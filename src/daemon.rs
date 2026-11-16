use crate::input::{self, Kind, Modifier, BTN_LEFT, EV_KEY, EV_REL, REL_WHEEL, REL_X, REL_Y};
use crate::input::{
    KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_RIGHTALT, KEY_RIGHTCTRL,
    KEY_RIGHTMETA, KEY_RIGHTSHIFT,
};
use crate::logic::{self, Action};
use crate::overlay::Overlay;
use crate::umbriel::{runtime_path, Conn};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Dragging only pushes the canvas at screen edges: no need for every screen frame.
const DRAG_FRAME: Duration = Duration::from_millis(16);
const MAX_FRAME: Duration = Duration::from_millis(50); // a stall must not jump
const SETTLE: Duration = Duration::from_millis(200); // udev sets mode, group, ACL in steps
const INVERT_FILE: &str = "infinite-desktop-state"; // in $XDG_RUNTIME_DIR

type Event = (Kind, u16, u16, i32);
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
        self.held & self.pan == self.pan
    }

    fn active(&self) -> bool {
        self.pan() || self.held(Modifier::Super) && self.btn && !self.held(Modifier::Ctrl)
    }
}

pub fn run(speed: f64, pan: &[Modifier]) -> io::Result<()> {
    let (tx, rx) = mpsc::channel();
    let watch = input::watch(Path::new("/dev/input"))?;
    restore_animation(); // in case the daemon died mid-pan
    let mice = Mice::default();
    let copies = mice.clone();
    thread::spawn(move || scanner(watch, tx, copies));
    let mut mods = Mods::new(pan);
    for (kind, ty, code, value) in rx.iter() {
        let idle = !mods.active();
        mods.apply(kind, ty, code, value);
        if idle && mods.active() {
            if let Err(e) = gesture(&rx, &mut mods, &mice, speed) {
                eprintln!("infinite-desktop: {e}");
                restore_animation();
            }
            grab(&mice, false); // even when the gesture failed mid-pan
        }
    }
    Err(io::Error::other("input scanner stopped"))
}

/// Runs frames until Super+Alt and Super+click are released and the pan has
/// glided to a stop, on a fresh connection: one kept across gestures dies when
/// Umbriel restarts.
fn gesture(rx: &Receiver<Event>, mods: &mut Mods, mice: &Mice, speed: f64) -> io::Result<()> {
    let c = &mut Conn::open()?;
    let inverted = runtime_path(INVERT_FILE)
        .and_then(fs::read_to_string)
        .is_ok_and(|s| s.trim() == "inverse");
    let sign = if inverted { -1.0 } else { 1.0 };
    let (mut pan, mut raw, mut wheel) = ([0.0; 2], [0; 2], 0);
    let mut dragged = None;
    let mut camera = logic::Camera::default();
    let mut zoom: Option<Zoom> = None;
    let mut target = 1.0; // the scale the zoom heads for
    let mut still = false; // Umbriel move animation turned off
    let frame = c.frame()?;
    let (mut last, mut next) = (Instant::now(), Instant::now() + frame);
    let mut grabbed = false;
    while mods.active() || camera.moving() || zoom.is_some() {
        // a button already down when the pan starts would never come up for Umbriel
        let want = mods.pan() && (grabbed || !mods.btn);
        if want != grabbed {
            grabbed = want;
            grab(mice, want);
        }
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok((kind, ty, code, value)) => {
                mods.apply(kind, ty, code, value);
                if kind == Kind::Mouse && ty == EV_REL && (code == REL_X || code == REL_Y) {
                    let i = usize::from(code);
                    raw[i] += value;
                    if mods.pan() {
                        // the canvas follows the mouse on screen, whatever the zoom
                        let scale = zoom.as_ref().map_or(1.0, |z| z.scale);
                        pan[i] += f64::from(value) * speed * sign / scale;
                    }
                } else if kind == Kind::Mouse && ty == EV_REL && code == REL_WHEEL && mods.pan() {
                    wheel += value;
                }
                continue;
            }
            // a fixed schedule, without catching up after a stall
            Err(RecvTimeoutError::Timeout) => {
                let period = if mods.pan() || camera.moving() || zoom.is_some() {
                    frame
                } else {
                    DRAG_FRAME
                };
                next = (next + period).max(Instant::now());
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let dt = (Instant::now() - last).min(MAX_FRAME);
        last = Instant::now();
        let actions = if mods.pan() || camera.moving() || zoom.is_some() {
            dragged = None;
            if !still {
                c.animate("windows_move", false)?;
                still = true;
            }
            // the motion of the frame where the keys went up still counts
            let input = (mods.pan() || pan != [0.0; 2]).then_some(pan);
            let (dx, dy) = camera.step(input, dt.as_secs_f64());
            // zoomed out only while the keys are held
            target = if mods.pan() {
                logic::zoom(target, wheel)
            } else {
                1.0
            };
            if zoom.is_none() && target < 1.0 {
                // Umbriel would fade the view in while the windows hide under it
                c.animate("layers", false)?;
                match Zoom::open(c) {
                    Ok(opened) => zoom = Some(opened),
                    Err(e) => {
                        eprintln!("infinite-desktop: zoom: {e}");
                        c.animate("layers", true)?;
                        target = 1.0;
                    }
                }
                last = Instant::now(); // the time spent opening is no step of the zoom
            }
            if let Some(z) = &mut zoom {
                z.scale = logic::ease(z.scale, target, dt.as_secs_f64());
                z.overlay.frame(z.scale, dx, dy)?;
            }
            let moves = shift(c, None, dx, dy)?;
            if zoom.as_ref().is_some_and(|z| z.scale == 1.0) {
                // the real windows catch up with the view, then it goes over them
                logged(c.send(&moves))?;
                zoom = None;
                c.animate("layers", true)?;
                Vec::new()
            } else {
                moves
            }
        } else if raw == [0, 0] {
            Vec::new() // dragging, but the mouse did not move
        } else {
            let focused = logged(c.focused_window())?.flatten();
            if dragged.is_none() {
                dragged = focused.as_ref().map(|w| w.id.clone());
            }
            match focused {
                Some(w) if Some(&w.id) == dragged.as_ref() => {
                    let (dx, dy) = logic::edge_push(&w, c.screen()?, raw[0], raw[1]);
                    shift(c, Some(&w.id), dx, dy)?
                }
                _ => {
                    dragged = None; // focus moved: the next frame drags the new window
                    Vec::new()
                }
            }
        };
        (pan, raw, wheel) = ([0.0; 2], [0; 2], 0);
        logged(c.send(&actions))?;
    }
    if still {
        c.animate("windows_move", true)?;
    }
    Ok(())
}

/// The zoomed-out view of the floating windows of the active workspace, the
/// focused one on top. The real windows hide under it, and come back when it
/// goes, even when the gesture fails.
struct Zoom {
    overlay: Overlay,
    scale: f64,
}

impl Zoom {
    fn open(c: &mut Conn) -> io::Result<Zoom> {
        let workspace = c.active_workspace()?;
        // Umbriel answers an error when nothing has the focus: no window on top
        // then; a broken connection fails the next request anyway
        let focused = c.focused_window().unwrap_or(None).map(|w| w.id);
        let mut windows = c.windows()?;
        windows.retain(|w| w.floating && w.workspace == workspace);
        windows.sort_by_key(|w| Some(&w.id) == focused.as_ref());
        let overlay = Overlay::open(&windows, c.screen()?)?;
        c.send(&[Action::ShowDesktop])?;
        Ok(Zoom {
            overlay,
            scale: 1.0,
        })
    }
}

impl Drop for Zoom {
    fn drop(&mut self) {
        if let Err(e) = Conn::open().and_then(|mut c| c.send(&[Action::ShowDesktop])) {
            eprintln!("infinite-desktop: windows left hidden: {e}");
        }
        // the view goes once the real windows are back on screen under it
        if let Err(e) = self.overlay.settle() {
            eprintln!("infinite-desktop: zoom: {e}");
        }
    }
}

/// Moves the floating windows of the active workspace, read afresh like the Python.
fn shift(c: &mut Conn, except: Option<&String>, dx: i32, dy: i32) -> io::Result<Vec<Action>> {
    if (dx, dy) == (0, 0) {
        return Ok(Vec::new());
    }
    let workspace = c.active_workspace()?;
    let windows = c.windows()?;
    Ok(windows
        .into_iter()
        .filter(|w| w.floating && w.workspace == workspace && Some(&w.id) != except)
        .map(|w| Action::MoveBy {
            window: w.id,
            dx,
            dy,
        })
        .collect())
}

/// Gives Umbriel its animations back after a gesture that failed mid-pan.
/// Usually there is nothing to give back, and Umbriel says so: not an error.
fn restore_animation() {
    if let Ok(mut c) = Conn::open() {
        let _ = c.animate("windows_move", true);
        let _ = c.animate("layers", true);
    }
}

/// Takes the mice away from Umbriel, or gives them back. The kernel gives them
/// back by itself if the daemon dies.
fn grab(mice: &Mice, on: bool) {
    for (path, mouse) in mice.lock().unwrap().iter() {
        match input::grab(mouse, on) {
            Err(e) if on => eprintln!("infinite-desktop: {}: {e}", path.display()),
            _ => {} // giving back a mouse that was not taken fails harmlessly
        }
    }
}

/// Umbriel refusing a request (closed window…) is logged and gives `None`;
/// a broken connection ends the gesture.
fn logged<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == ErrorKind::Other => {
            eprintln!("infinite-desktop: {e}");
            Ok(None)
        }
        result => result.map(Some),
    }
}

/// Starts a reader per new device, or per device whose reader has stopped,
/// then sleeps until /dev/input changes.
fn scanner(mut watch: File, tx: Sender<Event>, mice: Mice) {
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
                    eprintln!("{}: {}", format!("{kind:?}").to_lowercase(), path.display());
                    if let (Kind::Mouse, Ok(copy)) = (kind, file.try_clone()) {
                        mice.lock().unwrap().insert(path.clone(), copy);
                    }
                    let tx = tx.clone();
                    readers.insert(path, thread::spawn(move || read(file, kind, tx)));
                }
                Err(e) => {
                    if failed.insert(path.clone()) {
                        eprintln!("infinite-desktop: {}: {e}", path.display());
                    }
                }
            }
        }
        if let Err(e) = watch.read(&mut [0; 4096]) {
            eprintln!("infinite-desktop: /dev/input: {e}");
            return;
        }
        thread::sleep(SETTLE);
    }
}

fn read(mut file: File, kind: Kind, tx: Sender<Event>) {
    let mut buf = [0; 24];
    while file.read_exact(&mut buf).is_ok() {
        let (ty, code, value) = input::parse_event(&buf);
        // skip EV_SYN and the rest: the main thread only wakes for what it uses
        if (ty == EV_KEY || ty == EV_REL) && tx.send((kind, ty, code, value)).is_err() {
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
    }
}
