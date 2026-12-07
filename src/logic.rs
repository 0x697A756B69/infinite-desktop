use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;

const MIN_SIZE: i32 = 100;
const NEAR_CENTER: i32 = 100;
const PROTECTED_PENALTY: f64 = 1000.0;
const EDGE_MARGIN: i32 = 10;
/// Edge scrolling, in pixels per second: its speed when it starts, how much
/// it gains each second, and its top speed.
const EDGE_START: f64 = 400.0;
const EDGE_GAIN: f64 = 1600.0;
const EDGE_MAX: f64 = 3200.0;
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
/// Pixels a window advances at a time when it looks for a free spot.
const MARCH: i32 = 10;
/// Directions each window tries: more gives a rounder, tighter cloud.
const TRIES: usize = 6;
/// Zoom levels are quarter octaves: this many from a scale of 1 down to 1/16.
const ZOOM_QUARTERS: i32 = 16;
/// Part of the screen left clear around the windows of a fitted zoom.
const FIT_MARGIN: f64 = 0.05;
/// Seconds for the zoom to go 63 % of the way to its target.
const ZOOM_EASE: f64 = 0.15; // long enough for wheel notches to blend into one move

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

impl Dir {
    /// As the compositors write it.
    pub fn name(&self) -> &'static str {
        match self {
            Dir::Left => "left",
            Dir::Right => "right",
            Dir::Up => "up",
            Dir::Down => "down",
        }
    }
}

impl FromStr for Dir {
    type Err = serde_json::Error;

    fn from_str(s: &str) -> Result<Dir, Self::Err> {
        serde_json::from_value(s.into())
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
/// window to the screen size, so its thumbnail would be partial.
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
    // umbriel rejects a zero delta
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
        let others = windows
            .iter()
            .filter(|w| w.floating && !w.fullscreen && w.id != active.id);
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
    // nothing further that way: wrap round to the far end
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
    if !is_canvas(windows, workspace) {
        return here.filter(|w| !w.floating).map(toggle_floating).collect();
    }
    let positions = here.clone().map(|w| (w.id.clone(), SavedWindow::from(w)));
    saved.insert(workspace.to_string(), positions.collect());
    here.map(toggle_floating).collect()
}

/// A canvas is a workspace whose windows all float: one that floats among
/// tiles (a dialog, a window the config keeps floating) leaves the others to
/// the canvas. An empty workspace is none.
pub fn is_canvas(windows: &[Window], workspace: &str) -> bool {
    let mut here = windows.iter().filter(|w| w.workspace == workspace);
    here.clone().next().is_some() && here.all(|w| w.floating)
}

/// Lays the windows out in a loose cloud around `center`: the focused one in
/// the middle, then each of `others` in turn on a `free_spot`.
pub fn spread(
    focused: &Window,
    others: &[Window],
    center: (i32, i32),
    gap: i32,
    rng: &mut Rng,
) -> Vec<Action> {
    let (x, y) = (center.0 - focused.w / 2, center.1 - focused.h / 2);
    let mut actions = vec![Action::MoveTo {
        window: focused.id.clone(),
        x,
        y,
    }];
    let placed = vec![[x, y, focused.w, focused.h]];
    actions.extend(place(others, placed, center, gap, rng));
    actions
}

/// Where to put `w` among the `placed` rectangles (`[x, y, w, h]`): it heads
/// off from `center` in a few random directions and keeps the one where it
/// stops nearest, at the first spot that leaves its own random gap, between
/// `gap` and twice `gap`, to every rectangle. Its top left corner.
fn free_spot(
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
    let placed = shown.map(|w| [w.x, w.y, w.w, w.h]).collect();
    place(new, placed, center, gap, rng)
}

/// Puts each of `new` on a `free_spot` among `placed` and those before it.
fn place(
    new: &[Window],
    mut placed: Vec<[i32; 4]>,
    center: (i32, i32),
    gap: i32,
    rng: &mut Rng,
) -> Vec<Action> {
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

/// Puts each of `windows` that another covers by more than half on a
/// `free_spot` among the rest: hidden that way, it would be lost on the canvas.
pub fn uncover(windows: &[Window], center: (i32, i32), gap: i32, rng: &mut Rng) -> Vec<Action> {
    let mut placed: Vec<[i32; 4]> = windows.iter().map(|w| [w.x, w.y, w.w, w.h]).collect();
    let mut actions = Vec::new();
    for (i, w) in windows.iter().enumerate() {
        let [x, y, ..] = placed[i];
        let covered = |&[px, py, pw, ph]: &[i32; 4]| {
            let dx = (x + w.w).min(px + pw) - x.max(px);
            let dy = (y + w.h).min(py + ph) - y.max(py);
            2 * i64::from(dx.max(0)) * i64::from(dy.max(0)) > i64::from(w.w) * i64::from(w.h)
        };
        let mut rest = placed.clone();
        rest.remove(i);
        if rest.iter().any(covered) {
            let (x, y) = free_spot(w, &rest, center, gap, rng);
            placed[i] = [x, y, w.w, w.h];
            actions.push(Action::MoveTo {
                window: w.id.clone(),
                x,
                y,
            });
        }
    }
    actions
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

    /// Fisher–Yates.
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, (self.next() % (i as u64 + 1)) as usize);
        }
    }
}

/// The screen scale `notches` wheel notches away from `scale`: levels are
/// powers of 2^(1/4), from 1/16 to 1, as the canvas only zooms out.
pub fn zoom(scale: f64, notches: i32) -> f64 {
    let level = (scale.log2() * 4.0).round() as i32 + notches;
    2f64.powf(f64::from(level.clamp(-ZOOM_QUARTERS, 0)) / 4.0)
}

/// The scale that shows all of `windows` on `screen`, zoomed around its
/// centre, with a margin: at least one notch out, at most down to 1/16.
/// Read when the view opens: only its first notch fits.
pub fn fit(windows: &[Window], screen: Screen) -> f64 {
    let (cx, cy) = (
        f64::from(screen.x) + f64::from(screen.w) / 2.0,
        f64::from(screen.y) + f64::from(screen.h) / 2.0,
    );
    // how far from the centre a window reaches, along one axis
    let reach = |start: i32, len: i32, c: f64| {
        (f64::from(start) - c)
            .abs()
            .max((f64::from(start + len) - c).abs())
    };
    let room = |len: i32| f64::from(len) / 2.0 * (1.0 - FIT_MARGIN);
    windows
        .iter()
        .fold(1.0_f64, |scale, w| {
            scale
                .min(room(screen.w) / reach(w.x, w.w, cx))
                .min(room(screen.h) / reach(w.y, w.h, cy))
        })
        .clamp(zoom(1.0, -ZOOM_QUARTERS), zoom(1.0, -1))
}

/// A critical spring of rate w is halfway at w·t = HALFWAY, the root of
/// (1 + u)·e^-u = 1/2.
const HALFWAY: f64 = 1.678;

/// The rate of the spring of `ease`: as late as a plain exponential of `ZOOM_EASE`.
fn ease_rate() -> f64 {
    HALFWAY / (ZOOM_EASE * std::f64::consts::LN_2)
}

/// One frame of `dt` seconds of the zoom heading from `from` to `to` at
/// `speed`, in octaves of the scale per second: a critically damped spring,
/// so it sets off and lands without a jolt, and a new target mid-way keeps
/// the motion going. Returns the new scale and speed.
pub fn ease(from: f64, to: f64, speed: f64, dt: f64) -> (f64, f64) {
    // in octaves, not differences: halving the scale always takes as long.
    let w = ease_rate();
    let x = from.log2() - to.log2();
    let pull = (speed + w * x) * dt;
    let fade = (-w * dt).exp();
    let scale = to * ((x + pull) * fade).exp2();
    let speed = (speed - w * pull) * fade;
    // under half a pixel of a wide screen: a later snap shows on the text
    if (to.log2() - scale.log2()).abs() < 0.0002 && speed.abs() < 0.002 {
        (to, 0.0)
    } else {
        (scale, speed)
    }
}

/// The speed for `ease` to set off from `from` to `to` at once and slow down
/// all the way, a plain exponential: from rest, a spring takes a while to start.
pub fn launch(from: f64, to: f64) -> f64 {
    -ease_rate() * (from.log2() - to.log2())
}

/// One frame of `dt` seconds of a critically damped spring pulling `x`, moving
/// at `v`, towards `to`: it keeps the speed it had, sets off without a jolt and
/// lands without overshooting, `half` seconds closing half the gap from rest.
/// Exact whatever the frame rate. Returns the new place and speed.
pub fn spring(x: f64, v: f64, to: f64, half: f64, dt: f64) -> (f64, f64) {
    // the rate whose critical spring is halfway at `half`: see `ease`
    let w = HALFWAY / half;
    let gap = x - to;
    let pull = v + w * gap;
    let fade = (-w * dt).exp();
    (to + (gap + pull * dt) * fade, (v - w * pull * dt) * fade)
}

/// How far, in octaves, pushing `depth` into the edge zooms out, up to `most`:
/// easy at first, harder and harder near the end, never a wall.
pub fn rubber(depth: f64, most: f64, give: f64) -> f64 {
    most * (1.0 - (-depth / give).exp())
}

/// Where the held window at `at`, zoomed out, heads for, `mid` the middle of
/// the screen: it goes with the mouse inside a free zone around the middle,
/// `zone` of the half screen per axis, is held at its border outside, the
/// canvas going by under it, and goes back to the middle once the mouse rests.
pub fn follow(at: (f64, f64), mid: (f64, f64), zone: f64, resting: bool) -> (f64, f64) {
    let zone = if resting { 0.0 } else { zone };
    let axis = |at: f64, mid: f64| at.clamp(mid * (1.0 - zone), mid * (1.0 + zone));
    (axis(at.0, mid.0), axis(at.1, mid.1))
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
/// column before it when their bands overlap by more than half the wider,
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
            Some((l, r, column)) if 2 * (right.min(*r) - left.max(*l)) > w.w.max(*r - *l) => {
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
    let known: HashSet<&String> = columns.iter().flat_map(|c| &c.windows).collect();
    for w in here.iter().filter(|w| !known.contains(&w.id)) {
        actions.extend([focus(&w.id), Action::ColumnMoveToLast]);
    }
    actions.extend(focused.map(focus));
    actions
}

/// Glides the canvas by a set distance, like the zoom: 63 % of what is left
/// every `ZOOM_EASE` seconds, in whole pixels through a `Camera`.
pub struct Glide {
    left: [f64; 2],
    camera: Camera,
}

impl Glide {
    pub fn new(dx: f64, dy: f64) -> Glide {
        Glide {
            left: [dx, dy],
            camera: Camera::default(),
        }
    }

    /// The whole pixels to move by in a frame of `dt` seconds.
    pub fn step(&mut self, dt: f64) -> (i32, i32) {
        let near = self.left.iter().all(|v| v.abs() < 0.5);
        let part = if near {
            1.0
        } else {
            1.0 - (-dt / ZOOM_EASE).exp()
        };
        let moved = self.left.map(|v| v * part);
        self.left = [self.left[0] - moved[0], self.left[1] - moved[1]];
        self.camera.step(moved)
    }

    /// The whole distance sent.
    pub fn done(&self) -> bool {
        self.left == [0.0; 2] && !self.camera.moving()
    }
}

/// How far a dropped window goes, at most, to snap to a neighbour.
const MAGNET: i32 = 100;
/// How far apart two parallel edges of neighbours may be, at most, to align.
const ALIGN: i32 = 24;

/// Snaps `w`, just dropped, `gap` away from the nearest floating window of
/// its workspace facing it within `MAGNET` pixels, each axis apart, or over
/// it, however far; then, on the other axis, when it did not snap there,
/// aligns it with that neighbour's nearest parallel edge within `ALIGN`
/// pixels, or however far when both are the same size there.
pub fn magnet(w: &Window, others: &[Window], gap: i32) -> Option<Action> {
    let near = |o: &&Window| {
        o.id != w.id && o.floating && o.workspace == w.workspace && !o.fullscreen && !o.minimized
    };
    let nearest = |moves: &mut dyn Iterator<Item = (i32, usize)>, reach: i32| {
        moves
            .filter(|(d, _)| d.abs() <= reach)
            .min_by_key(|(d, _)| d.abs())
    };
    // (start, size) of a window on each axis
    let span = |o: &Window, axis: usize| if axis == 0 { (o.x, o.w) } else { (o.y, o.h) };
    let snap = |axis: usize| {
        let (ws, wl) = span(w, axis);
        let (cs, cl) = span(w, 1 - axis);
        let moves = others
            .iter()
            .enumerate()
            .filter(|(_, o)| near(o))
            .filter_map(|(i, o)| {
                let (os, ol) = span(o, axis);
                let (ps, pl) = span(o, 1 - axis);
                // side by side on that axis: they share a row
                (ps < cs + cl && cs < ps + pl).then(|| {
                    // before it, or after it: the side its middle is on
                    let d = if ws + wl / 2 < os + ol / 2 {
                        os - gap - wl - ws
                    } else {
                        os + ol + gap - ws
                    };
                    // over it: pushed out, however far
                    let over = os < ws + wl && ws < os + ol;
                    (if over { 0 } else { d }, d, i)
                })
            });
        moves
            .filter(|(reach, _, _)| reach.abs() <= MAGNET)
            .min_by_key(|(_, d, _)| d.abs())
            .map(|(_, d, i)| (d, i))
    };
    let align = |axis: usize, i: usize| {
        let (ws, wl) = span(w, axis);
        let (os, ol) = span(&others[i], axis);
        let mut moves = [(os - ws, i), (os + ol - ws - wl, i)].into_iter();
        // the same size: lined up, however far, while side by side
        let reach = if ol == wl { i32::MAX } else { ALIGN };
        nearest(&mut moves, reach).map_or(0, |(d, _)| d)
    };
    // over a neighbour, it snaps on both axes: only the shorter way out
    let (x, y) = match (snap(0), snap(1)) {
        (Some(x), Some(y)) if x.0.abs() <= y.0.abs() => (Some(x), None),
        (Some(_), Some(y)) => (None, Some(y)),
        both => both,
    };
    let dx = x.map_or_else(|| y.map_or(0, |(_, i)| align(0, i)), |(d, _)| d);
    let dy = y.map_or_else(|| x.map_or(0, |(_, i)| align(1, i)), |(d, _)| d);
    (dx != 0 || dy != 0).then(|| Action::MoveBy {
        window: w.id.clone(),
        dx,
        dy,
    })
}

/// How fast a window pushed aside by a drag closes in on its spot, per second.
const ROOM_SPEED: f64 = 18.0;

/// A floating window moved aside by the drag.
struct Pushed {
    home: (i32, i32),    // where it was before
    side: Option<usize>, // the way out: left, right, up, down; none on its way home
    at: (f64, f64),      // where it is, easing
    sent: (i32, i32),    // where the compositor has it
    target: (i32, i32),  // where it heads
}

/// Moves aside, while a floating window is dragged, the floating windows its
/// path covers, `gap` away from it, the shortest way out; each pushes in
/// turn, the same way, those its new spot covers, like a queue. Each goes
/// back home once it is free again, and stays where it is at the drop.
#[derive(Default)]
pub struct Room {
    pushed: BTreeMap<String, Pushed>,
}

/// (x, y, w, h) of a window.
type Rect = (i32, i32, i32, i32);

fn overlap(a: Rect, b: Rect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

/// Where a window of `size` at `home` goes, `gap` out of `by` on `side`:
/// left, right, up, down.
fn out_of(by: Rect, side: usize, home: (i32, i32), size: (i32, i32), gap: i32) -> (i32, i32) {
    match side {
        0 => (by.0 - gap - size.0, home.1),
        1 => (by.0 + by.2 + gap, home.1),
        2 => (home.0, by.1 - gap - size.1),
        _ => (home.0, by.1 + by.3 + gap),
    }
}

impl Room {
    /// The moves of one frame of `dt` seconds, `dragged` now where it is.
    pub fn step(&mut self, dragged: &Window, windows: &[Window], gap: i32, dt: f64) -> Vec<Action> {
        let d = (dragged.x, dragged.y, dragged.w, dragged.h);
        let ease = 1.0 - (-ROOM_SPEED * dt).exp();
        let others: Vec<&Window> = (windows.iter())
            .filter(|o| {
                o.id != dragged.id
                    && o.floating
                    && o.workspace == dragged.workspace
                    && !o.fullscreen
                    && !o.minimized
            })
            .collect();
        let homes: Vec<(i32, i32)> = (others.iter())
            .map(|o| self.pushed.get(&o.id).map_or((o.x, o.y), |p| p.home))
            .collect();
        let size = |i: usize| (others[i].w, others[i].h);
        let at_home = |i: usize| (homes[i].0, homes[i].1, others[i].w, others[i].h);
        // (side, spot) of each window pushed this frame
        let mut out: Vec<Option<(usize, (i32, i32))>> = vec![None; others.len()];
        // those the dragged window covers: the side taken holds, no jumping across
        for i in 0..others.len() {
            if overlap(d, at_home(i)) {
                let before = self.pushed.get(&others[i].id).and_then(|p| p.side);
                let side = before.unwrap_or_else(|| {
                    (0..4)
                        .min_by_key(|&s| {
                            let to = out_of(d, s, homes[i], size(i), gap);
                            (to.0 - homes[i].0).abs() + (to.1 - homes[i].1).abs()
                        })
                        .unwrap_or(0)
                });
                out[i] = Some((side, out_of(d, side, homes[i], size(i), gap)));
            }
        }
        // then those a pushed one covers, the same way, down the queue
        let mut moved = true;
        while moved {
            moved = false;
            for i in 0..others.len() {
                if out[i].is_some() {
                    continue;
                }
                let by = (0..others.len()).find_map(|j| {
                    let (side, to) = out[j]?;
                    let r = (to.0, to.1, others[j].w, others[j].h);
                    overlap(r, at_home(i)).then_some((side, r))
                });
                if let Some((side, r)) = by {
                    out[i] = Some((side, out_of(r, side, homes[i], size(i), gap)));
                    moved = true;
                }
            }
        }
        let mut actions = Vec::new();
        for (i, o) in others.iter().enumerate() {
            let home = homes[i];
            if out[i].is_none() && !self.pushed.contains_key(&o.id) {
                continue;
            }
            let p = self.pushed.entry(o.id.clone()).or_insert(Pushed {
                home,
                side: None,
                at: (f64::from(o.x), f64::from(o.y)),
                sent: (o.x, o.y),
                target: home,
            });
            p.side = out[i].map(|(side, _)| side);
            p.target = out[i].map_or(home, |(_, to)| to);
            let close = |a: f64, b: i32| {
                let b = f64::from(b);
                if (b - a).abs() < 0.5 {
                    b
                } else {
                    a + (b - a) * ease
                }
            };
            p.at = (close(p.at.0, p.target.0), close(p.at.1, p.target.1));
            #[allow(clippy::cast_possible_truncation)] // on screen
            let now = (p.at.0.round() as i32, p.at.1.round() as i32);
            if now != p.sent {
                actions.push(Action::MoveBy {
                    window: o.id.clone(),
                    dx: now.0 - p.sent.0,
                    dy: now.1 - p.sent.1,
                });
                p.sent = now;
            }
        }
        self.pushed
            .retain(|_, p| p.side.is_some() || p.sent != p.home);
        actions
    }

    /// Some window still on its way.
    pub fn moving(&self) -> bool {
        self.pushed.values().any(|p| p.sent != p.target)
    }

    /// The view moved by (`dx`, `dy`), these windows with it.
    pub fn shift(&mut self, dx: i32, dy: i32) {
        let by = |(x, y): (i32, i32)| (x + dx, y + dy);
        for p in self.pushed.values_mut() {
            (p.home, p.sent, p.target) = (by(p.home), by(p.sent), by(p.target));
            p.at = (p.at.0 + f64::from(dx), p.at.1 + f64::from(dy));
        }
    }

    /// The drag over: each window still on its way goes to its spot at once.
    pub fn finish(self) -> Vec<Action> {
        self.pushed
            .into_iter()
            .filter(|(_, p)| p.sent != p.target)
            .map(|(id, p)| Action::MoveBy {
                window: id,
                dx: p.target.0 - p.sent.0,
                dy: p.target.1 - p.sent.1,
            })
            .collect()
    }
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

/// Scrolls the canvas while a dragged window stays against the screen edge it
/// was pushed into, without the mouse moving: slowly at first, faster the
/// longer it stays. Pulling the window away, or off the edge, stops it.
#[derive(Default)]
pub struct EdgeScroll {
    dir: [i32; 2], // the way the canvas goes, per axis: -1, 0 or 1
    held: f64,     // seconds of scrolling
    owed: [f64; 2],
}

impl EdgeScroll {
    pub fn active(&self) -> bool {
        self.dir != [0, 0]
    }

    /// One frame of `dt` seconds, `mouse` the motion since the last. Returns
    /// how far to shift the other windows.
    pub fn step(
        &mut self,
        dragged: &Window,
        screen: Screen,
        mouse: [i32; 2],
        dt: f64,
    ) -> (i32, i32) {
        let pushed = edge_push(dragged, screen, mouse[0], mouse[1]);
        // a mouse motion towards the edge the canvas goes from: still against it?
        let against = edge_push(dragged, screen, -self.dir[0], -self.dir[1]);
        for (i, (p, a)) in [(pushed.0, against.0), (pushed.1, against.1)]
            .into_iter()
            .enumerate()
        {
            self.dir[i] = if p != 0 {
                p.signum()
            } else if a != 0 && mouse[i] * self.dir[i] <= 0 {
                self.dir[i]
            } else {
                0
            };
        }
        if !self.active() {
            *self = EdgeScroll::default();
            return (0, 0);
        }
        self.held += dt;
        let speed = (EDGE_START + EDGE_GAIN * self.held).min(EDGE_MAX);
        let mut axis = |i: usize| {
            self.owed[i] += f64::from(self.dir[i]) * speed * dt;
            let whole = self.owed[i].trunc();
            self.owed[i] -= whole;
            whole as i32
        };
        (axis(0), axis(1))
    }
}

/// A dragged window stuck at the edge of the screen for that much mouse
/// motion: the window stops, the mouse goes on.
pub const STUCK: i32 = 8;
/// For at least that many frames of motion: the compositor may move the window
/// a frame late.
pub const LAG: u32 = 3;

/// Tells when the pointer dragging a window has stopped at the edge of the
/// screen: the window, at that edge, no longer follows the mouse that way.
#[derive(Default)]
pub struct EdgeStick {
    stuck: [i32; 2],         // mouse motion the window did not follow
    lagged: [u32; 2],        // and for how many frames of motion: a lag is one
    was: Option<(i32, i32)>, // where the window was at the last frame
}

impl EdgeStick {
    /// One frame: the window `w` now, the mouse moved by `raw`. Whether the
    /// pointer is stuck.
    pub fn step(&mut self, w: &Window, screen: Screen, raw: [i32; 2]) -> bool {
        for i in 0..2 {
            let moved = self.was.is_some_and(|(x, y)| [w.x - x, w.y - y][i] != 0);
            // the window lagging a frame behind, at the start of the drag, is
            // no edge: the cursor on it, the window reaches the edge the cursor is at
            let (start, size) = [(w.x, w.w), (w.y, w.h)][i];
            let (low, high) = [(screen.x, screen.w), (screen.y, screen.h)][i];
            let reaches = raw[i] < 0 && start <= low || raw[i] > 0 && start + size >= low + high;
            let stuck = &mut self.stuck[i];
            *stuck = if moved || raw[i] * *stuck < 0 || raw[i] != 0 && !reaches {
                0
            } else {
                *stuck + raw[i]
            };
            self.lagged[i] = match (*stuck, raw[i]) {
                (0, _) => 0,
                (_, 0) => self.lagged[i],
                _ => self.lagged[i] + 1,
            };
        }
        self.was = Some((w.x, w.y));
        (0..2).any(|i| self.stuck[i].abs() >= STUCK && self.lagged[i] >= LAG)
    }

    /// The edge the pointer is stuck at, per axis: -1, 0 or 1.
    pub fn edge(&self) -> [i32; 2] {
        self.stuck.map(|s| i32::from(s.abs() >= STUCK) * s.signum())
    }

    /// How far the mouse went on past the edge, on the axis it went furthest.
    pub fn depth(&self) -> i32 {
        self.stuck[0].abs().max(self.stuck[1].abs())
    }
}

/// Pans like the Python original: the canvas moves with the mouse, pixel for
/// pixel, and stops when it stops.
#[derive(Default)]
pub struct Camera {
    owed: [f64; 2], // the move not made yet: fractions and deferred moves
}

impl Camera {
    /// One frame: `input` is the mouse motion since the last frame. Returns
    /// the whole pixels to move by, a deferred move included.
    pub fn step(&mut self, input: [f64; 2]) -> (i32, i32) {
        let mut moved = [0; 2];
        for i in 0..2 {
            self.owed[i] += input[i];
            let whole = self.owed[i].round();
            self.owed[i] -= whole;
            moved[i] = whole as i32;
        }
        (moved[0], moved[1])
    }

    /// A move the canvas could not make yet: made at once on the next frame.
    pub fn defer(&mut self, dx: i32, dy: i32) {
        self.owed[0] += f64::from(dx);
        self.owed[1] += f64::from(dy);
    }

    /// Still owes a deferred move.
    pub fn moving(&self) -> bool {
        self.owed.iter().any(|v| v.abs() > 0.5)
    }
}

/// Seconds of pan, before the release, its speed is measured over.
const INERTIA_SAMPLE: f64 = 0.08;
/// Px/s: a slower release stops dead, and the glide ends below `INERTIA_END`.
const INERTIA_START: f64 = 250.0;
const INERTIA_END: f64 = 20.0;
const INERTIA_MAX: f64 = 5000.0;
/// Per second: the glide slows down exponentially, over about a second.
const INERTIA_FRICTION: f64 = 4.0;

/// The pan glides on once let go, at the speed of its last moments, and slows
/// down: the idea of hyprland-infinite-canvas, in canvas pixels.
#[derive(Default)]
pub struct Inertia {
    recent: Vec<(f64, f64, [f64; 2])>, // age and length in seconds, motion, per frame
    speed: [f64; 2],                   // px/s of the glide
}

impl Inertia {
    /// A frame of pan: `input` moved over `dt` seconds. Stops a glide.
    pub fn track(&mut self, input: [f64; 2], dt: f64) {
        self.speed = [0.0; 2];
        for r in &mut self.recent {
            r.0 += dt;
        }
        self.recent.retain(|r| r.0 < INERTIA_SAMPLE);
        self.recent.push((0.0, dt, input));
    }

    /// The pan let go: glides, if it went fast enough.
    pub fn release(&mut self) {
        let time: f64 = self.recent.iter().map(|r| r.1).sum();
        let moved = self
            .recent
            .drain(..)
            .fold([0.0; 2], |m, r| [m[0] + r.2[0], m[1] + r.2[1]]);
        let speed = moved.map(|m| m / time.max(f64::EPSILON));
        let norm = speed[0].hypot(speed[1]);
        if norm >= INERTIA_START {
            self.speed = speed.map(|s| s * (INERTIA_MAX / norm).min(1.0));
        }
    }

    /// A frame of glide, `dt` seconds: the move, exactly what the slowing
    /// speed covers meanwhile, whatever the frame rate.
    pub fn step(&mut self, dt: f64) -> [f64; 2] {
        let kept = (-INERTIA_FRICTION * dt).exp();
        let moved = self.speed.map(|s| s * (1.0 - kept) / INERTIA_FRICTION);
        self.speed = self.speed.map(|s| s * kept);
        if self.speed[0].hypot(self.speed[1]) < INERTIA_END {
            self.speed = [0.0; 2];
        }
        moved
    }

    /// Stops a glide.
    pub fn stop(&mut self) {
        self.speed = [0.0; 2];
    }

    pub fn moving(&self) -> bool {
        self.speed != [0.0; 2]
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

    const STEP: i32 = 90; // the step the Python cases were captured with
    const SCREEN: Screen = Screen {
        x: 0,
        y: 0,
        w: 2560,
        h: 1440,
    };
    const BIG: Screen = Screen {
        x: 0,
        y: 0,
        w: 10_000,
        h: 10_000,
    };

    /// A floating window on workspace 1.
    fn win(id: &str, x: i32, y: i32, w: i32, h: i32) -> Window {
        Window {
            id: id.into(),
            x,
            y,
            w,
            h,
            floating: true,
            workspace: "1".into(),
            ..Window::default()
        }
    }

    fn magnet_moves(w: &Window, o: &Window) -> Option<(i32, i32)> {
        magnet(w, std::slice::from_ref(o), 30).map(|a| match a {
            Action::MoveBy { dx, dy, .. } => (dx, dy),
            other => panic!("{other:?}"),
        })
    }

    #[test]
    fn magnet_keeps_the_gap_to_a_near_neighbour() {
        let o = win("o", 0, 0, 400, 300);
        // 45 px away on the right, tops 50 px apart: too far to align
        assert_eq!(
            magnet_moves(&win("a", 445, 50, 200, 200), &o),
            Some((-15, 0))
        );
        // overlapping it by 10 px on its left
        assert_eq!(
            magnet_moves(&win("a", -190, 50, 200, 200), &o),
            Some((-40, 0))
        );
    }

    #[test]
    fn magnet_aligns_the_edges_with_the_neighbour() {
        let o = win("o", 0, 0, 400, 300);
        // below it, the left edges 8 px apart
        assert_eq!(
            magnet_moves(&win("a", 8, 320, 200, 200), &o),
            Some((-8, 10))
        );
        // the bottoms 5 px apart
        assert_eq!(
            magnet_moves(&win("a", 420, 105, 200, 200), &o),
            Some((10, -5))
        );
    }

    #[test]
    fn magnet_lines_up_windows_of_the_same_size() {
        let o = win("o", 0, 0, 400, 300);
        // same height: lined up however far apart, while side by side
        assert_eq!(
            magnet_moves(&win("a", 440, 80, 200, 300), &o),
            Some((-10, -80))
        );
        // another height: only near edges align
        assert_eq!(
            magnet_moves(&win("a", 440, 60, 200, 200), &o),
            Some((-10, 0))
        );
    }

    /// Runs `room` till its windows rest, `windows` kept where the moves put
    /// them; the total move of each, by id.
    fn room_settle(room: &mut Room, d: &Window, windows: &mut [Window]) -> Vec<(String, i32, i32)> {
        let mut total: Vec<(String, i32, i32)> = Vec::new();
        for _ in 0..200 {
            for a in room.step(d, windows, 10, 1.0 / 60.0) {
                let Action::MoveBy { window, dx, dy } = a else {
                    panic!()
                };
                let o = windows.iter_mut().find(|o| o.id == window).unwrap();
                (o.x, o.y) = (o.x + dx, o.y + dy);
                match total.iter_mut().find(|t| t.0 == window) {
                    Some(t) => (t.1, t.2) = (t.1 + dx, t.2 + dy),
                    None => total.push((window, dx, dy)),
                }
            }
            if !room.moving() {
                break;
            }
        }
        total.retain(|t| (t.1, t.2) != (0, 0));
        total
    }

    #[test]
    fn room_moves_a_covered_window_aside_then_home() {
        let mut room = Room::default();
        let mut ws = vec![win("o", 0, 0, 400, 300), win("far", 2000, 0, 100, 100)];
        // 150 px into its right side: out the left, gap away
        let d = win("d", 250, 50, 200, 200);
        assert_eq!(
            room_settle(&mut room, &d, &mut ws),
            vec![("o".into(), -160, 0)]
        );
        // further in, the same side holds: further out
        let d = win("d", 100, 50, 200, 200);
        assert_eq!(
            room_settle(&mut room, &d, &mut ws),
            vec![("o".into(), -150, 0)]
        );
        // gone: back home
        let d = win("d", 1000, 50, 200, 200);
        assert_eq!(
            room_settle(&mut room, &d, &mut ws),
            vec![("o".into(), 310, 0)]
        );
        assert_eq!((ws[0].x, ws[0].y), (0, 0));
        assert!(room.finish().is_empty());
    }

    #[test]
    fn room_pushes_down_the_queue_the_same_way() {
        let mut room = Room::default();
        let mut ws = vec![
            win("o", 0, 0, 400, 300),
            win("q", 450, 0, 200, 300),
            win("far", 2000, 0, 100, 100),
        ];
        // 50 px into o's left: o out the right, q in its way pushed right too
        let d = win("d", -150, 50, 200, 200);
        assert_eq!(
            room_settle(&mut room, &d, &mut ws),
            vec![("o".into(), 60, 0), ("q".into(), 20, 0)]
        );
        // gone: both back home
        let d = win("d", -1000, 50, 200, 200);
        room_settle(&mut room, &d, &mut ws);
        assert_eq!((ws[0].x, ws[1].x), (0, 450));
    }

    #[test]
    fn room_follows_the_view_and_leaves_the_rest() {
        let mut room = Room::default();
        let mut ws = vec![win("o", 0, 0, 400, 300)];
        let d = win("d", 100, 250, 200, 200);
        // out the top, the shorter way
        assert_eq!(
            room_settle(&mut room, &d, &mut ws),
            vec![("o".into(), 0, -60)]
        );
        // the view moves, home with it
        room.shift(-50, 0);
        ws[0].x -= 50;
        let d = win("d", 1000, 250, 200, 200);
        room_settle(&mut room, &d, &mut ws);
        assert_eq!((ws[0].x, ws[0].y), (-50, 0));
        // the drop mid-way: straight to the spot
        let d = win("d", 0, 250, 200, 200);
        let moved: Vec<Action> = room
            .step(&d, &ws, 10, 1.0 / 60.0)
            .into_iter()
            .chain(room.finish())
            .collect();
        let sum = moved.iter().fold((0, 0), |s, a| match a {
            Action::MoveBy { dx, dy, .. } => (s.0 + dx, s.1 + dy),
            _ => s,
        });
        // out the top, from home (-50, 0)
        assert_eq!(sum, (0, -60));
    }

    #[test]
    fn magnet_pushes_out_a_window_dropped_over_its_neighbour() {
        let o = win("o", 0, 0, 400, 300);
        // 150 px into it: out the nearer side, right, however far
        assert_eq!(
            magnet_moves(&win("a", 250, 50, 200, 200), &o),
            Some((180, 0))
        );
        // deep down into it: out the bottom
        assert_eq!(
            magnet_moves(&win("a", 100, 200, 200, 200), &o),
            Some((0, 130))
        );
    }

    #[test]
    fn magnet_leaves_far_or_unrelated_windows() {
        let o = win("o", 0, 0, 400, 300);
        assert_eq!(magnet_moves(&win("a", 600, 0, 200, 200), &o), None);
        // close on x, but beside it on no row
        assert_eq!(magnet_moves(&win("a", 430, 400, 200, 200), &o), None);
        // already in place
        assert_eq!(magnet_moves(&win("a", 430, 0, 200, 200), &o), None);
        let mut tiled = o.clone();
        tiled.floating = false;
        assert_eq!(magnet_moves(&win("a", 440, 0, 200, 200), &tiled), None);
        let mut away = o;
        away.workspace = "2".into();
        assert_eq!(magnet_moves(&win("a", 440, 0, 200, 200), &away), None);
    }

    #[test]
    fn resize_stops_at_the_screen_size() {
        let w = win("a", 0, 0, 1880, 1000);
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
        let w = win("a", 0, 0, 100, 100);
        assert_eq!(resize(&w, BIG, Dir::Left, STEP), None);
        assert_eq!(resize(&w, BIG, Dir::Up, STEP), None);
    }

    #[test]
    fn step_comes_from_the_caller() {
        let w = win("a", 500, 0, 300, 300);
        assert_eq!(
            move_window(&w, &[], SCREEN, Dir::Left, 50),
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
    fn move_at_the_edge_leaves_fullscreen_windows_put() {
        let active = win("a", 0, 0, 800, 600);
        let full = Window {
            fullscreen: true,
            ..win("f", 0, 0, 2560, 1440)
        };
        let others = [active.clone(), win("b", 1000, 0, 800, 600), full];
        assert_eq!(
            move_window(&active, &others, SCREEN, Dir::Left, 50),
            [move_by(&others[1], 50, 0)]
        );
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
        let screen = SCREEN;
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
        let screen = SCREEN;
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
            if c.name == "tile_saves_floating" {
                // floating and tiled windows mixed: the Python tiles the
                // floating ones, we float the tiled ones (a canvas is all
                // floating)
                let t1 = Action::ToggleFloating {
                    window: "t1".into(),
                };
                assert_eq!(got, vec![t1]);
                assert!(!c.saved_before.contains_key("DP-3:1"));
                continue;
            }
            assert_eq!(got, c.expected, "{}", c.name);
            assert_eq!(c.saved_before, c.saved_after, "{}", c.name);
        }
    }

    #[test]
    fn toggle_tiles_a_canvas_and_keeps_its_places() {
        let windows = [win("a", 100, 200, 800, 600), win("b", -50, 0, 400, 300)];
        let mut saved = Saved::default();
        let got = toggle(&mut saved, "1", &windows);
        let float = |id: &str| Action::ToggleFloating { window: id.into() };
        assert_eq!(got, vec![float("a"), float("b")]);
        let kept = &saved["1"];
        assert_eq!((kept["a"].x, kept["a"].y), (100, 200));
        assert_eq!((kept["b"].x, kept["b"].y), (-50, 0));
        // an empty workspace is no canvas: nothing kept, nothing to do
        assert!(toggle(&mut saved, "2", &windows).is_empty());
        assert!(!saved.contains_key("2"));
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

    #[test]
    fn edge_stick_waits_for_the_window_to_stop_at_the_edge() {
        let screen = Screen {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let at = |x| Window {
            x,
            y: 300,
            w: 800,
            h: 600,
            ..Window::default()
        };
        let mut stick = EdgeStick::default();
        // the window a frame late, away from the edge: no edge
        for _ in 0..5 {
            assert!(!stick.step(&at(1000), screen, [5, 0]));
        }
        // following the mouse up to the edge
        assert!(!stick.step(&at(1500), screen, [5, 0]));
        assert!(!stick.step(&at(1760), screen, [5, 0]));
        // stuck there: enough motion, but not yet enough frames
        assert!(!stick.step(&at(1760), screen, [9, 0]));
        assert!(!stick.step(&at(1760), screen, [5, 0]));
        assert!(stick.step(&at(1760), screen, [5, 0]));
        assert_eq!(stick.edge(), [1, 0]);
        assert_eq!(stick.depth(), 19);
        // pulled back: free again
        assert!(!stick.step(&at(1760), screen, [-2, 0]));
        assert_eq!(stick.edge(), [0, 0]);
    }

    #[test]
    fn edge_scroll_runs_while_held_against_the_edge() {
        let screen = Screen {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let right = Window {
            x: 1760,
            y: 300,
            w: 800,
            h: 600,
            ..Window::default()
        };
        let mut edge = EdgeScroll::default();
        assert_eq!(
            edge.step(&right, screen, [0, 0], 0.1),
            (0, 0),
            "not pushed yet"
        );
        let (first, _) = edge.step(&right, screen, [5, 0], 0.1);
        assert!(first < 0, "the canvas goes left");
        let (later, _) = edge.step(&right, screen, [0, 0], 0.1);
        assert!(later < first, "goes on without the mouse, faster");
        assert_eq!(
            edge.step(&right, screen, [-3, 0], 0.1),
            (0, 0),
            "pulled away"
        );
        edge.step(&right, screen, [5, 0], 0.1);
        let middle = Window {
            x: 900,
            ..right.clone()
        };
        assert_eq!(
            edge.step(&middle, screen, [0, 0], 0.1),
            (0, 0),
            "off the edge"
        );
        assert!(!edge.active());
    }

    #[test]
    fn camera_follows_the_mouse_exactly() {
        let mut cam = Camera::default();
        assert_eq!(cam.step([100.0, -40.0]), (100, -40));
        assert_eq!(cam.step([0.3, 0.0]), (0, 0));
        assert_eq!(cam.step([0.3, 0.0]), (1, 0), "carries the fractions");
        assert!(!cam.moving(), "no glide after the mouse stops");
    }

    #[test]
    fn camera_makes_a_deferred_move_at_once() {
        let mut cam = Camera::default();
        for _ in 0..6 {
            let (dx, dy) = cam.step([50.0, 20.0]);
            cam.defer(dx, dy); // held back: nothing moved
        }
        assert!(cam.moving());
        assert_eq!(cam.step([0.0; 2]), (300, 120));
        assert!(!cam.moving());
    }

    /// Pans at `speed` px/s for half a second, in 60 Hz frames, then lets go.
    fn released_at(speed: f64) -> Inertia {
        let mut inertia = Inertia::default();
        for _ in 0..30 {
            inertia.track([speed / 60.0, 0.0], 1.0 / 60.0);
        }
        inertia.release();
        inertia
    }

    /// How far the glide goes, frame after frame, till it stops.
    fn glide(inertia: &mut Inertia) -> f64 {
        let mut x = 0.0;
        while inertia.moving() {
            x += inertia.step(1.0 / 60.0)[0];
        }
        x
    }

    #[test]
    fn inertia_glides_on_at_the_speed_of_the_release() {
        let mut inertia = released_at(1000.0);
        assert!(inertia.moving());
        let x = glide(&mut inertia);
        // speed / friction, less the tail cut at the minimum speed
        assert!((240.0..=250.0).contains(&x), "{x}");
    }

    #[test]
    fn inertia_stops_dead_after_a_slow_release() {
        assert!(!released_at(200.0).moving());
    }

    #[test]
    fn inertia_caps_the_speed() {
        let x = glide(&mut released_at(50_000.0));
        assert!((1240.0..=1250.0).contains(&x), "{x}");
    }

    #[test]
    fn inertia_forgets_motion_older_than_the_sample() {
        let mut inertia = released_at(1000.0);
        glide(&mut inertia);
        inertia.track([0.0; 2], 0.1); // held still before letting go
        inertia.release();
        assert!(!inertia.moving());
    }

    #[test]
    fn inertia_stops_when_the_pan_starts_again() {
        let mut inertia = released_at(1000.0);
        inertia.track([1.0, 0.0], 1.0 / 60.0);
        assert!(!inertia.moving());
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
            spread_rects(&win("a", 0, 0, 800, 600), &[], 30, 1),
            [(880, 420, 800, 600)]
        );
    }

    #[test]
    fn spread_keeps_the_gap_between_all_windows() {
        let others = [
            win("b", 0, 0, 800, 600),
            win("c", 0, 0, 400, 900),
            win("d", 0, 0, 1200, 300),
            win("e", 0, 0, 500, 500),
            win("f", 0, 0, 300, 300),
        ];
        for seed in 0..50 {
            let rects = spread_rects(&win("a", 0, 0, 1000, 700), &others, 30, seed);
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
        let others = [win("b", 0, 0, 800, 600), win("c", 0, 0, 400, 900)];
        for seed in 0..50 {
            let rects = spread_rects(&win("a", 0, 0, 1000, 700), &others, 30, seed);
            for (i, &w) in rects.iter().enumerate().skip(1) {
                let nearest = rects[..i].iter().map(|&p| apart(p, w)).min().unwrap();
                assert!(nearest < 60 + MARCH, "{w:?} floats {nearest} px away");
            }
        }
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
        let w = win("n", 0, 0, 700, 500);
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
        let mut others = [win("a", 0, 0, 800, 600), win("b", 0, 0, 800, 600)];
        others[1].x = 830;
        let new = [win("n", 0, 0, 500, 400), win("m", 0, 0, 500, 400)];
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
    fn uncover_moves_only_windows_mostly_covered() {
        let windows = [
            win("a", 0, 0, 800, 600),
            win("hidden", 100, 100, 400, 300), // all under a
            win("half", 700, 0, 200, 600),     // 100 of 200 px under a
            win("b", 2000, 0, 800, 600),
            win("twin", 2000, 0, 800, 600), // b's spot exactly
        ];
        let actions = uncover(&windows, (1280, 720), 30, &mut Rng::new(5));
        let moved: Vec<&str> = actions
            .iter()
            .map(|a| match a {
                Action::MoveTo { window, .. } => window.as_str(),
                _ => panic!("{a:?}"),
            })
            .collect();
        assert_eq!(moved, ["hidden", "b"], "one of two twins is enough");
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

    fn tile(id: &str, w: i32) -> Window {
        Window {
            id: id.into(),
            workspace: "1".into(),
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
            ..tile("e", 900)
        };
        let windows = [tile("c", 0), tile("n", 0), elsewhere, tile("a", 0)];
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
        let windows = [tile("b", 0), tile("a", 0)];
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
            tile("f", 900),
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
    fn canvas_columns_keep_apart_what_a_wide_window_spans() {
        let windows = [
            on_canvas("wide", 0, 0, 2400),
            on_canvas("a", 100, 700, 800),
            on_canvas("b", 1300, 700, 800),
        ];
        assert_eq!(
            canvas_columns(&windows, "1", 2540).len(),
            3,
            "800 px of 2400"
        );
    }

    #[test]
    fn on_screen_means_overlapping_it() {
        let screen = SCREEN;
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
        Rng::new(7).shuffle(&mut items);
        assert_ne!(items, (0..50).collect::<Vec<_>>());
        items.sort();
        assert_eq!(items, (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn zoom_fits_every_window_on_screen() {
        let screen = Screen {
            x: 0,
            y: 0,
            w: 1000,
            h: 1000,
        };
        let at = |x, y| win("a", x, y, 100, 100);
        // reaches 2000 px right of the centre: 475 px of room once the margin is taken
        let scale = fit(&[at(400, 400), at(2400, 450)], screen);
        assert!((scale - 475.0 / 2000.0).abs() < 1e-9, "{scale}");
        assert_eq!(
            fit(&[at(400, 400)], screen),
            zoom(1.0, -1),
            "at least a notch"
        );
        assert_eq!(fit(&[at(90_000, 0)], screen), 1.0 / 16.0, "at most 1/16");
    }

    #[test]
    fn spring_is_halfway_at_half_then_lands_without_overshoot() {
        let step = |frames: usize, dt: f64| {
            let (mut x, mut v) = (1.0, 0.0);
            for _ in 0..frames {
                (x, v) = spring(x, v, 0.0, 0.2, dt);
                assert!(x >= 0.0, "overshot");
            }
            x
        };
        assert!((step(20, 0.01) - 0.5).abs() < 0.01);
        assert!((step(5, 0.04) - step(20, 0.01)).abs() < 1e-9); // whatever the frame rate
        assert!(step(300, 0.01) < 1e-6);
        // a moving start keeps its speed: no jolt
        let (x, _) = spring(0.0, 1.0, 0.0, 0.2, 0.001);
        assert!((x - 0.001).abs() < 1e-5);
    }

    #[test]
    fn rubber_gives_less_and_less_but_never_stops() {
        assert_eq!(rubber(0.0, 2.0, 300.0), 0.0);
        let (a, b, c) = (
            rubber(100.0, 2.0, 300.0),
            rubber(200.0, 2.0, 300.0),
            rubber(300.0, 2.0, 300.0),
        );
        assert!(a < b && b < c && c < 2.0);
        assert!(b - a < a); // harder further in
        assert!(rubber(5000.0, 2.0, 300.0) > 1.999);
    }

    #[test]
    fn follow_keeps_the_window_in_its_zone() {
        let mid = (500.0, 400.0);
        // free inside, held at the border outside
        assert_eq!(follow((600.0, 300.0), mid, 0.6, false), (600.0, 300.0));
        assert_eq!(follow((900.0, 100.0), mid, 0.6, false), (800.0, 160.0));
        // back to the middle at rest
        assert_eq!(follow((600.0, 300.0), mid, 0.6, true), mid);
    }

    #[test]
    fn zoom_moves_out_by_quarter_octaves_down_to_a_sixteenth() {
        assert_eq!(zoom(1.0, -4), 0.5);
        assert_eq!(zoom(0.5, 1), 0.5946035575013605); // 2^-3/4
        assert_eq!(
            zoom(0.8409, 1),
            1.0,
            "a scale read back rounded still finds its level"
        );
        assert_eq!(zoom(1.0 / 16.0, -1), 1.0 / 16.0);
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
        assert!(steps[0] < 0.03, "no jump on the first frame");
        // as fast from 1 to 1/2 as from 1/2 to 1/4
        let octaves = |from: f64, to: f64| (ease(from, to, 0.0, 0.15).0 / from).log2();
        assert!((octaves(1.0, 0.5) - octaves(0.5, 0.25)).abs() < 1e-9);
    }
}
