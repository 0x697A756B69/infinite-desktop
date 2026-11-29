use crate::compositor::{self, runtime_path};
use crate::logic::{self, Action, Dir, Rng, Window};
use std::fs::{self, File, TryLockError};
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

const LOCK_FILE: &str = "floating_tile_toggle.lock"; // in $XDG_RUNTIME_DIR
const STATE_FILE: &str = "floating_tile_state.json";

/// `navigate`, `move`, `move-tiled` or `resize`.
pub fn with_dir(cmd: &str, dir: Dir, step: i32) -> io::Result<()> {
    let mut conn = compositor::open()?;
    let focused = conn.focused_window()?;
    if cmd == "resize" {
        let screen = conn.screen()?;
        let action = focused.and_then(|w| logic::resize(&w, screen, dir, step));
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
/// free spots around the others; or tiles it the way its canvas stands.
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
    let mut conn = compositor::open()?;
    let workspace = conn.active_workspace()?;
    let windows = conn.windows()?;
    let focused = conn.focused_window().unwrap_or(None).map(|w| w.id);
    let state = runtime_path(STATE_FILE)?;
    let mut saved: logic::Saved = fs::read_to_string(&state)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let before = saved.clone();
    let positions = saved.get(&workspace).cloned();
    let floating = windows
        .iter()
        .any(|w| w.floating && w.workspace == workspace);
    // to the tiling: columns the way the canvas stands now
    let columns = if positions.is_none() && floating {
        logic::canvas_columns(&windows, &workspace, conn.tiling_width()?)
    } else {
        Vec::new()
    };
    let mut actions = logic::toggle(&mut saved, &workspace, &windows);
    if saved != before {
        fs::write(&state, serde_json::to_string_pretty(&saved)?)?;
    }
    // all tiled and no place kept: each window stays where it is tiled, which
    // mango forgets as it floats them (it centres them all, one on another)
    let positions = match positions {
        None if !floating && !conn.floats_in_place() => {
            let here = windows.iter().filter(|w| w.workspace == workspace);
            actions.extend(here.clone().map(|w| Action::MoveTo {
                window: w.id.clone(),
                x: w.x,
                y: w.y,
            }));
            Some(here.map(|w| (w.id.clone(), w.into())).collect())
        }
        positions => positions,
    };
    let Some(positions) = positions else {
        if columns.is_empty() {
            return conn.send(&actions);
        }
        actions.insert(0, Action::Columns); // before the windows tile
        conn.send(&actions)?;
        let windows = conn.windows()?; // tiled now
        let focused = focused.as_deref();
        return conn.send(&logic::restore(&columns, &windows, &workspace, focused));
    };
    // back to the canvas: the windows tiled since have no place there yet
    let new: Vec<&Window> = windows
        .iter()
        .filter(|w| w.workspace == workspace && !w.floating && !positions.contains_key(&w.id))
        .collect();
    actions.extend(new.iter().map(|w| logic::toggle_floating(w)));
    // the moves after the sizes, which a compositor may have to give back
    let (moves, floats): (Vec<Action>, Vec<Action>) = actions
        .into_iter()
        .partition(|a| matches!(a, Action::MoveTo { .. }));
    conn.send(&floats)?;
    let sizes: Vec<(String, i32, i32)> = floats
        .iter()
        .filter_map(|a| match a {
            Action::ToggleFloating { window } => {
                positions.get(window).map(|p| (window.clone(), p.w, p.h))
            }
            _ => None,
        })
        .collect();
    conn.restore_sizes(&sizes)?;
    conn.send(&moves)?;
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

/// Floats every window of the workspace and lays them out around the focused one.
pub fn spread(gap: i32) -> io::Result<()> {
    let mut conn = compositor::open()?;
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
    let mut rng = clock_rng();
    rng.shuffle(&mut windows);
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
