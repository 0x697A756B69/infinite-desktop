//! sway (1.11 and later), over its i3 IPC on `$SWAYSOCK`: a header
//! (`i3-ipc`, length, type), then JSON; events on a second connection
//! after a `SUBSCRIBE`. Commands name windows by sway's `con_id`, the
//! daemon by the window's `ext_foreign_toplevel` identifier, as the
//! zoomed-out view does.
//!
//! sway tiles its own way, every column on the screen: the canvas's
//! columns become its columns, side by side, as wide as they were in
//! proportion.

use super::{Animation, Compositor};
use crate::logic::{Action, Dir, Screen, Window};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

/// The workspace the floating windows wait on while the zoomed-out view shows.
const STASH: &str = "infinite-desktop";
/// Where sway keeps the scratchpad: its windows count as minimized.
const SCRATCHPAD: &str = "__i3_scratch";
/// How far a window may end from the size it is given: it can round its
/// size, a terminal to its cells.
const SNAP: i32 = 32;

const RUN_COMMAND: u32 = 0;
const GET_WORKSPACES: u32 = 1;
const SUBSCRIBE: u32 = 2;
const GET_OUTPUTS: u32 = 3;
const GET_TREE: u32 = 4;

pub struct Conn {
    socket: UnixStream,
    events: Option<UnixStream>, // on a `watch` connection
    listed: bool,               // `next_windows` gave the first list
    cons: Cons,                 // for the commands
}

/// A window as sway knows it, by the daemon's id.
type Cons = HashMap<String, Con>;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Con {
    id: u64,
    dx: i32, // where the window sits inside the container: its border
    dy: i32,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Node {
    id: u64,
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    rect: Rect,
    window_rect: Rect,
    deco_rect: Rect, // the title bar, left out of `rect`
    focused: bool,
    fullscreen_mode: u8,
    app_id: Option<String>,
    window_properties: Option<Properties>,
    foreign_toplevel_identifier: Option<String>,
    nodes: Vec<Node>,
    floating_nodes: Vec<Node>,
}

#[derive(Deserialize, Default, Clone, Copy)]
#[serde(default)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Properties {
    class: Option<String>,
}

#[derive(Deserialize)]
struct Workspace {
    name: String,
    focused: bool,
    rect: Rect,
}

#[derive(Deserialize)]
struct Reply {
    success: bool,
    error: Option<String>,
}

impl Conn {
    /// Whether sway is the compositor in use.
    pub fn running() -> bool {
        env::var_os("SWAYSOCK").is_some()
    }

    fn connect() -> io::Result<UnixStream> {
        let path =
            env::var_os("SWAYSOCK").ok_or_else(|| io::Error::other("SWAYSOCK is not set"))?;
        UnixStream::connect(path)
    }

    pub fn open() -> io::Result<Conn> {
        Ok(Conn {
            socket: Conn::connect()?,
            events: None,
            listed: false,
            cons: HashMap::new(),
        })
    }

    pub fn watch() -> io::Result<Conn> {
        let mut conn = Conn::open()?;
        let mut events = Conn::connect()?;
        let reply = ask(&mut events, SUBSCRIBE, r#"["window"]"#)?;
        if reply["success"] != true {
            return Err(io::Error::other("sway refused the subscription"));
        }
        conn.events = Some(events);
        Ok(conn)
    }

    fn tree(&mut self) -> io::Result<Node> {
        Ok(serde_json::from_value(ask(
            &mut self.socket,
            GET_TREE,
            "",
        )?)?)
    }

    /// The tree once the windows' sizes have held for a few reads in a
    /// row, or after half a second.
    fn settled(&mut self) -> io::Result<Node> {
        let sizes = |tree: &Node| -> Vec<(i32, i32)> {
            windows_from(tree).0.iter().map(|w| (w.w, w.h)).collect()
        };
        let mut tree = self.tree()?;
        let mut held = 0;
        for _ in 0..25 {
            thread::sleep(Duration::from_millis(20));
            let next = self.tree()?;
            held = if sizes(&next) == sizes(&tree) {
                held + 1
            } else {
                0
            };
            tree = next;
            if held == 3 {
                break;
            }
        }
        Ok(tree)
    }

    fn workspaces(&mut self) -> io::Result<Vec<Workspace>> {
        Ok(serde_json::from_value(ask(
            &mut self.socket,
            GET_WORKSPACES,
            "",
        )?)?)
    }

    fn output(&mut self) -> io::Result<Value> {
        let outputs = ask(&mut self.socket, GET_OUTPUTS, "")?;
        outputs
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["focused"] == true)
            .cloned()
            .ok_or_else(|| io::Error::other("no focused output"))
    }

    /// Runs commands, `;` between them; the first failure is the error.
    fn run(&mut self, commands: &[String]) -> io::Result<()> {
        if commands.is_empty() {
            return Ok(());
        }
        let replies: Vec<Reply> =
            serde_json::from_value(ask(&mut self.socket, RUN_COMMAND, &commands.join("; "))?)?;
        match replies.into_iter().find(|r| !r.success) {
            Some(r) => Err(io::Error::other(r.error.unwrap_or_default())),
            None => Ok(()),
        }
    }
}

/// Sends one message, reads its reply.
fn ask(socket: &mut UnixStream, kind: u32, payload: &str) -> io::Result<Value> {
    socket.write_all(&message(kind, payload))?;
    Ok(serde_json::from_slice(&receive(socket)?.1)?)
}

fn message(kind: u32, payload: &str) -> Vec<u8> {
    let mut m = b"i3-ipc".to_vec();
    m.extend((payload.len() as u32).to_ne_bytes());
    m.extend(kind.to_ne_bytes());
    m.extend(payload.as_bytes());
    m
}

/// The type and payload of the next message.
fn receive(socket: &mut UnixStream) -> io::Result<(u32, Vec<u8>)> {
    let mut header = [0; 14];
    socket.read_exact(&mut header)?;
    if &header[..6] != b"i3-ipc" {
        return Err(io::Error::other("not a sway message"));
    }
    let len = u32::from_ne_bytes(header[6..10].try_into().unwrap());
    let kind = u32::from_ne_bytes(header[10..14].try_into().unwrap());
    let mut payload = vec![0; len as usize];
    socket.read_exact(&mut payload)?;
    Ok((kind, payload))
}

impl Compositor for Conn {
    fn windows(&mut self) -> io::Result<Vec<Window>> {
        let (windows, cons) = windows_from(&self.tree()?);
        self.cons = cons;
        Ok(windows)
    }

    fn focused_window(&mut self) -> io::Result<Option<Window>> {
        let tree = self.tree()?;
        let focused = focused_view(&tree).and_then(|f| f.foreign_toplevel_identifier.clone());
        let (windows, cons) = windows_from(&tree);
        self.cons = cons;
        Ok(windows
            .into_iter()
            .find(|w| Some(&w.id) == focused.as_ref()))
    }

    fn active_workspace(&mut self) -> io::Result<String> {
        Ok(focused(&self.workspaces()?)?.name.clone())
    }

    fn screen(&mut self) -> io::Result<Screen> {
        Ok(screen_of(&self.output()?))
    }

    fn frame(&mut self) -> io::Result<Duration> {
        Ok(frame_of(&self.output()?))
    }

    /// The focused workspace's width, bars left out: what `SetWidth`'s
    /// proportions are of.
    fn tiling_width(&mut self) -> io::Result<i32> {
        Ok(focused(&self.workspaces()?)?.rect.width)
    }

    fn animate(&mut self, _: Animation, _: bool) -> io::Result<()> {
        Ok(())
    }

    /// The commands go in one message, but those that need to see the tree
    /// as the ones before left it.
    fn send(&mut self, actions: &[Action]) -> io::Result<()> {
        if self.cons.is_empty() {
            self.windows()?;
        }
        let mut commands = Vec::new();
        for a in actions {
            if let Some(more) = command(a, &self.cons)? {
                commands.extend(more);
                continue;
            }
            self.run(&commands)?;
            let workspace = self.active_workspace()?;
            let tree = self.tree()?;
            let (windows, cons) = windows_from(&tree);
            self.cons = cons; // a window that floated got a title bar
            commands = match a {
                Action::ColumnMoveToLast => column_move_to_last(&tree),
                Action::ConsumeLeft => consume_left(&tree),
                _ => show_desktop(&windows, &self.cons, &workspace),
            };
        }
        self.run(&commands)?;
        // sway sizes a window that floats, which may answer late with the
        // size it had tiled: keep sway's
        let toggled: Vec<&String> = actions
            .iter()
            .filter_map(|a| match a {
                Action::ToggleFloating { window } => Some(window),
                _ => None,
            })
            .collect();
        if toggled.is_empty() {
            return Ok(());
        }
        let floated: Vec<(String, i32, i32)> = self
            .windows()?
            .into_iter()
            .filter(|w| w.floating && toggled.contains(&&w.id))
            .map(|w| (w.id, w.w, w.h))
            .collect();
        self.restore_sizes(&floated)
    }

    /// A window answers the size sway gives it as it floats when it gets
    /// round to it, and sway then takes that size: wait for the answers,
    /// size the windows, and again for those that answered late.
    fn restore_sizes(&mut self, sizes: &[(String, i32, i32)]) -> io::Result<()> {
        if sizes.is_empty() {
            return Ok(());
        }
        for _ in 0..3 {
            let tree = self.settled()?;
            let (windows, _) = windows_from(&tree);
            let off = |(window, w, h): &&(String, i32, i32)| {
                let now = windows.iter().find(|n| n.id == *window);
                now.is_some_and(|n| (n.w - w).abs() > SNAP || (n.h - h).abs() > SNAP)
            };
            let commands: Vec<String> = sizes
                .iter()
                .filter(off)
                .flat_map(|(window, w, h)| size_to(&tree, window, *w, *h))
                .collect();
            if commands.is_empty() {
                return Ok(());
            }
            self.run(&commands)?;
        }
        Ok(())
    }

    /// Those on the stash: `ShowDesktop` alone would hide the others instead.
    fn show_hidden(&mut self) -> io::Result<()> {
        let windows = self.windows()?;
        let workspace = self.active_workspace()?;
        let commands = bring_back(&windows, &self.cons, &workspace);
        self.run(&commands)
    }

    /// The first call answers at once: the list to start from.
    fn next_windows(&mut self) -> io::Result<Vec<Window>> {
        if self.listed {
            let events = self
                .events
                .as_mut()
                .ok_or_else(|| io::Error::other("not watching"))?;
            loop {
                let (_, payload) = receive(events)?;
                let event: Value = serde_json::from_slice(&payload)?;
                if changes_windows(&event) {
                    break;
                }
            }
        }
        self.listed = true;
        self.windows()
    }
}

/// The windows, and the containers they are in. Positions are in sway's
/// layout, the whole desktop: a window's is that of its content, past the
/// border and title bar.
fn windows_from(tree: &Node) -> (Vec<Window>, Cons) {
    let mut windows = Vec::new();
    let mut cons = HashMap::new();
    collect(tree, "", false, &mut windows, &mut cons);
    (windows, cons)
}

fn collect(
    node: &Node,
    workspace: &str,
    floating: bool,
    windows: &mut Vec<Window>,
    cons: &mut Cons,
) {
    let workspace = match node.kind.as_str() {
        "workspace" => node.name.as_deref().unwrap_or_default(),
        _ => workspace,
    };
    if let Some(id) = &node.foreign_toplevel_identifier {
        let (r, inner) = (node.rect, node.window_rect);
        let class = node
            .window_properties
            .as_ref()
            .and_then(|p| p.class.clone());
        windows.push(Window {
            id: id.clone(),
            x: r.x + inner.x,
            y: r.y + inner.y,
            w: inner.width,
            h: inner.height,
            floating,
            workspace: workspace.to_string(),
            app_id: node.app_id.clone().or(class).unwrap_or_default(),
            title: node.name.clone().unwrap_or_default(),
            fullscreen: node.fullscreen_mode != 0,
            minimized: workspace == SCRATCHPAD,
            ..Window::default()
        });
        let con = Con {
            id: node.id,
            dx: inner.x,
            dy: inner.y + node.deco_rect.height,
        };
        cons.insert(id.clone(), con);
    }
    for n in &node.nodes {
        collect(n, workspace, floating, windows, cons);
    }
    for n in &node.floating_nodes {
        collect(n, workspace, true, windows, cons);
    }
}

/// The focused window, when the focus is on one.
fn focused_view(node: &Node) -> Option<&Node> {
    if node.focused {
        return node.foreign_toplevel_identifier.is_some().then_some(node);
    }
    node.nodes
        .iter()
        .chain(&node.floating_nodes)
        .find_map(focused_view)
}

/// The output's place in the layout: the windows' positions are there too.
fn screen_of(output: &Value) -> Screen {
    let rect: Rect = serde_json::from_value(output["rect"].clone()).unwrap_or_default();
    Screen {
        x: rect.x,
        y: rect.y,
        w: rect.width,
        h: rect.height,
    }
}

/// sway gives the refresh rate in millihertz, 0 when it has none.
fn frame_of(output: &Value) -> Duration {
    let millihertz = output["current_mode"]["refresh"].as_f64().unwrap_or(0.0);
    let hertz = if millihertz > 0.0 {
        millihertz / 1000.0
    } else {
        60.0
    };
    Duration::from_secs_f64(1.0 / hertz.clamp(30.0, 500.0))
}

fn focused(workspaces: &[Workspace]) -> io::Result<&Workspace> {
    workspaces
        .iter()
        .find(|w| w.focused)
        .ok_or_else(|| io::Error::other("no focused workspace"))
}

/// Whether a window event can mean a window came, went or floated.
fn changes_windows(event: &Value) -> bool {
    ["new", "close", "floating", "move", "fullscreen_mode"]
        .contains(&event["change"].as_str().unwrap_or_default())
}

fn con(cons: &Cons, window: &str) -> io::Result<Con> {
    cons.get(window)
        .copied()
        .ok_or_else(|| io::Error::other(format!("sway has no window {window}")))
}

/// `move` commands by so many pixels, none for 0.
fn shift(dx: i32, dy: i32) -> Vec<String> {
    let moved = |d: i32, minus: &str, plus: &str| {
        let side = if d < 0 { minus } else { plus };
        (d != 0).then(|| format!("move {side} {} px", d.abs()))
    };
    [moved(dx, "left", "right"), moved(dy, "up", "down")]
        .into_iter()
        .flatten()
        .collect()
}

/// The commands for one action; none for those `send` reads the tree for.
fn command(action: &Action, cons: &Cons) -> io::Result<Option<Vec<String>>> {
    let dir = |d: &Dir| match d {
        Dir::Left => "left",
        Dir::Right => "right",
        Dir::Up => "up",
        Dir::Down => "down",
    };
    let on = |window: &str, commands: Vec<String>| -> io::Result<Vec<String>> {
        let id = con(cons, window)?.id;
        Ok(commands
            .into_iter()
            .map(|c| format!("[con_id={id}] {c}"))
            .collect())
    };
    let commands = match action {
        Action::MoveBy { window, dx, dy } => on(window, shift(*dx, *dy)),
        // sway places the container: the window sits inside it
        Action::MoveTo { window, x, y } => {
            let c = con(cons, window)?;
            let at = format!("move absolute position {} {}", x - c.dx, y - c.dy);
            on(window, vec![at])
        }
        // sway resizes a floating window about its centre: move it back
        Action::ResizeBy { dw, dh } => {
            let resized = |d: i32, side: &str| {
                let how = if d < 0 { "shrink" } else { "grow" };
                (d != 0).then(|| format!("resize {how} {side} {} px", d.abs()))
            };
            let mut commands: Vec<String> = [resized(*dw, "width"), resized(*dh, "height")]
                .into_iter()
                .flatten()
                .collect();
            commands.extend(shift(dw / 2, dh / 2));
            Ok(commands)
        }
        Action::Focus { window } => on(window, vec!["focus".into()]),
        Action::FocusDir { dir: d } => Ok(vec![format!("focus {}", dir(d))]),
        Action::MoveTiled { dir: d } => Ok(vec![format!("move {}", dir(d))]),
        Action::ToggleFloating { window } => on(window, vec!["floating toggle".into()]),
        Action::Columns => Ok(Vec::new()), // sway's own tiling
        Action::SetWidth { fraction } => Ok(vec![format!(
            "resize set width {} ppt",
            (fraction * 100.0).round() as i32
        )]),
        // `send` reads the tree for them
        Action::ColumnMoveToLast | Action::ConsumeLeft | Action::ShowDesktop => return Ok(None),
    }?;
    Ok(Some(commands))
}

/// The focused workspace, the column of the focused window and its place
/// among the workspace's columns.
fn focused_column(tree: &Node) -> Option<(&Node, usize)> {
    fn holds_focus(node: &Node) -> bool {
        node.focused || node.nodes.iter().any(holds_focus)
    }
    fn workspace(node: &Node) -> Option<&Node> {
        if node.kind == "workspace" {
            return holds_focus(node).then_some(node);
        }
        node.nodes.iter().find_map(workspace)
    }
    let workspace = workspace(tree)?;
    let column = workspace.nodes.iter().position(holds_focus)?;
    Some((workspace, column))
}

/// The focused window's column to the right of the others.
fn column_move_to_last(tree: &Node) -> Vec<String> {
    let Some((workspace, i)) = focused_column(tree) else {
        return Vec::new();
    };
    // a window moving right would go into a column it meets: swap instead
    let id = workspace.nodes[i].id;
    workspace.nodes[i + 1..]
        .iter()
        .map(|n| format!("[con_id={id}] swap container with con_id {}", n.id))
        .collect()
}

/// The window's size, its title bar and border added: sway sizes the
/// container, and forgets the size a window had floating once it tiles.
fn size_to(tree: &Node, window: &str, w: i32, h: i32) -> Vec<String> {
    fn find<'a>(node: &'a Node, window: &str) -> Option<&'a Node> {
        if node.foreign_toplevel_identifier.as_deref() == Some(window) {
            return Some(node);
        }
        let mut children = node.nodes.iter().chain(&node.floating_nodes);
        children.find_map(|n| find(n, window))
    }
    let Some(n) = find(tree, window) else {
        return Vec::new();
    };
    let (dw, dh) = (
        n.rect.width - n.window_rect.width,
        n.rect.height + n.deco_rect.height - n.window_rect.height,
    );
    vec![format!(
        "[con_id={}] resize set width {} px height {} px",
        n.id,
        w + dw,
        h + dh
    )]
}

/// The focused window, alone in its column, to the bottom of the column on
/// its left; that one is made a column first when it is a lone window.
fn consume_left(tree: &Node) -> Vec<String> {
    let Some((workspace, i)) = focused_column(tree) else {
        return Vec::new();
    };
    if i == 0 {
        return Vec::new();
    }
    let left = &workspace.nodes[i - 1];
    let mut commands = Vec::new();
    if left.foreign_toplevel_identifier.is_some() {
        commands.push(format!("[con_id={}] splitv", left.id));
    }
    commands.push(format!("[con_id={}] move left", workspace.nodes[i].id));
    commands
}

/// Hides the floating windows of `workspace` on the stash, or brings back
/// those on it. sway makes the stash when a window goes there and removes
/// it once empty: a stash left by a killed daemon is found by its name.
fn show_desktop(windows: &[Window], cons: &Cons, workspace: &str) -> Vec<String> {
    let back = bring_back(windows, cons, workspace);
    if !back.is_empty() {
        return back;
    }
    moved(
        windows,
        cons,
        |w| w.workspace == workspace && w.floating,
        STASH,
    )
}

fn bring_back(windows: &[Window], cons: &Cons, workspace: &str) -> Vec<String> {
    moved(windows, cons, |w| w.workspace == STASH, workspace)
}

fn moved(
    windows: &[Window],
    cons: &Cons,
    which: impl Fn(&Window) -> bool,
    to: &str,
) -> Vec<String> {
    let to = serde_json::to_string(to).unwrap_or_default();
    windows
        .iter()
        .filter(|w| which(w))
        .filter_map(|w| cons.get(&w.id))
        .map(|c| format!("[con_id={}] move container to workspace {to}", c.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> Node {
        serde_json::from_value(json!({
            "id": 1, "type": "root", "nodes": [{
                "id": 2, "type": "output", "nodes": [{
                    "id": 3, "type": "workspace", "name": "1",
                    "nodes": [
                        {"id": 5, "type": "con", "foreign_toplevel_identifier": "a",
                         "app_id": "foot", "name": "left",
                         "rect": {"x": 0, "y": 0, "width": 960, "height": 1080},
                         "window_rect": {"x": 2, "y": 2, "width": 956, "height": 1076}},
                        {"id": 10, "type": "con", "nodes": [
                            {"id": 6, "type": "con", "foreign_toplevel_identifier": "b",
                             "focused": true, "app_id": null,
                             "window_properties": {"class": "Firefox"},
                             "rect": {"x": 960, "y": 0, "width": 960, "height": 540},
                             "window_rect": {"x": 0, "y": 0, "width": 960, "height": 540}}]},
                        {"id": 11, "type": "con", "foreign_toplevel_identifier": "d",
                         "rect": {"x": 0, "y": 0, "width": 10, "height": 10}}
                    ],
                    "floating_nodes": [
                        {"id": 7, "type": "floating_con", "foreign_toplevel_identifier": "c",
                         "fullscreen_mode": 0,
                         "rect": {"x": -500, "y": 126, "width": 600, "height": 404},
                         "window_rect": {"x": 2, "y": 0, "width": 596, "height": 400},
                         "deco_rect": {"x": -500, "y": 100, "width": 600, "height": 26}}
                    ]
                }]
            }, {
                "id": 4, "type": "workspace", "name": "__i3_scratch",
                "floating_nodes": [{"id": 8, "type": "floating_con",
                                    "foreign_toplevel_identifier": "e"}]
            }]
        }))
        .unwrap()
    }

    #[test]
    fn windows_come_from_the_tree() {
        let (windows, cons) = windows_from(&tree());
        let c = windows.iter().find(|w| w.id == "c").unwrap();
        assert_eq!((c.x, c.y, c.w, c.h), (-498, 126, 596, 400));
        assert!(c.floating);
        assert_eq!(c.workspace, "1");
        let b = windows.iter().find(|w| w.id == "b").unwrap();
        assert_eq!((b.app_id.as_str(), b.floating), ("Firefox", false));
        let e = windows.iter().find(|w| w.id == "e").unwrap();
        assert!(e.minimized && e.floating);
        assert_eq!(
            cons["c"],
            Con {
                id: 7,
                dx: 2,
                dy: 26
            }
        );
        assert_eq!(windows.len(), 5);
    }

    #[test]
    fn focus_is_found() {
        assert_eq!(focused_view(&tree()).unwrap().id, 6);
    }

    #[test]
    fn messages_have_sways_header() {
        let m = message(RUN_COMMAND, "nop");
        assert_eq!(&m[..6], b"i3-ipc");
        assert_eq!(u32::from_ne_bytes(m[6..10].try_into().unwrap()), 3);
        assert_eq!(u32::from_ne_bytes(m[10..14].try_into().unwrap()), 0);
        assert_eq!(&m[14..], b"nop");
    }

    #[test]
    fn actions_become_commands() {
        let (_, cons) = windows_from(&tree());
        let c = |a: Action| command(&a, &cons).unwrap().unwrap();
        assert_eq!(
            c(Action::MoveBy {
                window: "c".into(),
                dx: -5,
                dy: 7
            }),
            ["[con_id=7] move left 5 px", "[con_id=7] move down 7 px"]
        );
        assert!(c(Action::MoveBy {
            window: "c".into(),
            dx: 0,
            dy: 0
        })
        .is_empty());
        assert_eq!(
            c(Action::MoveTo {
                window: "c".into(),
                x: 100,
                y: 50
            }),
            ["[con_id=7] move absolute position 98 24"]
        );
        assert_eq!(
            c(Action::ResizeBy { dw: -40, dh: 0 }),
            ["resize shrink width 40 px", "move left 20 px"]
        );
        assert_eq!(
            c(Action::Focus { window: "b".into() }),
            ["[con_id=6] focus"]
        );
        assert_eq!(c(Action::FocusDir { dir: Dir::Up }), ["focus up"]);
        assert_eq!(c(Action::MoveTiled { dir: Dir::Left }), ["move left"]);
        assert_eq!(
            c(Action::ToggleFloating { window: "a".into() }),
            ["[con_id=5] floating toggle"]
        );
        assert_eq!(
            c(Action::SetWidth { fraction: 0.4 }),
            ["resize set width 40 ppt"]
        );
        assert!(c(Action::Columns).is_empty());
        assert!(command(&Action::Focus { window: "z".into() }, &cons).is_err());
    }

    #[test]
    fn the_focused_column_goes_last() {
        assert_eq!(
            column_move_to_last(&tree()),
            ["[con_id=10] swap container with con_id 11"]
        );
    }

    #[test]
    fn consuming_makes_a_lone_window_a_column() {
        assert_eq!(
            consume_left(&tree()),
            ["[con_id=5] splitv", "[con_id=10] move left"]
        );
    }

    #[test]
    fn sizes_count_the_title_bar() {
        assert_eq!(
            size_to(&tree(), "c", 500, 300),
            ["[con_id=7] resize set width 504 px height 330 px"]
        );
        assert!(size_to(&tree(), "z", 500, 300).is_empty());
    }

    #[test]
    fn show_desktop_stashes_then_brings_back() {
        let (mut windows, cons) = windows_from(&tree());
        assert_eq!(
            show_desktop(&windows, &cons, "1"),
            [r#"[con_id=7] move container to workspace "infinite-desktop""#]
        );
        windows.iter_mut().find(|w| w.id == "c").unwrap().workspace = STASH.into();
        assert_eq!(
            show_desktop(&windows, &cons, "1"),
            [r#"[con_id=7] move container to workspace "1""#]
        );
    }

    #[test]
    fn window_events_ask_for_the_list_again() {
        assert!(changes_windows(&json!({"change": "new"})));
        assert!(changes_windows(&json!({"change": "floating"})));
        assert!(!changes_windows(&json!({"change": "focus"})));
        assert!(!changes_windows(&json!({"change": "title"})));
    }

    #[test]
    fn frame_falls_back_to_60_hz() {
        assert_eq!(
            frame_of(&json!({"current_mode": {"refresh": 0}})),
            Duration::from_secs_f64(1.0 / 60.0)
        );
        assert_eq!(
            frame_of(&json!({"current_mode": {"refresh": 144000}})),
            Duration::from_secs_f64(1.0 / 144.0)
        );
    }
}
