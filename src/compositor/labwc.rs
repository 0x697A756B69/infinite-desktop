//! labwc (0.20) with nix/labwc-ipc.patch, over its socket at `$LABWC_SOCK`:
//! lines of text, a line of JSON back for each, several per connection; a
//! `watch` connection then sends the windows at each change. Commands name
//! windows by labwc's view id, the daemon by the window's
//! `ext_foreign_toplevel` identifier, as the zoomed-out view does.
//!
//! labwc stacks windows and tiles them only by snapping them to the edges of
//! a screen: the canvas's windows snap there from left to right, in halves
//! then quarters. Its workspaces are global.

use super::{runtime_path, Animation, Compositor};
use crate::logic::{Action, Dir, Screen, Window};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// The windows the zoomed-out view hid, by identifier: a daemon killed
/// meanwhile leaves them there for the next one.
const HIDDEN: &str = "infinite-desktop-labwc-hidden";

pub struct Conn {
    events: Option<BufReader<UnixStream>>, // on a `watch` connection
    listed: Option<Vec<Shape>>,            // what `next_windows` last gave
    views: Views,                          // for the commands
}

/// The views by the daemon's id.
type Views = HashMap<String, View>;

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
struct View {
    id: u64,
    identifier: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    app_id: String,
    title: String,
    workspace: String,
    parent: u64,
    floating: bool,
    fullscreen: bool,
    minimized: bool,
    focused: bool,
    omnipresent: bool,
    edge: u32, // the lab_edge it is snapped to
}

/// What a change to the windows that matters to the daemon changes.
type Shape = (String, bool, bool, bool, String);

#[derive(Deserialize, Default)]
#[serde(default)]
struct State {
    workspace: String,
    outputs: Vec<Output>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Output {
    name: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    usable: Area,
    refresh: i32, // mHz, 0 when unknown
    focused: bool,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Area {
    w: i32,
}

// enum lab_edge
const TOP: u32 = 1;
const BOTTOM: u32 = 2;
const LEFT: u32 = 4;
const RIGHT: u32 = 8;

impl Conn {
    /// Whether labwc, patched, is the compositor in use.
    pub fn running() -> bool {
        env::var_os("LABWC_SOCK").is_some()
    }

    fn connect() -> io::Result<UnixStream> {
        let path =
            env::var_os("LABWC_SOCK").ok_or_else(|| io::Error::other("LABWC_SOCK is not set"))?;
        UnixStream::connect(path)
    }

    pub fn open() -> io::Result<Conn> {
        Ok(Conn {
            events: None,
            listed: None,
            views: HashMap::new(),
        })
    }

    pub fn watch() -> io::Result<Conn> {
        let mut socket = Conn::connect()?;
        socket.write_all(b"watch\n")?;
        let mut conn = Conn::open()?;
        conn.events = Some(BufReader::new(socket));
        Ok(conn)
    }

    /// Sends them all on one connection, reads a reply for each; the first
    /// reply with an `error` is the error.
    fn ask(&self, requests: &[String]) -> io::Result<Vec<Value>> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let mut socket = Conn::connect()?;
        socket.write_all(
            requests
                .iter()
                .map(|r| format!("{r}\n"))
                .collect::<String>()
                .as_bytes(),
        )?;
        let mut replies = BufReader::new(socket);
        let mut values = Vec::new();
        let mut first = Ok(());
        for request in requests {
            let Some(line) = read_line(&mut replies)? else {
                return Err(io::Error::other("labwc closed the socket"));
            };
            let reply: Value = serde_json::from_str(&line)?;
            if let (Some(e), true) = (reply["error"].as_str(), first.is_ok()) {
                first = Err(io::Error::other(format!("labwc: {e}: {request}")));
            }
            values.push(reply);
        }
        first.map(|()| values)
    }

    fn run(&self, commands: &[String]) -> io::Result<()> {
        let requests: Vec<String> = commands.iter().map(|c| format!("run {c}")).collect();
        self.ask(&requests).map(drop)
    }

    /// The views and the state, the views kept for the commands.
    fn read(&mut self) -> io::Result<(Vec<View>, State)> {
        let mut replies = self.ask(&["windows".into(), "state".into()])?.into_iter();
        let views: Vec<View> = serde_json::from_value(replies.next().unwrap_or_default())?;
        let state: State = serde_json::from_value(replies.next().unwrap_or_default())?;
        self.views = by_identifier(&views);
        Ok((views, state))
    }

    fn state(&self) -> io::Result<State> {
        let reply = self.ask(&["state".into()])?.pop().unwrap_or_default();
        Ok(serde_json::from_value(reply)?)
    }

    fn output(&self) -> io::Result<Output> {
        focused_output(&self.state()?)
    }

    /// The views read first unless the known ones will do: the pan sends
    /// many moves at each frame.
    fn send_part(&mut self, actions: &[Action]) -> io::Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        let outputs = if known(actions, &self.views) {
            Vec::new()
        } else {
            self.read()?.1.outputs
        };
        let done = self.run(&commands(actions, &self.views, &outputs)?);
        if done.is_err() {
            self.views.clear(); // a window may have gone: read them again next time
        }
        done
    }

    /// Hides the floating windows of the workspace, or gives back those it hid.
    fn show_desktop(&mut self) -> io::Result<()> {
        if self.bring_back()? {
            return Ok(());
        }
        let (views, state) = self.read()?;
        let hide: Vec<&View> = views
            .iter()
            .filter(|v| !v.identifier.is_empty() && v.floating && !v.minimized)
            .filter(|v| v.omnipresent || v.workspace == state.workspace)
            .collect();
        // written even empty: the next call is the one that gives back, not a
        // second hide of the windows that opened meanwhile
        let ids: Vec<&str> = hide.iter().map(|v| v.identifier.as_str()).collect();
        fs::write(runtime_path(HIDDEN)?, ids.join("\n"))?;
        let commands: Vec<String> = hide.iter().map(|v| format!("{} Iconify", v.id)).collect();
        self.run(&commands)
    }

    /// Whether some were hidden: those still there come back, the bottom one
    /// first so that they stack as they did.
    fn bring_back(&mut self) -> io::Result<bool> {
        let path = runtime_path(HIDDEN)?;
        let Ok(hidden) = fs::read_to_string(&path) else {
            return Ok(false);
        };
        let (views, _) = self.read()?;
        self.run(&bring_back(&views, &hidden))?;
        fs::remove_file(&path)?; // kept until they are back
        Ok(true)
    }
}

impl Compositor for Conn {
    fn windows(&mut self) -> io::Result<Vec<Window>> {
        let (views, state) = self.read()?;
        Ok(windows_from(&views, &state.workspace))
    }

    fn focused_window(&mut self) -> io::Result<Option<Window>> {
        let (views, state) = self.read()?;
        let focused = views
            .iter()
            .find(|v| v.focused)
            .map(|v| v.identifier.clone());
        Ok(windows_from(&views, &state.workspace)
            .into_iter()
            .find(|w| Some(&w.id) == focused.as_ref()))
    }

    fn active_workspace(&mut self) -> io::Result<String> {
        Ok(self.state()?.workspace)
    }

    fn screen(&mut self) -> io::Result<Screen> {
        let o = self.output()?;
        Ok(Screen {
            x: o.x,
            y: o.y,
            w: o.w,
            h: o.h,
        })
    }

    fn frame(&mut self) -> io::Result<Duration> {
        let refresh = self.output()?.refresh;
        let hz = if refresh > 0 {
            f64::from(refresh) / 1000.0
        } else {
            60.0
        };
        Ok(Duration::from_secs_f64(1.0 / hz))
    }

    /// The width of the screen less its panels: labwc has no columns.
    fn tiling_width(&mut self) -> io::Result<i32> {
        Ok(self.output()?.usable.w)
    }

    /// labwc does not animate.
    fn animate(&mut self, _animation: Animation, _on: bool) -> io::Result<()> {
        Ok(())
    }

    /// Each part on one connection, the first error kept.
    fn send(&mut self, actions: &[Action]) -> io::Result<()> {
        let mut first = Ok(());
        // in order: each `ShowDesktop` before the part after it
        for (i, part) in actions.split(|a| *a == Action::ShowDesktop).enumerate() {
            let done = if i == 0 { Ok(()) } else { self.show_desktop() };
            let done = done.and_then(|()| self.send_part(part));
            if first.is_ok() {
                first = done;
            }
        }
        first
    }

    fn show_hidden(&mut self) -> io::Result<()> {
        self.bring_back().map(drop)
    }

    /// The first call answers at once: the list to start from. labwc sends
    /// the views at each move too: wait for one that changes their shape.
    fn next_windows(&mut self) -> io::Result<Vec<Window>> {
        loop {
            let events = self
                .events
                .as_mut()
                .ok_or_else(|| io::Error::other("not watching"))?;
            let Some(line) = read_line(events)? else {
                return Err(io::Error::other("labwc closed the watch"));
            };
            let views: Vec<View> = serde_json::from_str(&line)?;
            let shape: Vec<Shape> = views.iter().map(shape).collect();
            if self.listed.as_ref() == Some(&shape) {
                continue;
            }
            self.listed = Some(shape);
            let workspace = self.state()?.workspace;
            self.views = by_identifier(&views);
            return Ok(windows_from(&views, &workspace));
        }
    }
}

/// A line, its bytes not UTF-8 replaced (an X11 title may be Latin-1); None at
/// the end.
fn read_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    if reader.read_until(b'\n', &mut bytes)? == 0 {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Only the views with an identifier: the others are no windows to the
/// daemon (labwc gives none to those it keeps off its taskbars).
fn by_identifier(views: &[View]) -> Views {
    views
        .iter()
        .filter(|v| !v.identifier.is_empty())
        .map(|v| (v.identifier.clone(), v.clone()))
        .collect()
}

fn windows_from(views: &[View], workspace: &str) -> Vec<Window> {
    let identifier = |id: u64| {
        views
            .iter()
            .find(|v| v.id == id && id != 0)
            .map(|v| v.identifier.clone())
            .unwrap_or_default()
    };
    views
        .iter()
        .filter(|v| !v.identifier.is_empty())
        .map(|v| Window {
            id: v.identifier.clone(),
            x: v.x,
            y: v.y,
            w: v.w,
            h: v.h,
            floating: v.floating,
            workspace: if v.omnipresent {
                workspace.into()
            } else {
                v.workspace.clone()
            },
            app_id: v.app_id.clone(),
            title: v.title.clone(),
            column: if v.floating { -1 } else { 0 },
            row: 0,
            parent: identifier(v.parent),
            fullscreen: v.fullscreen,
            minimized: v.minimized,
        })
        .collect()
}

fn shape(v: &View) -> Shape {
    (
        v.identifier.clone(),
        v.floating,
        v.fullscreen,
        v.minimized,
        v.workspace.clone(),
    )
}

fn focused_output(state: &State) -> io::Result<Output> {
    state
        .outputs
        .iter()
        .find(|o| o.focused)
        .or(state.outputs.first())
        .cloned()
        .ok_or_else(|| io::Error::other("no output"))
}

/// Whether the known views are enough for them: moves of windows it knows.
fn known(actions: &[Action], views: &Views) -> bool {
    actions.iter().all(|a| match a {
        Action::MoveBy { window, .. }
        | Action::MoveTo { window, .. }
        | Action::Focus { window } => views.contains_key(window),
        Action::ResizeBy { .. } => true,
        _ => false,
    })
}

/// The commands for them, but `ShowDesktop`; the windows that leave the
/// canvas snap together, at the end.
fn commands(actions: &[Action], views: &Views, outputs: &[Output]) -> io::Result<Vec<String>> {
    let view = |window: &String| {
        views
            .get(window)
            .ok_or_else(|| io::Error::other(format!("labwc: no window {window}")))
    };
    let mut commands = Vec::new();
    let mut to_tile = Vec::new();
    for a in actions {
        match a {
            Action::MoveBy { window, dx, dy } => {
                commands.push(format!("{} MoveRelative x={dx} y={dy}", view(window)?.id));
            }
            Action::MoveTo { window, x, y } => {
                commands.push(format!("{} MoveTo x={x} y={y}", view(window)?.id));
            }
            Action::ResizeBy { dw, dh } => {
                commands.push(format!("- ResizeRelative right={dw} bottom={dh}"));
            }
            Action::Focus { window } => commands.extend(focus(view(window)?)),
            Action::FocusDir { dir } => {
                if let Some(next) = focused(views).and_then(|f| neighbour(views, f, *dir)) {
                    commands.extend(focus(next));
                }
            }
            Action::MoveTiled { dir } => commands.extend(move_tiled(views, *dir)),
            Action::ToggleFloating { window } => {
                let v = view(window)?;
                if v.floating {
                    to_tile.push(v);
                } else {
                    commands.push(format!("{} UnSnap", v.id));
                }
            }
            // labwc's tiling has no columns
            Action::Columns
            | Action::ColumnMoveToLast
            | Action::ConsumeLeft
            | Action::SetWidth { .. }
            | Action::ShowDesktop => {}
        }
    }
    let output = (outputs.len() > 1)
        .then(|| outputs.iter().find(|o| o.focused))
        .flatten();
    for (v, edge) in snaps(to_tile) {
        if let Some(o) = output {
            commands.push(format!("{} MoveToOutput output={}", v.id, o.name));
        }
        commands.push(format!("{} SnapToEdge direction={edge}", v.id));
    }
    Ok(commands)
}

fn focus(v: &View) -> [String; 2] {
    [format!("{} Focus", v.id), format!("{} Raise", v.id)]
}

fn focused(views: &Views) -> Option<&View> {
    views.values().find(|v| v.focused)
}

fn center(v: &View) -> (i32, i32) {
    (v.x + v.w / 2, v.y + v.h / 2)
}

/// The nearest snapped window of its workspace that way, the ones in line
/// with it first.
fn neighbour<'a>(views: &'a Views, from: &View, dir: Dir) -> Option<&'a View> {
    let (fx, fy) = center(from);
    views
        .values()
        .filter(|v| v.id != from.id && !v.floating && !v.minimized && v.workspace == from.workspace)
        .filter_map(|v| {
            let (x, y) = center(v);
            let (along, across) = match dir {
                Dir::Left => (fx - x, y - fy),
                Dir::Right => (x - fx, y - fy),
                Dir::Up => (fy - y, x - fx),
                Dir::Down => (y - fy, x - fx),
            };
            (along > 0).then_some((along + 2 * across.abs(), v))
        })
        .min_by_key(|(score, v)| (*score, v.id))
        .map(|(_, v)| v)
}

/// Swaps the focused snapped window with the next one that way, or snaps it
/// to that edge when there is none, as labwc's own keys do.
fn move_tiled(views: &Views, dir: Dir) -> Vec<String> {
    let Some(f) = focused(views).filter(|f| !f.floating) else {
        return Vec::new();
    };
    match neighbour(views, f, dir) {
        Some(n) => vec![
            format!("{} SnapToEdge direction={}", f.id, edge_name(n.edge)),
            format!("{} SnapToEdge direction={}", n.id, edge_name(f.edge)),
        ],
        None => {
            let edge = match dir {
                Dir::Left => "left",
                Dir::Right => "right",
                Dir::Up => "up",
                Dir::Down => "down",
            };
            vec![format!("{} SnapToEdge direction={edge}", f.id)]
        }
    }
}

/// A lab_edge as SnapToEdge names it; maximized, a window is at the center.
fn edge_name(edge: u32) -> &'static str {
    match edge & (TOP | BOTTOM | LEFT | RIGHT) {
        LEFT => "left",
        RIGHT => "right",
        TOP => "up",
        BOTTOM => "down",
        e if e == TOP | LEFT => "up-left",
        e if e == TOP | RIGHT => "up-right",
        e if e == BOTTOM | LEFT => "down-left",
        e if e == BOTTOM | RIGHT => "down-right",
        _ => "center",
    }
}

/// Where each snaps: alone at the center; else the left ones in the left
/// half, the others in the right one; two or more in a half share it from
/// top to bottom, by turns in its upper and lower quarter.
fn snaps(mut views: Vec<&View>) -> Vec<(&View, &'static str)> {
    if views.len() == 1 {
        return vec![(views[0], "center")];
    }
    views.sort_by_key(|v| (center(v), v.id));
    let right = views.split_off(views.len() / 2);
    let mut snaps = Vec::new();
    for (mut half, side) in [(views, "left"), (right, "right")] {
        if half.len() == 1 {
            snaps.push((half[0], side));
            continue;
        }
        half.sort_by_key(|v| (center(v).1, v.id));
        for (i, v) in half.into_iter().enumerate() {
            let edge = match (side, i % 2) {
                ("left", 0) => "up-left",
                ("left", _) => "down-left",
                (_, 0) => "up-right",
                _ => "down-right",
            };
            snaps.push((v, edge));
        }
    }
    snaps
}

/// Those of `hidden` still minimized, from the bottom of the stack up:
/// labwc lists them from the top.
fn bring_back(views: &[View], hidden: &str) -> Vec<String> {
    let hidden: Vec<&str> = hidden.lines().collect();
    views
        .iter()
        .rev()
        .filter(|v| v.minimized && hidden.contains(&v.identifier.as_str()))
        .map(|v| format!("{} Focus", v.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn views() -> Vec<View> {
        serde_json::from_value(json!([
            {"id": 3, "identifier": "c", "x": 900, "y": 0, "w": 400, "h": 300,
             "app_id": "foot", "title": "c", "workspace": "1", "parent": 0,
             "floating": true, "focused": true},
            {"id": 0, "identifier": "a", "x": 0, "y": 0, "w": 400, "h": 300,
             "workspace": "1", "floating": true},
            {"id": 1, "identifier": "b", "x": 500, "y": 400, "w": 400, "h": 300,
             "workspace": "2", "parent": 0, "floating": false, "edge": 4},
            {"id": 2, "identifier": "", "x": 0, "y": 0, "w": 10, "h": 10,
             "workspace": "1", "floating": true},
            {"id": 4, "identifier": "d", "x": 10, "y": 10, "w": 100, "h": 100,
             "workspace": "3", "parent": 3, "floating": true, "omnipresent": true,
             "minimized": true}
        ]))
        .unwrap()
    }

    fn c(actions: &[Action], views: &Views) -> Vec<String> {
        commands(actions, views, &[]).unwrap()
    }

    #[test]
    fn windows_by_identifier_with_their_parent() {
        let windows = windows_from(&views(), "1");
        let ids: Vec<&str> = windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["c", "a", "b", "d"]); // the one without an identifier left out
        let d = &windows[3];
        assert_eq!((d.parent.as_str(), d.workspace.as_str()), ("c", "1")); // omnipresent
        assert_eq!((windows[2].column, windows[1].column), (0, -1));
        assert_eq!(windows[0].parent, ""); // 0 is no parent, though a view's id
    }

    #[test]
    fn moves_resizes_and_focus() {
        let v = by_identifier(&views());
        assert_eq!(
            c(
                &[
                    Action::MoveBy {
                        window: "a".into(),
                        dx: -5,
                        dy: 7
                    },
                    Action::MoveTo {
                        window: "c".into(),
                        x: -3000,
                        y: 20
                    },
                    Action::ResizeBy { dw: 40, dh: 0 },
                    Action::Focus { window: "b".into() },
                ],
                &v
            ),
            [
                "0 MoveRelative x=-5 y=7",
                "3 MoveTo x=-3000 y=20",
                "- ResizeRelative right=40 bottom=0",
                "1 Focus",
                "1 Raise",
            ]
        );
        assert!(commands(&[Action::Focus { window: "z".into() }], &v, &[]).is_err());
        assert!(known(
            &[Action::MoveBy {
                window: "a".into(),
                dx: 1,
                dy: 0
            }],
            &v
        ));
        assert!(!known(
            &[Action::MoveBy {
                window: "z".into(),
                dx: 1,
                dy: 0
            }],
            &v
        ));
        assert!(!known(&[Action::FocusDir { dir: Dir::Left }], &v));
    }

    fn snapped(id: u64, x: i32, y: i32, edge: u32, focused: bool) -> View {
        View {
            id,
            identifier: id.to_string(),
            x,
            y,
            w: 100,
            h: 100,
            workspace: "1".into(),
            edge,
            focused,
            ..View::default()
        }
    }

    #[test]
    fn tiling_snaps_left_to_right_then_top_to_bottom() {
        let v: Vec<View> = (0..5)
            .map(|i| snapped(i, 1000 - 200 * i as i32, 50 * i as i32, 0, false))
            .collect();
        let edges = |n: usize| -> Vec<(u64, &str)> {
            snaps(v[..n].iter().collect())
                .into_iter()
                .map(|(v, e)| (v.id, e))
                .collect()
        };
        assert_eq!(edges(1), [(0, "center")]);
        assert_eq!(edges(2), [(1, "left"), (0, "right")]);
        assert_eq!(edges(3), [(2, "left"), (0, "up-right"), (1, "down-right")]);
        assert_eq!(
            edges(5),
            [
                (3, "up-left"),
                (4, "down-left"),
                (0, "up-right"),
                (1, "down-right"),
                (2, "up-right")
            ]
        );
    }

    #[test]
    fn toggling_snaps_the_floating_and_unsnaps_the_others() {
        let mut v = by_identifier(&views());
        v.get_mut("c").unwrap().x = 2000;
        let outputs = [
            Output {
                name: "A".into(),
                ..Output::default()
            },
            Output {
                name: "B".into(),
                focused: true,
                ..Output::default()
            },
        ];
        let toggle = |w: &str| Action::ToggleFloating { window: w.into() };
        assert_eq!(
            commands(
                &[Action::Columns, toggle("c"), toggle("b"), toggle("a")],
                &v,
                &outputs
            )
            .unwrap(),
            [
                "1 UnSnap",
                "0 MoveToOutput output=B",
                "0 SnapToEdge direction=left",
                "3 MoveToOutput output=B",
                "3 SnapToEdge direction=right",
            ]
        );
        assert_eq!(c(&[toggle("a")], &v), ["0 SnapToEdge direction=center"]);
    }

    #[test]
    fn move_tiled_swaps_edges_or_snaps_to_one() {
        let v = by_identifier(&[
            snapped(1, 0, 0, LEFT, true),
            snapped(2, 500, 0, TOP | RIGHT, false),
            snapped(3, 500, 400, BOTTOM | RIGHT, false),
        ]);
        assert_eq!(
            c(&[Action::MoveTiled { dir: Dir::Right }], &v),
            [
                "1 SnapToEdge direction=up-right",
                "2 SnapToEdge direction=left"
            ]
        );
        assert_eq!(
            c(&[Action::MoveTiled { dir: Dir::Up }], &v),
            ["1 SnapToEdge direction=up"]
        );
        assert_eq!(
            c(&[Action::FocusDir { dir: Dir::Right }], &v),
            ["2 Focus", "2 Raise"]
        );
        assert!(c(&[Action::FocusDir { dir: Dir::Left }], &v).is_empty());
    }

    #[test]
    fn hidden_windows_come_back_bottom_first() {
        let mut v = views();
        v[1].minimized = true; // a, under c
        v[0].minimized = true;
        assert_eq!(bring_back(&v, "c\na\nd"), ["4 Focus", "0 Focus", "3 Focus"]);
        assert!(bring_back(&v, "").is_empty());
    }

    #[test]
    fn edge_names() {
        assert_eq!(edge_name(LEFT), "left");
        assert_eq!(edge_name(BOTTOM | RIGHT), "down-right");
        assert_eq!(edge_name(0), "center");
    }
}
