use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::str::FromStr;

const STEP: i32 = 90;
const MIN_SIZE: i32 = 100;
const NEAR_CENTER: i32 = 100;
const PROTECTED_PENALTY: f64 = 1000.0;
const PROTECTED_APPS: [&str; 10] = [
    "brave-browser",
    "chromium",
    "chromium-browser",
    "google-chrome",
    "firefox",
    "firefoxdeveloperedition",
    "librewolf",
    "vivaldi",
    "opera",
    "microsoft-edge",
];

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Window {
    pub id: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub floating: bool,
    pub workspace: String,
    pub app_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub class: String,
    pub title: String,
}

/// workspace → window id → window
pub type Saved = BTreeMap<String, BTreeMap<String, SavedWindow>>;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Screen {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl FromStr for Dir {
    type Err = ();

    fn from_str(s: &str) -> Result<Dir, ()> {
        match s {
            "left" => Ok(Dir::Left),
            "right" => Ok(Dir::Right),
            "up" => Ok(Dir::Up),
            "down" => Ok(Dir::Down),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    MoveBy { window: String, dx: i32, dy: i32 },
    MoveTo { window: String, x: i32, y: i32 },
    ResizeBy { dw: i32, dh: i32 },
    Focus { window: String },
    FocusDir { dir: Dir },
    MoveTiled { dir: Dir },
    ToggleFloating { window: String },
}

pub fn resize(active: &Window, dir: Dir) -> Option<Action> {
    if !active.floating {
        return None;
    }
    let (dw, dh) = match dir {
        Dir::Right => (STEP, 0),
        Dir::Left => (MIN_SIZE.max(active.w - STEP) - active.w, 0),
        Dir::Down => (0, STEP),
        Dir::Up => (0, MIN_SIZE.max(active.h - STEP) - active.h),
    };
    Some(Action::ResizeBy { dw, dh })
}

pub fn move_window(active: &Window, windows: &[Window], screen: Screen, dir: Dir) -> Vec<Action> {
    if !active.floating {
        return vec![];
    }
    let ((dx, dy), room) = match dir {
        Dir::Left => ((-1, 0), active.x - screen.x),
        Dir::Right => ((1, 0), screen.x + screen.w - active.x - active.w),
        Dir::Up => ((0, -1), active.y - screen.y),
        Dir::Down => ((0, 1), screen.y + screen.h - active.y - active.h),
    };
    // room is not clamped: a window already past the edge comes back on screen
    let step = STEP.min(room);
    let mut actions = Vec::new();
    if step != 0 {
        actions.push(move_by(active, dx * step, dy * step));
    }
    if step != STEP {
        let others = windows.iter().filter(|w| w.floating && w.id != active.id);
        actions.extend(others.map(|w| move_by(w, -dx * STEP, -dy * STEP)));
    }
    actions
}

pub fn move_tiled(active: &Window, windows: &[Window], screen: Screen, dir: Dir) -> Vec<Action> {
    if active.floating {
        move_window(active, windows, screen, dir)
    } else {
        vec![Action::MoveTiled { dir }]
    }
}

pub fn navigate(
    windows: &[Window],
    focused: Option<&Window>,
    screen: Screen,
    dir: Dir,
) -> Vec<Action> {
    let floating: Vec<&Window> = windows.iter().filter(|w| w.floating).collect();
    if floating.is_empty() {
        return vec![Action::FocusDir { dir }];
    }
    if floating.len() == 1 {
        return vec![];
    }
    let (cx, cy) = (screen.x + screen.w / 2, screen.y + screen.h / 2);
    let near_center = floating.iter().any(|w| {
        let (wx, wy) = center(w);
        (wx - cx).abs() < NEAR_CENTER && (wy - cy).abs() < NEAR_CENTER
    });
    let target = match focused {
        Some(f) if near_center => find_target(&floating, f, (cx, cy), dir),
        _ => floating.iter().copied().min_by(|a, b| {
            let dist = |w: &Window| {
                let (dx, dy) = (f64::from(center(w).0 - cx), f64::from(center(w).1 - cy));
                let penalty = if is_protected(w) {
                    PROTECTED_PENALTY
                } else {
                    0.0
                };
                (dx * dx + dy * dy).sqrt() + penalty
            };
            dist(a).total_cmp(&dist(b))
        }),
    };
    let Some(target) = target else {
        return vec![];
    };
    let (tx, ty) = center(target);
    let mut actions: Vec<Action> = floating
        .iter()
        .map(|w| move_by(w, cx - tx, cy - ty))
        .collect();
    if !is_protected(target) {
        actions.push(Action::Focus {
            window: target.id.clone(),
        });
    }
    actions
}

// Closest window past the center along `dir`: first aligned with `current`,
// then any, then wrapping to the opposite side. Ties keep list order.
fn find_target<'a>(
    floating: &[&'a Window],
    current: &Window,
    (cx, cy): (i32, i32),
    dir: Dir,
) -> Option<&'a Window> {
    let closest = |dir: Dir, aligned_only: bool| {
        let aligned = |w: &Window| match dir {
            Dir::Left | Dir::Right => current.y < w.y + w.h && w.y < current.y + current.h,
            Dir::Up | Dir::Down => current.x < w.x + w.w && w.x < current.x + current.w,
        };
        let past = |w: &Window| {
            let (wx, wy) = center(w);
            let d = match dir {
                Dir::Left => cx - wx,
                Dir::Right => wx - cx,
                Dir::Up => cy - wy,
                Dir::Down => wy - cy,
            };
            (d > 0 && (!aligned_only || aligned(w))).then_some(d)
        };
        floating
            .iter()
            .filter_map(|w| Some((*w, past(w)?)))
            .min_by_key(|(_, d)| *d)
            .map(|(w, _)| w)
    };
    let opposite = match dir {
        Dir::Left => Dir::Right,
        Dir::Right => Dir::Left,
        Dir::Up => Dir::Down,
        Dir::Down => Dir::Up,
    };
    closest(dir, true)
        .or_else(|| closest(dir, false))
        .or_else(|| closest(opposite, false))
}

pub fn toggle(saved: &mut Saved, workspace: &str, windows: &[Window]) -> Vec<Action> {
    let here = windows.iter().filter(|w| w.workspace == workspace);
    if let Some(positions) = saved.remove(workspace) {
        let known = here.filter(|w| positions.contains_key(&w.id));
        let mut targets: Vec<&Window> = known.clone().filter(|w| !w.floating).collect();
        let mut actions: Vec<Action> = targets.iter().map(|w| toggle_floating(w)).collect();
        // only the tiled ones are moved, unless none is
        if targets.is_empty() {
            targets = known.collect();
        }
        actions.extend(targets.iter().map(|w| Action::MoveTo {
            window: w.id.clone(),
            x: positions[&w.id].x,
            y: positions[&w.id].y,
        }));
        return actions;
    }
    let floating: Vec<&Window> = here.clone().filter(|w| w.floating).collect();
    if floating.is_empty() {
        return here.map(toggle_floating).collect();
    }
    let positions = floating.iter().map(|w| {
        let saved = SavedWindow {
            x: w.x,
            y: w.y,
            w: w.w,
            h: w.h,
            class: w.app_id.clone(),
            title: w.title.clone(),
        };
        (w.id.clone(), saved)
    });
    saved.insert(workspace.to_string(), positions.collect());
    floating.iter().map(|w| toggle_floating(w)).collect()
}

pub fn load_saved(text: Option<&str>) -> Saved {
    text.and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or_default()
}

fn center(w: &Window) -> (i32, i32) {
    (w.x + w.w / 2, w.y + w.h / 2)
}

fn is_protected(w: &Window) -> bool {
    let app = w.app_id.to_lowercase();
    PROTECTED_APPS.iter().any(|p| app.contains(p))
}

fn toggle_floating(w: &Window) -> Action {
    Action::ToggleFloating {
        window: w.id.clone(),
    }
}

fn move_by(w: &Window, dx: i32, dy: i32) -> Action {
    Action::MoveBy {
        window: w.id.clone(),
        dx,
        dy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Case {
        name: String,
        dir: Option<Dir>,
        screen: Screen,
        active: Option<Window>,
        windows: Vec<Window>,
        expected: Vec<Action>,
        #[serde(default)]
        saved_before: Saved,
        #[serde(default)]
        saved_after: Saved,
    }

    fn cases(name: &str) -> Vec<Case> {
        let path = format!("{}/tests/cases/{name}.json", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn resize_matches_python() {
        for c in cases("resize") {
            let got = Vec::from_iter(resize(c.active.as_ref().unwrap(), c.dir.unwrap()));
            assert_eq!(got, c.expected, "{}", c.name);
        }
    }

    #[test]
    fn move_matches_python() {
        for c in cases("move") {
            let got = move_window(
                c.active.as_ref().unwrap(),
                &c.windows,
                c.screen,
                c.dir.unwrap(),
            );
            assert_eq!(got, c.expected, "{}", c.name);
        }
    }

    #[test]
    fn move_tiled_matches_python() {
        for c in cases("move_tiled") {
            let got = move_tiled(
                c.active.as_ref().unwrap(),
                &c.windows,
                c.screen,
                c.dir.unwrap(),
            );
            assert_eq!(got, c.expected, "{}", c.name);
        }
    }

    #[test]
    fn navigate_matches_python() {
        for c in cases("navigate") {
            let got = navigate(&c.windows, c.active.as_ref(), c.screen, c.dir.unwrap());
            assert_eq!(got, c.expected, "{}", c.name);
        }
    }

    #[test]
    fn toggle_matches_python() {
        for mut c in cases("toggle") {
            let got = toggle(&mut c.saved_before, "DP-3:1", &c.windows);
            assert_eq!(got, c.expected, "{}", c.name);
            assert_eq!(c.saved_before, c.saved_after, "{}", c.name);
        }
    }

    #[test]
    fn load_saved_missing_or_invalid_is_empty() {
        for text in [None, Some(""), Some("{oops")] {
            assert_eq!(load_saved(text), Saved::new(), "{text:?}");
        }
    }
}
