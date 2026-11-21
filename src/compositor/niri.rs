//! niri (git, patched by this flake's `packages.niri`), over its JSON IPC on
//! `$NIRI_SOCKET`: one JSON line per request, one line back, several requests
//! on one connection; events on a second connection after `EventStream`.

use super::{Animation, Compositor};
use crate::config;
use crate::logic::{Action, Dir, Screen, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// The workspace the floating windows wait on while the zoomed-out view shows.
const STASH: &str = "infinite-desktop";

pub struct Conn {
    socket: BufReader<UnixStream>,
    events: Option<BufReader<UnixStream>>, // on a `watch` connection
    listed: bool,                          // `next_windows` gave the first list
    offsets: Offsets,                      // for `MoveTo`
}

#[derive(Deserialize)]
struct NiriWindow {
    id: u64,
    title: Option<String>,
    app_id: Option<String>,
    workspace_id: Option<u64>,
    is_floating: bool,
    layout: Layout,
}

#[derive(Deserialize)]
struct Layout {
    pos_in_scrolling_layout: Option<(i32, i32)>, // column, row, from 1
    window_size: (i32, i32),
    tile_pos_in_workspace_view: Option<(f64, f64)>,
    window_offset_in_tile: (f64, f64),
}

#[derive(Deserialize)]
struct Workspace {
    id: u64,
    name: Option<String>,
    output: Option<String>,
    is_focused: bool,
}

impl Conn {
    /// Whether niri is the compositor in use.
    pub fn running() -> bool {
        env::var_os("NIRI_SOCKET").is_some()
    }

    fn connect() -> io::Result<BufReader<UnixStream>> {
        let path =
            env::var_os("NIRI_SOCKET").ok_or_else(|| io::Error::other("NIRI_SOCKET is not set"))?;
        Ok(BufReader::new(UnixStream::connect(path)?))
    }

    pub fn open() -> io::Result<Conn> {
        Ok(Conn {
            socket: Conn::connect()?,
            events: None,
            listed: false,
            offsets: HashMap::new(),
        })
    }

    pub fn watch() -> io::Result<Conn> {
        let mut conn = Conn::open()?;
        conn.events = Some(Conn::events()?);
        Ok(conn)
    }

    /// A connection niri sends its events on, the current state first.
    fn events() -> io::Result<BufReader<UnixStream>> {
        let mut events = Conn::connect()?;
        ask(&mut events, &Value::from("EventStream"))?;
        Ok(events)
    }

    /// What niri answers, inside its `Ok`.
    fn request(&mut self, request: Value) -> io::Result<Value> {
        ask(&mut self.socket, &request)
    }

    /// The field of a reply named after the request, e.g. `Windows`.
    fn get(&mut self, what: &str) -> io::Result<Value> {
        Ok(self.request(Value::from(what))?[what].take())
    }

    fn output(&mut self) -> io::Result<Value> {
        let output = self.get("FocusedOutput")?;
        if output.is_null() {
            return Err(io::Error::other("no focused output"));
        }
        Ok(output)
    }
}

/// Writes one request line, reads one reply line.
fn ask(socket: &mut BufReader<UnixStream>, request: &Value) -> io::Result<Value> {
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    socket.get_mut().write_all(&line)?;
    answer(&read(socket)?)
}

/// The next event on an `EventStream` connection.
fn event(events: &mut BufReader<UnixStream>) -> io::Result<Value> {
    Ok(serde_json::from_str(&read(events)?)?)
}

fn read(socket: &mut BufReader<UnixStream>) -> io::Result<String> {
    let mut line = String::new();
    if socket.read_line(&mut line)? == 0 {
        return Err(io::Error::other("niri closed the connection"));
    }
    Ok(line)
}

/// `{"Ok": x}` → x; `{"Err": message}` → an error with niri's message.
fn answer(reply: &str) -> io::Result<Value> {
    let mut reply: Value = serde_json::from_str(reply)?;
    if let Some(message) = reply.get("Err") {
        return Err(io::Error::other(
            message.as_str().unwrap_or_default().to_string(),
        ));
    }
    Ok(reply["Ok"].take())
}

impl Compositor for Conn {
    fn windows(&mut self) -> io::Result<Vec<Window>> {
        let (windows, offsets) = windows_from(self.get("Windows")?)?;
        self.offsets = offsets;
        Ok(windows)
    }

    fn focused_window(&mut self) -> io::Result<Option<Window>> {
        let focused = self.get("FocusedWindow")?;
        if focused.is_null() {
            return Ok(None);
        }
        Ok(windows_from(Value::Array(vec![focused]))?.0.pop())
    }

    fn active_workspace(&mut self) -> io::Result<String> {
        let workspaces = self.get("Workspaces")?;
        workspaces
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["is_focused"] == true)
            .map(|w| w["id"].to_string())
            .ok_or_else(|| io::Error::other("no focused workspace"))
    }

    fn screen(&mut self) -> io::Result<Screen> {
        Ok(screen_of(&self.output()?))
    }

    fn frame(&mut self) -> io::Result<Duration> {
        Ok(frame_of(&self.output()?))
    }

    /// The screen's width: `SetWidth` turns its fraction back into pixels
    /// of this same width, so niri's gaps do not matter.
    fn tiling_width(&mut self) -> io::Result<i32> {
        Ok(self.screen()?.w)
    }

    /// Writes the daemon's own animations file, has niri read it at once (its
    /// file watcher would be late for the pan's first step) and waits until
    /// it has: niri parses it on another thread. Back on = an empty file, the
    /// user's config rules again. niri shows layers without a fade: nothing
    /// to turn off for them.
    fn animate(&mut self, animation: Animation, on: bool) -> io::Result<()> {
        if animation == Animation::Layers {
            return Ok(());
        }
        let off = "animations {\n    window-movement { off; }\n}\n";
        fs::write(animations_file(), if on { "" } else { off })?;
        let mut events = Conn::events()?;
        // a config niri cannot find is never loaded
        events
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(1)))?;
        self.request(json!({"Action": {"LoadConfigFile": {"path": null}}}))?;
        // the stream starts with the state of the last load
        let mut loads = 0;
        while loads < 2 {
            if event(&mut events)?.get("ConfigLoaded").is_some() {
                loads += 1;
            }
        }
        Ok(())
    }

    fn send(&mut self, actions: &[Action]) -> io::Result<()> {
        let sets_width = actions.iter().any(|a| matches!(a, Action::SetWidth { .. }));
        let width = if sets_width { self.tiling_width()? } else { 0 };
        for a in actions {
            let requests = match a {
                Action::Columns => Vec::new(), // niri always tiles in scrolling columns
                Action::ShowDesktop => {
                    let workspaces: Vec<Workspace> =
                        serde_json::from_value(self.get("Workspaces")?)?;
                    show_desktop(&self.windows()?, &workspaces)?
                }
                _ => vec![action(a, &self.offsets, width)?],
            };
            for request in requests {
                self.request(request)?;
            }
        }
        Ok(())
    }

    /// Those on the stash: `ShowDesktop` alone would hide the others instead.
    fn show_hidden(&mut self) -> io::Result<()> {
        let workspaces: Vec<Workspace> = serde_json::from_value(self.get("Workspaces")?)?;
        for request in bring_back(&self.windows()?, &workspaces)? {
            self.request(request)?;
        }
        Ok(())
    }

    /// The first call answers at once: the list to start from.
    fn next_windows(&mut self) -> io::Result<Vec<Window>> {
        if self.listed {
            let events = self
                .events
                .as_mut()
                .ok_or_else(|| io::Error::other("not watching"))?;
            while !changes_windows(&event(events)?) {}
        }
        self.listed = true;
        self.windows()
    }
}

/// Where each window sits inside its tile (its border), by id.
type Offsets = HashMap<String, (f64, f64)>;

/// The windows, and their offsets.
fn windows_from(windows: Value) -> io::Result<(Vec<Window>, Offsets)> {
    let windows: Vec<NiriWindow> = serde_json::from_value(windows)?;
    let mut offsets = HashMap::new();
    let windows = windows.into_iter().map(|n| {
        let id = n.id.to_string();
        let l = n.layout;
        let (x, y) = l.tile_pos_in_workspace_view.unwrap_or_default();
        let (dx, dy) = l.window_offset_in_tile;
        let (column, row) = l.pos_in_scrolling_layout.unwrap_or_default();
        offsets.insert(id.clone(), (dx, dy));
        Window {
            id,
            x: (x + dx).round() as i32,
            y: (y + dy).round() as i32,
            w: l.window_size.0,
            h: l.window_size.1,
            floating: n.is_floating,
            workspace: n.workspace_id.map(|w| w.to_string()).unwrap_or_default(),
            app_id: n.app_id.unwrap_or_default(),
            title: n.title.unwrap_or_default(),
            column: column - 1,
            row: row - 1,
            ..Window::default()
        }
    });
    let windows = windows.collect();
    Ok((windows, offsets))
}

/// niri's positions are local to the screen: it sits at 0, 0.
fn screen_of(output: &Value) -> Screen {
    let size = |key: &str| output["logical"][key].as_i64().unwrap_or_default() as i32;
    Screen {
        x: 0,
        y: 0,
        w: size("width"),
        h: size("height"),
    }
}

fn frame_of(output: &Value) -> Duration {
    let mode = output["current_mode"].as_u64().unwrap_or_default() as usize;
    let millihertz = output["modes"][mode]["refresh_rate"]
        .as_f64()
        .unwrap_or(60_000.0);
    Duration::from_secs_f64(1.0 / (millihertz / 1000.0).clamp(30.0, 500.0))
}

/// Whether an event can mean a window came, went or floated.
fn changes_windows(event: &Value) -> bool {
    ["WindowOpenedOrChanged", "WindowClosed", "WindowsChanged"]
        .iter()
        .any(|name| event.get(name).is_some())
}

/// niri's id of a window, a number: a missing one would mean the focused window.
fn id(window: &str) -> io::Result<u64> {
    window.parse().map_err(io::Error::other)
}

/// The request for one action, but `Columns` and `ShowDesktop`; `width` is
/// the tiling width. A `ResizeBy` changes one side only, as `logic::resize`
/// gives it.
fn action(action: &Action, offsets: &Offsets, width: i32) -> io::Result<Value> {
    let named = |d: &Dir, column: &str, window: &str| {
        let (name, side) = match d {
            Dir::Left => (column, "Left"),
            Dir::Right => (column, "Right"),
            Dir::Up => (window, "Up"),
            Dir::Down => (window, "Down"),
        };
        json!({ format!("{name}{side}"): {} })
    };
    let request = match action {
        Action::MoveBy { window, dx, dy } => json!({"MoveFloatingWindow": {
            "id": id(window)?, "x": {"AdjustFixed": dx}, "y": {"AdjustFixed": dy}}}),
        // niri places the tile: the window sits inside it, past the border
        Action::MoveTo { window, x, y } => {
            let (dx, dy) = offsets.get(window).copied().unwrap_or_default();
            json!({"MoveFloatingWindow": {"id": id(window)?,
                "x": {"SetFixed": f64::from(*x) - dx}, "y": {"SetFixed": f64::from(*y) - dy}}})
        }
        Action::ResizeBy { dw, dh } => {
            let (name, change) = if *dw != 0 {
                ("SetWindowWidth", dw)
            } else {
                ("SetWindowHeight", dh)
            };
            json!({ name: {"id": null, "change": {"AdjustFixed": change}} })
        }
        Action::Focus { window } => json!({"FocusWindow": {"id": id(window)?}}),
        Action::FocusDir { dir } => named(dir, "FocusColumn", "FocusWindow"),
        Action::MoveTiled { dir } => named(dir, "MoveColumn", "MoveWindow"),
        Action::ToggleFloating { window } => json!({"ToggleWindowFloating": {"id": id(window)?}}),
        Action::ColumnMoveToLast => json!({"MoveColumnToLast": {"focus": true}}),
        Action::ConsumeLeft => json!({"ConsumeOrExpelWindowLeft": {"id": null}}),
        Action::SetWidth { fraction } => json!({"SetColumnWidth": {"change": {
            "SetFixed": (fraction * f64::from(width)).round() as i32}}}),
        Action::Columns | Action::ShowDesktop => unreachable!("`send` handles {action:?}"),
    };
    Ok(json!({ "Action": request }))
}

/// Hides the floating windows of the focused workspace on the stash, or
/// brings back those on it. The stash is the empty workspace niri keeps on
/// the screen, named while it holds them: nothing to remember, and a stash
/// left by a killed daemon is found by its name.
fn show_desktop(windows: &[Window], workspaces: &[Workspace]) -> io::Result<Vec<Value>> {
    let mut requests = bring_back(windows, workspaces)?;
    if !requests.is_empty() {
        return Ok(requests);
    }
    let active = focused(workspaces)?;
    for window in on(windows, active.id).filter(|w| w.floating) {
        requests.push(moved_to(window, json!({ "Name": STASH }))?);
    }
    let stash = workspaces.iter().any(|w| w.name.as_deref() == Some(STASH));
    if !stash && !requests.is_empty() {
        let empty = workspaces
            .iter()
            .filter(|w| w.id != active.id && w.output == active.output && w.name.is_none())
            .find(|w| on(windows, w.id).next().is_none())
            .ok_or_else(|| io::Error::other("no empty workspace"))?;
        let name =
            json!({"Action": {"SetWorkspaceName": {"name": STASH, "workspace": {"Id": empty.id}}}});
        requests.insert(0, name);
    }
    Ok(requests)
}

/// The windows on the stash back to the focused workspace, and the stash
/// unnamed; nothing when there are none.
fn bring_back(windows: &[Window], workspaces: &[Workspace]) -> io::Result<Vec<Value>> {
    let active = focused(workspaces)?;
    let Some(stash) = workspaces.iter().find(|w| w.name.as_deref() == Some(STASH)) else {
        return Ok(Vec::new());
    };
    let mut requests = on(windows, stash.id)
        .map(|w| moved_to(w, json!({"Id": active.id})))
        .collect::<io::Result<Vec<_>>>()?;
    if !requests.is_empty() {
        requests.push(json!({"Action": {"UnsetWorkspaceName": {"reference": {"Name": STASH}}}}));
    }
    Ok(requests)
}

fn focused(workspaces: &[Workspace]) -> io::Result<&Workspace> {
    workspaces
        .iter()
        .find(|w| w.is_focused)
        .ok_or_else(|| io::Error::other("no focused workspace"))
}

fn on(windows: &[Window], workspace: u64) -> impl Iterator<Item = &Window> {
    let workspace = workspace.to_string();
    windows.iter().filter(move |w| w.workspace == workspace)
}

fn moved_to(window: &Window, reference: Value) -> io::Result<Value> {
    Ok(json!({"Action": {"MoveWindowToWorkspace": {
        "window_id": id(&window.id)?, "reference": reference, "focus": false}}}))
}

/// The file the daemon turns niri's animations off in, included at the end
/// of the one the module writes.
fn animations_file() -> PathBuf {
    config::dir().join("niri/infinite-desktop-animations.kdl")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logic::{Dir, Screen};
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn windows_come_from_niri() {
        let layout = |pos: Value, column: Value, offset| {
            json!({"pos_in_scrolling_layout": column, "tile_size": [508.0, 708.0],
                   "window_size": [500, 700], "tile_pos_in_workspace_view": pos,
                   "window_offset_in_tile": [offset, offset]})
        };
        let windows = json!([
            {"id": 7, "title": "k1", "app_id": "kitty", "pid": 1, "workspace_id": 3,
             "is_focused": false, "is_floating": true, "is_urgent": false,
             "layout": layout(json!([-3000.25, 100.75]), Value::Null, 4.0), "focus_timestamp": null},
            {"id": 8, "title": "k2", "app_id": "kitty", "pid": 2, "workspace_id": 3,
             "is_focused": true, "is_floating": false, "is_urgent": false,
             "layout": layout(json!([643.0, 16.0]), json!([2, 1]), 0.0), "focus_timestamp": null},
            {"id": 9, "title": null, "app_id": null, "pid": null, "workspace_id": null,
             "is_focused": false, "is_floating": false, "is_urgent": false,
             "layout": layout(Value::Null, Value::Null, 0.0), "focus_timestamp": null}
        ]);
        let (windows, offsets) = windows_from(windows).unwrap();
        let w = &windows[0];
        assert_eq!(
            (w.x, w.y, w.w, w.h, w.floating),
            (-2996, 105, 500, 700, true)
        );
        assert_eq!(
            (w.id.as_str(), w.workspace.as_str(), w.app_id.as_str()),
            ("7", "3", "kitty")
        );
        assert_eq!(w.column, -1);
        assert_eq!(offsets["7"], (4.0, 4.0));
        assert_eq!(
            (windows[1].column, windows[1].row, windows[1].floating),
            (1, 0, false)
        );
        let w = &windows[2];
        assert_eq!(
            (w.x, w.y, w.workspace.as_str(), w.title.as_str()),
            (0, 0, "", "")
        );
        assert_eq!((w.column, w.row), (-1, -1));
    }

    #[test]
    fn screen_is_local_to_the_output() {
        let output = json!({"name": "DP-2", "modes": [
                {"width": 1920, "height": 1080, "refresh_rate": 60000, "is_preferred": true},
                {"width": 2560, "height": 1440, "refresh_rate": 279961, "is_preferred": false}
            ], "current_mode": 1,
            "logical": {"x": 2560, "y": 0, "width": 1280, "height": 720, "scale": 2.0,
                        "transform": "Normal"}});
        assert_eq!(
            screen_of(&output),
            Screen {
                x: 0,
                y: 0,
                w: 1280,
                h: 720
            }
        );
        assert_eq!(frame_of(&output).as_micros(), 3571);
    }

    #[test]
    fn window_events_ask_for_the_list_again() {
        for event in [
            json!({"WindowOpenedOrChanged": {"window": {}}}),
            json!({"WindowClosed": {"id": 7}}),
            json!({"WindowsChanged": {"windows": []}}),
        ] {
            assert!(changes_windows(&event), "{event}");
        }
        for event in [
            json!({"WindowLayoutsChanged": {"changes": []}}),
            json!({"WindowFocusChanged": {"id": 7}}),
            json!({"WorkspacesChanged": {"workspaces": []}}),
        ] {
            assert!(!changes_windows(&event), "{event}");
        }
    }

    #[test]
    fn actions_become_niri_requests() {
        let offsets = HashMap::from([("7".to_string(), (4.0, 4.0))]);
        let id = || "7".to_string();
        let cases = [
            (
                Action::MoveBy {
                    window: id(),
                    dx: -30,
                    dy: 5,
                },
                json!({"MoveFloatingWindow": {"id": 7, "x": {"AdjustFixed": -30}, "y": {"AdjustFixed": 5}}}),
            ),
            (
                Action::MoveTo {
                    window: id(),
                    x: 100,
                    y: -2000,
                },
                json!({"MoveFloatingWindow": {"id": 7, "x": {"SetFixed": 96.0}, "y": {"SetFixed": -2004.0}}}),
            ),
            (
                Action::ResizeBy { dw: 90, dh: 0 },
                json!({"SetWindowWidth": {"id": null, "change": {"AdjustFixed": 90}}}),
            ),
            (
                Action::ResizeBy { dw: 0, dh: -40 },
                json!({"SetWindowHeight": {"id": null, "change": {"AdjustFixed": -40}}}),
            ),
            (
                Action::Focus { window: id() },
                json!({"FocusWindow": {"id": 7}}),
            ),
            (
                Action::FocusDir { dir: Dir::Left },
                json!({"FocusColumnLeft": {}}),
            ),
            (
                Action::FocusDir { dir: Dir::Right },
                json!({"FocusColumnRight": {}}),
            ),
            (
                Action::FocusDir { dir: Dir::Up },
                json!({"FocusWindowUp": {}}),
            ),
            (
                Action::FocusDir { dir: Dir::Down },
                json!({"FocusWindowDown": {}}),
            ),
            (
                Action::MoveTiled { dir: Dir::Left },
                json!({"MoveColumnLeft": {}}),
            ),
            (
                Action::MoveTiled { dir: Dir::Right },
                json!({"MoveColumnRight": {}}),
            ),
            (
                Action::MoveTiled { dir: Dir::Up },
                json!({"MoveWindowUp": {}}),
            ),
            (
                Action::MoveTiled { dir: Dir::Down },
                json!({"MoveWindowDown": {}}),
            ),
            (
                Action::ToggleFloating { window: id() },
                json!({"ToggleWindowFloating": {"id": 7}}),
            ),
            (
                Action::ColumnMoveToLast,
                json!({"MoveColumnToLast": {"focus": true}}),
            ),
            (
                Action::ConsumeLeft,
                json!({"ConsumeOrExpelWindowLeft": {"id": null}}),
            ),
            (
                Action::SetWidth { fraction: 0.5 },
                json!({"SetColumnWidth": {"change": {"SetFixed": 1280}}}),
            ),
        ];
        for (a, expected) in cases {
            assert_eq!(
                action(&a, &offsets, 2560).unwrap(),
                json!({"Action": expected}),
                "{a:?}"
            );
        }
        assert!(action(&Action::Focus { window: "x".into() }, &offsets, 0).is_err());
    }

    fn workspace(id: u64, name: Option<&str>, output: &str, focused: bool) -> Workspace {
        Workspace {
            id,
            name: name.map(String::from),
            output: Some(output.into()),
            is_focused: focused,
        }
    }

    fn on(id: &str, workspace: &str, floating: bool) -> Window {
        Window {
            id: id.into(),
            workspace: workspace.into(),
            floating,
            ..Window::default()
        }
    }

    fn moved(id: u64, to: Value) -> Value {
        json!({"Action": {"MoveWindowToWorkspace": {"window_id": id, "reference": to, "focus": false}}})
    }

    #[test]
    fn show_desktop_hides_into_the_empty_workspace() {
        let workspaces = [
            workspace(1, None, "DP-1", true),
            workspace(9, None, "DP-2", false),
            workspace(2, None, "DP-1", false),
        ];
        let windows = [on("4", "1", true), on("5", "1", false), on("6", "1", true)];
        assert_eq!(
            show_desktop(&windows, &workspaces).unwrap(),
            [
                json!({"Action": {"SetWorkspaceName": {"name": "infinite-desktop", "workspace": {"Id": 2}}}}),
                moved(4, json!({"Name": "infinite-desktop"})),
                moved(6, json!({"Name": "infinite-desktop"})),
            ]
        );
        // nothing floats: no workspace is named
        assert_eq!(
            show_desktop(&windows[1..2], &workspaces).unwrap(),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn show_desktop_brings_them_back() {
        let workspaces = [
            workspace(1, None, "DP-1", true),
            workspace(2, Some("infinite-desktop"), "DP-1", false),
        ];
        let windows = [on("4", "2", true), on("5", "1", true), on("6", "2", true)];
        assert_eq!(
            show_desktop(&windows, &workspaces).unwrap(),
            [
                moved(4, json!({"Id": 1})),
                moved(6, json!({"Id": 1})),
                json!({"Action": {"UnsetWorkspaceName": {"reference": {"Name": "infinite-desktop"}}}}),
            ]
        );
    }

    #[test]
    fn bring_back_only_empties_a_stash() {
        let workspaces = [
            workspace(1, None, "DP-1", true),
            workspace(2, Some("infinite-desktop"), "DP-1", false),
        ];
        let windows = [on("4", "2", true), on("5", "1", true)];
        assert_eq!(
            bring_back(&windows, &workspaces).unwrap(),
            [
                moved(4, json!({"Id": 1})),
                json!({"Action": {"UnsetWorkspaceName": {"reference": {"Name": "infinite-desktop"}}}}),
            ]
        );
        // an empty stash, or none: the floating windows stay
        let none = Vec::<Value>::new();
        assert_eq!(bring_back(&windows[1..], &workspaces).unwrap(), none);
        assert_eq!(bring_back(&windows, &workspaces[..1]).unwrap(), none);
    }

    #[test]
    fn show_desktop_finds_a_stash_left_behind() {
        let workspaces = [
            workspace(3, Some("infinite-desktop"), "DP-1", false),
            workspace(1, None, "DP-1", true),
            workspace(2, None, "DP-1", false),
        ];
        let windows = [on("4", "1", true)];
        assert_eq!(
            show_desktop(&windows, &workspaces).unwrap(),
            [moved(4, json!({"Name": "infinite-desktop"}))]
        );
    }

    #[test]
    fn animations_go_in_the_daemons_own_file() {
        let (config, home) = (env::var_os("XDG_CONFIG_HOME"), env::var_os("HOME"));
        env::set_var("XDG_CONFIG_HOME", "/x");
        let with = animations_file();
        env::remove_var("XDG_CONFIG_HOME");
        env::set_var("HOME", "/home/u");
        let without = animations_file();
        for (key, value) in [("XDG_CONFIG_HOME", config), ("HOME", home)] {
            match value {
                Some(v) => env::set_var(key, v),
                None => env::remove_var(key),
            }
        }
        assert_eq!(with, Path::new("/x/niri/infinite-desktop-animations.kdl"));
        assert_eq!(
            without,
            Path::new("/home/u/.config/niri/infinite-desktop-animations.kdl")
        );
    }

    #[test]
    fn errors_from_niri_are_errors() {
        let error = answer(r#"{"Err":"no window"}"#).unwrap_err();
        assert_eq!(error.to_string(), "no window");
        assert_eq!(answer(r#"{"Ok":"Handled"}"#).unwrap(), json!("Handled"));
    }
}
