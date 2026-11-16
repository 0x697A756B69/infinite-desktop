use crate::logic::{self, Action, Dir};
use crate::umbriel::{runtime_path, Conn};
use std::fs::{self, File, TryLockError};
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

const LOCK_FILE: &str = "floating_tile_toggle.lock"; // in $XDG_RUNTIME_DIR
const STATE_FILE: &str = "floating_tile_state.json";

/// `navigate`, `move`, `move-tiled` or `resize`.
pub fn with_dir(cmd: &str, dir: Dir, step: i32) -> io::Result<()> {
    let mut conn = Conn::open()?;
    let focused = conn.focused_window()?;
    if cmd == "resize" {
        let action = focused.and_then(|w| logic::resize(&w, dir, step));
        return conn.send(Vec::from_iter(action).as_slice());
    }
    let workspace = conn.active_workspace()?;
    let mut windows = conn.windows()?;
    windows.retain(|w| w.workspace == workspace);
    let screen = conn.screen()?;
    let actions = match (cmd, focused) {
        ("navigate", focused) => logic::navigate(&windows, focused.as_ref(), screen, dir),
        (_, None) => return Ok(()),
        ("move", Some(active)) => logic::move_window(&active, &windows, screen, dir, step),
        (_, Some(active)) => logic::move_tiled(&active, &windows, screen, dir, step),
    };
    conn.send(&actions)
}

pub fn toggle() -> io::Result<()> {
    let lock = File::create(runtime_path(LOCK_FILE)?)?;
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
    let state = runtime_path(STATE_FILE)?;
    let mut saved = logic::load_saved(fs::read_to_string(&state).ok().as_deref());
    let before = saved.clone();
    let actions = logic::toggle(&mut saved, &workspace, &windows);
    if saved != before {
        fs::write(&state, serde_json::to_string_pretty(&saved)?)?;
    }
    conn.send(&actions)
}

/// Floats every window of the workspace and lays them out around the focused one.
pub fn spread(gap: i32) -> io::Result<()> {
    let mut conn = Conn::open()?;
    let Some(focused) = conn.focused_window()? else {
        return Ok(());
    };
    let workspace = conn.active_workspace()?;
    let mut windows = conn.windows()?;
    windows.retain(|w| w.workspace == workspace);
    let tiled: Vec<Action> = windows
        .iter()
        .filter(|w| !w.floating)
        .map(logic::toggle_floating)
        .collect();
    conn.send(&tiled)?;
    let mut windows = conn.windows()?; // their floating sizes
    windows.retain(|w| w.workspace == workspace);
    let Some(i) = windows.iter().position(|w| w.id == focused.id) else {
        return Ok(());
    };
    let focused = windows.swap_remove(i);
    shuffle(&mut windows);
    let s = conn.screen()?;
    let mut actions = logic::spread(&focused, &windows, (s.x + s.w / 2, s.y + s.h / 2), gap);
    actions.push(Action::Focus { window: focused.id });
    conn.send(&actions)
}

/// Fisher–Yates with a xorshift seeded by the clock: random enough for a layout.
fn shuffle<T>(items: &mut [T]) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let mut seed = now.map_or(1, |d| d.as_nanos() as u64) | 1;
    for i in (1..items.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        items.swap(i, (seed % (i as u64 + 1)) as usize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffle_keeps_every_item() {
        let mut items: Vec<u32> = (0..50).collect();
        shuffle(&mut items);
        assert_ne!(
            items,
            (0..50).collect::<Vec<_>>(),
            "1 chance in 50! to fail"
        );
        items.sort();
        assert_eq!(items, (0..50).collect::<Vec<_>>());
    }
}
