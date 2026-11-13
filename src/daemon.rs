use crate::input::{self, Kind, BTN_LEFT, EV_KEY, EV_REL, REL_X, REL_Y};
use crate::input::{
    KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_RIGHTALT, KEY_RIGHTCTRL, KEY_RIGHTMETA,
};
use crate::logic::{self, Action, Window};
use crate::umbriel::Conn;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FRAME: Duration = Duration::from_millis(16);
const WARMUP: Duration = Duration::from_secs(20);
const WARMUP_SCAN: Duration = Duration::from_millis(500);
const SCAN: Duration = Duration::from_secs(3);
const INVERT_FILE: &str = "/tmp/infinite-desktop-state";

type Event = (Kind, u16, u16, i32);

#[derive(Default)]
struct Mods {
    sup: bool,
    alt: bool,
    ctrl: bool,
    btn: bool,
}

impl Mods {
    fn apply(&mut self, kind: Kind, ty: u16, code: u16, value: i32) {
        if ty != EV_KEY || value == 2 {
            return;
        }
        let down = value == 1;
        match (kind, code) {
            (Kind::Keyboard, KEY_LEFTMETA | KEY_RIGHTMETA) => self.sup = down,
            (Kind::Keyboard, KEY_LEFTALT | KEY_RIGHTALT) => self.alt = down,
            (Kind::Keyboard, KEY_LEFTCTRL | KEY_RIGHTCTRL) => self.ctrl = down,
            (Kind::Mouse, BTN_LEFT) => self.btn = down,
            _ => {}
        }
    }

    fn pan(&self) -> bool {
        self.sup && self.alt
    }

    fn active(&self) -> bool {
        self.pan() || self.sup && self.btn && !self.ctrl
    }
}

pub fn run(speed: f64) -> io::Result<()> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || scanner(tx));
    let mut mods = Mods::default();
    let mut conn = None;
    for (kind, ty, code, value) in rx.iter() {
        let idle = !mods.active();
        mods.apply(kind, ty, code, value);
        if idle && mods.active() {
            if let Err(e) = gesture(&rx, &mut mods, &mut conn, speed) {
                eprintln!("infinite-desktop: {e}");
                conn = None;
            }
        }
    }
    Err(io::Error::other("input scanner stopped"))
}

/// Runs one frame every 16 ms until Super+Alt and Super+click are both released.
fn gesture(
    rx: &Receiver<Event>,
    mods: &mut Mods,
    conn: &mut Option<Conn>,
    speed: f64,
) -> io::Result<()> {
    let c = match conn {
        Some(c) => c,
        None => conn.insert(Conn::open()?),
    };
    let mut floating = floating(c)?;
    let screen = c.screen()?;
    let inverted = fs::read_to_string(INVERT_FILE).is_ok_and(|s| s.trim() == "inverse");
    let sign = if inverted { -1.0 } else { 1.0 };
    let (mut pan, mut raw) = ([0.0; 2], [0; 2]);
    let mut dragged = None;
    let mut next = Instant::now() + FRAME;
    while mods.active() {
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok((kind, ty, code, value)) => {
                mods.apply(kind, ty, code, value);
                if kind == Kind::Mouse && ty == EV_REL && (code == REL_X || code == REL_Y) {
                    let i = usize::from(code);
                    raw[i] += value;
                    if mods.pan() {
                        pan[i] += f64::from(value) * speed * sign;
                    }
                }
                continue;
            }
            Err(RecvTimeoutError::Timeout) => next = Instant::now() + FRAME,
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let actions = if mods.pan() {
            dragged = None;
            let (dx, dy) = logic::pan_step((pan[0], pan[1]));
            shift(&floating, None, dx, dy)
        } else if raw == [0, 0] {
            Vec::new() // dragging, but the mouse did not move
        } else {
            let focused = logged(c.focused_window())?.flatten();
            if dragged.is_none() {
                dragged = focused.as_ref().map(|w| w.id.clone());
            }
            match focused {
                Some(w) if Some(&w.id) == dragged.as_ref() => {
                    let (dx, dy) = logic::edge_push(&w, screen, raw[0], raw[1]);
                    shift(&floating, Some(&w.id), dx, dy)
                }
                _ => {
                    dragged = None; // focus moved: the next frame drags the new window
                    Vec::new()
                }
            }
        };
        (pan, raw) = ([0.0; 2], [0; 2]);
        if logged(c.send(&actions))?.is_none() {
            floating = self::floating(c)?; // a window may have closed
        }
    }
    Ok(())
}

/// Floating windows of the active workspace.
fn floating(c: &mut Conn) -> io::Result<Vec<Window>> {
    let workspace = c.active_workspace()?;
    let mut windows = c.windows()?;
    windows.retain(|w| w.floating && w.workspace == workspace);
    Ok(windows)
}

fn shift(floating: &[Window], except: Option<&String>, dx: i32, dy: i32) -> Vec<Action> {
    if (dx, dy) == (0, 0) {
        return Vec::new();
    }
    floating
        .iter()
        .filter(|w| Some(&w.id) != except)
        .map(|w| Action::MoveBy {
            window: w.id.clone(),
            dx,
            dy,
        })
        .collect()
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

/// Starts a reader per new device, or per device whose reader has stopped.
fn scanner(tx: Sender<Event>) {
    let start = Instant::now();
    let mut readers: HashMap<PathBuf, JoinHandle<()>> = HashMap::new();
    let mut failed = HashSet::new(); // open errors already logged
    loop {
        let found = input::scan();
        readers.retain(|path, _| found.iter().any(|(p, _)| p == path));
        failed.retain(|path| found.iter().any(|(p, _)| p == path));
        for (path, kind) in found {
            if readers.get(&path).is_some_and(|t| !t.is_finished()) {
                continue;
            }
            match File::open(&path) {
                Ok(file) => {
                    eprintln!("{}: {}", format!("{kind:?}").to_lowercase(), path.display());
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
        let warm = start.elapsed() < WARMUP;
        thread::sleep(if warm { WARMUP_SCAN } else { SCAN });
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
        let mut mods = Mods::default();
        mods.apply(Kind::Keyboard, 1, 125, 1);
        assert!(mods.sup);
        mods.apply(Kind::Keyboard, 1, 125, 2);
        assert!(mods.sup, "repeat ignored");
        mods.apply(Kind::Keyboard, 1, 100, 1);
        assert!(mods.alt);
        mods.apply(Kind::Keyboard, 1, 56, 0);
        assert!(!mods.alt, "left and right alt share a flag");
        mods.apply(Kind::Keyboard, 1, 272, 1);
        assert!(!mods.btn, "BTN_LEFT from a keyboard ignored");
        mods.apply(Kind::Mouse, 1, 272, 1);
        assert!(mods.btn);
        assert!(!mods.ctrl);
    }
}
