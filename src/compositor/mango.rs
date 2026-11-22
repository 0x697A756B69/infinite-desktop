//! mango (0.18 and later), over its IPC on `$MANGO_INSTANCE_SIGNATURE`: a
//! line of text, a line of JSON back, one request per connection; a
//! `watch` connection then sends a line at each change. Commands name
//! windows by mango's client id, the daemon by the window's
//! `ext_foreign_toplevel` identifier, as the zoomed-out view does.
//!
//! mango tiles its own way: the canvas's columns become the columns of its
//! scroller layout, as wide as they were in proportion. A workspace is a
//! tag of a monitor.

use super::{Animation, Compositor};
use crate::logic::{Action, Dir, Screen, Window};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// The tag the floating windows wait on while the zoomed-out view shows:
/// mango's special tag, out of sight until the user calls it.
const STASH: u32 = 0;
/// What mango leaves of a screen's width to its scroller columns, with its
/// default struts (20 on each side) and gap between windows (5).
const SCROLLER_MARGIN: i32 = 2 * 20 + 5;

pub struct Conn {
    events: Option<BufReader<UnixStream>>, // on a `watch` connection
    listed: Option<Vec<Shape>>,            // what `next_windows` last gave
    clients: Clients,                      // for the commands
    stale: bool,                           // the clients may have moved since they were read
}

/// A window as mango knows it, by the daemon's id.
type Clients = HashMap<String, Client>;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Client {
    id: u32,
    x: i32,
    y: i32,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Raw {
    id: u32,
    foreign_toplevel_id: String,
    title: String,
    appid: String,
    monitor: String,
    tags: Vec<u32>,
    is_focused: bool,
    is_fullscreen: bool,
    is_floating: bool,
    is_minimized: bool,
    is_scratchpad: bool,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// What a change to the windows that matters to the daemon changes.
type Shape = (String, bool, bool, bool, String, Vec<u32>);

#[derive(Deserialize, Default)]
#[serde(default)]
struct Monitor {
    name: String,
    active: bool,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    active_tags: Vec<u32>,
}

impl Conn {
    /// Whether mango is the compositor in use.
    pub fn running() -> bool {
        env::var_os("MANGO_INSTANCE_SIGNATURE").is_some()
    }

    fn connect() -> io::Result<UnixStream> {
        let path = env::var_os("MANGO_INSTANCE_SIGNATURE")
            .ok_or_else(|| io::Error::other("MANGO_INSTANCE_SIGNATURE is not set"))?;
        UnixStream::connect(path)
    }

    pub fn open() -> io::Result<Conn> {
        Ok(Conn {
            events: None,
            listed: None,
            clients: HashMap::new(),
            stale: true,
        })
    }

    pub fn watch() -> io::Result<Conn> {
        let mut socket = Conn::connect()?;
        socket.write_all(b"watch all-clients\n")?;
        let mut conn = Conn::open()?;
        conn.events = Some(BufReader::new(socket));
        Ok(conn)
    }

    /// Sends one request, reads its reply; a reply with an `error` is one.
    fn ask(&self, request: &str) -> io::Result<Value> {
        let mut socket = Conn::connect()?;
        socket.write_all(format!("{request}\n").as_bytes())?;
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line)?;
        let reply: Value = serde_json::from_str(&line)?;
        match reply["error"].as_str() {
            Some(e) => Err(io::Error::other(format!("mango: {e}: {request}"))),
            None => Ok(reply),
        }
    }

    fn clients(&self) -> io::Result<Vec<Raw>> {
        parse_clients(&self.ask("get all-clients")?)
    }

    fn monitors(&self) -> io::Result<Vec<Monitor>> {
        Ok(serde_json::from_value(
            self.ask("get all-monitors")?["monitors"].clone(),
        )?)
    }

    fn monitor(&self) -> io::Result<Monitor> {
        self.monitors()?
            .into_iter()
            .find(|m| m.active)
            .ok_or_else(|| io::Error::other("no active monitor"))
    }

    /// The windows the clients are, kept for the commands.
    fn adopt(&mut self, raw: &[Raw]) -> io::Result<Vec<Window>> {
        let (windows, clients) = windows_from(raw, &self.monitors()?);
        self.clients = clients;
        self.stale = false;
        Ok(windows)
    }

    /// Sends them all, the first error kept.
    fn run(&self, commands: &[String]) -> io::Result<()> {
        first_error(
            commands
                .iter()
                .map(|c| self.ask(&format!("dispatch {c}")).map(drop)),
        )
    }

    fn send_one(&mut self, a: &Action) -> io::Result<()> {
        // mango places a window that floats or tiles: read where
        if self.stale && matches!(a, Action::MoveTo { .. }) {
            self.windows()?;
        }
        let keeps = matches!(
            a,
            Action::MoveBy { .. }
                | Action::MoveTo { .. }
                | Action::ResizeBy { .. }
                | Action::Focus { .. }
        );
        let commands = match a {
            Action::ShowDesktop => {
                let windows = self.windows()?;
                let workspace = self.active_workspace()?;
                show_desktop(&windows, &self.clients, &workspace)
            }
            Action::ColumnMoveToLast => return self.column_move_to_last(),
            _ => command(a, &mut self.clients)?,
        };
        let done = self.run(&commands);
        self.stale |= !keeps;
        done
    }

    /// Swaps the focused window to the right until no column is past it.
    fn column_move_to_last(&mut self) -> io::Result<()> {
        for _ in 0..self.clients.len() {
            let raw = self.clients()?;
            let Some(focused) = raw.iter().find(|c| c.is_focused && !c.is_floating) else {
                return Ok(());
            };
            let past = raw.iter().any(|c| {
                !c.is_floating
                    && c.monitor == focused.monitor
                    && c.tags == focused.tags
                    && c.x > focused.x + focused.width / 2
            });
            if !past {
                return Ok(());
            }
            self.run(&[format!("exchange_client,right client,{}", focused.id)])?;
        }
        Ok(())
    }
}

impl Compositor for Conn {
    fn windows(&mut self) -> io::Result<Vec<Window>> {
        let raw = self.clients()?;
        self.adopt(&raw)
    }

    fn focused_window(&mut self) -> io::Result<Option<Window>> {
        let raw = self.clients()?;
        let focused = raw
            .iter()
            .find(|c| c.is_focused)
            .map(|c| c.foreign_toplevel_id.clone());
        let windows = self.adopt(&raw)?;
        Ok(windows
            .into_iter()
            .find(|w| Some(&w.id) == focused.as_ref()))
    }

    /// The first tag the active monitor shows.
    fn active_workspace(&mut self) -> io::Result<String> {
        Ok(shown(&self.monitor()?))
    }

    fn screen(&mut self) -> io::Result<Screen> {
        let m = self.monitor()?;
        Ok(Screen {
            x: m.x,
            y: m.y,
            w: m.width,
            h: m.height,
        })
    }

    /// mango does not tell the refresh rate.
    fn frame(&mut self) -> io::Result<Duration> {
        Ok(Duration::from_secs_f64(1.0 / 60.0))
    }

    /// What `set_proportion`'s proportions are of.
    fn tiling_width(&mut self) -> io::Result<i32> {
        Ok(self.monitor()?.width - SCROLLER_MARGIN)
    }

    /// Back on, to the value the user's config gives, mango's default
    /// without one.
    fn animate(&mut self, animation: Animation, on: bool) -> io::Result<()> {
        let (option, default) = match animation {
            Animation::Moves => ("animations", 1),
            Animation::Layers => ("layer_animations", 0),
        };
        let value = if on {
            configured(option).unwrap_or(default)
        } else {
            0
        };
        self.run(&[format!("setoption,{option},{value}")])
    }

    /// One request per command, all sent, the first error kept; those that
    /// need to see the windows as the ones before left them read them first.
    fn send(&mut self, actions: &[Action]) -> io::Result<()> {
        if self.clients.is_empty() {
            self.windows()?;
        }
        first_error(actions.iter().map(|a| self.send_one(a)))
    }

    /// mango centres a window that floats, its size its own: give back the
    /// one it had on the canvas.
    fn restore_sizes(&mut self, sizes: &[(String, i32, i32)]) -> io::Result<()> {
        let commands: Vec<String> = sizes
            .iter()
            .filter_map(|(window, w, h)| {
                let id = self.clients.get(window)?.id;
                Some(format!("resizewin,{w},{h} client,{id}"))
            })
            .collect();
        self.run(&commands)
    }

    /// Those on each monitor's stash: `ShowDesktop` alone would hide the
    /// others instead.
    fn show_hidden(&mut self) -> io::Result<()> {
        let windows = self.windows()?;
        let commands: Vec<String> = self
            .monitors()?
            .iter()
            .flat_map(|m| bring_back(&windows, &self.clients, &shown(m)))
            .collect();
        self.run(&commands)
    }

    /// The first call answers at once: the list to start from. mango sends
    /// the clients at each move too: wait for one that changes their shape.
    fn next_windows(&mut self) -> io::Result<Vec<Window>> {
        if self.listed.is_none() {
            let raw = self.clients()?;
            self.listed = Some(raw.iter().map(shape).collect());
            return self.adopt(&raw);
        }
        loop {
            let events = self
                .events
                .as_mut()
                .ok_or_else(|| io::Error::other("not watching"))?;
            let mut line = String::new();
            if events.read_line(&mut line)? == 0 {
                return Err(io::Error::other("mango closed the watch"));
            }
            let raw = parse_clients(&serde_json::from_str(&line)?)?;
            let shape: Vec<Shape> = raw.iter().map(shape).collect();
            if self.listed.as_ref() == Some(&shape) {
                continue;
            }
            self.listed = Some(shape);
            return self.adopt(&raw);
        }
    }
}

fn parse_clients(reply: &Value) -> io::Result<Vec<Raw>> {
    Ok(serde_json::from_value(reply["clients"].clone())?)
}

/// Goes through them all, keeps the first error.
fn first_error(results: impl Iterator<Item = io::Result<()>>) -> io::Result<()> {
    let mut first = Ok(());
    for r in results {
        if first.is_ok() {
            first = r;
        }
    }
    first
}

fn shape(c: &Raw) -> Shape {
    (
        c.foreign_toplevel_id.clone(),
        c.is_floating,
        c.is_fullscreen,
        c.is_minimized,
        c.monitor.clone(),
        c.tags.clone(),
    )
}

fn workspace(monitor: &str, tag: u32) -> String {
    format!("{monitor}:{tag}")
}

/// The workspace a monitor shows: its first tag.
fn shown(m: &Monitor) -> String {
    workspace(&m.name, m.active_tags.first().copied().unwrap_or(1))
}

/// The monitor and the tag of a workspace.
fn split(workspace: &str) -> (&str, &str) {
    workspace.rsplit_once(':').unwrap_or(("", workspace))
}

/// The windows, and the clients they are. A window on several tags is on
/// the one its monitor shows, else the first; the special tag is 0, the
/// stash.
fn windows_from(raw: &[Raw], monitors: &[Monitor]) -> (Vec<Window>, Clients) {
    let mut windows = Vec::new();
    let mut clients = HashMap::new();
    for c in raw.iter().filter(|c| !c.foreign_toplevel_id.is_empty()) {
        let shown = monitors
            .iter()
            .find(|m| m.name == c.monitor)
            .map_or(&[][..], |m| &m.active_tags);
        let tag = c
            .tags
            .iter()
            .find(|t| shown.contains(t))
            .or(c.tags.first())
            .copied()
            .unwrap_or(1);
        windows.push(Window {
            id: c.foreign_toplevel_id.clone(),
            x: c.x,
            y: c.y,
            w: c.width,
            h: c.height,
            floating: c.is_floating,
            workspace: workspace(&c.monitor, tag),
            app_id: c.appid.clone(),
            title: c.title.clone(),
            fullscreen: c.is_fullscreen,
            minimized: c.is_minimized || c.is_scratchpad,
            ..Window::default()
        });
        let client = Client {
            id: c.id,
            x: c.x,
            y: c.y,
        };
        clients.insert(c.foreign_toplevel_id.clone(), client);
    }
    (windows, clients)
}

/// The last `option=` line of the user's config, without its includes.
fn configured(option: &str) -> Option<i32> {
    let dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let text = fs::read_to_string(dir.join("mango/config.conf")).ok()?;
    value_in(&text, option)
}

fn value_in(text: &str, option: &str) -> Option<i32> {
    text.lines()
        .map(|l| l.split_once('#').map_or(l, |(l, _)| l))
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.trim() == option)
        .filter_map(|(_, v)| v.trim().parse().ok())
        .next_back()
}

fn client(clients: &Clients, window: &str) -> io::Result<Client> {
    clients
        .get(window)
        .copied()
        .ok_or_else(|| io::Error::other(format!("mango has no window {window}")))
}

/// A signed offset as mango reads it: `+n` or `-n`.
fn offset(d: i32) -> String {
    if d < 0 {
        d.to_string()
    } else {
        format!("+{d}")
    }
}

/// The commands for one action. A position mango reads as an offset when
/// it is negative: windows move by offsets from where they were seen,
/// which the moves keep up to date.
fn command(action: &Action, clients: &mut Clients) -> io::Result<Vec<String>> {
    let dir = |d: &Dir| match d {
        Dir::Left => "left",
        Dir::Right => "right",
        Dir::Up => "up",
        Dir::Down => "down",
    };
    match action {
        Action::MoveBy { window, dx, dy } => move_by(clients, window, *dx, *dy),
        Action::MoveTo { window, x, y } => {
            let c = client(clients, window)?;
            move_by(clients, window, x - c.x, y - c.y)
        }
        // mango keeps a floating window's corner as it resizes it
        Action::ResizeBy { dw, dh } => {
            Ok(vec![format!("resizewin,{},{}", offset(*dw), offset(*dh))])
        }
        Action::Focus { window } => Ok(vec![format!(
            "focusid client,{}",
            client(clients, window)?.id
        )]),
        Action::FocusDir { dir: d } => Ok(vec![format!("focusdir,{}", dir(d))]),
        Action::MoveTiled { dir: d } => Ok(vec![format!("exchange_client,{}", dir(d))]),
        Action::ToggleFloating { window } => Ok(vec![format!(
            "togglefloating client,{}",
            client(clients, window)?.id
        )]),
        Action::Columns => Ok(vec!["setlayout,scroller".into()]),
        Action::ConsumeLeft => Ok(vec!["scroller_stack,left".into()]),
        Action::SetWidth { fraction } => Ok(vec![format!("set_proportion,{fraction}")]),
        // `send` reads the windows for them
        Action::ColumnMoveToLast | Action::ShowDesktop => Ok(Vec::new()),
    }
}

fn move_by(clients: &mut Clients, window: &str, dx: i32, dy: i32) -> io::Result<Vec<String>> {
    let c = client(clients, window)?;
    let moved = Client {
        x: c.x + dx,
        y: c.y + dy,
        ..c
    };
    clients.insert(window.to_string(), moved);
    let (dx, dy) = (offset(dx), offset(dy));
    Ok(vec![format!("movewin,{dx},{dy} client,{}", c.id)])
}

/// Hides the floating windows of `here` on its monitor's stash, or brings
/// back those on it.
fn show_desktop(windows: &[Window], clients: &Clients, here: &str) -> Vec<String> {
    let back = bring_back(windows, clients, here);
    if !back.is_empty() {
        return back;
    }
    let stash = STASH.to_string();
    moved(
        windows,
        clients,
        |w| w.workspace == here && w.floating,
        &stash,
    )
}

/// The floating windows on the stash of `here`'s monitor: a tiled one
/// there is the user's.
fn bring_back(windows: &[Window], clients: &Clients, here: &str) -> Vec<String> {
    let (monitor, tag) = split(here);
    let stash = workspace(monitor, STASH);
    moved(
        windows,
        clients,
        |w| w.workspace == stash && w.floating,
        tag,
    )
}

fn moved(
    windows: &[Window],
    clients: &Clients,
    which: impl Fn(&Window) -> bool,
    tag: &str,
) -> Vec<String> {
    windows
        .iter()
        .filter(|w| which(w))
        .filter_map(|w| clients.get(&w.id))
        .map(|c| format!("tagsilent,{tag} client,{}", c.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw() -> Vec<Raw> {
        serde_json::from_value(json!([
            {"id": 3, "foreign_toplevel_id": "a", "appid": "kitty", "title": "t",
             "monitor": "DP-1", "tags": [1], "is_focused": true,
             "x": 20, "y": 10, "width": 617, "height": 700},
            {"id": 2, "foreign_toplevel_id": "b", "monitor": "DP-1", "tags": [1],
             "is_floating": true, "x": -577, "y": 10, "width": 744, "height": 759},
            {"id": 4, "foreign_toplevel_id": "c", "monitor": "DP-1", "tags": [0],
             "is_floating": true},
            {"id": 5, "foreign_toplevel_id": "d", "monitor": "DP-1", "tags": [2],
             "is_minimized": true},
            {"id": 6, "foreign_toplevel_id": "e", "monitor": "HDMI-1", "tags": [1, 3]},
            {"id": 7, "foreign_toplevel_id": "f", "monitor": "HDMI-1", "tags": [0],
             "is_floating": true}
        ]))
        .unwrap()
    }

    fn monitors() -> Vec<Monitor> {
        serde_json::from_value(json!([
            {"name": "DP-1", "active": true, "active_tags": [1]},
            {"name": "HDMI-1", "active_tags": [3]}
        ]))
        .unwrap()
    }

    fn workspace_of(windows: &[Window], id: &str) -> String {
        windows
            .iter()
            .find(|w| w.id == id)
            .unwrap()
            .workspace
            .clone()
    }

    #[test]
    fn windows_come_from_the_clients() {
        let (windows, clients) = windows_from(&raw(), &monitors());
        let b = windows.iter().find(|w| w.id == "b").unwrap();
        assert_eq!((b.x, b.y, b.w, b.h, b.floating), (-577, 10, 744, 759, true));
        assert_eq!(b.workspace, "DP-1:1");
        assert_eq!(workspace_of(&windows, "c"), "DP-1:0");
        assert!(windows.iter().find(|w| w.id == "d").unwrap().minimized);
        assert_eq!(
            clients["a"],
            Client {
                id: 3,
                x: 20,
                y: 10
            }
        );
    }

    #[test]
    fn a_window_on_several_tags_is_on_the_one_shown() {
        let (windows, _) = windows_from(&raw(), &monitors());
        assert_eq!(workspace_of(&windows, "e"), "HDMI-1:3");
        let (windows, _) = windows_from(&raw(), &[]);
        assert_eq!(workspace_of(&windows, "e"), "HDMI-1:1");
    }

    #[test]
    fn moves_are_offsets_kept_up_to_date() {
        let (_, mut clients) = windows_from(&raw(), &monitors());
        let to = Action::MoveTo {
            window: "b".into(),
            x: -600,
            y: 30,
        };
        assert_eq!(
            command(&to, &mut clients).unwrap(),
            ["movewin,-23,+20 client,2"]
        );
        let by = Action::MoveBy {
            window: "b".into(),
            dx: 5,
            dy: -5,
        };
        assert_eq!(
            command(&by, &mut clients).unwrap(),
            ["movewin,+5,-5 client,2"]
        );
        assert_eq!((clients["b"].x, clients["b"].y), (-595, 25));
        let gone = Action::Focus { window: "z".into() };
        assert!(command(&gone, &mut clients).is_err());
    }

    #[test]
    fn the_stash_is_the_special_tag_of_the_monitor() {
        let (windows, clients) = windows_from(&raw(), &monitors());
        // a floating window on this monitor's stash comes back first
        assert_eq!(
            show_desktop(&windows, &clients, "DP-1:1"),
            ["tagsilent,1 client,4"]
        );
        let none: Vec<Window> = windows.into_iter().filter(|w| w.id != "c").collect();
        assert_eq!(
            show_desktop(&none, &clients, "DP-1:1"),
            ["tagsilent,0 client,2"]
        );
    }

    #[test]
    fn every_result_is_waited_for_the_first_error_kept() {
        let mut seen = 0;
        let results = (0..3).map(|i| {
            seen += 1;
            if i == 0 {
                Ok(())
            } else {
                Err(io::Error::other(i.to_string()))
            }
        });
        assert_eq!(first_error(results).unwrap_err().to_string(), "1");
        assert_eq!(seen, 3);
    }

    #[test]
    fn the_config_gives_the_animations() {
        let text = "animations=0\n# x\nlayer_animations = 1 # on\nanimations = 1\n";
        assert_eq!(value_in(text, "animations"), Some(1));
        assert_eq!(value_in(text, "layer_animations"), Some(1));
        assert_eq!(value_in(text, "animation_duration_move"), None);
    }
}
