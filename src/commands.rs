use crate::logic::{self, Dir};
use crate::umbriel::Conn;
use std::fs::{self, File, TryLockError};
use std::io;

const LOCK_FILE: &str = "/tmp/floating_tile_toggle.lock";
const STATE_FILE: &str = "/tmp/floating_tile_state.json";

/// `navigate`, `move`, `move-tiled` or `resize`.
pub fn with_dir(cmd: &str, dir: Dir) -> io::Result<()> {
    let mut conn = Conn::open()?;
    let focused = conn.focused_window()?;
    if cmd == "resize" {
        let action = focused.and_then(|w| logic::resize(&w, dir));
        return conn.send(Vec::from_iter(action).as_slice());
    }
    let workspace = conn.active_workspace()?;
    let mut windows = conn.windows()?;
    windows.retain(|w| w.workspace == workspace);
    let screen = conn.screen()?;
    let actions = match (cmd, focused) {
        ("navigate", focused) => logic::navigate(&windows, focused.as_ref(), screen, dir),
        (_, None) => return Ok(()),
        ("move", Some(active)) => logic::move_window(&active, &windows, screen, dir),
        (_, Some(active)) => logic::move_tiled(&active, &windows, screen, dir),
    };
    conn.send(&actions)
}

pub fn toggle() -> io::Result<()> {
    let lock = File::create(LOCK_FILE)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            eprintln!("toggle already running");
            return Ok(());
        }
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let mut conn = Conn::open()?;
    let workspace = conn.active_workspace()?;
    let windows = conn.windows()?;
    let mut saved = logic::load_saved(fs::read_to_string(STATE_FILE).ok().as_deref());
    let before = saved.clone();
    let actions = logic::toggle(&mut saved, &workspace, &windows);
    if saved != before {
        fs::write(STATE_FILE, serde_json::to_string_pretty(&saved)?)?;
    }
    conn.send(&actions)
}
