//! The zoomed-out view: a clear layer over the whole screen where the
//! compositor draws a snapshot of each window, scaled around the screen
//! center; the caller hides the real windows so that the wallpaper shows. The
//! compositor itself cannot zoom, but it scales a buffer for free (viewporter), so a frame only
//! moves and resizes subsurfaces: no client redraws anything.

use crate::compositor::ZoomView;
use crate::logic::{Screen, Window};
use std::ffi::c_char;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_shm::{self, Format};
use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm_pool};
use wayland_client::protocol::{wl_output, wl_subcompositor, wl_subsurface, wl_surface};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue};
use wayland_client::{QueueHandle, WEnum};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as handle, ext_foreign_toplevel_list_v1 as list,
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1 as sources, ext_image_capture_source_v1,
    ext_output_image_capture_source_manager_v1 as outputs,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1 as frame, ext_image_copy_capture_manager_v1 as copy,
    ext_image_copy_capture_session_v1 as session,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as layer_shell, zwlr_layer_surface_v1 as layer_surface,
};

/// Longest wait for the compositor: the daemon holds the mice while it waits.
const TIMEOUT: Duration = Duration::from_millis(500);

pub struct Overlay {
    queue: EventQueue<State>,
    state: State,
    screen: Screen,
    surface: wl_surface::WlSurface,
    background: wl_buffer::WlBuffer, // see-through
    globals: Globals,
    thumbs: Vec<Thumb>,
}

struct Globals {
    compositor: wl_compositor::WlCompositor,
    subcompositor: wl_subcompositor::WlSubcompositor,
    shm: wl_shm::WlShm,
    viewporter: wp_viewporter::WpViewporter,
    toplevels: sources::ExtForeignToplevelImageCaptureSourceManagerV1,
    outputs: outputs::ExtOutputImageCaptureSourceManagerV1,
    copy: copy::ExtImageCopyCaptureManagerV1,
}

/// A window's snapshot and where the window is on the canvas, relative to the screen.
struct Thumb {
    surface: wl_surface::WlSurface,
    sub: wl_subsurface::WlSubsurface,
    viewport: wp_viewport::WpViewport,
    rect: [f64; 4],
    /// The snapshot at full, half and quarter size, like a game's mipmaps:
    /// the compositor never shrinks one more than twice, which would make text
    /// shimmer. Each with its size, margin left out.
    levels: Vec<(wl_buffer::WlBuffer, (i32, i32))>,
    level: usize, // the one attached, none at first
}

/// The capture session of the screen itself, for `freeze`.
struct Still;

#[derive(Default)]
struct State {
    toplevels: Vec<(handle::ExtForeignToplevelHandleV1, String)>, // and their identifier
    formats: Vec<(i32, i32, Option<Format>)>,                     // per window
    still: (i32, i32, Option<Format>),                            // of the screen
    pending: usize,                                               // frames still being copied
    failed: bool,                                                 // a copy failed
    configured: Option<u32>,
    output: Option<wl_output::WlOutput>, // the screen the layer shows on
    shown: bool,                         // the last frame is on screen: like a game, draw only then
}

impl Overlay {
    /// A clear layer over the focused screen, `screen`: nothing on it yet.
    pub fn open(screen: Screen) -> io::Result<Overlay> {
        let conn = Connection::connect_to_env().map_err(io::Error::other)?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(io::Error::other)?;
        let qh = &queue.handle();
        let bind_err = |e| io::Error::other(format!("wayland: {e}"));
        let layers: layer_shell::ZwlrLayerShellV1 =
            globals.bind(qh, 1..=4, ()).map_err(bind_err)?;
        let _list: list::ExtForeignToplevelListV1 =
            globals.bind(qh, 1..=1, ()).map_err(bind_err)?;
        let found = Globals {
            compositor: globals.bind(qh, 4..=6, ()).map_err(bind_err)?,
            subcompositor: globals.bind(qh, 1..=1, ()).map_err(bind_err)?,
            shm: globals.bind(qh, 1..=1, ()).map_err(bind_err)?,
            viewporter: globals.bind(qh, 1..=1, ()).map_err(bind_err)?,
            toplevels: globals.bind(qh, 1..=1, ()).map_err(bind_err)?,
            outputs: globals.bind(qh, 1..=1, ()).map_err(bind_err)?,
            copy: globals.bind(qh, 1..=1, ()).map_err(bind_err)?,
        };
        // every screen: the layer's `enter` names the one it shows on
        globals.contents().with_list(|list| {
            for g in list.iter().filter(|g| g.interface == "wl_output") {
                let _: wl_output::WlOutput = globals.registry().bind(g.name, 1, qh, ());
            }
        });
        let surface = found.compositor.create_surface(qh, ());
        let layer = layers.get_layer_surface(
            &surface,
            None,
            layer_shell::Layer::Overlay,
            "infinite-desktop".into(),
            qh,
            (),
        );
        layer.set_anchor(layer_surface::Anchor::all());
        layer.set_exclusive_zone(-1);
        surface.commit();
        let mut state = State::default();
        wait(&mut queue, &mut state, |s| s.configured.is_some())?;
        layer.ack_configure(state.configured.unwrap_or_default());
        // see-through: the wallpaper shows, the real windows are hidden
        let (background, _) = buffer(&found.shm, qh, 1, 1, Format::Argb8888, &[0; 4])?;
        found
            .viewporter
            .get_viewport(&surface, qh, ())
            .set_destination(screen.w, screen.h);
        let mut overlay = Overlay {
            queue,
            state,
            screen,
            surface,
            background,
            globals: found,
            thumbs: Vec::new(),
        };
        overlay.cover(&overlay.background.clone())?;
        Ok(overlay)
    }

    /// Puts `buffer` under the snapshots, over the whole screen, and waits
    /// till it is on screen.
    fn cover(&mut self, buffer: &wl_buffer::WlBuffer) -> io::Result<()> {
        self.surface.attach(Some(buffer), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.state.shown = false;
        self.surface.frame(&self.queue.handle(), ());
        self.surface.commit();
        wait(&mut self.queue, &mut self.state, |s| s.shown)
    }

    fn copy(
        &self,
        session: &session::ExtImageCopyCaptureSessionV1,
        buffer: &wl_buffer::WlBuffer,
        w: i32,
        h: i32,
    ) {
        let frame = session.create_frame(&self.queue.handle(), ());
        frame.attach_buffer(buffer);
        frame.damage_buffer(0, 0, w, h);
        frame.capture();
    }
}

impl ZoomView for Overlay {
    /// Covers the screen with a still of itself: windows moved meanwhile
    /// are not seen, for compositors that only capture windows on screen.
    fn freeze(&mut self) -> io::Result<()> {
        let qh = &self.queue.handle();
        wait(&mut self.queue, &mut self.state, |s| s.output.is_some())?;
        let Some(output) = self.state.output.clone() else {
            return Err(io::Error::other("no screen for the zoomed-out view"));
        };
        let source = self.globals.outputs.create_source(&output, qh, ());
        let session = self
            .globals
            .copy
            .create_session(&source, copy::Options::empty(), qh, Still);
        wait(&mut self.queue, &mut self.state, |s| {
            s.still.0 > 0 && s.still.2.is_some()
        })?;
        let (w, h, format) = self.state.still;
        let (still, _) = buffer(
            &self.globals.shm,
            qh,
            w,
            h,
            format.unwrap_or(Format::Argb8888),
            &[],
        )?;
        self.copy(&session, &still, w, h);
        self.state.pending = 1;
        wait(&mut self.queue, &mut self.state, |s| s.pending == 0)?;
        if self.state.failed {
            return Err(io::Error::other("the screen could not be captured"));
        }
        self.cover(&still)
    }

    /// Snapshots `windows`, bottom first, at their place on the canvas:
    /// every one, or none, as a window left out would hide without one.
    fn capture(&mut self, windows: &[Window]) -> io::Result<()> {
        let qh = &self.queue.handle();
        self.state.formats = vec![(0, 0, None); windows.len()];
        let id = |s: &State, w: &Window| s.toplevels.iter().position(|(_, id)| *id == w.id);
        wait(&mut self.queue, &mut self.state, |s| {
            windows.iter().all(|w| id(s, w).is_some())
        })?;
        let sessions: Vec<_> = windows
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let toplevel = &self.state.toplevels[id(&self.state, w).unwrap_or_default()].0;
                let source = self.globals.toplevels.create_source(toplevel, qh, ());
                self.globals
                    .copy
                    .create_session(&source, copy::Options::empty(), qh, i)
            })
            .collect();
        wait(&mut self.queue, &mut self.state, |s| {
            s.formats.iter().all(|f| f.0 > 0 && f.2.is_some())
        })?;
        let mut captures = Vec::new();
        for (session, &(w, h, format)) in sessions.iter().zip(&self.state.formats) {
            let format = format.unwrap_or(Format::Argb8888); // known since the wait
            let (buffer, file) = buffer(&self.globals.shm, qh, w, h, format, &[])?;
            self.copy(session, &buffer, w, h);
            captures.push((buffer, file, (w, h, format)));
        }
        self.state.pending = captures.len();
        // some compositors copy as the screen redraws: have it redraw
        self.surface.damage_buffer(0, 0, 1, 1);
        self.surface.commit();
        wait(&mut self.queue, &mut self.state, |s| s.pending == 0)?;
        if self.state.failed {
            return Err(io::Error::other("a window could not be captured"));
        }
        for ((capture, file, (mut w, mut h, format)), window) in captures.into_iter().zip(windows) {
            let mut pixels = vec![0; (w * h * 4) as usize];
            file.read_exact_at(&mut pixels, 0)?;
            capture.destroy(); // copied out: its memory goes with the file
            let mut levels = Vec::new();
            for level in 0..=2 {
                if level > 0 && w > 1 && h > 1 {
                    pixels = half(&pixels, w, h);
                    (w, h) = (w / 2, h / 2);
                }
                let padded = pad(&pixels, w, h, format == Format::Xrgb8888);
                let m = 2 * MARGIN as i32;
                let (snapshot, _) = buffer(
                    &self.globals.shm,
                    qh,
                    w + m,
                    h + m,
                    Format::Argb8888,
                    &padded,
                )?;
                levels.push((snapshot, (w, h)));
            }
            let thumb = self.globals.compositor.create_surface(qh, ());
            let (sx, sy) = (self.screen.x, self.screen.y);
            self.thumbs.push(Thumb {
                sub: self
                    .globals
                    .subcompositor
                    .get_subsurface(&thumb, &self.surface, qh, ()),
                viewport: self.globals.viewporter.get_viewport(&thumb, qh, ()),
                surface: thumb,
                rect: [window.x - sx, window.y - sy, window.w, window.h].map(f64::from),
                levels,
                level: usize::MAX,
            });
        }
        Ok(())
    }

    /// The snapshots at their place, see-through around them, on screen:
    /// over the real windows, before they hide.
    fn show(&mut self) -> io::Result<()> {
        self.surface.attach(Some(&self.background), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.frame(1.0, 0, 0)?;
        wait(&mut self.queue, &mut self.state, |s| s.shown)
    }

    /// Draws the canvas at `scale`, after the windows moved by `dx`, `dy`, if
    /// the compositor has shown the last frame: frames never queue up behind
    /// the screen.
    fn frame(&mut self, scale: f64, dx: i32, dy: i32) -> io::Result<()> {
        for t in &mut self.thumbs {
            t.rect[0] += f64::from(dx);
            t.rect[1] += f64::from(dy);
        }
        read(&mut self.queue, Duration::ZERO)?;
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(io::Error::other)?;
        if !self.state.shown {
            return Ok(());
        }
        let center = (
            f64::from(self.screen.w) / 2.0,
            f64::from(self.screen.h) / 2.0,
        );
        let level = ((1.0 / scale).log2().floor() as usize).min(2);
        for t in &mut self.thumbs {
            if level != t.level {
                t.level = level;
                t.surface.attach(Some(&t.levels[level].0), 0, 0);
                t.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            }
            let ([x, y, w, h], source) = place(t.rect, center, scale);
            let [sx, sy, sw, sh] = to_buffer(source, (t.rect[2], t.rect[3]), t.levels[level].1);
            t.sub.set_position(x, y);
            t.viewport.set_source(sx, sy, sw, sh);
            t.viewport.set_destination(w, h);
            t.surface.commit(); // applied with the parent: one atomic frame
        }
        self.state.shown = false;
        self.surface.frame(&self.queue.handle(), ());
        self.surface.commit();
        self.queue.flush().map_err(io::Error::other)
    }

    /// Waits until what was asked of the compositor so far is on screen.
    fn settle(&mut self) -> io::Result<()> {
        wait(&mut self.queue, &mut self.state, |s| s.shown)?;
        self.state.shown = false;
        self.surface.frame(&self.queue.handle(), ());
        self.surface.commit();
        wait(&mut self.queue, &mut self.state, |s| s.shown)
    }
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn poll(fds: *mut PollFd, n: u64, timeout: i32) -> i32;
}

/// Dispatches events until `ready`, for at most `TIMEOUT`.
fn wait(
    queue: &mut EventQueue<State>,
    state: &mut State,
    ready: impl Fn(&State) -> bool,
) -> io::Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        queue.dispatch_pending(state).map_err(io::Error::other)?;
        if ready(state) {
            return Ok(());
        }
        queue.flush().map_err(io::Error::other)?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "the compositor did not answer",
            ));
        }
        read(queue, left)?;
    }
}

/// Reads what came from the compositor, waiting for it at most `timeout`.
fn read(queue: &mut EventQueue<State>, timeout: Duration) -> io::Result<()> {
    let Some(guard) = queue.prepare_read() else {
        return Ok(()); // already read, waiting in the queue
    };
    if !timeout.is_zero() {
        let mut pollfd = PollFd {
            fd: guard.connection_fd().as_raw_fd(),
            events: 1, // POLLIN
            revents: 0,
        };
        // SAFETY: one valid pollfd; the connection outlives the call.
        unsafe { poll(&mut pollfd, 1, timeout.as_millis() as i32) };
    }
    match guard.read() {
        Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        result => result.map(drop).map_err(io::Error::other),
    }
}

extern "C" {
    fn memfd_create(name: *const c_char, flags: u32) -> i32;
}

/// A `w`×`h` shared-memory buffer, starting with `pixels`, and its memory.
fn buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<State>,
    w: i32,
    h: i32,
    format: Format,
    pixels: &[u8],
) -> io::Result<(wl_buffer::WlBuffer, File)> {
    const MFD_CLOEXEC: u32 = 1;
    // SAFETY: a plain syscall; the fd is checked, then owned by the File.
    let mut file = unsafe {
        let fd = memfd_create(c"infinite-desktop".as_ptr(), MFD_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_fd(fd)
    };
    let size = w * h * 4;
    file.set_len(size as u64)?;
    file.write_all(pixels)?;
    let pool = shm.create_pool(file.as_fd(), size, qh, ());
    let buffer = pool.create_buffer(0, w, h, w * 4, format, qh, ());
    pool.destroy(); // the buffer keeps the memory
    Ok((buffer, file))
}

/// Clear pixels around each snapshot: the compositor blends the window's edge with
/// them, so the edge sits between pixels and glides instead of stepping, the
/// way games smooth the edges of sprites.
const MARGIN: f64 = 2.0;

/// Where to draw a window of `rect` zoomed by `scale` around `center`: the
/// whole pixels that cover it, and the part of the window, in window pixels
/// and reaching into the margin, that the zoom puts there. The content keeps
/// its exact place and size from frame to frame instead of snapping to pixels.
fn place(rect: [f64; 4], center: (f64, f64), scale: f64) -> ([i32; 4], [f64; 4]) {
    let [x, y, w, h] = rect;
    let (left, top) = (
        center.0 + (x - center.0) * scale,
        center.1 + (y - center.1) * scale,
    );
    let (x0, y0) = (left.floor(), top.floor());
    let (x1, y1) = ((left + w * scale).ceil(), (top + h * scale).ceil());
    (
        [x0, y0, x1 - x0, y1 - y0].map(|v| v as i32),
        [x0 - left, y0 - top, x1 - x0, y1 - y0].map(|v| v / scale),
    )
}

/// `source`, in window pixels, in the padded buffer of the window at `size`.
fn to_buffer(source: [f64; 4], window: (f64, f64), size: (i32, i32)) -> [f64; 4] {
    let (bw, bh) = (f64::from(size.0), f64::from(size.1));
    let (kx, ky) = (bw / window.0, bh / window.1);
    let x = (MARGIN + source[0] * kx).clamp(0.0, bw);
    let y = (MARGIN + source[1] * ky).clamp(0.0, bh);
    let (w, h) = (bw + 2.0 * MARGIN - x, bh + 2.0 * MARGIN - y);
    [x, y, (source[2] * kx).min(w), (source[3] * ky).min(h)]
}

/// `pixels` of a `w`×`h` image inside a clear margin, made opaque if the
/// window sent no alpha.
fn pad(pixels: &[u8], w: i32, h: i32, opaque: bool) -> Vec<u8> {
    let (line, side) = (w as usize * 4, MARGIN as usize * 4);
    let row = line + 2 * side;
    let mut out = vec![0; row * MARGIN as usize]; // the rows above
    for src in pixels.chunks(line).take(h as usize) {
        out.resize(out.len() + side, 0);
        for p in src.chunks(4) {
            out.extend([p[0], p[1], p[2], if opaque { 255 } else { p[3] }]);
        }
        out.resize(out.len() + side, 0);
    }
    out.resize(out.len() + row * MARGIN as usize, 0); // and below
    out
}

/// `pixels` of a `w`×`h` image at half size, each pixel the mean of four.
fn half(pixels: &[u8], w: i32, h: i32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = Vec::with_capacity(w / 2 * (h / 2) * 4);
    for y in (0..h - h % 2).step_by(2) {
        for x in (0..w - w % 2).step_by(2) {
            for c in 0..4 {
                let at = |x: usize, y: usize| u16::from(pixels[(y * w + x) * 4 + c]);
                let sum = at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1);
                out.push(((sum + 2) / 4) as u8);
            }
        }
    }
    out
}

impl Dispatch<list::ExtForeignToplevelListV1, ()> for State {
    fn event(
        _: &mut State,
        _: &list::ExtForeignToplevelListV1,
        _: list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }

    event_created_child!(State, list::ExtForeignToplevelListV1, [
        list::EVT_TOPLEVEL_OPCODE => (handle::ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<handle::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut State,
        toplevel: &handle::ExtForeignToplevelHandleV1,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let handle::Event::Identifier { identifier } = event {
            state.toplevels.push((toplevel.clone(), identifier));
        }
    }
}

/// Keyed by the window's index.
impl Dispatch<session::ExtImageCopyCaptureSessionV1, usize> for State {
    fn event(
        state: &mut State,
        _: &session::ExtImageCopyCaptureSessionV1,
        event: session::Event,
        &i: &usize,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            session::Event::BufferSize { width, height } => {
                (state.formats[i].0, state.formats[i].1) = (width as i32, height as i32);
            }
            // the first of the two that `pad` and `half` know
            session::Event::ShmFormat {
                format: WEnum::Value(format @ (Format::Argb8888 | Format::Xrgb8888)),
            } => {
                state.formats[i].2.get_or_insert(format);
            }
            _ => {}
        }
    }
}

impl Dispatch<session::ExtImageCopyCaptureSessionV1, Still> for State {
    fn event(
        state: &mut State,
        _: &session::ExtImageCopyCaptureSessionV1,
        event: session::Event,
        _: &Still,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            session::Event::BufferSize { width, height } => {
                (state.still.0, state.still.1) = (width as i32, height as i32);
            }
            session::Event::ShmFormat {
                format: WEnum::Value(format @ (Format::Argb8888 | Format::Xrgb8888)),
            } => {
                state.still.2.get_or_insert(format);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(
        state: &mut State,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wl_surface::Event::Enter { output } = event {
            state.output = Some(output);
        }
    }
}

impl Dispatch<frame::ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut State,
        frame: &frame::ExtImageCopyCaptureFrameV1,
        event: frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let frame::Event::Ready | frame::Event::Failed { .. } = event {
            state.failed |= matches!(event, frame::Event::Failed { .. });
            state.pending -= 1;
            frame.destroy();
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut State,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        state.shown = true; // the only event: done
    }
}

impl Dispatch<layer_surface::ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut State,
        _: &layer_surface::ZwlrLayerSurfaceV1,
        event: layer_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let layer_surface::Event::Configure { serial, .. } = event {
            state.configured = Some(serial);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut State,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }
}

delegate_noop!(State: wl_compositor::WlCompositor);
delegate_noop!(State: wl_subcompositor::WlSubcompositor);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: outputs::ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: wl_subsurface::WlSubsurface);
delegate_noop!(State: wp_viewporter::WpViewporter);
delegate_noop!(State: wp_viewport::WpViewport);
delegate_noop!(State: layer_shell::ZwlrLayerShellV1);
delegate_noop!(State: sources::ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(State: ext_image_capture_source_v1::ExtImageCaptureSourceV1);
delegate_noop!(State: copy::ExtImageCopyCaptureManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_averages_each_square_of_four() {
        #[rustfmt::skip]
        let pixels = [
            0, 10, 20, 255,  4, 10, 20, 255,  9, 9, 9, 9,
            8, 10, 20, 255,  0, 10, 24, 255,  9, 9, 9, 9,
        ];
        assert_eq!(half(&pixels, 3, 2), [3, 10, 21, 255], "odd column dropped");
    }

    #[test]
    fn place_covers_the_window_where_the_zoom_puts_it() {
        let rect = [-655.0, 20.0, 1270.0, 1401.0];
        for scale in [1.0, 0.937, 0.5, 0.3311, 0.25] {
            let (l, t) = (
                1280.0 + (rect[0] - 1280.0) * scale,
                720.0 + (rect[1] - 720.0) * scale,
            );
            let ([x, y, w, h], [sx, sy, sw, sh]) = place(rect, (1280.0, 720.0), scale);
            let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
            // the source shown in the whole pixels is exactly what the zoom puts there
            assert!(close(f64::from(x), l + sx * scale), "{scale}");
            assert!(close(f64::from(y), t + sy * scale), "{scale}");
            assert!(close(f64::from(w), sw * scale) && close(f64::from(h), sh * scale));
            // the whole window, and at most a pixel of the margin around it
            assert!(sx <= 0.0 && sy <= 0.0 && sx + sw >= 1270.0 && sy + sh >= 1401.0);
            assert!(-sx < 1.0 / scale && sx + sw - 1270.0 < 1.0 / scale);
        }
        let whole = place(rect, (1280.0, 720.0), 1.0);
        assert_eq!(whole, ([-655, 20, 1270, 1401], [0.0, 0.0, 1270.0, 1401.0]));
    }

    #[test]
    fn to_buffer_reaches_into_the_margin_of_an_odd_sized_mipmap() {
        // a 1271 px wide window halves to 635 px, not 635.5
        let k = 635.0 / 1271.0;
        let [x, _, w, _] = to_buffer([-1.5, 0.0, 1273.0, 1401.0], (1271.0, 1401.0), (635, 700));
        assert!((x - (MARGIN - 1.5 * k)).abs() < 1e-9);
        assert!(x >= 0.0 && x + w <= 635.0 + 2.0 * MARGIN, "{x} {w}");
    }

    #[test]
    fn pad_surrounds_with_clear_pixels_and_makes_opaque() {
        let padded = pad(&[1, 2, 3, 0], 1, 1, true);
        let side = 1 + 2 * MARGIN as usize;
        assert_eq!(padded.len(), side * side * 4);
        let at = |x: usize, y: usize| &padded[(y * side + x) * 4..][..4];
        assert_eq!(at(MARGIN as usize, MARGIN as usize), [1, 2, 3, 255]);
        assert_eq!(at(0, 0), [0, 0, 0, 0]);
        assert_eq!(
            pad(&[1, 2, 3, 7], 1, 1, false)[(side + 1) * 4 * MARGIN as usize + 3],
            7
        );
    }
}
