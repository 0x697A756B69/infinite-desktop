//! mango (0.18 and later), over its IPC on `$MANGO_INSTANCE_SIGNATURE`: a
//! line of text, a line of JSON back, one request per connection; a
//! `watch` connection then sends a line at each change. Commands name
//! windows by mango's client id, the daemon by the window's
//! `ext_foreign_toplevel` identifier, as the zoomed-out view does.
//!
//! mango tiles its own way: the canvas's columns become the columns of its
//! scroller layout, as wide as they were in proportion.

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
const STASH: &str = "0";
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

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Client {
    id: u32,
    x: i32,
    y: i32,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Raw {
    id: u32,
    foreign_toplevel_id: String,
    title: String,
    appid: String,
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
type Shape = (String, bool, bool, bool, Vec<u32>);

#[derive(Deserialize, Default)]
#[serde(default)]
struct Monitor {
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
        Ok(serde_json::from_value(
            self.ask("get all-clients")?["clients"].clone(),
        )?)
    }

    fn monitor(&self) -> io::Result<Monitor> {
        let monitors: Vec<Monitor> =
            serde_json::from_value(self.ask("get all-monitors")?["monitors"].clone())?;
        monitors
            .into_iter()
            .find(|m| m.active)
            .ok_or_else(|| io::Error::other("no active monitor"))
    }

    fn run(&mut self, commands: &[String]) -> io::Result<()> {
        commands
            .iter()
            .try_for_each(|c| self.ask(&format!("dispatch {c}")).map(drop))
    }
}

impl Compositor for Conn {
    fn windows(&mut self) -> io::Result<Vec<Window>> {
        let (windows, clients) = windows_from(&self.clients()?);
        self.clients = clients;
        self.stale = false;
        Ok(windows)
    }

    fn focused_window(&mut self) -> io::Result<Option<Window>> {
        let raw = self.clients()?;
        let focused = raw
            .iter()
            .find(|c| c.is_focused)
            .map(|c| &c.foreign_toplevel_id);
        let (windows, clients) = windows_from(&raw);
        self.clients = clients;
        self.stale = false;
        Ok(windows.into_iter().find(|w| Some(&w.id) == focused))
    }

    /// The first tag the active monitor shows.
    fn active_workspace(&mut self) -> io::Result<String> {
        let tags = self.monitor()?.active_tags;
        Ok(tags.first().copied().unwrap_or(1).to_string())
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

    /// One request per command; those that need to see the windows as the
    /// ones before left them read them first.
    fn send(&mut self, actions: &[Action]) -> io::Result<()> {
        if self.clients.is_empty() {
            self.windows()?;
        }
        for a in actions {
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
                Action::ColumnMoveToLast => {
                    self.column_move_to_last()?;
                    continue;
                }
                _ => command(a, &mut self.clients)?,
            };
            self.run(&commands)?;
            self.stale |= !keeps;
        }
        Ok(())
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

    /// Those on the stash: `ShowDesktop` alone would hide the others instead.
    fn show_hidden(&mut self) -> io::Result<()> {
        let windows = self.windows()?;
        let workspace = self.active_workspace()?;
        let commands = bring_back(&windows, &self.clients, &workspace);
        self.run(&commands)
    }

    /// The first call answers at once: the list to start from. mango sends
    /// the clients at each move too: wait for one that changes their shape.
    fn next_windows(&mut self) -> io::Result<Vec<Window>> {
        if self.listed.is_none() {
            let raw = self.clients()?;
            self.listed = Some(raw.iter().map(shape).collect());
            let (windows, clients) = windows_from(&raw);
            self.clients = clients;
            self.stale = false;
            return Ok(windows);
        }
        let events = self
            .events
            .as_mut()
            .ok_or_else(|| io::Error::other("not watching"))?;
        loop {
            let mut line = String::new();
            if events.read_line(&mut line)? == 0 {
                return Err(io::Error::other("mango closed the watch"));
            }
            let raw: Vec<Raw> =
                serde_json::from_value(serde_json::from_str::<Value>(&line)?["clients"].clone())?;
            let shape: Vec<Shape> = raw.iter().map(shape).collect();
            if self.listed.as_ref() == Some(&shape) {
                continue;
            }
            self.listed = Some(shape);
            let (windows, clients) = windows_from(&raw);
            self.clients = clients;
            self.stale = false;
            return Ok(windows);
        }
    }
}

impl Conn {
    /// Swaps the focused window to the right until no column is past it.
    fn column_move_to_last(&mut self) -> io::Result<()> {
        for _ in 0..self.clients.len() {
            let raw = self.clients()?;
            let Some(focused) = raw.iter().find(|c| c.is_focused && !c.is_floating) else {
                return Ok(());
            };
            let past = raw.iter().any(|c| {
                !c.is_floating && c.tags == focused.tags && c.x > focused.x + focused.width / 2
            });
            if !past {
                return Ok(());
            }
            self.run(&[format!("exchange_client,right client,{}", focused.id)])?;
        }
        Ok(())
    }
}

fn shape(c: &Raw) -> Shape {
    (
        c.foreign_toplevel_id.clone(),
        c.is_floating,
        c.is_fullscreen,
        c.is_minimized,
        c.tags.clone(),
    )
}

/// The windows, and the clients they are. A window on several tags is on
/// the first; the special tag is 0, the stash.
fn windows_from(raw: &[Raw]) -> (Vec<Window>, Clients) {
    let mut windows = Vec::new();
    let mut clients = HashMap::new();
    for c in raw.iter().filter(|c| !c.foreign_toplevel_id.is_empty()) {
        let workspace = c.tags.first().copied().unwrap_or(1).to_string();
        windows.push(Window {
            id: c.foreign_toplevel_id.clone(),
            x: c.x,
            y: c.y,
            w: c.width,
            h: c.height,
            floating: c.is_floating,
            workspace,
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

/// Hides the floating windows of `workspace` on the stash, or brings back
/// those on it.
fn show_desktop(windows: &[Window], clients: &Clients, workspace: &str) -> Vec<String> {
    let back = bring_back(windows, clients, workspace);
    if !back.is_empty() {
        return back;
    }
    moved(
        windows,
        clients,
        |w| w.workspace == workspace && w.floating,
        STASH,
    )
}

/// The floating windows on the stash: a tiled one there is the user's.
fn bring_back(windows: &[Window], clients: &Clients, workspace: &str) -> Vec<String> {
    moved(
        windows,
        clients,
        |w| w.workspace == STASH && w.floating,
        workspace,
    )
}

fn moved(
    windows: &[Window],
    clients: &Clients,
    which: impl Fn(&Window) -> bool,
    to: &str,
) -> Vec<String> {
    windows
        .iter()
        .filter(|w| which(w))
        .filter_map(|w| clients.get(&w.id))
        .map(|c| format!("tagsilent,{to} client,{}", c.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw() -> Vec<Raw> {
        serde_json::from_value(json!([
            {"id": 3, "foreign_toplevel_id": "a", "appid": "kitty", "title": "t",
             "tags": [1], "is_focused": true, "x": 20, "y": 10, "width": 617, "height": 700},
            {"id": 2, "foreign_toplevel_id": "b", "tags": [1], "is_floating": true,
             "x": -577, "y": 10, "width": 744, "height": 759},
            {"id": 4, "foreign_toplevel_id": "c", "tags": [0], "is_floating": true},
            {"id": 5, "foreign_toplevel_id": "d", "tags": [2], "is_minimized": true}
        ]))
        .unwrap()
    }

    #[test]
    fn windows_come_from_the_clients() {
        let (windows, clients) = windows_from(&raw());
        let b = windows.iter().find(|w| w.id == "b").unwrap();
        assert_eq!((b.x, b.y, b.w, b.h, b.floating), (-577, 10, 744, 759, true));
        assert_eq!(b.workspace, "1");
        assert_eq!(windows.iter().find(|w| w.id == "c").unwrap().workspace, "0");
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
    fn moves_are_offsets_kept_up_to_date() {
        let (_, mut clients) = windows_from(&raw());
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
    fn the_stash_is_the_special_tag() {
        let (windows, clients) = windows_from(&raw());
        // a floating window on the stash comes back first
        assert_eq!(
            show_desktop(&windows, &clients, "1"),
            ["tagsilent,1 client,4"]
        );
        let none: Vec<Window> = windows.into_iter().filter(|w| w.id != "c").collect();
        assert_eq!(show_desktop(&none, &clients, "1"), ["tagsilent,0 client,2"]);
    }

    #[test]
    fn the_config_gives_the_animations() {
        let text = "animations=0\n# x\nlayer_animations = 1\nanimations = 1\n";
        assert_eq!(value_in(text, "animations"), Some(1));
        assert_eq!(value_in(text, "layer_animations"), Some(1));
        assert_eq!(value_in(text, "animation_duration_move"), None);
    }
}
