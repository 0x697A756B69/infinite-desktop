use crate::commands::clock_rng;
use crate::compositor::{self, runtime_path, Animation, Compositor};
use crate::input::{self, Kind, Modifier, BTN_LEFT, EV_KEY, EV_REL, REL_WHEEL, REL_X, REL_Y};
use crate::input::{
    KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_RIGHTALT, KEY_RIGHTCTRL,
    KEY_RIGHTMETA, KEY_RIGHTSHIFT,
};
use crate::logic::{self, Action, Window};
use crate::overlay::Overlay;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_FRAME: Duration = Duration::from_millis(50); // a stall must not jump
const SETTLE: Duration = Duration::from_millis(200); // udev sets mode, group, ACL in steps
/// How far right the real windows wait while the zoomed-out view shows: off
/// screen but on their workspace, which a bar would otherwise see empty.
const HIDE: i32 = 100_000;
/// How far pushing on into the edge zooms out at most, in octaves, and how
/// much mouse motion gets two thirds of it: an elastic band, never a wall. The
/// wheel goes past it: all the windows would often be too far.
const PUSH_OCTAVES: f64 = 2.0;
const PUSH_GIVE: f64 = 300.0;
/// Half-life, in seconds, of the spring the scale follows the push with: it
/// smooths the jitter of the mouse, too short to feel late.
const PUSH_FOLLOW: f64 = 0.05;
/// Half-life, in seconds, of the spring that glides the held window, zoomed
/// out, back into its free zone or to the middle of the screen.
const TRACK: f64 = 0.12;
/// The free zone of the held window, zoomed out, around the middle of the
/// screen: that share of the half screen per axis. See `logic::follow`.
const ZONE: f64 = 0.6;
/// Seconds the mouse rests before the held window goes back to the middle.
const REST: f64 = 0.3;
/// Of how far the real cursor still is from the drawn one, the share it is
/// walked by each frame once the window is dropped: the compositor speeds our
/// mouse up or down, so a little at a time, checking.
const WALK: f64 = 0.5;
const HIDDEN_FILE: &str = "infinite-desktop-hidden";
const INVERT_FILE: &str = "infinite-desktop-state";

/// What wakes the main thread: an input event, or a window opened on the
/// canvas that the camera should glide to.
enum Msg {
    Input(Kind, u16, u16, i32),
    Track(String),
}
/// A copy of each open mouse, to grab it during a pan.
type Mice = Arc<Mutex<HashMap<PathBuf, File>>>;

#[derive(Default)]
struct Mods {
    held: u8, // Modifier bits
    pan: u8,  // the bits that pan
    btn: bool,
}

impl Mods {
    fn new(pan: &[Modifier]) -> Mods {
        let pan = pan.iter().fold(0, |bits, &m| bits | m as u8);
        Mods {
            pan,
            ..Mods::default()
        }
    }

    fn apply(&mut self, kind: Kind, ty: u16, code: u16, value: i32) {
        if ty != EV_KEY || value == 2 {
            return;
        }
        let down = value == 1;
        let modifier = match (kind, code) {
            (Kind::Keyboard, KEY_LEFTMETA | KEY_RIGHTMETA) => Modifier::Super,
            (Kind::Keyboard, KEY_LEFTALT | KEY_RIGHTALT) => Modifier::Alt,
            (Kind::Keyboard, KEY_LEFTCTRL | KEY_RIGHTCTRL) => Modifier::Ctrl,
            (Kind::Keyboard, KEY_LEFTSHIFT | KEY_RIGHTSHIFT) => Modifier::Shift,
            (Kind::Mouse, BTN_LEFT) => {
                self.btn = down;
                return;
            }
            _ => return,
        };
        if down {
            self.held |= modifier as u8;
        } else {
            self.held &= !(modifier as u8);
        }
    }

    fn held(&self, modifier: Modifier) -> bool {
        self.held & modifier as u8 != 0
    }

    fn pan(&self) -> bool {
        self.pan != 0 && self.held & self.pan == self.pan
    }

    fn active(&self) -> bool {
        self.pan()
            || self.held(Modifier::Super)
                && self.btn
                && !self.held(Modifier::Ctrl)
                && !self.held(Modifier::Alt)
    }
}

pub fn run(speed: f64, pan: &[Modifier], gap: i32) -> io::Result<()> {
    crate::log::line(&format!(
        "compositor {}, speed {speed}, pan {pan:?}, gap {gap}",
        compositor::name()
    ));
    let (tx, rx) = mpsc::channel();
    let watch = input::watch(Path::new("/dev/input"))?;
    restore(); // in case the daemon died mid-pan or zoomed out
    let mice = Mice::default();
    let copies = mice.clone();
    let windows = tx.clone();
    thread::spawn(move || scanner(watch, tx, copies));
    thread::spawn(move || watch_windows(&windows, gap));
    let mut mods = Mods::new(pan);
    let mut track = None; // a window to glide to, once the gesture is over
                          // without it, a drag never zooms out by itself
    let mut clicker = input::Clicker::new()
        .map_err(|e| crate::log::error(&format!("/dev/uinput: {e}")))
        .ok();
    loop {
        match track
            .take()
            .map_or_else(|| rx.recv(), |id| Ok(Msg::Track(id)))
        {
            Ok(Msg::Input(kind, ty, code, value)) => {
                let idle = !mods.active();
                mods.apply(kind, ty, code, value);
                if !idle || !mods.active() {
                    continue;
                }
            }
            Ok(Msg::Track(id)) => {
                if let Err(e) = glide_to(&rx, &mut mods, &id, &mut track) {
                    crate::log::error(&format!("{e}"));
                    restore();
                }
                if !mods.active() {
                    continue; // a gesture cut the glide short: it starts below
                }
            }
            Err(_) => return Err(io::Error::other("input scanner stopped")),
        }
        if let Err(e) = gesture(&rx, &mut mods, &mice, &mut clicker, speed, gap, &mut track) {
            crate::log::error(&format!("{e}"));
            restore();
        }
        grab(&mice, false); // even when the gesture failed mid-pan
    }
}

/// Glides the canvas to center window `id`, unless interrupted.
fn glide_to(
    rx: &Receiver<Msg>,
    mods: &mut Mods,
    id: &str,
    track: &mut Option<String>,
) -> io::Result<()> {
    let c = &mut *compositor::open()?;
    let Some(w) = c.windows()?.into_iter().find(|w| w.id == id) else {
        return Ok(()); // closed already
    };
    let (cx, cy) = c.screen()?.center();
    let (dx, dy) = (cx - w.x - w.w / 2, cy - w.y - w.h / 2);
    let mut glide = logic::Glide::new(f64::from(dx), f64::from(dy));
    let frame = c.frame()?;
    c.animate(Animation::Moves, false)?;
    let (mut last, mut next) = (Instant::now(), Instant::now() + frame);
    while !glide.done() {
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(Msg::Input(kind, ty, code, value)) => {
                mods.apply(kind, ty, code, value);
                if mods.active() {
                    break;
                }
                continue;
            }
            Ok(Msg::Track(other)) => {
                *track = Some(other); // the newest window wins
                break;
            }
            Err(RecvTimeoutError::Timeout) => next = (next + frame).max(Instant::now()),
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if c.active_workspace()? != w.workspace {
            break; // the user went elsewhere: those windows stay put
        }
        let dt = (Instant::now() - last).min(MAX_FRAME);
        last = Instant::now();
        let (dx, dy) = glide.step(dt.as_secs_f64());
        let moves = shift(c, Some(&w.workspace), None, dx, dy)?;
        logged(c.send(&moves))?;
    }
    c.animate(Animation::Moves, true)
}

/// Runs frames until Super+Alt and Super+click are released and the pan has
/// glided to a stop, on a fresh connection: one kept across gestures dies when
/// the compositor restarts. A window that wants the camera meanwhile waits in `track`.
fn gesture(
    rx: &Receiver<Msg>,
    mods: &mut Mods,
    mice: &Mice,
    clicker: &mut Option<input::Clicker>,
    speed: f64,
    gap: i32,
    track: &mut Option<String>,
) -> io::Result<()> {
    let c = &mut *compositor::open()?;
    // zoomed out by a drag pushed at the edge, till the button comes up
    let (mut auto, mut auto_tried) = (false, false);
    let (mut depth, mut extra) = (0.0, 0.0); // the push into the edge, the wheel's octaves
    let mut push = [0; 2]; // the edge the cursor stopped at, per axis: -1, 0 or 1
    let mut deep = 0; // mouse motion that way since the last frame
                      // the window dropped: the real cursor walks, hidden, to the drawn one
    let mut walking = false;
    // a dragged window zooms the view out once the pointer is stuck at the edge
    let mut stick = logic::EdgeStick::default();
    let inverted = runtime_path(INVERT_FILE)
        .and_then(fs::read_to_string)
        .is_ok_and(|s| s.trim() == "inverse");
    let sign = if inverted { -1.0 } else { 1.0 };
    let mut motion = [0.0; 2]; // of the mouse on screen since the last frame, dragging zoomed out
    let mut idle = 0.0; // how long it rested, in seconds
    let (mut pan, mut raw, mut wheel) = ([0.0; 2], [0; 2], 0);
    let mut dragged = None;
    let mut dropped = None; // the floating window dragged last: it snaps to a neighbour
    let mut room = logic::Room::default(); // the windows moved out of the drag's way
    let mut camera = logic::Camera::default();
    let (mut glide, mut panning) = (logic::Inertia::default(), false);
    let mut edge = logic::EdgeScroll::default();
    let mut zoom: Option<Zoom> = None;
    let (mut ahead, mut tried) = (None::<Ahead>, false); // one try per zoom
    let mut target = 1.0; // the scale the zoom heads for
    let mut fitting = false; // the first notch out: to the scale that shows every window
    let mut still = false; // the compositor's move animation turned off
    let frame = c.frame()?;
    let (mut last, mut next) = (Instant::now(), Instant::now() + frame);
    let mut grabbed = false;
    // one frame more once the pan is let go: the glide starts there
    while mods.active() || camera.moving() || zoom.is_some() || glide.moving() || panning {
        // a button already down when the pan starts would never come up for the compositor
        let want = auto || walking || mods.pan() && (grabbed || !mods.btn);
        if want != grabbed {
            grabbed = want;
            grab(mice, want);
        }
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(Msg::Track(id)) => {
                *track = Some(id);
                continue;
            }
            Ok(Msg::Input(kind, ty, code, value)) => {
                mods.apply(kind, ty, code, value);
                if kind == Kind::Mouse && ty == EV_REL && (code == REL_X || code == REL_Y) {
                    let i = usize::from(code);
                    raw[i] += value;
                    if auto {
                        // the canvas goes by under the window, the other way,
                        // as far as the window does not go with the mouse itself
                        let scale = zoom.as_ref().map_or(1.0, |z| z.scale);
                        pan[i] -= f64::from(value) * speed / scale;
                        motion[i] += f64::from(value) * speed;
                        deep += (value * push[i]).max(0);
                    } else if mods.pan() {
                        // the canvas follows the mouse on screen, whatever the zoom
                        let scale = zoom.as_ref().map_or(1.0, |z| z.scale);
                        pan[i] += f64::from(value) * speed * sign / scale;
                    }
                } else if kind == Kind::Mouse
                    && ty == EV_REL
                    && code == REL_WHEEL
                    && (mods.pan() || auto)
                {
                    wheel += value;
                }
                continue;
            }
            // a fixed schedule, without catching up after a stall
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        next = (next + frame).max(Instant::now());
        let dt = (Instant::now() - last).min(MAX_FRAME);
        last = Instant::now();
        // the pan let go glides on, unzoomed only
        if mods.pan() && zoom.is_none() {
            glide.track(pan, dt.as_secs_f64());
        } else if panning {
            glide.release();
        } else if mods.active() {
            glide.stop(); // a drag starts
        }
        panning = mods.pan() && zoom.is_none();
        if glide.moving() {
            let step = glide.step(dt.as_secs_f64());
            pan = [pan[0] + step[0], pan[1] + step[1]];
        }
        let moved = std::mem::take(&mut motion);
        idle = if moved == [0.0; 2] {
            idle + dt.as_secs_f64()
        } else {
            0.0
        };
        // the pan and the push at the edge both move windows every frame
        if !still {
            c.animate(Animation::Moves, false)?;
            still = true;
        }
        let actions = if mods.pan() || camera.moving() || zoom.is_some() || glide.moving() {
            (dragged, dropped) = (None, None);
            room = logic::Room::default();
            edge = logic::EdgeScroll::default();
            stick = logic::EdgeStick::default();
            if auto && !mods.btn {
                // the window dropped: the view goes back, at once
                (auto, walking) = (false, true);
                if let Some(z) = zoom.as_mut() {
                    z.speed = logic::launch(z.scale, 1.0);
                }
            }
            let (mut dx, mut dy) = camera.step(pan);
            let capturing = ahead.as_mut().is_some_and(Ahead::capturing);
            if capturing {
                // the windows are off screen for the capture: the camera
                // keeps this move and catches up afterwards
                camera.defer(dx, dy);
                (dx, dy) = (0, 0);
            }
            if auto {
                // pushing on into the edge zooms out, the wheel on top
                depth += f64::from(deep);
                extra += f64::from(-wheel) / 4.0;
                let out = logic::rubber(depth, PUSH_OCTAVES, PUSH_GIVE) + extra;
                target = 2f64.powf(-out.clamp(0.0, 4.0));
            } else if !mods.pan() {
                // zoomed out only while the keys are held
                (target, fitting) = (1.0, false);
            } else if target == 1.0 && wheel < 0 && zoom.is_none() {
                // a notch to start, until the view knows the windows
                (target, fitting) = (logic::zoom(1.0, -1), true);
            } else if wheel != 0 {
                (target, fitting) = (logic::zoom(target, wheel), false);
            }
            if zoom.is_none() && !tried && mods.pan() {
                ahead = logged(Ahead::start(c))?;
                tried = true;
            }
            // waiting for the capture would freeze the screen, then jump
            if zoom.is_none() && target < 1.0 && !capturing {
                // the compositor would fade the view in while the windows hide under it
                c.animate(Animation::Layers, false)?;
                match Zoom::open(c, ahead.take()) {
                    Ok(opened) => zoom = Some(opened),
                    Err(e) => {
                        crate::log::error(&format!("zoom: {e}"));
                        c.animate(Animation::Layers, true)?;
                        (target, fitting) = (1.0, false);
                    }
                }
                last = Instant::now(); // the time spent opening is no step of the zoom
            }
            match &mut zoom {
                None => shift(c, None, None, dx, dy)?,
                // the hidden windows wait: they move once, when the view goes
                Some(z) => {
                    if fitting {
                        (target, fitting) = (z.fit, false);
                    }
                    let before = z.scale;
                    (z.scale, z.speed) = if auto {
                        // its speed carries on into the way back, once dropped
                        let (x, v) = logic::spring(
                            z.scale.log2(),
                            z.speed,
                            target.log2(),
                            PUSH_FOLLOW,
                            dt.as_secs_f64(),
                        );
                        (x.exp2(), v)
                    } else {
                        logic::ease(z.scale, target, z.speed, dt.as_secs_f64())
                    };
                    if let Some(anchor) = &mut z.anchor {
                        // the zoom goes around the held window: it stays where it shows
                        let center = z.overlay.center();
                        let k = 1.0 / z.scale - 1.0 / before;
                        let (mut dx, mut dy) =
                            ((anchor.0 - center.0) * k, (anchor.1 - center.1) * k);
                        // and, zoomed out, it goes with the mouse, the canvas
                        // staying, and glides back into its zone or to the middle
                        if z.scale < 1.0 {
                            let dt = dt.as_secs_f64();
                            let x = (anchor.0 + moved[0], anchor.1 + moved[1]);
                            let to = logic::follow(x, center, ZONE, idle >= REST);
                            let v = z.glide;
                            let (ax, vx) = logic::spring(x.0, v.0, to.0, TRACK, dt);
                            let (ay, vy) = logic::spring(x.1, v.1, to.1, TRACK, dt);
                            let step = (ax - anchor.0, ay - anchor.1);
                            (*anchor, z.glide) = ((ax, ay), (vx, vy));
                            (dx, dy) = (dx + step.0 / z.scale, dy + step.1 / z.scale);
                        }
                        z.overlay.slide(dx, dy);
                        z.slid = (z.slid.0 + dx, z.slid.1 + dy);
                        // the cursor drawn in its middle, the real one hidden
                        z.overlay.cursor_to(*anchor);
                        // dropped, the real one walks there, to show up in its place
                        let ptr = z.overlay.pointer();
                        let p = ptr.filter(|_| walking);
                        // the pixel there and back again, until the compositor
                        // says the pointer is on the view: Hyprland misses the
                        // first, sent before the view shows, and leaves the real
                        // cursor next to the drawn one
                        if let (None, Some(clicker)) = (ptr, clicker.as_mut()) {
                            logged(clicker.nudge(REL_X, 1))?;
                            logged(clicker.nudge(REL_X, -1))?;
                        }
                        if let (Some(p), Some(clicker)) = (p, clicker.as_mut()) {
                            for (axis, gap) in [(REL_X, anchor.0 - p.0), (REL_Y, anchor.1 - p.1)] {
                                let step = (gap * WALK).round() as i32;
                                if step != 0 {
                                    logged(clicker.nudge(axis, step))?;
                                }
                            }
                        }
                    }
                    z.hold(mods.btn);
                    z.make_room(gap, dt.as_secs_f64());
                    z.overlay.frame(z.scale, dx, dy)?;
                    z.moved = (z.moved.0 + dx, z.moved.1 + dy);
                    if let Some(i) = z.held {
                        z.kept[i] = (z.kept[i].0 - dx, z.kept[i].1 - dy);
                    }
                    if z.scale == 1.0 && !auto {
                        if let Some(z) = zoom.take() {
                            z.close(c)?;
                        }
                        walking = false;
                        c.animate(Animation::Layers, true)?;
                    }
                    Vec::new()
                }
            }
        } else if raw == [0, 0] && !edge.active() && !room.moving() {
            Vec::new() // dragging, but the mouse did not move
        } else {
            let focused = logged(c.focused_window())?.flatten();
            if dragged.is_none() {
                dragged = focused.as_ref().map(|w| w.id.clone());
            }
            match focused {
                Some(w) if Some(&w.id) == dragged.as_ref() => {
                    dropped = w.floating.then(|| w.id.clone());
                    let screen = c.screen()?;
                    let (dx, dy) = edge.step(&w, screen, raw, dt.as_secs_f64());
                    // the view made ahead, while the drag goes on: it shows at
                    // once at the edge. Not where the capture moves windows.
                    if !tried && clicker.is_some() && w.floating && c.captures_offscreen() {
                        ahead = logged(Ahead::start(c))?;
                        tried = true;
                    }
                    let at_edge = stick.step(&w, screen, raw);
                    let ready = clicker.as_mut().filter(|_| !auto_tried && w.floating);
                    match ready.filter(|_| at_edge) {
                        Some(clicker) => {
                            auto_tried = true; // a failure is not retried every frame
                            match snatch(c, mice, clicker, &w.id, ahead.take()) {
                                Ok(z) => {
                                    zoom = Some(z);
                                    (auto, grabbed) = (true, true);
                                    push = stick.edge();
                                    // the push so far already counts
                                    (depth, extra) = (f64::from(stick.depth()), 0.0);
                                    fitting = false;
                                }
                                Err(e) => crate::log::error(&format!("zoom: {e}")),
                            }
                            last = Instant::now(); // the capture is no step of the zoom
                            Vec::new()
                        }
                        None => {
                            let mut moves = shift(c, None, Some(&w.id), dx, dy)?;
                            room.shift(dx, dy);
                            if w.floating {
                                let mut windows = c.windows()?;
                                // as they are once the shift is through
                                for o in windows.iter_mut().filter(|o| {
                                    o.floating
                                        && !o.fullscreen
                                        && o.workspace == w.workspace
                                        && o.id != w.id
                                }) {
                                    (o.x, o.y) = (o.x + dx, o.y + dy);
                                }
                                moves.extend(room.step(&w, &windows, gap, dt.as_secs_f64()));
                            }
                            moves
                        }
                    }
                }
                _ => {
                    dragged = None; // focus moved: the next frame drags the new window
                    room = logic::Room::default();
                    edge = logic::EdgeScroll::default();
                    stick = logic::EdgeStick::default();
                    Vec::new()
                }
            }
        };
        (pan, raw, wheel, deep) = ([0.0; 2], [0; 2], 0, 0);
        logged(c.send(&actions))?;
    }
    if let Some(mut ahead) = ahead {
        ahead.wait(); // the windows away for the capture come back first
    }
    if still {
        c.animate(Animation::Moves, true)?;
    }
    c.send(&room.finish())?;
    if let Some(id) = dropped {
        let windows = c.windows()?;
        let w = windows.iter().find(|w| w.id == id);
        c.send(&Vec::from_iter(
            w.and_then(|w| logic::magnet(w, &windows, gap)),
        ))?;
    }
    Ok(())
}

/// The zoomed-out view of the floating windows of the active workspace, the
/// focused one on top. The real windows hide under it, and come back when it
/// goes, even when the gesture fails; the view itself goes in that same frame.
struct Zoom {
    overlay: Overlay,
    scale: f64,
    speed: f64,              // of the scale, in octaves per second
    hidden: Vec<String>,     // the real windows: they come back when it goes
    moved: (i32, i32),       // by the pan meanwhile
    focused: Option<String>, // given back at the end
    fit: f64,                // the scale that shows every window
    /// The one of `hidden` held by the mouse: the pan moves the others.
    held: Option<usize>,
    /// The point the zoom goes around, for a window taken from a drag: it
    /// stays where it shows. None: the middle of the screen.
    anchor: Option<(f64, f64)>,
    slid: (f64, f64),      // the whole canvas, by the zoom around `anchor`
    glide: (f64, f64),     // the speed of `anchor` heading for the middle
    kept: Vec<(i32, i32)>, // per hidden window, how much less the pan moved it
    down: bool,            // the button, at the last frame
    room: logic::Room,     // the windows moved out of the held one's way
}

/// The floating windows of the active workspace, the focused one last, the
/// focused window, and whether it is among them.
fn scene(c: &mut dyn Compositor) -> io::Result<(Vec<Window>, Option<String>, bool)> {
    let workspace = c.active_workspace()?;
    // the compositor may answer an error when nothing has the focus: no
    // window on top then; a broken connection fails the next request anyway
    let focused = c.focused_window().unwrap_or(None).map(|w| w.id);
    let mut windows = c.windows()?;
    windows.retain(|w| w.floating && !w.fullscreen && w.workspace == workspace);
    windows.sort_by_key(|w| Some(&w.id) == focused.as_ref());
    let on_top = windows
        .last()
        .is_some_and(|w| Some(&w.id) == focused.as_ref());
    Ok((windows, focused, on_top))
}

/// The zoomed-out view made ahead, from the moment the keys go down, on a
/// thread of its own: the wheel then only shows it.
struct Ahead {
    windows: Vec<Window>, // as they were captured
    focused: Option<String>,
    made: Receiver<io::Result<Overlay>>,
    done: Option<io::Result<Overlay>>, // once received
}

impl Ahead {
    fn start(c: &mut dyn Compositor) -> io::Result<Ahead> {
        let (windows, focused, on_top) = scene(c)?;
        let screen = c.screen()?;
        let opacity = windows
            .iter()
            .map(|w| c.opacity(w))
            .collect::<io::Result<Vec<_>>>()?;
        let decoration = c.decoration()?;
        // a compositor that only copies windows on its screen: the others
        // overlap its top right pixel meanwhile, moved by as much and back,
        // whatever the pan does to them in between
        let away: Vec<(String, i32, i32)> = windows
            .iter()
            .filter(|w| !c.captures_offscreen() && !logic::on_screen(w, screen))
            .map(|w| {
                let dx = screen.x + screen.w - 1 - w.x;
                (w.id.clone(), dx, screen.y - w.y)
            })
            .collect();
        let moves = |sign: i32| -> Vec<Action> {
            away.iter()
                .map(|(id, dx, dy)| Action::MoveBy {
                    window: id.clone(),
                    dx: sign * dx,
                    dy: sign * dy,
                })
                .collect()
        };
        let back = moves(-1);
        if let Err(e) = c.send(&moves(1)) {
            let _ = c.send(&back); // those moved before the failure
            return Err(e);
        }
        let (tx, made) = mpsc::channel();
        let captured = windows.clone();
        thread::spawn(move || {
            let overlay = Overlay::open(screen).and_then(|mut overlay| {
                overlay.capture(&captured, &decoration, &opacity, on_top)?;
                Ok(overlay)
            });
            // back, even when that failed half way
            let back = compositor::open().and_then(|mut c| c.send(&back));
            let _ = tx.send(back.and(overlay)); // none when the gesture is over
        });
        Ok(Ahead {
            windows,
            focused,
            made,
            done: None,
        })
    }

    /// Still capturing: the windows off screen are away.
    fn capturing(&mut self) -> bool {
        match self.made.try_recv() {
            Ok(made) => self.done = Some(made),
            Err(TryRecvError::Disconnected) if self.done.is_none() => {
                self.done = Some(Err(io::Error::other("the capture stopped")));
            }
            Err(_) => {}
        }
        self.done.is_none()
    }

    /// Waits till the capture is over.
    fn wait(&mut self) {
        if self.done.is_none() {
            let made = self.made.recv().map_err(io::Error::other);
            self.done = Some(made.and_then(|m| m));
        }
    }

    /// The view once made, if the windows are still those captured, maybe
    /// moved meanwhile.
    fn ready(mut self, c: &mut dyn Compositor) -> io::Result<Option<Zoom>> {
        self.wait();
        let made = self.done.take().expect("set by wait");
        // read once the windows away for the capture are back
        let (windows, focused, _) = scene(c)?;
        let mut overlay = match made {
            Ok(overlay) => overlay,
            Err(e) => {
                crate::log::error(&format!("zoom: {e}"));
                return Ok(None);
            }
        };
        // moved meanwhile, by the pan or the drag: each goes where it is now
        let same = self.focused == focused
            && self.windows.len() == windows.len()
            && (self.windows.iter().zip(&windows))
                .all(|(a, b)| (&a.id, a.w, a.h) == (&b.id, b.w, b.h));
        if !same {
            return Ok(None);
        }
        for (i, (a, b)) in self.windows.iter().zip(&windows).enumerate() {
            overlay.move_window(i, f64::from(b.x - a.x), f64::from(b.y - a.y));
        }
        Ok(Some(Zoom {
            overlay,
            scale: 1.0,
            speed: 0.0,
            fit: logic::fit(&windows, c.screen()?),
            kept: vec![(0, 0); windows.len()],
            hidden: windows.into_iter().map(|w| w.id).collect(),
            moved: (0, 0),
            focused,
            held: None,
            anchor: None,
            slid: (0.0, 0.0),
            glide: (0.0, 0.0),
            down: true, // a button already down holds nothing
            room: logic::Room::default(),
        }))
    }
}

impl Zoom {
    /// The view of `ahead` when still right, else one made now.
    fn open(c: &mut dyn Compositor, ahead: Option<Ahead>) -> io::Result<Zoom> {
        let made = ahead.map(|a| a.ready(c)).transpose()?.flatten();
        let mut zoom = match made {
            Some(zoom) => zoom,
            None => Ahead::start(c)?
                .ready(c)?
                .ok_or_else(|| io::Error::other("the windows changed while captured"))?,
        };
        // a daemon killed meanwhile leaves them for the next one
        fs::write(runtime_path(HIDDEN_FILE)?, zoom.hidden.join("\n"))?;
        // back to back, for one frame: shown twice, translucent windows flicker
        zoom.overlay.show()?;
        let hide: Vec<Action> = zoom
            .hidden
            .iter()
            .map(|id| Action::MoveBy {
                window: id.clone(),
                dx: HIDE,
                dy: 0,
            })
            .collect();
        c.send(&hide)?;
        Ok(zoom)
    }

    /// Holds the window under the pointer when the button goes down, the
    /// focus going to it, and lets it go when the button comes up.
    fn hold(&mut self, down: bool) {
        if down && !self.down {
            self.held = self.overlay.pick(self.scale);
            if let Some(i) = self.held {
                self.focused = Some(self.hidden[i].clone());
                self.overlay.hold(self.held);
            }
        } else if !down && self.held.is_some() {
            self.held = None;
            self.overlay.hold(None);
        }
        self.down = down;
    }

    /// Moves aside the windows the held one covers, as unzoomed; let go,
    /// those still on their way go to their spot at once. The real windows
    /// follow when the view goes, through `kept`.
    fn make_room(&mut self, gap: i32, dt: f64) {
        // where the pan and the slide do not move them: only the drag and the room do
        let (ox, oy) = (
            self.slid.0 + f64::from(self.moved.0),
            self.slid.1 + f64::from(self.moved.1),
        );
        let moves = match self.held {
            None => std::mem::take(&mut self.room).finish(),
            Some(held) => {
                #[allow(clippy::cast_possible_truncation)] // on screen
                let windows: Vec<Window> = (self.hidden.iter().enumerate())
                    .filter_map(|(i, id)| {
                        let [x, y, w, h] = self.overlay.rect(i)?;
                        Some(Window {
                            id: id.clone(),
                            x: (x - ox).round() as i32,
                            y: (y - oy).round() as i32,
                            w: w.round() as i32,
                            h: h.round() as i32,
                            floating: true,
                            ..Window::default()
                        })
                    })
                    .collect();
                let d = windows.iter().find(|w| w.id == self.hidden[held]);
                match d {
                    Some(d) => self.room.step(d, &windows, gap, dt),
                    None => Vec::new(),
                }
            }
        };
        for a in moves {
            let Action::MoveBy { window, dx, dy } = a else {
                continue;
            };
            if let Some(i) = self.hidden.iter().position(|h| *h == window) {
                self.overlay.move_window(i, f64::from(dx), f64::from(dy));
                self.kept[i] = (self.kept[i].0 - dx, self.kept[i].1 - dy);
            }
        }
    }

    /// Holds window `id`, the button already down, the zoom going around it.
    fn take(&mut self, id: &str) -> io::Result<()> {
        let i = self.hidden.iter().position(|h| h == id);
        let rect = i.and_then(|i| self.overlay.rect(i));
        let (Some(i), Some([x, y, w, h])) = (i, rect) else {
            return Err(io::Error::other("the dragged window is not in the view"));
        };
        self.held = Some(i);
        self.overlay.hold(self.held);
        self.focused = Some(id.to_string());
        self.anchor = Some((x + w / 2.0, y + h / 2.0));
        self.overlay.own_cursor()
    }

    /// Brings the real windows back over the view, where the pan took it
    /// meanwhile, with the focus; the view goes right after.
    fn close(mut self, c: &mut dyn Compositor) -> io::Result<()> {
        let slid = (self.slid.0.round() as i32, self.slid.1.round() as i32);
        self.moved = (self.moved.0 + slid.0, self.moved.1 + slid.1);
        let hidden = std::mem::take(&mut self.hidden); // tried once
        let kept: Vec<_> = hidden
            .iter()
            .zip(&self.kept)
            .map(|(id, &kept)| (id, kept))
            .collect();
        logged(unhide(c, &hidden, self.moved, &kept, self.focused.take()))?;
        Ok(())
    }
}

impl Drop for Zoom {
    fn drop(&mut self) {
        if !self.hidden.is_empty() {
            let shown = compositor::open()
                .and_then(|mut c| unhide(&mut *c, &self.hidden, (0, 0), &[], None));
            if let Err(e) = shown {
                crate::log::error(&format!("windows left hidden: {e}"));
            }
        }
    }
}

/// Takes window `id`, dragged by the compositor, into the zoomed-out view: the
/// real mouse grabbed, a click of our own ends the drag, else the compositor
/// would put the window back under the pointer as soon as it is hidden.
fn snatch(
    c: &mut dyn Compositor,
    mice: &Mice,
    clicker: &mut input::Clicker,
    id: &str,
    ahead: Option<Ahead>,
) -> io::Result<Zoom> {
    grab(mice, true);
    let opened = clicker.click().and_then(|()| {
        // the compositor would fade the view in while the windows hide under it
        c.animate(Animation::Layers, false)?;
        let mut zoom = Zoom::open(c, ahead)?;
        zoom.take(id)?;
        // a pixel there and back: the compositor then says the pointer is
        // on the view, which hides it; held still, it never would
        clicker.nudge(REL_X, 1)?;
        clicker.nudge(REL_X, -1)?;
        Ok(zoom)
    });
    if opened.is_err() {
        grab(mice, false);
        let _ = c.animate(Animation::Layers, true);
    }
    opened
}

/// Brings back those of `hidden` still there and still away: one closed
/// meanwhile would fail the others. The floating windows of the active
/// workspace move by `pan` too, less what `kept` says, and `focus` gets the focus
/// back, in the same frame: a window focused a frame late flickers from
/// inactive to active.
fn unhide(
    c: &mut dyn Compositor,
    hidden: &[String],
    pan: (i32, i32),
    kept: &[(&String, (i32, i32))],
    focus: Option<String>,
) -> io::Result<()> {
    // no pan rather than windows left hidden
    let workspace = c.active_workspace().ok();
    let mut actions: Vec<Action> = c
        .windows()?
        .into_iter()
        .filter_map(|w| {
            let away = w.x >= HIDE / 2 && hidden.contains(&w.id);
            let panned = w.floating && !w.fullscreen && Some(&w.workspace) == workspace.as_ref();
            let (kx, ky) = kept
                .iter()
                .find(|(id, _)| **id == w.id)
                .map_or((0, 0), |(_, k)| *k);
            let (dx, dy) = if panned {
                (pan.0 + kx, pan.1 + ky)
            } else {
                (0, 0)
            };
            let dx = dx - if away { HIDE } else { 0 };
            ((dx, dy) != (0, 0)).then_some(Action::MoveBy {
                window: w.id,
                dx,
                dy,
            })
        })
        .collect();
    actions.extend(focus.map(|window| Action::Focus { window }));
    c.send(&actions)?;
    let _ = fs::remove_file(runtime_path(HIDDEN_FILE)?); // none when the open failed
    Ok(())
}

/// Moves the floating windows of the active workspace, read afresh like the
/// Python unless the caller just read it.
fn shift(
    c: &mut dyn Compositor,
    workspace: Option<&String>,
    except: Option<&String>,
    dx: i32,
    dy: i32,
) -> io::Result<Vec<Action>> {
    if (dx, dy) == (0, 0) {
        return Ok(Vec::new());
    }
    let workspace = match workspace {
        Some(w) => w.clone(),
        None => c.active_workspace()?,
    };
    let windows = c.windows()?;
    Ok(windows
        .into_iter()
        .filter(|w| {
            w.floating && !w.fullscreen && w.workspace == workspace && Some(&w.id) != except
        })
        .map(|w| Action::MoveBy {
            window: w.id,
            dx,
            dy,
        })
        .collect())
}

/// Gives the compositor its animations and hidden windows back after a gesture
/// or a daemon that died half way. Usually nothing was turned off or hidden:
/// an error then is nothing to report.
fn restore() {
    if let Ok(mut c) = compositor::open() {
        let _ = c.animate(Animation::Moves, true);
        let _ = c.animate(Animation::Layers, true);
        // those a daemon killed while zoomed out left away
        if let Ok(hidden) = runtime_path(HIDDEN_FILE).and_then(fs::read_to_string) {
            let hidden: Vec<String> = hidden.lines().map(String::from).collect();
            let _ = unhide(&mut *c, &hidden, (0, 0), &[], None);
        }
    }
}

/// Takes the mice away from the compositor, or gives them back. The kernel gives them
/// back by itself if the daemon dies.
fn grab(mice: &Mice, on: bool) {
    for (path, mouse) in mice.lock().unwrap().iter() {
        match input::grab(mouse, on) {
            Err(e) if on => crate::log::error(&format!("{}: {e}", path.display())),
            _ => {} // giving back a mouse that was not taken fails harmlessly
        }
    }
}

/// The compositor refusing a request (closed window…) is logged and gives `None`;
/// a broken connection ends the gesture.
fn logged<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == ErrorKind::Other => {
            crate::log::error(&format!("{e}"));
            Ok(None)
        }
        result => result.map(Some),
    }
}

/// Runs `follow_windows`, again after 1 s, 2, 4… up to 30 s if the compositor goes away.
fn watch_windows(tx: &Sender<Msg>, gap: i32) {
    let mut wait = Duration::from_secs(1);
    loop {
        if let Err(e) = follow_windows(tx, gap, &mut wait) {
            crate::log::error(&format!("windows: {e}"));
        }
        thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_secs(30));
    }
}

/// Floats each window opened tiled on a canvas onto a free spot, and asks
/// the main thread to glide to it when it is on the active workspace.
fn follow_windows(tx: &Sender<Msg>, gap: i32, wait: &mut Duration) -> io::Result<()> {
    let mut watch = compositor::watch()?;
    let mut before = watch.next_windows()?; // already there: left alone
    *wait = Duration::from_secs(1);
    loop {
        let mut now = watch.next_windows()?;
        for w in logic::arrivals(&before, &now) {
            match land(&w, gap) {
                Ok(true) => tx
                    .send(Msg::Track(w.id.clone()))
                    .map_err(io::Error::other)?,
                Ok(false) => {}
                Err(e) => crate::log::error(&format!("{}: {e}", w.app_id)),
            }
            // floated now: a window opening right after it still finds a canvas
            if let Some(landed) = now.iter_mut().find(|n| n.id == w.id) {
                landed.floating = true;
            }
        }
        before = now;
    }
}

/// Floats `w` onto a free spot of its canvas, and focuses it if its
/// workspace is the active one: then the camera should come to it.
fn land(w: &Window, gap: i32) -> io::Result<bool> {
    let c = &mut *compositor::open()?;
    c.send(&[logic::toggle_floating(w)])?;
    let mut windows = c.windows()?; // its floating size
    windows.retain(|o| o.workspace == w.workspace);
    let Some(i) = windows.iter().position(|o| o.id == w.id) else {
        return Ok(false); // closed already
    };
    let new = windows.swap_remove(i);
    let center = c.screen()?.center();
    let mut actions = logic::place_new(&[new], &windows, center, gap, &mut clock_rng());
    let active = c.active_workspace()? == w.workspace;
    if active {
        actions.push(Action::Focus {
            window: w.id.clone(),
        });
    }
    c.send(&actions)?;
    Ok(active)
}

/// Starts a reader per new device, or per device whose reader has stopped,
/// then sleeps until /dev/input changes.
fn scanner(mut watch: File, tx: Sender<Msg>, mice: Mice) {
    let mut readers: HashMap<PathBuf, JoinHandle<()>> = HashMap::new();
    let mut failed = HashSet::new(); // open errors already logged
    loop {
        let found = input::scan();
        readers.retain(|path, _| found.iter().any(|(p, _)| p == path));
        failed.retain(|path| found.iter().any(|(p, _)| p == path));
        mice.lock()
            .unwrap()
            .retain(|path, _| found.iter().any(|(p, _)| p == path));
        for (path, kind) in found {
            if readers.get(&path).is_some_and(|t| !t.is_finished()) {
                continue;
            }
            match File::open(&path) {
                Ok(file) => {
                    crate::log::note(&format!(
                        "{}: {}",
                        format!("{kind:?}").to_lowercase(),
                        path.display()
                    ));
                    if kind == Kind::Mouse {
                        match file.try_clone() {
                            Ok(copy) => drop(mice.lock().unwrap().insert(path.clone(), copy)),
                            Err(e) => crate::log::error(&format!("{}: {e}", path.display())),
                        }
                    }
                    let tx = tx.clone();
                    readers.insert(path, thread::spawn(move || read(file, kind, tx)));
                }
                Err(e) => {
                    if failed.insert(path.clone()) {
                        crate::log::error(&format!("{}: {e}", path.display()));
                    }
                }
            }
        }
        if let Err(e) = watch.read(&mut [0; 4096]) {
            crate::log::error(&format!("/dev/input: {e}"));
            return;
        }
        thread::sleep(SETTLE);
    }
}

fn read(mut file: File, kind: Kind, tx: Sender<Msg>) {
    let mut buf = [0; 24];
    while file.read_exact(&mut buf).is_ok() {
        let (ty, code, value) = input::parse_event(&buf);
        // skip EV_SYN and the rest: the main thread only wakes for what it uses
        if (ty == EV_KEY || ty == EV_REL) && tx.send(Msg::Input(kind, ty, code, value)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mods_follow_python_rules() {
        let mut mods = Mods::new(&[Modifier::Super, Modifier::Alt]);
        mods.apply(Kind::Keyboard, 1, 125, 1); // left super
        mods.apply(Kind::Keyboard, 1, 125, 2); // repeat, ignored
        mods.apply(Kind::Keyboard, 1, 100, 1); // right alt
        assert!(mods.pan());
        mods.apply(Kind::Keyboard, 1, 56, 0); // left alt up
        assert!(!mods.pan(), "left and right alt share a flag");
        mods.apply(Kind::Keyboard, 1, 272, 1);
        assert!(!mods.active(), "BTN_LEFT from a keyboard ignored");
        mods.apply(Kind::Mouse, 1, 272, 1);
        assert!(mods.active(), "super+click");
        mods.apply(Kind::Keyboard, 1, 29, 1); // left ctrl
        assert!(!mods.active(), "not with ctrl");
    }

    #[test]
    fn pan_keys_come_from_the_config() {
        let mut mods = Mods::new(&[Modifier::Super, Modifier::Shift]);
        mods.apply(Kind::Keyboard, 1, 125, 1);
        mods.apply(Kind::Keyboard, 1, 56, 1);
        assert!(!mods.pan(), "super+alt no longer pans");
        mods.apply(Kind::Keyboard, 1, 54, 1); // right shift
        assert!(mods.pan());
        let mut off = Mods::new(&[]);
        assert!(!off.pan(), "no pan keys: the pan is off");
        off.apply(Kind::Keyboard, 1, 125, 1);
        assert!(!off.pan());
    }
}
