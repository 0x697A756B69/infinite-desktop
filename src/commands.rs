use crate::logic::{self, Action, Dir, Rng, Tiling, Window};
use crate::umbriel::{runtime_path, Conn};
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const LOCK_FILE: &str = "floating_tile_toggle.lock"; // in $XDG_RUNTIME_DIR
const STATE_FILE: &str = "floating_tile_state.json";
const TILING_FILE: &str = "infinite-desktop-tiling.json";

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

/// Floats the workspace back to its canvas, the windows tiled since put on
/// free spots around the others; or tiles it back the way it last was.
pub fn toggle(gap: i32) -> io::Result<()> {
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
    let focused = conn.focused_window().unwrap_or(None).map(|w| w.id);
    let state = runtime_path(STATE_FILE)?;
    let mut saved = logic::load_saved(fs::read_to_string(&state).ok().as_deref());
    let before = saved.clone();
    let positions = saved.get(&workspace).cloned();
    let floating = windows
        .iter()
        .any(|w| w.floating && w.workspace == workspace);
    if positions.is_some() || !floating {
        remember_tiling(&mut conn, &workspace, &windows).unwrap_or_else(tiling_error);
    }
    let mut actions = logic::toggle(&mut saved, &workspace, &windows);
    if saved != before {
        fs::write(&state, serde_json::to_string_pretty(&saved)?)?;
    }
    let Some(positions) = positions else {
        conn.send(&actions)?;
        if floating {
            restore_tiling(&mut conn, &workspace, focused.as_deref()).unwrap_or_else(tiling_error);
        }
        return Ok(());
    };
    // back to the canvas: the windows tiled since have no place there yet
    let new: Vec<&Window> = windows
        .iter()
        .filter(|w| w.workspace == workspace && !w.floating && !positions.contains_key(&w.id))
        .collect();
    actions.extend(new.iter().map(|w| logic::toggle_floating(w)));
    conn.send(&actions)?;
    let mut windows = conn.windows()?; // their floating sizes
    windows.retain(|w| w.workspace == workspace);
    let (new, others): (Vec<Window>, Vec<Window>) = windows
        .into_iter()
        .partition(|w| new.iter().any(|n| n.id == w.id));
    let center = conn.screen()?.center();
    conn.send(&logic::place_new(
        &new,
        &others,
        center,
        gap,
        &mut clock_rng(),
    ))
}

/// Keeps how `workspace` is tiled now, for `toggle` to tile it back so.
fn remember_tiling(conn: &mut Conn, workspace: &str, windows: &[Window]) -> io::Result<()> {
    let columns = logic::tiling(windows, workspace, conn.tiling_width()?);
    if columns.is_empty() {
        return Ok(());
    }
    let path = runtime_path(TILING_FILE)?;
    let mut tiling = load_tiling(&path);
    tiling.insert(workspace.to_string(), columns);
    fs::write(path, serde_json::to_string(&tiling)?)
}

/// Puts the windows just tiled back in the columns kept for `workspace`.
fn restore_tiling(conn: &mut Conn, workspace: &str, focused: Option<&str>) -> io::Result<()> {
    let Some(columns) = load_tiling(&runtime_path(TILING_FILE)?).remove(workspace) else {
        return Ok(());
    };
    let windows = conn.windows()?;
    conn.send(&logic::restore(&columns, &windows, workspace, focused))
}

/// The tiling memory is a bonus: toggling and spreading go on without it.
fn tiling_error(e: io::Error) {
    eprintln!("infinite-desktop: tiling: {e}");
}

fn load_tiling(path: &Path) -> Tiling {
    let text = fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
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
    remember_tiling(&mut conn, &workspace, &windows).unwrap_or_else(tiling_error);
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
    let mut rng = clock_rng();
    logic::shuffle(&mut windows, &mut rng);
    let center = conn.screen()?.center();
    let mut actions = logic::spread(&focused, &windows, center, gap, &mut rng);
    actions.push(Action::Focus { window: focused.id });
    conn.send(&actions)
}

/// Seeded by the clock: a new layout each time.
pub fn clock_rng() -> Rng {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    Rng::new(now.map_or(0, |d| d.as_nanos() as u64))
}
