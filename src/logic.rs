use serde::Deserialize;
use std::str::FromStr;

const STEP: i32 = 90;
const MIN_SIZE: i32 = 100;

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
}
