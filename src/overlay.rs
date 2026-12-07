//! The zoomed-out view: a clear layer over the wallpaper, under the bars, where the
//! compositor draws a snapshot of each window, scaled around the screen
//! center; the caller hides the real windows so that the wallpaper shows. The
//! compositor itself cannot zoom, but it scales a buffer for free (viewporter), so a frame only
//! moves and resizes subsurfaces: no client redraws anything.

use crate::compositor::{Decoration, Shadow};
use crate::logic::{Screen, Window};
use std::env;
use std::ffi::c_char;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::os::unix::fs::FileExt;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_shm::{self, Format};
use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm_pool};
use wayland_client::protocol::{wl_pointer, wl_region, wl_seat, wl_subcompositor};
use wayland_client::protocol::{wl_subsurface, wl_surface};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue};
use wayland_client::{QueueHandle, WEnum};
use wayland_cursor::CursorTheme;
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1 as effects, ext_background_effect_surface_v1 as effect,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as handle, ext_foreign_toplevel_list_v1 as list,
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1 as sources, ext_image_capture_source_v1,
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
    /// Only kept: the view goes with it.
    _layer: layer_surface::ZwlrLayerSurfaceV1,
    /// A clear pixel over the whole screen, the wallpaper showing through.
    background: wl_buffer::WlBuffer,
    /// The compositor's blur behind the windows, like behind the real ones:
    /// asked by the view itself, as Hyprland blurs no subsurface.
    effect: Option<effect::ExtBackgroundEffectSurfaceV1>,
    globals: Globals,
    thumbs: Vec<Thumb>,
    /// The smaller levels of the thumbnails, made meanwhile: only needed
    /// under half the size, they held the zoom back.
    smaller: Option<Receiver<Vec<Levels>>>,
    /// Each thumbnail's full-size image, for the sharp ones.
    images: Arc<Vec<Image>>,
    last: f64,    // the scale of the last frame
    nudged: bool, // a window moved on its own since the last frame
    sharp: Sharp,
    /// The window held by the mouse: it stays where it is while the rest moves.
    held: Option<usize>,
    conn: Connection,
    /// The cursor drawn by the view itself, from the user's theme.
    cursor: Option<Cursor>,
}

/// A copy of the cursor, on top of the thumbnails, where the view puts it:
/// the real one, held still or walked by the daemon, is hidden over the view.
struct Cursor {
    _theme: CursorTheme, // owns the image
    _surface: wl_surface::WlSurface,
    sub: wl_subsurface::WlSubsurface,
    hotspot: (i32, i32),
}

/// The thumbnails made at the very size they show while the zoom rests:
/// shrunk by the compositor, text blurs and shimmers.
enum Sharp {
    None,
    Coming(Receiver<Vec<Placed>>),
    Shown(Vec<wl_buffer::WlBuffer>),
}

struct Globals {
    compositor: wl_compositor::WlCompositor,
    subcompositor: wl_subcompositor::WlSubcompositor,
    shm: wl_shm::WlShm,
    viewporter: wp_viewporter::WpViewporter,
    toplevels: sources::ExtForeignToplevelImageCaptureSourceManagerV1,
    copy: copy::ExtImageCopyCaptureManagerV1,
    effects: Option<effects::ExtBackgroundEffectManagerV1>, // the compositor's blur
    _seat: Option<wl_seat::WlSeat>, // for the pointer, the one held still by the pan
}

/// A window's snapshot and where the window is on the canvas, relative to the screen.
struct Thumb {
    surface: wl_surface::WlSurface,
    sub: wl_subsurface::WlSubsurface,
    viewport: wp_viewport::WpViewport,
    rect: [f64; 4],
    window: usize, // its index in the captured windows
    image: usize,  // its index in `images`
    /// The snapshot at full size and halved down to 1/16, like a game's mipmaps:
    /// the compositor never shrinks one more than twice, which would make text
    /// shimmer. Each with its size, margin left out.
    levels: Vec<(wl_buffer::WlBuffer, (i32, i32))>,
    level: Level, // the one attached, none at first
    /// The window's corners, rounding and power, blurred behind; none for a shadow.
    corners: Option<(f64, f64)>,
}

/// What a thumbnail shows.
#[derive(Clone, Copy, PartialEq)]
enum Level {
    /// Nothing: off screen, shown again with a buffer.
    None,
    /// Its sharp image, made while the zoom rests.
    Sharp,
    /// One of its `levels`.
    Mip(usize),
}

#[derive(Default)]
struct State {
    toplevels: Vec<(handle::ExtForeignToplevelHandleV1, String)>, // and their identifier
    formats: Vec<(i32, i32, Option<Format>)>,                     // per window
    pending: usize,                                               // frames still being copied
    copied: Vec<bool>,                                            // per window
    failed: bool,                                                 // a copy failed
    configured: Option<u32>,
    shown: bool, // the last frame is on screen: like a game, draw only then
    blur: bool,  // the compositor blurs behind surfaces that ask
    pointer: Option<wl_pointer::WlPointer>,
    at: Option<(f64, f64)>, // where the pointer is on the view, if on it
    entered: Option<u32>,   // the serial of the pointer coming onto the view
    hide: bool,             // no cursor over the view
}

impl Overlay {
    /// A clear layer on the focused screen, `screen`, under the windows and
    /// panels: nothing on it yet.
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
            copy: globals.bind(qh, 1..=1, ()).map_err(bind_err)?,
            effects: globals.bind(qh, 1..=1, ()).ok(),
            _seat: globals.bind(qh, 1..=1, ()).ok(),
        };
        let surface = found.compositor.create_surface(qh, ());
        let layer = layers.get_layer_surface(
            &surface,
            None,
            layer_shell::Layer::Bottom,
            "infinite-desktop".into(),
            qh,
            (),
        );
        // clicks go through: it may be made ahead, while the pan goes on
        let region = found.compositor.create_region(qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        layer.set_anchor(layer_surface::Anchor::all());
        layer.set_exclusive_zone(-1);
        surface.commit();
        let mut state = State::default();
        wait(&mut queue, &mut state, "configure", |s| {
            s.configured.is_some()
        })?;
        layer.ack_configure(state.configured.expect("configured since the wait"));
        let effect = found
            .effects
            .as_ref()
            .filter(|_| state.blur)
            .map(|e| e.get_background_effect(&surface, qh, ()));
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
            _layer: layer,
            background,
            effect,
            globals: found,
            thumbs: Vec::new(),
            smaller: None,
            images: Arc::default(),
            last: 1.0,
            nudged: false,
            sharp: Sharp::None,
            held: None,
            conn,
            cursor: None,
        };
        overlay.cover(&overlay.background.clone())?;
        Ok(overlay)
    }

    /// Snapshots `windows`, bottom first, at their place on the canvas:
    /// every one, or none, as a window left out would hide without one. Drawn
    /// with `decoration` and as opaque as `opacity` says, its active colors
    /// around the last one when `focused`.
    pub fn capture(
        &mut self,
        windows: &[Window],
        decoration: &Decoration,
        opacity: &[f64],
        focused: bool,
    ) -> io::Result<()> {
        let qh = &self.queue.handle();
        self.state.formats = vec![(0, 0, None); windows.len()];
        let id = |s: &State, w: &Window| s.toplevels.iter().position(|(_, id)| *id == w.id);
        wait(
            &mut self.queue,
            &mut self.state,
            "the windows listed",
            |s| windows.iter().all(|w| id(s, w).is_some()),
        )?;
        let sessions: Vec<_> = windows
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let toplevel =
                    &self.state.toplevels[id(&self.state, w).expect("listed since the wait")].0;
                let source = self.globals.toplevels.create_source(toplevel, qh, ());
                self.globals
                    .copy
                    .create_session(&source, copy::Options::empty(), qh, i)
            })
            .collect();
        wait(
            &mut self.queue,
            &mut self.state,
            "the capture formats",
            |s| s.formats.iter().all(|f| f.0 > 0 && f.2.is_some()),
        )?;
        let mut captures = Vec::new();
        self.state.copied = vec![false; windows.len()];
        for (i, (session, &(w, h, format))) in sessions.iter().zip(&self.state.formats).enumerate()
        {
            let format = format.expect("known since the wait");
            let (buffer, file) = buffer(&self.globals.shm, qh, w, h, format, &[])?;
            self.copy(session, &buffer, w, h, i);
            captures.push((buffer, file, (w, h, format)));
        }
        self.state.pending = captures.len();
        // some compositors copy as the screen redraws: have it redraw
        self.surface.damage_buffer(0, 0, 1, 1);
        self.surface.commit();
        wait(&mut self.queue, &mut self.state, "the copies", |s| {
            s.pending == 0
        })
        .map_err(|e| {
            let missing: Vec<_> = windows
                .iter()
                .zip(&self.state.copied)
                .filter(|(_, done)| !**done)
                .map(|(w, _)| format!("{} at {},{} {}x{}", w.id, w.x, w.y, w.w, w.h))
                .collect();
            io::Error::new(e.kind(), format!("{e} ({})", missing.join(", ")))
        })?;
        if self.state.failed {
            return Err(io::Error::other("a window could not be captured"));
        }
        let last = windows.len().saturating_sub(1);
        let screen = (self.screen.x, self.screen.y);
        // each window, then each shadow, on a core of its own: one after the
        // other, they held the zoom back for a quarter of a second
        let prepared: Vec<_> = std::thread::scope(|scope| {
            let jobs: Vec<_> = captures
                .iter()
                .zip(windows)
                .enumerate()
                .map(|(i, ((_, file, (w, h, format)), window))| {
                    let active = focused && i == last;
                    let alpha = opacity[i];
                    let (w, h, format) = (*w, *h, *format);
                    let rect = [window.x - screen.0, window.y - screen.1, window.w, window.h]
                        .map(f64::from);
                    let shade = decoration
                        .shadow
                        .as_ref()
                        .map(|s| scope.spawn(move || shade(w, h, rect, decoration, s, active)));
                    let thumb = scope.spawn(move || -> io::Result<_> {
                        let mut pixels = vec![0; (w * h * 4) as usize];
                        file.read_exact_at(&mut pixels, 0)?;
                        Ok(prepare(
                            (pixels, w, h),
                            format,
                            rect,
                            decoration,
                            active,
                            alpha,
                        ))
                    });
                    (shade, thumb)
                })
                .collect();
            let mut prepared = Vec::new();
            for (i, (shade, thumb)) in jobs.into_iter().enumerate() {
                if let Some(shade) = shade {
                    prepared.push((shade.join().expect("a shadow panicked"), None, i));
                }
                let corners = Some((decoration.rounding, decoration.power));
                prepared.push((thumb.join().expect("a thumbnail panicked")?, corners, i));
            }
            io::Result::Ok(prepared)
        })?;
        for (capture, _, _) in captures {
            capture.destroy(); // copied out: its memory goes with the file
        }
        let mut full = Vec::new();
        for (
            Prepared {
                image,
                padded,
                rect,
            },
            corners,
            window,
        ) in prepared
        {
            let levels = vec![(padded, image.1, image.2)];
            let thumb = self.thumb(levels, rect, corners, window)?;
            self.thumbs.push(thumb);
            full.push(image);
        }
        let full = Arc::new(full);
        self.images = Arc::clone(&full);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let smaller = par_map(full.iter(), |(pixels, w, h)| smaller(pixels, *w, *h));
            let _ = tx.send(smaller); // none when the zoom is over
        });
        self.smaller = Some(rx);
        Ok(())
    }

    /// Shared memory buffers of `prepared` levels, each with its size.
    fn buffers(&self, prepared: Levels) -> io::Result<Vec<(wl_buffer::WlBuffer, (i32, i32))>> {
        let m = 2 * MARGIN as i32;
        let qh = &self.queue.handle();
        prepared
            .into_iter()
            .map(|(padded, w, h)| {
                let (snapshot, _) = buffer(
                    &self.globals.shm,
                    qh,
                    w + m,
                    h + m,
                    Format::Argb8888,
                    &padded,
                )?;
                Ok((snapshot, (w, h)))
            })
            .collect()
    }

    /// A subsurface showing the `prepared` levels of an image over `rect` of
    /// the screen, blurred behind within its `corners` if it has some.
    fn thumb(
        &mut self,
        prepared: Levels,
        rect: [f64; 4],
        corners: Option<(f64, f64)>,
        window: usize,
    ) -> io::Result<Thumb> {
        let qh = &self.queue.handle();
        let levels = self.buffers(prepared)?;
        let surface = self.globals.compositor.create_surface(qh, ());
        // the pointer goes through to the view, which says where it is
        let region = self.globals.compositor.create_region(qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        Ok(Thumb {
            window,
            image: self.thumbs.len(),
            corners,
            sub: self
                .globals
                .subcompositor
                .get_subsurface(&surface, &self.surface, qh, ()),
            viewport: self.globals.viewporter.get_viewport(&surface, qh, ()),
            surface,
            rect,
            levels,
            level: Level::None,
        })
    }

    /// The snapshots at their place, see-through around them, sent without
    /// waiting: the windows hide in the same frame, never shown twice.
    pub fn show(&mut self) -> io::Result<()> {
        self.surface.set_input_region(None); // the pointer, held still by the pan, on it
        self.surface.attach(Some(&self.background), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.frame(1.0, 0, 0)
    }

    /// Puts `buffer` under the snapshots, over the whole screen, and waits
    /// till it is on screen.
    fn cover(&mut self, buffer: &wl_buffer::WlBuffer) -> io::Result<()> {
        self.surface.attach(Some(buffer), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.state.shown = false;
        self.surface.frame(&self.queue.handle(), ());
        self.surface.commit();
        wait(&mut self.queue, &mut self.state, "the frame shown", |s| {
            s.shown
        })
    }

    fn copy(
        &self,
        session: &session::ExtImageCopyCaptureSessionV1,
        buffer: &wl_buffer::WlBuffer,
        w: i32,
        h: i32,
        i: usize,
    ) {
        let frame = session.create_frame(&self.queue.handle(), i);
        frame.attach_buffer(buffer);
        frame.damage_buffer(0, 0, w, h);
        frame.capture();
    }

    /// Moves the snapshots by `dx`, `dy` on the screen, for the next frame,
    /// but the one held.
    pub fn shift(&mut self, dx: i32, dy: i32) {
        for t in self
            .thumbs
            .iter_mut()
            .filter(|t| Some(t.window) != self.held)
        {
            t.rect[0] += f64::from(dx);
            t.rect[1] += f64::from(dy);
        }
    }

    /// The window under the pointer at `scale`, the topmost.
    pub fn pick(&self, scale: f64) -> Option<usize> {
        let center = (
            f64::from(self.screen.w) / 2.0,
            f64::from(self.screen.h) / 2.0,
        );
        let windows = self.thumbs.iter().filter(|t| t.corners.is_some());
        hit(
            windows.map(|t| (t.window, t.rect)),
            self.state.at?,
            center,
            scale,
        )
    }

    /// Draws the cursor itself from now on, on top, at `cursor_to`; the real
    /// one is hidden over the view, from when the compositor says it is on it.
    pub fn own_cursor(&mut self) -> io::Result<()> {
        self.state.hide = true;
        if let (Some(pointer), Some(serial)) = (&self.state.pointer, self.state.entered) {
            pointer.set_cursor(serial, None, 0, 0);
        }
        let size = env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(24);
        let mut theme = CursorTheme::load(&self.conn, self.globals.shm.clone(), size)
            .map_err(io::Error::other)?;
        let name = if theme.get_cursor("default").is_some() {
            "default"
        } else {
            "left_ptr"
        };
        let image = &theme
            .get_cursor(name)
            .ok_or_else(|| io::Error::other("no cursor in the theme"))?[0];
        let (hx, hy) = image.hotspot();
        let qh = &self.queue.handle();
        let surface = self.globals.compositor.create_surface(qh, ());
        let sub = (self.globals.subcompositor).get_subsurface(&surface, &self.surface, qh, ());
        let region = self.globals.compositor.create_region(qh, ());
        surface.set_input_region(Some(&region)); // the view's pointer, not its own
        region.destroy();
        if let Some(top) = self.thumbs.last() {
            sub.place_above(&top.surface);
        }
        surface.attach(Some(image), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        surface.commit();
        let hotspot = (
            i32::try_from(hx).unwrap_or(0),
            i32::try_from(hy).unwrap_or(0),
        );
        self.cursor = Some(Cursor {
            _theme: theme,
            _surface: surface,
            sub,
            hotspot,
        });
        self.queue.flush().map_err(io::Error::other)
    }

    /// Where the drawn cursor points, from the next frame.
    pub fn cursor_to(&mut self, (x, y): (f64, f64)) {
        if let Some(c) = &self.cursor {
            let at = (x.round() as i32, y.round() as i32);
            c.sub.set_position(at.0 - c.hotspot.0, at.1 - c.hotspot.1);
        }
    }

    /// Moves `window` on the canvas, alone.
    pub fn move_window(&mut self, window: usize, dx: f64, dy: f64) {
        self.nudged = true;
        for t in self.thumbs.iter_mut().filter(|t| t.window == window) {
            t.rect[0] += dx;
            t.rect[1] += dy;
        }
    }

    /// Where the real pointer is on the view, once the compositor has said.
    pub fn pointer(&self) -> Option<(f64, f64)> {
        self.state.at
    }

    /// Where `window` shows at scale 1.
    pub fn rect(&self, window: usize) -> Option<[f64; 4]> {
        self.thumbs
            .iter()
            .find(|t| t.window == window && t.corners.is_some())
            .map(|t| t.rect)
    }

    /// The middle of the screen, which the zoom goes around.
    pub fn center(&self) -> (f64, f64) {
        (
            f64::from(self.screen.w) / 2.0,
            f64::from(self.screen.h) / 2.0,
        )
    }

    /// Shifts the whole canvas, the held window too.
    pub fn slide(&mut self, dx: f64, dy: f64) {
        for t in &mut self.thumbs {
            t.rect[0] += dx;
            t.rect[1] += dy;
        }
    }

    /// Holds `window`, on top of the others, or lets it go.
    pub fn hold(&mut self, window: Option<usize>) {
        self.held = window;
        let Some(window) = window else { return };
        // its shadow then itself, after the others, in their order
        let (mut held, others): (Vec<_>, Vec<_>) =
            self.thumbs.drain(..).partition(|t| t.window == window);
        self.thumbs = others;
        if let Some(top) = self.thumbs.last() {
            let mut below = top.surface.clone();
            for t in &held {
                t.sub.place_above(&below);
                below = t.surface.clone();
            }
        }
        self.thumbs.append(&mut held);
    }

    /// While `scale` rests, makes the sharp thumbnails meanwhile, then shows
    /// them: true when they are on screen, nothing else to draw. Any move
    /// goes back to the levels.
    fn rest(&mut self, scale: f64, dx: i32, dy: i32, center: (f64, f64)) -> io::Result<bool> {
        let nudged = std::mem::take(&mut self.nudged);
        let still = scale == self.last && dx == 0 && dy == 0 && scale < 1.0 && !nudged;
        self.last = scale;
        if !still {
            if let Sharp::Shown(buffers) = std::mem::replace(&mut self.sharp, Sharp::None) {
                buffers.iter().for_each(wl_buffer::WlBuffer::destroy);
            }
            return Ok(false);
        }
        match &self.sharp {
            Sharp::None => {
                let images = Arc::clone(&self.images);
                // a shadow is blurred anyway: only the windows
                let rects: Vec<_> = self
                    .thumbs
                    .iter()
                    .map(|t| t.corners.map(|_| (t.image, t.rect)))
                    .collect();
                let screen = (self.screen.w, self.screen.h);
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let sharp = par_map(&rects, |&rect| {
                        let (image, rect) = rect?;
                        sharp(&images[image], rect, center, scale, screen)
                    });
                    let _ = tx.send(sharp); // none when the zoom moved on
                });
                self.sharp = Sharp::Coming(rx);
                Ok(false)
            }
            Sharp::Coming(rx) => {
                let Ok(sharp) = rx.try_recv() else {
                    return Ok(false);
                };
                let qh = &self.queue.handle();
                let mut buffers = Vec::new();
                for (t, image) in self.thumbs.iter_mut().zip(sharp) {
                    let Some((pixels, [x, y, w, h])) = image else {
                        continue; // a shadow, or off screen
                    };
                    let (buffer, _) =
                        buffer(&self.globals.shm, qh, w, h, Format::Argb8888, &pixels)?;
                    t.level = Level::Sharp; // a level again once the zoom moves
                    t.surface.attach(Some(&buffer), 0, 0);
                    t.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                    t.sub.set_position(x, y);
                    t.viewport.set_source(0.0, 0.0, f64::from(w), f64::from(h));
                    t.viewport.set_destination(w, h);
                    t.surface.commit();
                    buffers.push(buffer);
                }
                self.sharp = Sharp::Shown(buffers);
                self.state.shown = false;
                self.surface.frame(qh, ());
                self.surface.commit();
                self.queue.flush().map_err(io::Error::other)?;
                Ok(true)
            }
            Sharp::Shown(_) => Ok(true),
        }
    }

    /// Draws the canvas at `scale`, after the windows moved by `dx`, `dy`, if
    /// the compositor has shown the last frame: frames never queue up behind
    /// the screen.
    pub fn frame(&mut self, scale: f64, dx: i32, dy: i32) -> io::Result<()> {
        self.shift(dx, dy);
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
        if let Some(Ok(smaller)) = self.smaller.as_ref().map(Receiver::try_recv) {
            self.smaller = None;
            for (i, levels) in smaller.into_iter().enumerate() {
                let buffers = self.buffers(levels)?;
                let t = self.thumbs.iter_mut().find(|t| t.image == i);
                t.expect("one thumbnail per image").levels.extend(buffers);
            }
        }
        if self.rest(scale, dx, dy, center)? {
            return Ok(());
        }
        let wanted = ((1.0 / scale).log2().floor() as usize).min(LEVELS);
        let screen = (self.screen.w, self.screen.h);
        let mut blur = Vec::new();
        for t in &mut self.thumbs {
            let level = wanted.min(t.levels.len() - 1); // the smaller ones may come later
            let (dest, source) = place(t.rect, center, scale);
            let Some(([x, y, w, h], source)) = clip(dest, source, screen) else {
                if t.level != Level::None {
                    t.level = Level::None;
                    t.surface.attach(None, 0, 0);
                    t.surface.commit();
                }
                continue;
            };
            // the same buffer too, as Hyprland applies a new viewport only
            // with a buffer attached: a pixel of damage then
            let damage = if t.level == Level::Mip(level) {
                1
            } else {
                i32::MAX
            };
            t.level = Level::Mip(level);
            t.surface.attach(Some(&t.levels[level].0), 0, 0);
            t.surface.damage_buffer(0, 0, damage, damage);
            let [sx, sy, sw, sh] = to_buffer(source, (t.rect[2], t.rect[3]), t.levels[level].1);
            if let Some((r, power)) = t.corners {
                // the corners where the zoom puts them: the compositor cuts to the surface
                let corners = rounded(dest[2], dest[3], r * scale, power);
                blur.extend(
                    corners
                        .into_iter()
                        .map(|[rx, ry, rw, rh]| [rx + dest[0], ry + dest[1], rw, rh]),
                );
            }
            t.sub.set_position(x, y);
            t.viewport.set_source(sx, sy, sw, sh);
            t.viewport.set_destination(w, h);
            t.surface.commit(); // applied with the parent: one atomic frame
        }
        if let Some(effect) = &self.effect {
            let qh = &self.queue.handle();
            let region = region_of(&self.globals.compositor, qh, &blur);
            effect.set_blur_region(Some(&region));
            region.destroy(); // copied by the request
        }
        self.state.shown = false;
        self.surface.frame(&self.queue.handle(), ());
        self.surface.commit();
        self.queue.flush().map_err(io::Error::other)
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
    what: &str,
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
                format!("the compositor did not answer: {what}"),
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

/// Which of `windows`, bottom first, each with its `rect` on the screen, is
/// under `point` once zoomed by `scale` around `center`: the topmost.
fn hit(
    windows: impl DoubleEndedIterator<Item = (usize, [f64; 4])>,
    point: (f64, f64),
    center: (f64, f64),
    scale: f64,
) -> Option<usize> {
    let x = center.0 + (point.0 - center.0) / scale;
    let y = center.1 + (point.1 - center.1) / scale;
    windows
        .rev()
        .find(|(_, [rx, ry, w, h])| (*rx..rx + w).contains(&x) && (*ry..ry + h).contains(&y))
        .map(|(i, _)| i)
}

/// `dest` and its `source` cut to the `screen`: a compositor may squeeze a
/// subsurface that reaches past its parent. None when nothing is left.
fn clip(dest: [i32; 4], source: [f64; 4], screen: (i32, i32)) -> Option<([i32; 4], [f64; 4])> {
    let [x, y, w, h] = dest;
    let [mut sx, mut sy, mut sw, mut sh] = source;
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w).min(screen.0), (y + h).min(screen.1));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (kx, ky) = (sw / f64::from(w), sh / f64::from(h));
    sx += f64::from(x0 - x) * kx;
    sy += f64::from(y0 - y) * ky;
    sw = f64::from(x1 - x0) * kx;
    sh = f64::from(y1 - y0) * ky;
    Some(([x0, y0, x1 - x0, y1 - y0], [sx, sy, sw, sh]))
}

/// `image` of a window over `rect`, made at the very size and place the zoom
/// at `scale` around `center` puts it, cut to the `screen`: each pixel
/// resampled like `area`. With where it goes; none off screen.
fn sharp(
    image: &Image,
    rect: [f64; 4],
    center: (f64, f64),
    scale: f64,
    screen: (i32, i32),
) -> Placed {
    let (dest, _) = place(rect, center, scale);
    let ([x, y, w, h], _) = clip(dest, [0.0; 4], screen)?;
    let (pixels, iw, ih) = image;
    let (kx, ky) = (f64::from(*iw) / rect[2], f64::from(*ih) / rect[3]);
    let left = center.0 + (rect[0] - center.0) * scale;
    let top = center.1 + (rect[1] - center.1) * scale;
    let from = [
        (f64::from(x) - left) / scale * kx,
        (f64::from(y) - top) / scale * ky,
    ];
    let step = [kx / scale, ky / scale];
    Some((area(pixels, *iw, *ih, from, step, (w, h)), [x, y, w, h]))
}

/// For each of `n` pixels, `step` source pixels wide from `start` on, the
/// pixels of a row of `len` it is made of and their weights: Lanczos, the
/// sharpest for text. Past the edges counts as clear.
fn spans(start: f64, step: f64, n: i32, len: i32) -> Vec<Vec<(usize, f32)>> {
    const LOBES: f64 = 3.0;
    let reach = LOBES * step.max(1.0); // shrinking widens the filter
    let lanczos = |x: f64| {
        if x.abs() < 1e-9 {
            1.0
        } else if x.abs() >= LOBES {
            0.0
        } else {
            let px = std::f64::consts::PI * x;
            LOBES * px.sin() * (px / LOBES).sin() / (px * px)
        }
    };
    (0..n)
        .map(|i| {
            let c = start + (f64::from(i) + 0.5) * step;
            let (first, last) = ((c - reach).floor() as i32, (c + reach).ceil() as i32);
            let weights: Vec<_> = (first..last)
                .map(|j| (j, lanczos((f64::from(j) + 0.5 - c) / step.max(1.0))))
                .collect();
            let total: f64 = weights.iter().map(|w| w.1).sum();
            weights
                .into_iter()
                .filter(|&(j, k)| j >= 0 && j < len && k != 0.0)
                .map(|(j, k)| (j as usize, (k / total) as f32))
                .collect()
        })
        .collect()
}

/// The `w`×`h` premultiplied `pixels` resampled to `size`, each new pixel
/// `step` pixels wide, from `start`. Clear past the edges.
fn area(
    pixels: &[u8],
    w: i32,
    h: i32,
    start: [f64; 2],
    step: [f64; 2],
    size: (i32, i32),
) -> Vec<u8> {
    let (dw, dh) = (size.0 as usize, size.1 as usize);
    let across = spans(start[0], step[0], size.0, w);
    let down = spans(start[1], step[1], size.1, h);
    let rows = down.iter().flatten().map(|&(j, _)| j);
    let (first, last) = (rows.clone().min().unwrap_or(0), rows.max().unwrap_or(0));
    // across first, only the rows needed
    let mut wide = vec![0.0f32; dw * 4 * (last + 1 - first)];
    for y in first..=last {
        let row = &pixels[y * w as usize * 4..(y + 1) * w as usize * 4];
        let out = &mut wide[(y - first) * dw * 4..(y - first + 1) * dw * 4];
        for (i, span) in across.iter().enumerate() {
            for &(j, k) in span {
                for c in 0..4 {
                    out[i * 4 + c] += f32::from(row[j * 4 + c]) * k;
                }
            }
        }
    }
    let mut result = vec![0u8; dw * dh * 4];
    for (o, span) in down.iter().enumerate() {
        let out = &mut result[o * dw * 4..(o + 1) * dw * 4];
        let mut sum = vec![0.0f32; dw * 4];
        for &(j, k) in span {
            let row = &wide[(j - first) * dw * 4..(j - first + 1) * dw * 4];
            sum.iter_mut().zip(row).for_each(|(s, v)| *s += v * k);
        }
        for (p, v) in out.chunks_mut(4).zip(sum.chunks(4)) {
            let a = v[3].round().clamp(0.0, 255.0);
            p[3] = a as u8;
            for c in 0..3 {
                p[c] = v[c].round().clamp(0.0, a) as u8; // premultiplied: never past alpha
            }
        }
    }
    result
}

/// A region made of `rects`.
fn region_of(
    compositor: &wl_compositor::WlCompositor,
    qh: &QueueHandle<State>,
    rects: &[[i32; 4]],
) -> wl_region::WlRegion {
    let region = compositor.create_region(qh, ());
    for &[x, y, w, h] in rects {
        region.add(x, y, w, h);
    }
    region
}

/// A `w`×`h` rectangle with corners of radius `r` and `power`, as rows of
/// pixels: a pixel is in if the outline covers half of it.
fn rounded(w: i32, h: i32, r: f64, power: f64) -> Vec<[i32; 4]> {
    let r = r.min(f64::from(w.min(h)) / 2.0).max(0.0);
    let rows = (r.ceil() as i32).min(h / 2);
    let mut rects = Vec::new();
    for y in 0..rows {
        let dy = r - (f64::from(y) + 0.5);
        let inset = if dy <= 0.0 {
            0
        } else if power == 2.0 || power <= 0.0 {
            (r - (r * r - dy * dy).max(0.0).sqrt()).round() as i32
        } else {
            (r - (r.powf(power) - dy.powf(power)).max(0.0).powf(1.0 / power)).round() as i32
        };
        rects.push([inset, y, w - 2 * inset, 1]);
        rects.push([inset, h - 1 - y, w - 2 * inset, 1]);
    }
    rects.push([0, rows, w, h - 2 * rows]);
    rects.retain(|r| r[2] > 0 && r[3] > 0);
    rects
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

/// Rounds the corners of the `w`×`h` premultiplied `pixels` and draws
/// `color` along their edge, inside it: the snapshot keeps the window's size.
fn decorate(pixels: &mut [u8], w: i32, h: i32, d: &Decoration, color: [u8; 4]) {
    let (hw, hh) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    let r = d.rounding.min(hw).min(hh).max(0.0);
    let b = if color[3] == 0 { 0.0 } else { d.border };
    if r == 0.0 && b == 0.0 {
        return;
    }
    // only the pixels this close to an edge change
    let reach = r.max(b) + 1.0;
    for y in 0..h {
        let qy = (f64::from(y) + 0.5 - hh).abs() - hh;
        for x in 0..w {
            let qx = (f64::from(x) + 0.5 - hw).abs() - hw;
            if qx < -reach && qy < -reach {
                continue;
            }
            let dist = outline(qx, qy, r, d.power);
            let outer = (0.5 - dist).clamp(0.0, 1.0);
            let inner = (0.5 - dist - b).clamp(0.0, 1.0);
            let at = ((y * w + x) * 4) as usize;
            for c in 0..4 {
                let v = f64::from(pixels[at + c]) * inner + f64::from(color[c]) * (outer - inner);
                pixels[at + c] = v.round().min(255.0) as u8;
            }
        }
    }
}

/// The signed distance to a rounded outline of corner radius `r`, negative
/// inside: `qx`, `qy` are a point's distances to the nearest sides,
/// negative inside too. A corner of `power` 2 is a circle.
fn outline(qx: f64, qy: f64, r: f64, power: f64) -> f64 {
    let (cx, cy) = (qx + r, qy + r);
    let (x, y) = (cx.max(0.0), cy.max(0.0));
    let norm = if power == 2.0 || power <= 0.0 {
        x.hypot(y)
    } else {
        (x.powf(power) + y.powf(power)).powf(1.0 / power)
    };
    norm + cx.max(cy).min(0.0) - r
}

/// The shadow of a `w`×`h` window with corners like `rounding` and `power`,
/// premultiplied `color` fading out over `s.range` around it, like
/// Hyprland's: clear under the window. Returns the image and its size, the
/// window's grown by the range rounded up on each side.
fn shadow(
    w: i32,
    h: i32,
    rounding: f64,
    power: f64,
    s: &Shadow,
    color: [u8; 4],
) -> (Vec<u8>, i32, i32) {
    let range = s.range.ceil() as i32;
    let (sw, sh) = (w + 2 * range, h + 2 * range);
    let mut pixels = vec![0; (sw * sh * 4) as usize];
    let (hw, hh) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    let r = rounding.min(hw).min(hh).max(0.0);
    let (cx, cy) = (f64::from(sw) / 2.0, f64::from(sh) / 2.0);
    for y in 0..sh {
        let qy = (f64::from(y) + 0.5 - cy).abs() - hh;
        for x in 0..sw {
            let qx = (f64::from(x) + 0.5 - cx).abs() - hw;
            if qx < -r - 1.0 && qy < -r - 1.0 {
                continue; // under the window
            }
            let dist = outline(qx, qy, r, power);
            let fade = if s.range > 0.0 {
                (1.0 - dist / s.range)
                    .clamp(0.0, 1.0)
                    .powf(s.power.max(1.0))
            } else {
                0.0
            };
            let alpha = fade * (dist + 0.5).clamp(0.0, 1.0); // cut out smoothly
            let at = ((y * sw + x) * 4) as usize;
            let a = f64::from(color[3]) / 255.0;
            pixels[at + 3] = (f64::from(color[3]) * alpha).round() as u8;
            for c in 0..3 {
                let v = f64::from(color[c]) / 255.0;
                pixels[at + c] = if s.linear && a > 0.0 {
                    // back to the plain color, premultiplied by the whole alpha in linear light
                    (srgb(linear(v / a) * a * alpha) * 255.0).round() as u8
                } else {
                    (v * alpha * 255.0).round() as u8
                };
            }
        }
    }
    (pixels, sw, sh)
}

/// An image made ready to show, away from the Wayland queue.
struct Prepared {
    image: Image,
    /// Its full-size level.
    padded: Vec<u8>,
    /// What it covers on the screen.
    rect: [f64; 4],
}

/// The captured window `image` over `rect`, made ready to show with
/// `decoration` and `alpha`.
fn prepare(
    (mut pixels, w, h): Image,
    format: Format,
    rect: [f64; 4],
    decoration: &Decoration,
    active: bool,
    alpha: f64,
) -> Prepared {
    if format == Format::Xrgb8888 {
        pixels.chunks_mut(4).for_each(|p| p[3] = 255);
    }
    let border = if active {
        decoration.active
    } else {
        decoration.inactive
    };
    decorate(&mut pixels, w, h, decoration, border);
    if alpha < 1.0 {
        let a = (alpha * 255.0).round() as u16;
        pixels
            .iter_mut()
            .for_each(|p| *p = ((u16::from(*p) * a + 127) / 255) as u8);
    }
    let padded = pad(&pixels, w, h);
    Prepared {
        image: (pixels, w, h),
        padded,
        rect,
    }
}

/// The shadow `s` of a `w`×`h` window over `rect`, made like `prepare`.
fn shade(
    w: i32,
    h: i32,
    rect: [f64; 4],
    decoration: &Decoration,
    s: &Shadow,
    active: bool,
) -> Prepared {
    let color = if active { s.active } else { s.inactive };
    let (pixels, sw, sh) = shadow(w, h, decoration.rounding, decoration.power, s, color);
    let r = s.range.ceil();
    let at = [rect[0] - r + s.offset.0, rect[1] - r + s.offset.1];
    let padded = pad(&pixels, sw, sh);
    Prepared {
        image: (pixels, sw, sh),
        padded,
        rect: [at[0], at[1], f64::from(sw), f64::from(sh)],
    }
}

/// `f` of each item, each on a thread of its own.
fn par_map<T: Send, R: Send>(
    items: impl IntoIterator<Item = T>,
    f: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let f = &f;
    std::thread::scope(|scope| {
        let jobs: Vec<_> = items
            .into_iter()
            .map(|item| scope.spawn(move || f(item)))
            .collect();
        jobs.into_iter()
            .map(|job| job.join().expect("a thumbnail panicked"))
            .collect()
    })
}

/// Pixels and the rect of the screen they go to, if any.
type Placed = Option<(Vec<u8>, [i32; 4])>;

/// Pixels with their width and height.
type Image = (Vec<u8>, i32, i32);

/// Padded pixels, each level with its size, margin left out.
type Levels = Vec<(Vec<u8>, i32, i32)>;

/// How many times a thumbnail is halved: down to the smallest zoom, 1/16.
const LEVELS: usize = 4;

/// `pixels` of a `w`×`h` image halved again and again, each inside a clear
/// margin.
fn smaller(pixels: &[u8], mut w: i32, mut h: i32) -> Levels {
    let mut levels: Levels = Vec::new();
    let mut current = None;
    for _ in 0..LEVELS {
        let from = current.as_deref().unwrap_or(pixels);
        let next = if w > 1 && h > 1 {
            let halved = half(from, w, h);
            (w, h) = (w / 2, h / 2);
            halved
        } else {
            from.to_vec()
        };
        levels.push((pad(&next, w, h), w, h));
        current = Some(next);
    }
    levels
}

/// An sRGB value in linear light.
fn linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// A value in linear light back to sRGB.
fn srgb(v: f64) -> f64 {
    if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// `pixels` of a `w`×`h` image inside a clear margin.
fn pad(pixels: &[u8], w: i32, h: i32) -> Vec<u8> {
    let (line, side) = (w as usize * 4, MARGIN as usize * 4);
    let row = line + 2 * side;
    let mut out = vec![0; row * MARGIN as usize]; // the rows above
    for src in pixels.chunks(line).take(h as usize) {
        out.resize(out.len() + side, 0);
        for p in src.chunks(4) {
            out.extend_from_slice(p);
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
            // the first of the two that `prepare` knows
            session::Event::ShmFormat {
                format: WEnum::Value(format @ (Format::Argb8888 | Format::Xrgb8888)),
            } => {
                state.formats[i].2.get_or_insert(format);
            }
            _ => {}
        }
    }
}

impl Dispatch<frame::ExtImageCopyCaptureFrameV1, usize> for State {
    fn event(
        state: &mut State,
        frame: &frame::ExtImageCopyCaptureFrameV1,
        event: frame::Event,
        &i: &usize,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let frame::Event::Ready | frame::Event::Failed { .. } = event {
            state.failed |= matches!(event, frame::Event::Failed { .. });
            state.pending -= 1;
            state.copied[i] = true;
            frame.destroy();
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut State,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<State>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(c),
        } = event
        {
            if c.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

/// Only the view takes the pointer: where it is is where it is on the screen.
impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut State,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                serial,
                ..
            } => {
                state.entered = Some(serial);
                if state.hide {
                    pointer.set_cursor(serial, None, 0, 0);
                }
                state.at = Some((surface_x, surface_y));
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => state.at = Some((surface_x, surface_y)),
            wl_pointer::Event::Leave { .. } => state.at = None,
            _ => {}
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
delegate_noop!(State: wl_region::WlRegion);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: wl_subsurface::WlSubsurface);
delegate_noop!(State: effect::ExtBackgroundEffectSurfaceV1);

impl Dispatch<effects::ExtBackgroundEffectManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &effects::ExtBackgroundEffectManagerV1,
        event: effects::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let effects::Event::Capabilities { flags } = event {
            state.blur = flags
                .into_result()
                .is_ok_and(|f| f.contains(effects::Capability::Blur));
        }
    }
}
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
    fn clip_cuts_to_the_screen() {
        let screen = (100, 50);
        let inside = ([10, 10, 20, 20], [0.0, 0.0, 40.0, 40.0]);
        assert_eq!(clip(inside.0, inside.1, screen), Some(inside));
        // half past the right edge: the left half of the window shows
        assert_eq!(
            clip([90, 10, 20, 20], [0.0, 0.0, 40.0, 40.0], screen),
            Some(([90, 10, 10, 20], [0.0, 0.0, 20.0, 40.0]))
        );
        // past the top-left corner: the bottom-right part
        assert_eq!(
            clip([-5, -10, 20, 20], [-1.0, -1.0, 40.0, 40.0], screen),
            Some(([0, 0, 15, 10], [9.0, 19.0, 30.0, 20.0]))
        );
        assert_eq!(clip([100, 0, 20, 20], [0.0; 4], screen), None);
    }

    #[test]
    fn decorate_rounds_the_corners_and_borders_the_edge() {
        let (w, h) = (40, 30);
        let mut pixels = vec![200; (w * h * 4) as usize];
        let d = Decoration {
            rounding: 10.0,
            power: 2.0,
            border: 1.0,
            active: [10, 20, 30, 255],
            inactive: [0; 4],
            shadow: None,
        };
        decorate(&mut pixels, w, h, &d, d.active);
        let px = |x: i32, y: i32| &pixels[((y * w + x) * 4) as usize..][..4];
        assert_eq!(px(0, 0), [0, 0, 0, 0], "outside the corner");
        assert_eq!(px(20, 0), [10, 20, 30, 255], "the border");
        assert_eq!(px(20, 15), [200, 200, 200, 200], "the middle");
        let mut plain = vec![200; (w * h * 4) as usize];
        decorate(&mut plain, w, h, &Decoration::default(), [0; 4]);
        assert!(plain.iter().all(|&v| v == 200), "nothing to draw");
    }

    #[test]
    fn a_faint_shadow_glows_brighter_premultiplied_in_linear_light() {
        // white at 0x10, like caelestia's: Hyprland shows about 0.4 next to the window
        let mut s = Shadow {
            range: 15.0,
            power: 1.0,
            active: [16, 16, 16, 16],
            ..Shadow::default()
        };
        let red = |s: &Shadow| {
            let (pixels, sw, _) = shadow(40, 30, 0.0, 2.0, s, s.active);
            pixels[((22 * sw + 14) * 4) as usize] // a pixel left of the window
        };
        let plain = red(&s);
        s.linear = true;
        let lit = red(&s);
        assert!(plain <= 16 && lit > 4 * plain, "{plain} then {lit}");
    }

    #[test]
    fn shadow_fades_out_around_the_window_and_leaves_it_clear() {
        let s = Shadow {
            range: 10.0,
            power: 2.0,
            active: [0, 0, 0, 200],
            ..Shadow::default()
        };
        let (pixels, sw, sh) = shadow(40, 30, 0.0, 2.0, &s, s.active);
        assert_eq!((sw, sh), (60, 50));
        let alpha = |x: i32, y: i32| pixels[((y * sw + x) * 4 + 3) as usize];
        assert_eq!(alpha(30, 25), 0, "under the window");
        assert!(alpha(0, 25) <= 1, "faded out at the range");
        assert!(alpha(9, 25) > alpha(5, 25), "darker near the window");
        assert!(alpha(9, 25) <= 200);
    }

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
    fn hit_finds_the_topmost_window_where_the_zoom_puts_it() {
        let windows = [
            (0, [0.0, 0.0, 100.0, 100.0]),
            (1, [50.0, 0.0, 100.0, 100.0]),
        ];
        let at = |point, scale| hit(windows.into_iter(), point, (100.0, 50.0), scale);
        assert_eq!(at((75.0, 50.0), 1.0), Some(1), "the one on top");
        assert_eq!(at((25.0, 50.0), 1.0), Some(0));
        // at half the size, x 0..200 shows over 50..150
        assert_eq!(at((60.0, 50.0), 0.5), Some(0));
        assert_eq!(at((40.0, 50.0), 0.5), None);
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
    fn area_keeps_flat_colors_and_sharp_edges() {
        // a flat image stays flat away from the edges
        let flat = vec![200; 40 * 4];
        let out = area(&flat, 40, 1, [0.0, 0.0], [1.25, 1.0], (32, 1));
        assert!(out[16..out.len() - 16].iter().all(|&v| v == 200), "{out:?}");
        // an edge keeps more contrast than the mean of each span would
        let edge: Vec<u8> = (0..40)
            .flat_map(|x| [if x < 20 { 0 } else { 255 }; 4])
            .collect();
        let out = area(&edge, 40, 1, [0.0, 0.0], [1.25, 1.0], (32, 1));
        let (before, after) = (out[14 * 4], out[17 * 4]);
        assert!(before < 10 && after > 245, "{:?}", &out[13 * 4..18 * 4]);
    }

    #[test]
    fn sharp_goes_where_the_zoom_puts_the_thumbnail() {
        // a 100×50 window, black on the left, white on the right
        let pixels = (0..50 * 100)
            .flat_map(|i| [if i % 100 < 50 { 0 } else { 255 }; 4])
            .collect();
        let image = (pixels, 100, 50);
        let rect = [10.0, 20.0, 100.0, 50.0];
        // halved around (500, 300): from 255, 160, 50×25
        let (pixels, at) = sharp(&image, rect, (500.0, 300.0), 0.5, (1000, 600)).unwrap();
        assert_eq!(at, [255, 160, 50, 25]);
        assert_eq!(pixels.len(), 50 * 25 * 4);
        let row = &pixels[12 * 50 * 4..][..50 * 4];
        assert!(row[4 * 4] < 10 && row[45 * 4] > 245, "{row:?}");
        // cut to the screen, and nothing when off it
        let (_, at) = sharp(&image, rect, (500.0, 300.0), 0.5, (270, 600)).unwrap();
        assert_eq!(at, [255, 160, 15, 25]);
        assert!(sharp(&image, rect, (500.0, 300.0), 0.5, (200, 600)).is_none());
    }

    #[test]
    fn rounded_leaves_out_the_corners() {
        assert_eq!(rounded(10, 6, 0.0, 2.0), vec![[0, 0, 10, 6]]);
        let rects = rounded(10, 10, 3.0, 2.0);
        assert!(rects.contains(&[1, 0, 8, 1])); // top row, cut at the corners
        assert!(rects.contains(&[1, 9, 8, 1])); // bottom row
        assert!(rects.contains(&[0, 1, 10, 1])); // under the corner, all of it
        assert!(rects.contains(&[0, 3, 10, 4]));
        let area: i32 = rects.iter().map(|r| r[2] * r[3]).sum();
        assert_eq!(area, 96);
    }

    #[test]
    fn pad_surrounds_with_clear_pixels() {
        let padded = pad(&[1, 2, 3, 7], 1, 1);
        let side = 1 + 2 * MARGIN as usize;
        assert_eq!(padded.len(), side * side * 4);
        let at = |x: usize, y: usize| &padded[(y * side + x) * 4..][..4];
        assert_eq!(at(MARGIN as usize, MARGIN as usize), [1, 2, 3, 7]);
        assert_eq!(at(0, 0), [0, 0, 0, 0]);
    }
}
