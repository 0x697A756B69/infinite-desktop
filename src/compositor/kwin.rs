//! KWin (6.8), through its script (kwin/) and `infinite-desktop kwin-bridge`:
//! a line of JSON for each request over the bridge's socket, a line back for
//! each, several per connection; a `watch` connection then gets the windows
//! at each change. Windows go by KWin's internal id.
//!
//! KWin tiles windows into the tiles of its layout (Meta+T): a canvas window
//! goes to the tile with the fewest windows. Its virtual desktops are global.
//! It lets no client capture a window: the script draws the zoomed-out view.

use super::{Animation, Compositor, ZoomView};
use crate::kwin_bridge::SOCKET;
use crate::logic::{Action, Dir, Screen, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// Longer than the bridge waits for the script.
const TIMEOUT: Duration = Duration::from_secs(5);

pub struct Conn {
    events: Option<BufReader<UnixStream>>, // on a `watch` connection
    listed: Option<Vec<Shape>>,            // what `next_windows` last gave
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
struct View {
    id: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    app_id: String,
    title: String,
    workspace: String,
    omnipresent: bool,
    parent: String,
    floating: bool,
    fullscreen: bool,
    minimized: bool,
    focused: bool,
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
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    usable: Area,
    focused: bool,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Area {
    w: i32,
}

impl Conn {
    /// Whether KWin is the compositor in use.
    pub fn running() -> bool {
        env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d == "KDE"))
    }

    fn connect() -> io::Result<UnixStream> {
        let socket = UnixStream::connect(super::runtime_path(SOCKET)?)?;
        socket.set_read_timeout(Some(TIMEOUT))?;
        Ok(socket)
    }

    pub fn open() -> io::Result<Conn> {
        Ok(Conn {
            events: None,
            listed: None,
        })
    }

    pub fn watch() -> io::Result<Conn> {
        let mut socket = Conn::connect()?;
        socket.set_read_timeout(None)?; // changes come when they come
        socket.write_all(b"watch\n")?;
        let mut conn = Conn::open()?;
        conn.events = Some(BufReader::new(socket));
        Ok(conn)
    }

    fn state(&self) -> io::Result<State> {
        Ok(serde_json::from_value(
            ask(&[json!({"op": "state"})])?.remove(0),
        )?)
    }

    fn read(&self) -> io::Result<(Vec<View>, State)> {
        let mut replies = ask(&[json!({"op": "windows"}), json!({"op": "state"})])?.into_iter();
        let views = serde_json::from_value(replies.next().unwrap_or_default())?;
        let state = serde_json::from_value(replies.next().unwrap_or_default())?;
        Ok((views, state))
    }

    fn output(&self) -> io::Result<Output> {
        self.state()?
            .outputs
            .into_iter()
            .reduce(|first, o| if o.focused { o } else { first })
            .ok_or_else(|| io::Error::other("no output"))
    }
}

impl Compositor for Conn {
    fn windows(&mut self) -> io::Result<Vec<Window>> {
        let (views, state) = self.read()?;
        Ok(windows_from(&views, &state.workspace))
    }

    fn focused_window(&mut self) -> io::Result<Option<Window>> {
        let (views, state) = self.read()?;
        let focused = views.iter().find(|v| v.focused).map(|v| v.id.clone());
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

    /// KWin's script does not tell the refresh rate.
    fn frame(&mut self) -> io::Result<Duration> {
        Ok(Duration::from_secs_f64(1.0 / 60.0))
    }

    /// The width of the screen less its panels: KWin's tiles are no columns.
    fn tiling_width(&mut self) -> io::Result<i32> {
        Ok(self.output()?.usable.w)
    }

    /// A script's moves are not animated.
    fn animate(&mut self, _animation: Animation, _on: bool) -> io::Result<()> {
        Ok(())
    }

    fn send(&mut self, actions: &[Action]) -> io::Result<()> {
        let views = if actions.iter().any(needs_views) {
            self.read()?.0
        } else {
            Vec::new()
        };
        ask(&requests(actions, &views)).map(drop)
    }

    /// KWin gives a window leaving its tile the size it had before, which
    /// may not be the one of the canvas.
    fn restore_sizes(&mut self, sizes: &[(String, i32, i32)]) -> io::Result<()> {
        let requests: Vec<Value> = sizes
            .iter()
            .map(|(id, w, h)| json!({"op": "size", "id": id, "w": w, "h": h}))
            .collect();
        ask(&requests).map(drop)
    }

    /// The first call answers at once: the list to start from.
    fn next_windows(&mut self) -> io::Result<Vec<Window>> {
        loop {
            let events = self
                .events
                .as_mut()
                .ok_or_else(|| io::Error::other("not watching"))?;
            let Some(line) = read_line(events)? else {
                return Err(io::Error::other("the KWin bridge closed the watch"));
            };
            let views: Vec<View> = serde_json::from_str(&line)?;
            let shape: Vec<Shape> = views.iter().map(shape).collect();
            if self.listed.as_ref() == Some(&shape) {
                continue;
            }
            self.listed = Some(shape);
            let workspace = self.state()?.workspace;
            return Ok(windows_from(&views, &workspace));
        }
    }

    /// The view the script draws.
    fn zoom_view(&mut self, _screen: Screen) -> io::Result<Box<dyn ZoomView>> {
        Ok(Box::new(Zoom { ids: Vec::new() }))
    }
}

/// The zoomed-out view, drawn by the script over the active screen: it shows
/// any window, on screen or not, and covers the real ones with the wallpaper.
struct Zoom {
    ids: Vec<String>, // from the bottom up
}

impl ZoomView for Zoom {
    fn freeze(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn capture(&mut self, windows: &[Window]) -> io::Result<()> {
        self.ids = windows.iter().map(|w| w.id.clone()).collect();
        Ok(())
    }

    fn show(&mut self) -> io::Result<()> {
        ask(&[json!({"op": "zoom", "ids": self.ids})]).map(drop)
    }

    fn frame(&mut self, scale: f64, dx: i32, dy: i32) -> io::Result<()> {
        ask(&[json!({"op": "frame", "scale": scale, "dx": dx, "dy": dy})]).map(drop)
    }

    /// The real windows have moved by then: the script did that first.
    fn settle(&mut self) -> io::Result<()> {
        ask(&[json!({"op": "unzoom"})]).map(drop)
    }
}

/// Sends them all on one connection, reads a reply for each; the first
/// reply with an `error` is the error.
fn ask(requests: &[Value]) -> io::Result<Vec<Value>> {
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let mut socket = Conn::connect()?;
    let lines: String = requests.iter().map(|r| format!("{r}\n")).collect();
    socket.write_all(lines.as_bytes())?;
    let mut replies = BufReader::new(socket);
    let mut values = Vec::new();
    let mut first = Ok(());
    for request in requests {
        let Some(line) = read_line(&mut replies)? else {
            return Err(io::Error::other("the KWin bridge closed the socket"));
        };
        let reply: Value = serde_json::from_str(&line)?;
        if let (Some(e), true) = (reply["error"].as_str(), first.is_ok()) {
            first = Err(io::Error::other(format!("kwin: {e}: {request}")));
        }
        values.push(reply);
    }
    first.map(|()| values)
}

/// A line, bytes that are not UTF-8 replaced; None at the end.
fn read_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    if reader.read_until(b'\n', &mut bytes)? == 0 {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn windows_from(views: &[View], workspace: &str) -> Vec<Window> {
    views
        .iter()
        .map(|v| Window {
            id: v.id.clone(),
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
            parent: v.parent.clone(),
            fullscreen: v.fullscreen,
            minimized: v.minimized,
        })
        .collect()
}

fn shape(v: &View) -> Shape {
    (
        v.id.clone(),
        v.floating,
        v.fullscreen,
        v.minimized,
        v.workspace.clone(),
    )
}

/// Whether it needs the windows: those that go by the focused one.
fn needs_views(a: &Action) -> bool {
    matches!(
        a,
        Action::FocusDir { .. } | Action::MoveTiled { .. } | Action::ToggleFloating { .. }
    )
}

/// The requests for them; KWin's tiles have no columns and the zoomed-out
/// view covers the windows: those actions do nothing.
fn requests(actions: &[Action], views: &[View]) -> Vec<Value> {
    let focused = views.iter().find(|v| v.focused);
    let mut requests = Vec::new();
    for a in actions {
        match a {
            Action::MoveBy { window, dx, dy } => {
                requests.push(json!({"op": "moveby", "id": window, "dx": dx, "dy": dy}));
            }
            Action::MoveTo { window, x, y } => {
                requests.push(json!({"op": "move", "id": window, "x": x, "y": y}));
            }
            Action::ResizeBy { dw, dh } => {
                requests.push(json!({"op": "resizeby", "dw": dw, "dh": dh}));
            }
            Action::Focus { window } => requests.push(json!({"op": "focus", "id": window})),
            Action::FocusDir { dir } => {
                if let Some(next) = focused.and_then(|f| neighbour(views, f, *dir)) {
                    requests.push(json!({"op": "focus", "id": next.id}));
                }
            }
            Action::MoveTiled { dir } => {
                let tiled = focused.filter(|f| !f.floating);
                if let Some((f, n)) = tiled.and_then(|f| Some((f, neighbour(views, f, *dir)?))) {
                    requests.push(json!({"op": "swap", "a": f.id, "b": n.id}));
                }
            }
            Action::ToggleFloating { window } => {
                let floating = views
                    .iter()
                    .find(|v| &v.id == window)
                    .is_some_and(|v| v.floating);
                let op = if floating { "tile" } else { "float" };
                requests.push(json!({"op": op, "id": window}));
            }
            Action::Columns
            | Action::ColumnMoveToLast
            | Action::ConsumeLeft
            | Action::SetWidth { .. }
            | Action::ShowDesktop => {}
        }
    }
    requests
}

fn center(v: &View) -> (i32, i32) {
    (v.x + v.w / 2, v.y + v.h / 2)
}

/// The nearest tiled window of its workspace that way, the ones in line
/// with it first.
fn neighbour<'a>(views: &'a [View], from: &View, dir: Dir) -> Option<&'a View> {
    let (fx, fy) = center(from);
    views
        .iter()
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
        .min_by_key(|(score, v)| (*score, &v.id))
        .map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: &str, x: i32, y: i32, floating: bool) -> View {
        View {
            id: id.into(),
            x,
            y,
            w: 100,
            h: 100,
            workspace: "1".into(),
            floating,
            ..View::default()
        }
    }

    #[test]
    fn toggle_tiles_a_floating_window_and_floats_a_tiled_one() {
        let views = [view("a", 0, 0, true), view("b", 0, 0, false)];
        let actions = [
            Action::ToggleFloating { window: "a".into() },
            Action::ToggleFloating { window: "b".into() },
        ];
        let r = requests(&actions, &views);
        let ops: Vec<&str> = r.iter().map(|r| r["op"].as_str().unwrap()).collect();
        assert_eq!(ops, ["tile", "float"]);
    }

    #[test]
    fn move_tiled_swaps_with_the_neighbour_that_way() {
        let mut f = view("f", 0, 0, false);
        f.focused = true;
        let views = [f, view("r", 500, 0, false), view("l", -500, 0, true)];
        let r = requests(&[Action::MoveTiled { dir: Dir::Right }], &views);
        assert_eq!(r, [json!({"op": "swap", "a": "f", "b": "r"})]);
        // the floating one on the left is no tile to swap with
        assert!(requests(&[Action::MoveTiled { dir: Dir::Left }], &views).is_empty());
    }

    #[test]
    fn omnipresent_windows_are_on_the_active_workspace() {
        let mut v = view("a", 0, 0, true);
        v.omnipresent = true;
        v.workspace = String::new();
        assert_eq!(windows_from(&[v], "2")[0].workspace, "2");
    }
}
