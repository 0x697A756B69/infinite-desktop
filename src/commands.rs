use crate::compositor::{self, runtime_path, Compositor};
use crate::logic::{self, Action, Column, Dir, Rng, SavedWindow, Window};
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

const LOCK_FILE: &str = "floating_tile_toggle.lock"; // in $XDG_RUNTIME_DIR
const STATE_FILE: &str = "floating_tile_state.json";

/// `navigate`, `move`, `move-tiled` or `resize`; only `navigate` acts with no
/// focused window.
pub fn with_dir(cmd: &str, dir: Dir, step: i32) -> io::Result<()> {
    let mut conn = compositor::open()?;
    let focused = conn.focused_window()?;
    let screen = conn.screen()?;
    if cmd == "resize" {
        let action = focused.and_then(|w| logic::resize(&w, screen, dir, step));
        return conn.send(action.as_slice());
    }
    let workspace = conn.active_workspace()?;
    let mut windows = conn.windows()?;
    windows.retain(|w| w.workspace == workspace);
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
            crate::log::note("toggle already running");
            return Ok(());
        }
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let mut conn = compositor::open()?;
    let workspace = conn.active_workspace()?;
    let windows = conn.windows()?;
    let focused = conn.focused_window()?.map(|w| w.id);
    let state = runtime_path(STATE_FILE)?;
    let mut saved: logic::Saved = fs::read_to_string(&state)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let before = saved.clone();
    let positions = saved.get(&workspace).cloned();
    let floating = logic::is_canvas(&windows, &workspace);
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
    let conn = &mut *conn;
    match positions {
        Some(positions) => to_canvas(conn, &windows, &workspace, actions, &positions, gap),
        None if floating => to_columns(conn, &workspace, actions, &columns, focused.as_deref()),
        None if !conn.centres_floats() => conn.send(&actions),
        // no place kept: each tiled window stays where it is tiled, which
        // mango forgets as it floats them (it centres them all, one on
        // another)
        None => {
            let here: Vec<&Window> = windows
                .iter()
                .filter(|w| w.workspace == workspace && !w.floating)
                .collect();
            actions.extend(here.iter().map(|w| Action::MoveTo {
                window: w.id.clone(),
                x: w.x,
                y: w.y,
            }));
            let positions = here.iter().map(|w| (w.id.clone(), SavedWindow::from(*w)));
            to_canvas(
                conn,
                &windows,
                &workspace,
                actions,
                &positions.collect(),
                gap,
            )
        }
    }
}

/// Tiles the workspace, then puts its windows back in `columns`.
fn to_columns(
    conn: &mut dyn Compositor,
    workspace: &str,
    mut actions: Vec<Action>,
    columns: &[Column],
    focused: Option<&str>,
) -> io::Result<()> {
    if columns.is_empty() {
        return conn.send(&actions);
    }
    actions.insert(0, Action::Columns); // before the windows tile
    conn.send(&actions)?;
    let windows = conn.windows()?; // tiled now
    conn.send(&logic::restore(columns, &windows, workspace, focused))
}

/// Floats the workspace back to `positions`, at their sizes; the windows tiled
/// since have no place there yet and go on free spots around the others.
fn to_canvas(
    conn: &mut dyn Compositor,
    windows: &[Window],
    workspace: &str,
    actions: Vec<Action>,
    positions: &BTreeMap<String, SavedWindow>,
    gap: i32,
) -> io::Result<()> {
    let tiled = windows
        .iter()
        .filter(|w| w.workspace == workspace && !w.floating);
    let (kept, new): (Vec<&Window>, Vec<&Window>) =
        tiled.partition(|w| positions.contains_key(&w.id));
    // the moves after the sizes, which a compositor may have to give back
    let (moves, mut floats): (Vec<Action>, Vec<Action>) = actions
        .into_iter()
        .partition(|a| matches!(a, Action::MoveTo { .. }));
    floats.extend(new.iter().map(|w| logic::toggle_floating(w)));
    conn.send(&floats)?;
    // the new ones keep their tiled size
    let sizes: Vec<(String, i32, i32)> = kept
        .iter()
        .map(|w| (w.id.clone(), positions[&w.id].w, positions[&w.id].h))
        .chain(new.iter().map(|w| (w.id.clone(), w.w, w.h)))
        .collect();
    conn.restore_sizes(&sizes)?;
    conn.send(&moves)?;
    let mut windows = conn.windows()?; // their floating sizes
    windows.retain(|w| w.workspace == workspace && w.floating && !w.minimized);
    let (new, kept): (Vec<Window>, Vec<Window>) = windows
        .into_iter()
        .partition(|w| new.iter().any(|n| n.id == w.id));
    let center = conn.screen()?.center();
    // one may have come back under another
    conn.send(&logic::uncover(&kept, center, gap, &mut clock_rng()))?;
    if new.is_empty() {
        return Ok(());
    }
    let mut others = conn.windows()?;
    others.retain(|w| w.workspace == workspace && !new.iter().any(|n| n.id == w.id));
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
    Rng::new(now.unwrap_or_default().as_nanos() as u64)
}
