use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::str::FromStr;

#[cfg(test)]
const STEP: i32 = 90; // the step the Python cases were captured with
const MIN_SIZE: i32 = 100;
const NEAR_CENTER: i32 = 100;
const PROTECTED_PENALTY: f64 = 1000.0;
const EDGE_MARGIN: i32 = 10;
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

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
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
    // the parity cases come without these
    #[serde(default)]
    pub column: i32, // in the tiling, from the left; -1 when floating
    #[serde(default)]
    pub row: i32, // in its column, from the top
    #[serde(default)]
    pub parent: String, // set for a dialog
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub minimized: bool,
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

impl From<&Window> for SavedWindow {
    fn from(w: &Window) -> Self {
        SavedWindow {
            x: w.x,
            y: w.y,
            w: w.w,
            h: w.h,
            class: w.app_id.clone(),
            title: w.title.clone(),
        }
    }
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

impl Screen {
    pub fn center(self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

/// Whether any of `w` shows on `screen`.
pub fn on_screen(w: &Window, s: Screen) -> bool {
    w.x < s.x + s.w && s.x < w.x + w.w && w.y < s.y + s.h && s.y < w.y + w.h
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
    Columns,                    // the active workspace tiles in scrolling columns
    ColumnMoveToLast,           // the focused column
    ConsumeLeft,                // stacks the focused window into the column on its left
    SetWidth { fraction: f64 }, // of the focused column, of the tiling width
}

/// Grows no further than the screen: Hyprland cuts the capture of a larger
/// window to the screen size, so its thumbnail would be partial (the Python
/// grew without bound).
pub fn resize(active: &Window, screen: Screen, dir: Dir, step: i32) -> Option<Action> {
    if !active.floating {
        return None;
    }
    let grow = |size: i32, room: i32| step.min(room - size).max(0);
    let (dw, dh) = match dir {
        Dir::Right => (grow(active.w, screen.w), 0),
        Dir::Left => (MIN_SIZE.max(active.w - step) - active.w, 0),
        Dir::Down => (0, grow(active.h, screen.h)),
        Dir::Up => (0, MIN_SIZE.max(active.h - step) - active.h),
    };
    // umbriel rejects a zero delta; the Python resized to the same size
    (dw != 0 || dh != 0).then_some(Action::ResizeBy { dw, dh })
}

pub fn move_window(
    active: &Window,
    windows: &[Window],
    screen: Screen,
    dir: Dir,
    step: i32,
) -> Vec<Action> {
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
    let moved = step.min(room);
    let mut actions = Vec::new();
    if moved != 0 {
        actions.push(move_by(active, dx * moved, dy * moved));
    }
    if moved != step {
        let others = windows.iter().filter(|w| w.floating && w.id != active.id);
        actions.extend(others.map(|w| move_by(w, -dx * step, -dy * step)));
    }
    actions
}

pub fn move_tiled(
    active: &Window,
    windows: &[Window],
    screen: Screen,
    dir: Dir,
    step: i32,
) -> Vec<Action> {
    if active.floating {
        move_window(active, windows, screen, dir, step)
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
    // fullscreen windows stay put: not part of the canvas
    let floating: Vec<&Window> = windows
        .iter()
        .filter(|w| w.floating && !w.fullscreen)
        .collect();
    if floating.is_empty() {
        return vec![Action::FocusDir { dir }];
    }
    if floating.len() == 1 {
        return vec![];
    }
    let (cx, cy) = screen.center();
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
    let past = |dir: Dir, aligned_only: bool| {
        let aligned = move |w: &Window| match dir {
            Dir::Left | Dir::Right => current.y < w.y + w.h && w.y < current.y + current.h,
            Dir::Up | Dir::Down => current.x < w.x + w.w && w.x < current.x + current.w,
        };
        let distance = move |w: &Window| {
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
            .filter_map(move |w| Some((*w, distance(w)?)))
    };
    let nearest = |dir, aligned_only| past(dir, aligned_only).min_by_key(|(_, d)| *d);
    let opposite = match dir {
        Dir::Left => Dir::Right,
        Dir::Right => Dir::Left,
        Dir::Up => Dir::Down,
        Dir::Down => Dir::Up,
    };
    // nothing further that way: wrap round to the far end, as the Python
    // meant to (it took the nearest, and a held key bounced between two)
    nearest(dir, true)
        .or_else(|| nearest(dir, false))
        .or_else(|| past(opposite, false).max_by_key(|(_, d)| *d))
        .map(|(w, _)| w)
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
    let positions = floating
        .iter()
        .map(|w| (w.id.clone(), SavedWindow::from(*w)));
    saved.insert(workspace.to_string(), positions.collect());
    floating.iter().map(|w| toggle_floating(w)).collect()
}

/// Pixels a window advances at a time when it looks for a free spot.
const MARCH: i32 = 10;
/// Directions each window tries: more gives a rounder, tighter cloud.
const TRIES: usize = 6;

/// Lays the windows out in a loose cloud around `center`: the focused one in
/// the middle, then each of `others` in turn on a `free_spot`.
pub fn spread(
    focused: &Window,
    others: &[Window],
    center: (i32, i32),
    gap: i32,
    rng: &mut Rng,
) -> Vec<Action> {
    let (cx, cy) = center;
    let mut placed = vec![[cx - focused.w / 2, cy - focused.h / 2, focused.w, focused.h]];
    for w in others {
        let (x, y) = free_spot(w, &placed, center, gap, rng);
        placed.push([x, y, w.w, w.h]);
    }
    std::iter::once(focused)
        .chain(others)
        .zip(placed)
        .map(|(w, [x, y, _, _])| Action::MoveTo {
            window: w.id.clone(),
            x,
            y,
        })
        .collect()
}

/// Where to put `w` among the `placed` rectangles (`[x, y, w, h]`): it heads
/// off from `center` in a few random directions and keeps the one where it
/// stops nearest, at the first spot that leaves its own random gap, between
/// `gap` and twice `gap`, to every rectangle. Its top left corner.
pub fn free_spot(
    w: &Window,
    placed: &[[i32; 4]],
    center: (i32, i32),
    gap: i32,
    rng: &mut Rng,
) -> (i32, i32) {
    let (cx, cy) = center;
    let room = gap + (rng.unit() * f64::from(gap)) as i32;
    let free = |x: i32, y: i32| {
        placed.iter().all(|&[px, py, pw, ph]| {
            x + w.w + room <= px
                || px + pw + room <= x
                || y + w.h + room <= py
                || py + ph + room <= y
        })
    };
    let (_, x, y) = (0..TRIES)
        .map(|_| {
            let (sin, cos) = (rng.unit() * std::f64::consts::TAU).sin_cos();
            (0..)
                .map(|k| k * MARCH)
                .map(|r| {
                    let (x, y) = (f64::from(r) * cos, f64::from(r) * sin);
                    (r, cx - w.w / 2 + x as i32, cy - w.h / 2 + y as i32)
                })
                .find(|&(_, x, y)| free(x, y)) // far enough is always free
                .unwrap()
        })
        .min_by_key(|&(r, _, _)| r)
        .unwrap();
    (x, y)
}

/// Puts each of `new` on a `free_spot` among the floating windows of
/// `others` and the new ones already placed.
pub fn place_new(
    new: &[Window],
    others: &[Window],
    center: (i32, i32),
    gap: i32,
    rng: &mut Rng,
) -> Vec<Action> {
    let shown = others.iter().filter(|w| w.floating && !w.minimized);
    let mut placed: Vec<[i32; 4]> = shown.map(|w| [w.x, w.y, w.w, w.h]).collect();
    new.iter()
        .map(|w| {
            let (x, y) = free_spot(w, &placed, center, gap, rng);
            placed.push([x, y, w.w, w.h]);
            Action::MoveTo {
                window: w.id.clone(),
                x,
                y,
            }
        })
        .collect()
}

/// xorshift64: random enough for a layout, without a dependency.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed | 1) // zero would stay zero
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// In [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Fisher–Yates.
pub fn shuffle<T>(items: &mut [T], rng: &mut Rng) {
    for i in (1..items.len()).rev() {
        items.swap(i, (rng.next() % (i as u64 + 1)) as usize);
    }
}

/// The screen scale `notches` wheel notches away from `scale`: levels are
/// powers of 2^(1/4), from 1/4 to 1, as the canvas only zooms out.
pub fn zoom(scale: f64, notches: i32) -> f64 {
    let level = (scale.log2() * 4.0).round() as i32 + notches;
    2f64.powf(f64::from(level.clamp(-8, 0)) / 4.0)
}

/// One frame of `dt` seconds of the zoom heading from `from` to `to` at
/// `speed`, in octaves of the scale per second: a critically damped spring,
/// so it sets off and lands without a jolt, and a new target mid-way keeps
/// the motion going. Returns the new scale and speed.
pub fn ease(from: f64, to: f64, speed: f64, dt: f64) -> (f64, f64) {
    // in octaves, not differences: halving the scale always takes as long.
    // A critical spring of rate w is halfway at w·t = 1.678, the root of
    // (1 + u)·e^-u = 1/2: there when a plain exponential of `ZOOM_EASE` was
    let w = 1.678 / (ZOOM_EASE * std::f64::consts::LN_2);
    let x = from.log2() - to.log2();
    let pull = (speed + w * x) * dt;
    let fade = (-w * dt).exp();
    let scale = to * ((x + pull) * fade).exp2();
    let speed = (speed - w * pull) * fade;
    // under half a pixel of a wide screen: a later snap shows on the text
    if (to - scale).abs() < 0.0002 && speed.abs() < 0.002 {
        (to, 0.0)
    } else {
        (scale, speed)
    }
}

/// The windows of `now` that just opened tiled on a canvas: a workspace that,
/// in `before`, had windows, all of them floating or minimized. Dialogs and
/// fullscreen windows are left alone.
pub fn arrivals(before: &[Window], now: &[Window]) -> Vec<Window> {
    let canvas = |workspace: &str| {
        let mut shown = before
            .iter()
            .filter(|w| w.workspace == workspace && !w.minimized)
            .peekable();
        shown.peek().is_some() && shown.all(|w| w.floating)
    };
    now.iter()
        .filter(|w| !before.iter().any(|b| b.id == w.id))
        .filter(|w| !w.floating && w.parent.is_empty() && !w.fullscreen)
        .filter(|w| canvas(&w.workspace))
        .cloned()
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub windows: Vec<String>, // from the top
    pub width: f64,           // of the tiling width (see `Compositor::tiling_width`)
}

/// The canvas of `workspace` as columns, left to right: a window joins the
/// column before it when their bands overlap by more than half the narrower,
/// and goes under the others in it. A column is as wide as its widest window.
pub fn canvas_columns(windows: &[Window], workspace: &str, tiling_width: i32) -> Vec<Column> {
    let mut shown: Vec<&Window> = windows
        .iter()
        .filter(|w| w.floating && !w.minimized && w.workspace == workspace)
        .collect();
    shown.sort_by_key(|w| w.x);
    let mut bands: Vec<(i32, i32, Vec<&Window>)> = Vec::new();
    for w in shown {
        let (left, right) = (w.x, w.x + w.w);
        match bands.last_mut() {
            Some((l, r, column)) if 2 * (right.min(*r) - left.max(*l)) > w.w.min(*r - *l) => {
                (*l, *r) = ((*l).min(left), (*r).max(right));
                column.push(w);
            }
            _ => bands.push((left, right, vec![w])),
        }
    }
    bands
        .into_iter()
        .map(|(_, _, mut column)| {
            column.sort_by_key(|w| w.y);
            let widest = column.iter().map(|w| w.w).max().unwrap_or(0);
            // in 1/200ths: Umbriel gives the edge columns a pixel more
            let width = (200.0 * f64::from(widest) / f64::from(tiling_width)).round() / 200.0;
            Column {
                windows: column.iter().map(|w| w.id.clone()).collect(),
                width: width.clamp(0.1, 1.0),
            }
        })
        .collect()
}

/// Puts the just tiled windows of `workspace` back in `columns`, the
/// windows it does not know at the end. The compositors only rearrange the focused
/// window, hence a focus before each move.
pub fn restore(
    columns: &[Column],
    windows: &[Window],
    workspace: &str,
    focused: Option<&str>,
) -> Vec<Action> {
    let here: Vec<&Window> = windows
        .iter()
        .filter(|w| w.workspace == workspace)
        .collect();
    let open = |id: &String| here.iter().any(|w| w.id == *id);
    let focus = |id: &str| Action::Focus { window: id.into() };
    let mut actions = Vec::new();
    for column in columns {
        let mut ids = column.windows.iter().filter(|id| open(id));
        if let Some(first) = ids.next() {
            actions.extend([focus(first), Action::ColumnMoveToLast]);
            actions.push(Action::SetWidth {
                fraction: column.width,
            });
        }
        for id in ids {
            actions.extend([focus(id), Action::ColumnMoveToLast, Action::ConsumeLeft]);
        }
    }
    let known = |w: &&&Window| columns.iter().any(|c| c.windows.contains(&w.id));
    for w in here.iter().filter(|w| !known(w)) {
        actions.extend([focus(&w.id), Action::ColumnMoveToLast]);
    }
    actions.extend(focused.map(focus));
    actions
}

/// Glides the canvas by a set distance, like the zoom: 63 % of what is left
/// every `ZOOM_EASE` seconds, in whole pixels with the fractions carried.
pub struct Glide {
    target: [f64; 2],
    pos: [f64; 2],
    sent: [f64; 2],
}

impl Glide {
    pub fn new(dx: f64, dy: f64) -> Glide {
        Glide {
            target: [dx, dy],
            pos: [0.0; 2],
            sent: [0.0; 2],
        }
    }

    /// The whole pixels to move by in a frame of `dt` seconds.
    pub fn step(&mut self, dt: f64) -> (i32, i32) {
        let near = (0..2).all(|i| (self.target[i] - self.pos[i]).abs() < 0.5);
        for i in 0..2 {
            self.pos[i] = if near {
                self.target[i]
            } else {
                self.pos[i] + (self.target[i] - self.pos[i]) * (1.0 - (-dt / ZOOM_EASE).exp())
            };
        }
        let want = self.pos.map(f64::round);
        let moved = (want[0] - self.sent[0], want[1] - self.sent[1]);
        self.sent = want;
        (moved.0 as i32, moved.1 as i32)
    }

    /// The whole distance sent.
    pub fn done(&self) -> bool {
        self.sent == self.target.map(f64::round)
    }
}

pub fn load_saved(text: Option<&str>) -> Saved {
    text.and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or_default()
}

/// How far to shift the other windows while `dragged` is pushed against a screen edge.
pub fn edge_push(dragged: &Window, screen: Screen, mdx: i32, mdy: i32) -> (i32, i32) {
    let push = |start: i32, size: i32, screen_start: i32, screen_size: i32, m: i32| {
        let low = start <= screen_start + EDGE_MARGIN;
        let high = start + size >= screen_start + screen_size - EDGE_MARGIN;
        if (high && m > 0) || (low && m < 0) {
            -m
        } else {
            0
        }
    };
    (
        push(dragged.x, dragged.w, screen.x, screen.w, mdx),
        push(dragged.y, dragged.h, screen.y, screen.h, mdy),
    )
}

/// Seconds for the canvas to cover 63 % of the way to where the mouse took it.
const FOLLOW: f64 = 0.035;
/// Averaging window of the mouse speed that the glide inherits.
const VELOCITY: f64 = 0.040;
/// After release, the glide speed drops by e every this many seconds.
const GLIDE: f64 = 0.180;
/// Glide speed in px/s under which the canvas stops.
const STOP_SPEED: f64 = 25.0;
/// Seconds for the zoom to go 63 % of the way to its target.
const ZOOM_EASE: f64 = 0.15; // long enough for wheel notches to blend into one move

/// Pans like a game camera: the canvas eases toward where the mouse took it
/// and, once released, glides on at the speed it had, slowing down.
#[derive(Default)]
pub struct Camera {
    target: [f64; 2],
    pos: [f64; 2],
    sent: [f64; 2], // whole pixels already moved
    vel: [f64; 2],  // px/s
}

impl Camera {
    /// One frame of `dt` seconds: `input` is the mouse motion since the last
    /// frame, `None` once released. Returns the whole pixels to move by.
    pub fn step(&mut self, input: Option<[f64; 2]>, dt: f64) -> (i32, i32) {
        for i in 0..2 {
            if let Some(input) = input {
                self.target[i] += input[i];
                self.vel[i] += (input[i] / dt - self.vel[i]) * (1.0 - (-dt / VELOCITY).exp());
            } else {
                self.target[i] += self.vel[i] * dt;
                self.vel[i] *= (-dt / GLIDE).exp();
            }
            self.pos[i] += (self.target[i] - self.pos[i]) * (1.0 - (-dt / FOLLOW).exp());
        }
        let gap = (self.target[0] - self.pos[0]).hypot(self.target[1] - self.pos[1]);
        if input.is_none() && self.vel[0].hypot(self.vel[1]) < STOP_SPEED && gap < 0.5 {
            (self.pos, self.vel) = (self.target, [0.0; 2]);
        }
        let want = self.pos.map(f64::round);
        let moved = (want[0] - self.sent[0], want[1] - self.sent[1]);
        self.sent = want;
        (moved.0 as i32, moved.1 as i32)
    }

    /// A move the canvas could not make yet: the camera catches it up
    /// smoothly instead, as when it trails the mouse.
    pub fn defer(&mut self, dx: i32, dy: i32) {
        for (i, d) in [dx, dy].into_iter().enumerate() {
            self.pos[i] -= f64::from(d);
            self.sent[i] -= f64::from(d);
        }
    }

    /// Still gliding or catching up after release.
    pub fn moving(&self) -> bool {
        self.vel != [0.0; 2] || self.pos != self.target
    }
}

fn center(w: &Window) -> (i32, i32) {
    (w.x + w.w / 2, w.y + w.h / 2)
}

fn is_protected(w: &Window) -> bool {
    let app = w.app_id.to_lowercase();
    PROTECTED_APPS.iter().any(|p| app.contains(p))
}

pub fn toggle_floating(w: &Window) -> Action {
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

    const BIG: Screen = Screen {
        x: 0,
        y: 0,
        w: 10_000,
        h: 10_000,
    };

    #[test]
    fn resize_stops_at_the_screen_size() {
        let w: Window = serde_json::from_str(r#"{"id":"a","x":0,"y":0,"w":1880,"h":1000,"floating":true,"workspace":"1","app_id":"","title":""}"#).unwrap();
        let screen = Screen {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        assert_eq!(
            resize(&w, screen, Dir::Right, 100),
            Some(Action::ResizeBy { dw: 40, dh: 0 })
        );
        assert_eq!(
            resize(&w, screen, Dir::Down, 100),
            Some(Action::ResizeBy { dw: 0, dh: 80 })
        );
        let full = Window {
            w: 1920,
            h: 1080,
            ..w
        };
        assert_eq!(resize(&full, screen, Dir::Right, 100), None);
        assert_eq!(resize(&full, screen, Dir::Down, 100), None);
    }

    #[test]
    fn resize_matches_python() {
        for c in cases("resize") {
            let got = Vec::from_iter(resize(
                c.active.as_ref().unwrap(),
                BIG,
                c.dir.unwrap(),
                STEP,
            ));
            assert_eq!(got, c.expected, "{}", c.name);
        }
    }

    #[test]
    fn resize_at_minimum_sends_nothing() {
        let w: Window = serde_json::from_str(r#"{"id":"a","x":0,"y":0,"w":100,"h":100,"floating":true,"workspace":"1","app_id":"","title":""}"#).unwrap();
        assert_eq!(resize(&w, BIG, Dir::Left, STEP), None);
        assert_eq!(resize(&w, BIG, Dir::Up, STEP), None);
    }

    #[test]
    fn step_comes_from_the_caller() {
        let w: Window = serde_json::from_str(r#"{"id":"a","x":500,"y":0,"w":300,"h":300,"floating":true,"workspace":"1","app_id":"","title":""}"#).unwrap();
        assert_eq!(
            resize(&w, BIG, Dir::Right, 50),
            Some(Action::ResizeBy { dw: 50, dh: 0 })
        );
        let screen = Screen {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        assert_eq!(
            move_window(&w, &[], screen, Dir::Left, 50),
            vec![move_by(&w, -50, 0)]
        );
    }

    #[test]
    fn move_matches_python() {
        for c in cases("move") {
            let got = move_window(
                c.active.as_ref().unwrap(),
                &c.windows,
                c.screen,
                c.dir.unwrap(),
                STEP,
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
                STEP,
            );
            assert_eq!(got, c.expected, "{}", c.name);
        }
    }

    #[test]
    fn navigate_wraps_to_the_farthest_window() {
        // held at the edge, the key went back and forth between the last two
        let at = |id: &str, x: i32| Window {
            id: id.into(),
            x,
            y: 20,
            w: 1270,
            h: 1400,
            floating: true,
            ..Window::default()
        };
        let windows = [at("a", -2100), at("b", -700), at("c", 645)];
        let screen = Screen {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let focused = |dir| {
            navigate(&windows, Some(&windows[2]), screen, dir)
                .into_iter()
                .find_map(|a| match a {
                    Action::Focus { window } => Some(window),
                    _ => None,
                })
        };
        assert_eq!(focused(Dir::Right).as_deref(), Some("a"));
        assert_eq!(focused(Dir::Left).as_deref(), Some("b"));
    }

    #[test]
    fn navigate_leaves_fullscreen_windows_out_of_the_canvas() {
        // Hyprland refuses to move them: they stay put while the canvas pans
        let at = |id: &str, x: i32, fullscreen| Window {
            id: id.into(),
            x,
            y: 20,
            w: 1270,
            h: 1400,
            floating: true,
            fullscreen,
            ..Window::default()
        };
        let windows = [at("a", 645, false), at("b", 2000, false), at("f", 0, true)];
        let screen = Screen {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let actions = navigate(&windows, Some(&windows[0]), screen, Dir::Right);
        let moved: Vec<&str> = actions
            .iter()
            .filter_map(|a| match a {
                Action::MoveBy { window, .. } => Some(window.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(moved, ["a", "b"]);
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

    #[derive(Deserialize)]
    struct DaemonCases {
        edge_push: Vec<EdgeCase>,
    }

    #[derive(Deserialize)]
    struct EdgeCase {
        name: String,
        window: Window,
        screen: Screen,
        mouse: (i32, i32),
        expected: (i32, i32),
    }

    #[test]
    fn daemon_matches_python() {
        let path = format!("{}/tests/cases/daemon.json", env!("CARGO_MANIFEST_DIR"));
        let d: DaemonCases = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        for c in d.edge_push {
            let got = edge_push(&c.window, c.screen, c.mouse.0, c.mouse.1);
            assert_eq!(got, c.expected, "{}", c.name);
        }
    }

    const DT: f64 = 0.016;

    /// Runs frames without new input until the camera stops (or 5 s), adding up the moves.
    fn settle(cam: &mut Camera, held: bool, mut total: (i32, i32)) -> (i32, i32) {
        for _ in 0..300 {
            let (dx, dy) = cam.step(held.then_some([0.0; 2]), DT);
            total = (total.0 + dx, total.1 + dy);
        }
        total
    }

    #[test]
    fn camera_held_eases_to_the_mouse() {
        let mut cam = Camera::default();
        let first = cam.step(Some([100.0, -40.0]), DT);
        assert!(first.0 > 0 && first.0 < 100, "trails the mouse: {first:?}");
        assert_eq!(settle(&mut cam, true, first), (100, -40));
    }

    #[test]
    fn camera_glides_after_release_then_stops() {
        let mut cam = Camera::default();
        let mut total = (0, 0);
        for _ in 0..10 {
            let (dx, dy) = cam.step(Some([20.0, 0.0]), DT);
            total = (total.0 + dx, total.1 + dy);
        }
        let total = settle(&mut cam, false, total);
        let mouse = 10 * 20;
        assert!(total.0 > mouse + 100, "glides on past the mouse: {total:?}");
        assert_eq!(total.1, 0);
        assert!(!cam.moving());
    }

    #[test]
    fn camera_catches_up_a_deferred_move_smoothly() {
        let mut cam = Camera::default();
        for _ in 0..6 {
            let (dx, dy) = cam.step(Some([50.0, 20.0]), DT);
            cam.defer(dx, dy); // held back: nothing moved
        }
        let first = cam.step(Some([0.0; 2]), DT);
        assert!(
            first.0 > 0 && first.0 < 150,
            "eases back rather than jumping 300 px: {first:?}"
        );
        assert_eq!(settle(&mut cam, true, first), (300, 120));
    }

    #[test]
    fn camera_without_motion_stays_put() {
        let mut cam = Camera::default();
        assert_eq!(cam.step(Some([0.0; 2]), DT), (0, 0));
        assert_eq!(cam.step(None, DT), (0, 0));
        assert!(!cam.moving());
    }

    fn sized(id: &str, w: i32, h: i32) -> Window {
        let json = format!(
            r#"{{"id":"{id}","x":0,"y":0,"w":{w},"h":{h},"floating":true,"workspace":"1","app_id":"","title":""}}"#
        );
        serde_json::from_str(&json).unwrap()
    }

    /// (x, y, w, h) of each window once spread, in the order of `windows`.
    fn spread_rects(
        focused: &Window,
        others: &[Window],
        gap: i32,
        seed: u64,
    ) -> Vec<(i32, i32, i32, i32)> {
        let actions = spread(focused, others, (1280, 720), gap, &mut Rng::new(seed));
        std::iter::once(focused)
            .chain(others)
            .map(|w| {
                let at = actions.iter().find_map(|a| match a {
                    Action::MoveTo { window, x, y } if *window == w.id => Some((*x, *y)),
                    _ => None,
                });
                let (x, y) = at.unwrap_or_else(|| panic!("{} not moved", w.id));
                (x, y, w.w, w.h)
            })
            .collect()
    }

    /// Pixels between two rectangles along the axis that separates them most.
    fn apart(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> i32 {
        [
            b.0 - a.0 - a.2,
            a.0 - b.0 - b.2,
            b.1 - a.1 - a.3,
            a.1 - b.1 - b.3,
        ]
        .into_iter()
        .max()
        .unwrap()
    }

    #[test]
    fn spread_centers_the_focused_window() {
        assert_eq!(
            spread_rects(&sized("a", 800, 600), &[], 30, 1),
            [(880, 420, 800, 600)]
        );
    }

    #[test]
    fn spread_keeps_the_gap_between_all_windows() {
        let others = [
            sized("b", 800, 600),
            sized("c", 400, 900),
            sized("d", 1200, 300),
            sized("e", 500, 500),
            sized("f", 300, 300),
        ];
        for seed in 0..50 {
            let rects = spread_rects(&sized("a", 1000, 700), &others, 30, seed);
            for (i, &a) in rects.iter().enumerate() {
                for &b in &rects[i + 1..] {
                    assert!(apart(a, b) >= 30, "{a:?} and {b:?} closer than the gap");
                }
            }
        }
    }

    #[test]
    fn spread_packs_each_window_against_the_others() {
        // its own gap is at most twice the gap, plus one step of the march
        let others = [sized("b", 800, 600), sized("c", 400, 900)];
        for seed in 0..50 {
            let rects = spread_rects(&sized("a", 1000, 700), &others, 30, seed);
            for (i, &w) in rects.iter().enumerate().skip(1) {
                let nearest = rects[..i].iter().map(|&p| apart(p, w)).min().unwrap();
                assert!(nearest < 60 + MARCH, "{w:?} floats {nearest} px away");
            }
        }
    }

    #[test]
    fn spread_changes_with_the_seed() {
        let others = [sized("b", 800, 600), sized("c", 400, 900)];
        let a = sized("a", 1000, 700);
        assert_ne!(
            spread_rects(&a, &others, 30, 1),
            spread_rects(&a, &others, 30, 2)
        );
    }

    #[test]
    fn free_spot_avoids_every_rect() {
        let placed = [
            [0, 0, 800, 600],
            [830, 0, 400, 900],
            [-500, 700, 1200, 300],
            [300, -700, 500, 500],
            [-900, -300, 300, 300],
        ];
        let w = sized("n", 700, 500);
        for seed in 0..50 {
            let (x, y) = free_spot(&w, &placed, (400, 300), 30, &mut Rng::new(seed));
            for [px, py, pw, ph] in placed {
                let gap = apart((px, py, pw, ph), (x, y, 700, 500));
                assert!(gap >= 30, "seed {seed}: {gap} px from {px},{py}");
            }
        }
    }

    #[test]
    fn place_new_puts_new_windows_apart() {
        let mut others = [sized("a", 800, 600), sized("b", 800, 600)];
        others[1].x = 830;
        let new = [sized("n", 500, 400), sized("m", 500, 400)];
        let actions = place_new(&new, &others, (1280, 720), 30, &mut Rng::new(3));
        let mut rects: Vec<_> = others.iter().map(|w| (w.x, w.y, w.w, w.h)).collect();
        for (a, w) in actions.iter().zip(&new) {
            let Action::MoveTo { window, x, y } = a else {
                panic!("{a:?}")
            };
            assert_eq!(*window, w.id);
            rects.push((*x, *y, w.w, w.h));
        }
        assert_eq!(rects.len(), 4);
        for (i, &a) in rects.iter().enumerate() {
            for &b in &rects[i + 1..] {
                assert!(apart(a, b) >= 30, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn arrivals_only_tiled_toplevels_on_a_canvas() {
        let on = |id: &str, workspace: &str, floating: bool| Window {
            id: id.into(),
            workspace: workspace.into(),
            floating,
            ..Window::default()
        };
        let before = [on("x", "1", true), on("y", "1", true), on("z", "2", false)];
        let dialog = Window {
            parent: "x".into(),
            ..on("b", "1", false)
        };
        let fullscreen = Window {
            fullscreen: true,
            ..on("c", "1", false)
        };
        let mut now = before.to_vec();
        now.extend([
            on("a", "1", false),
            dialog,
            fullscreen,
            on("d", "1", true),
            on("e", "2", false),
            on("f", "3", false),
        ]);
        let ids: Vec<String> = arrivals(&before, &now).into_iter().map(|w| w.id).collect();
        assert_eq!(ids, ["a"]);
        assert!(
            arrivals(&now, &now).is_empty(),
            "a reference list replays nothing"
        );
    }

    fn tile(id: &str, column: i32, row: i32, w: i32) -> Window {
        Window {
            id: id.into(),
            workspace: "1".into(),
            column,
            row,
            w,
            ..Window::default()
        }
    }

    #[test]
    fn restore_rebuilds_columns_then_appends_new() {
        let columns = [
            Column {
                windows: vec!["a".into(), "b".into()], // b closed since
                width: 0.4,
            },
            Column {
                windows: vec!["c".into()],
                width: 0.6,
            },
        ];
        let elsewhere = Window {
            workspace: "2".into(),
            ..tile("e", 0, 0, 900)
        };
        let windows = [
            tile("c", 0, 0, 0),
            tile("n", 1, 0, 0),
            elsewhere,
            tile("a", 2, 0, 0),
        ];
        let focus = |id: &str| Action::Focus { window: id.into() };
        assert_eq!(
            restore(&columns, &windows, "1", Some("n")),
            [
                focus("a"),
                Action::ColumnMoveToLast,
                Action::SetWidth { fraction: 0.4 },
                focus("c"),
                Action::ColumnMoveToLast,
                Action::SetWidth { fraction: 0.6 },
                focus("n"),
                Action::ColumnMoveToLast,
                focus("n"),
            ]
        );
    }

    #[test]
    fn restore_stacks_the_rest_of_a_column() {
        let columns = [Column {
            windows: vec!["a".into(), "b".into()],
            width: 0.5,
        }];
        let windows = [tile("b", 0, 0, 0), tile("a", 1, 0, 0)];
        let focus = |id: &str| Action::Focus { window: id.into() };
        assert_eq!(
            restore(&columns, &windows, "1", None),
            [
                focus("a"),
                Action::ColumnMoveToLast,
                Action::SetWidth { fraction: 0.5 },
                focus("b"),
                Action::ColumnMoveToLast,
                Action::ConsumeLeft,
            ]
        );
    }

    #[test]
    fn glide_moves_exactly_the_distance() {
        let mut glide = Glide::new(1000.0, -333.0);
        let (mut total, mut time) = ((0, 0), 0.0);
        let first = glide.step(0.004);
        assert!(first.0 < 100 && first.0 > 0, "eases in: {first:?}");
        total = (total.0 + first.0, total.1 + first.1);
        while !glide.done() {
            let (dx, dy) = glide.step(0.004);
            total = (total.0 + dx, total.1 + dy);
            time += 0.004;
            assert!(time < 2.0, "still {total:?} after 2 s");
        }
        assert_eq!(total, (1000, -333));
    }

    fn on_canvas(id: &str, x: i32, y: i32, w: i32) -> Window {
        Window {
            id: id.into(),
            workspace: "1".into(),
            floating: true,
            x,
            y,
            w,
            h: 600,
            ..Window::default()
        }
    }

    #[test]
    fn canvas_columns_follow_the_canvas() {
        let minimized = Window {
            minimized: true,
            ..on_canvas("e", 100, 0, 800)
        };
        let elsewhere = Window {
            workspace: "2".into(),
            ..on_canvas("g", 0, 0, 800)
        };
        let windows = [
            on_canvas("d", 1800, 100, 600),
            on_canvas("c", 950, 700, 700), // under b, mostly within its band
            on_canvas("a", 0, 0, 800),
            on_canvas("b", 900, 0, 800),
            minimized,
            tile("f", 0, 0, 900),
            elsewhere,
        ];
        let columns = canvas_columns(&windows, "1", 2540);
        let ids: Vec<Vec<&str>> = columns
            .iter()
            .map(|c| c.windows.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(ids, [vec!["a"], vec!["b", "c"], vec!["d"]]);
        let widths: Vec<f64> = columns.iter().map(|c| c.width).collect();
        assert_eq!(widths, [0.315, 0.315, 0.235], "widest window, in 1/200ths");
    }

    #[test]
    fn canvas_columns_stack_only_on_more_than_half_overlap() {
        let windows = [on_canvas("x", 0, 0, 1000), on_canvas("y", 700, 700, 1000)];
        assert_eq!(
            canvas_columns(&windows, "1", 2540).len(),
            2,
            "300 px of 1000"
        );
        let windows = [on_canvas("x", 0, 0, 1000), on_canvas("y", 400, 700, 1000)];
        assert_eq!(
            canvas_columns(&windows, "1", 2540).len(),
            1,
            "600 px of 1000"
        );
    }

    #[test]
    fn on_screen_means_overlapping_it() {
        let screen = Screen {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let at = |x, y| Window {
            x,
            y,
            w: 800,
            h: 600,
            ..Window::default()
        };
        assert!(on_screen(&at(100, 100), screen));
        assert!(on_screen(&at(-799, 100), screen), "one pixel in");
        assert!(!on_screen(&at(-800, 100), screen), "touching the edge only");
        assert!(!on_screen(&at(2560, 0), screen));
        assert!(!on_screen(&at(100, -5000), screen));
    }

    #[test]
    fn shuffle_keeps_every_item() {
        let mut items: Vec<u32> = (0..50).collect();
        shuffle(&mut items, &mut Rng::new(7));
        assert_ne!(items, (0..50).collect::<Vec<_>>());
        items.sort();
        assert_eq!(items, (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn zoom_moves_out_by_quarter_octaves_down_to_a_quarter() {
        assert_eq!(zoom(1.0, -4), 0.5);
        assert_eq!(zoom(0.5, 1), 2f64.powf(-0.75));
        assert_eq!(
            zoom(0.8409, 1),
            1.0,
            "a scale read back rounded still finds its level"
        );
        assert_eq!(zoom(0.25, -1), 0.25);
        assert_eq!(zoom(1.0, 1), 1.0, "no zoom in");
    }

    #[test]
    fn ease_reaches_the_target_and_stays() {
        let (mut scale, mut speed) = (1.0, 0.0);
        let mut steps = Vec::new();
        for _ in 0..500 {
            let before = scale;
            (scale, speed) = ease(scale, 0.5, speed, 1.0 / 60.0);
            steps.push(before - scale);
            assert!(scale >= 0.5, "no overshoot");
        }
        assert_eq!((scale, speed), (0.5, 0.0));
        // sets off slowly: each of the first frames moves further than the last
        assert!(steps[0] < steps[1] && steps[1] < steps[2], "{steps:?}");
        assert!(
            steps[0] < 0.03,
            "no jump on the first frame: the old curve made 0.07"
        );
        // as fast from 1 to 1/2 as from 1/2 to 1/4
        let octaves = |from: f64, to: f64| (ease(from, to, 0.0, 0.15).0 / from).log2();
        assert!((octaves(1.0, 0.5) - octaves(0.5, 0.25)).abs() < 1e-9);
    }

    #[test]
    fn load_saved_missing_or_invalid_is_empty() {
        for text in [None, Some(""), Some("{oops")] {
            assert_eq!(load_saved(text), Saved::new(), "{text:?}");
        }
    }
}
