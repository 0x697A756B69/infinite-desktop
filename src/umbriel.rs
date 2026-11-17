use crate::logic::{Action, Screen, Window};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// `name` in $XDG_RUNTIME_DIR, private to the user and cleared at logout.
pub fn runtime_path(name: &str) -> io::Result<PathBuf> {
    let dir = env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    Ok(PathBuf::from(dir).join(name))
}

pub struct Conn {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

#[derive(Deserialize)]
struct Point {
    x: i32,
    y: i32,
}

#[derive(Deserialize)]
struct Size {
    width: i32,
    height: i32,
}

#[derive(Deserialize, Default)]
struct Area {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[derive(Deserialize)]
struct Output {
    focused: bool,
    position: Point,
    logical_size: Size,
    usable_area: Area,
    #[serde(default)]
    modes: Vec<Mode>,
}

#[derive(Deserialize)]
struct Mode {
    current: bool,
    refresh_mhz: u32,
}

#[derive(Deserialize)]
struct Workspace {
    id: String,
    focused: bool,
}

impl Conn {
    /// A connection for requests; subscribed to something, else Umbriel
    /// would close it after the first answer.
    pub fn open() -> io::Result<Conn> {
        Conn::subscribed("submap")
    }

    /// A connection that hears of every change to the windows: `next_windows`.
    pub fn watch() -> io::Result<Conn> {
        Conn::subscribed("windows")
    }

    fn subscribed(event: &str) -> io::Result<Conn> {
        let path = match env::var_os("UMBRIEL_SOCKET") {
            Some(path) => PathBuf::from(path),
            None => {
                let display = env::var("WAYLAND_DISPLAY")
                    .map_err(|_| io::Error::other("WAYLAND_DISPLAY is not set"))?;
                runtime_path(&format!("umbriel-{display}.sock"))?
            }
        };
        let mut conn = Conn::from_stream(UnixStream::connect(&path)?)?;
        let request = json!({"cmd": "subscribe", "events": [event]});
        writeln!(conn.writer, "{request}")?;
        Ok(conn)
    }

    /// Every window, at the next change to any of them. Blocks till then.
    pub fn next_windows(&mut self) -> io::Result<Vec<Window>> {
        loop {
            let mut message = self.message()?;
            if message["event"] == "windows" {
                return Ok(serde_json::from_value(message["data"].take())?);
            }
        }
    }

    fn from_stream(stream: UnixStream) -> io::Result<Conn> {
        Ok(Conn {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
        })
    }

    /// Next line from Umbriel.
    fn message(&mut self) -> io::Result<Value> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "umbriel closed the connection",
            ));
        }
        Ok(serde_json::from_str(&line)?)
    }

    /// Next `ok` value, skipping events.
    fn reply(&mut self) -> io::Result<Value> {
        loop {
            let mut reply = self.message()?;
            if let Some(err) = reply.get("err") {
                return Err(io::Error::other(
                    err.as_str().unwrap_or_default().to_string(),
                ));
            }
            if let Some(ok) = reply.get_mut("ok") {
                return Ok(ok.take());
            }
        }
    }

    fn query<T: DeserializeOwned>(&mut self, cmd: &str) -> io::Result<T> {
        writeln!(self.writer, "{}", json!({ "cmd": cmd }))?;
        Ok(serde_json::from_value(self.reply()?)?)
    }

    pub fn windows(&mut self) -> io::Result<Vec<Window>> {
        self.query("windows")
    }

    pub fn focused_window(&mut self) -> io::Result<Option<Window>> {
        self.query("focused-window")
    }

    pub fn active_workspace(&mut self) -> io::Result<String> {
        let workspaces: Vec<Workspace> = self.query("workspaces")?;
        workspaces
            .into_iter()
            .find(|w| w.focused)
            .map(|w| w.id)
            .ok_or_else(|| io::Error::other("no focused workspace"))
    }

    fn focused_output(&mut self) -> io::Result<Output> {
        let outputs: Vec<Output> = self.query("outputs")?;
        outputs
            .into_iter()
            .find(|o| o.focused)
            .ok_or_else(|| io::Error::other("no focused output"))
    }

    /// Time between two frames of the focused screen, 60 Hz if unknown.
    pub fn frame(&mut self) -> io::Result<Duration> {
        let output = self.focused_output()?;
        let current = output.modes.iter().find(|m| m.current);
        let mhz = current
            .map_or(60_000, |m| m.refresh_mhz)
            .clamp(30_000, 500_000);
        Ok(Duration::from_secs_f64(1000.0 / f64::from(mhz)))
    }

    /// How wide a column of the focused screen would be at a fraction of 1: the
    /// usable width less the tiling gaps (measured: four of them).
    pub fn tiling_width(&mut self) -> io::Result<i32> {
        let width = self.focused_output()?.usable_area.width;
        let request = json!({"cmd": "config-get", "args": ["layout.gap"]});
        writeln!(self.writer, "{request}")?;
        let gap = self.reply()?["value"].as_i64().unwrap_or(0);
        Ok(width - 4 * gap as i32)
    }

    pub fn screen(&mut self) -> io::Result<Screen> {
        let o = self.focused_output()?;
        Ok(Screen {
            x: o.position.x,
            y: o.position.y,
            w: o.logical_size.width,
            h: o.logical_size.height,
        })
    }

    /// Turns one of Umbriel's animations off (`windows_move` lags behind a pan,
    /// `layers` fades the zoomed-out view in) or back to what the user's config says.
    pub fn animate(&mut self, what: &str, on: bool) -> io::Result<()> {
        let key = format!("animation.{what}.enabled");
        let request = if on {
            json!({"cmd": "config-unset", "args": [key]})
        } else {
            json!({"cmd": "config-set", "args": [key, "false"]})
        };
        writeln!(self.writer, "{request}")?;
        self.reply().map(drop)
    }

    /// Sends every action at once, reads one reply per action, returns the first error.
    pub fn send(&mut self, actions: &[Action]) -> io::Result<()> {
        let needs_area = |a: &Action| matches!(a, Action::MoveTo { .. } | Action::ResizeBy { .. });
        let area = if actions.iter().any(needs_area) {
            self.focused_output()?.usable_area
        } else {
            Area::default() // unused by the other actions
        };
        let lines: String = actions
            .iter()
            .map(|a| to_json(a, &area).to_string() + "\n")
            .collect();
        self.writer.write_all(lines.as_bytes())?;
        let mut first = Ok(());
        for _ in actions {
            let reply = self.reply();
            if first.is_ok() {
                first = reply.map(drop);
            }
        }
        first
    }
}

/// `window-move-to` anchors are relative to the usable area,
/// and `window-modify-*` deltas are fractions of its size.
fn to_json(action: &Action, area: &Area) -> Value {
    let mut json = match action {
        Action::MoveBy { window, dx, dy } => {
            json!({"action": "window-move-by", "window": window, "dx": dx, "dy": dy})
        }
        Action::MoveTo { window, x, y } => {
            json!({"action": "window-move-to", "window": window, "anchor": "top_left", "x": x - area.x, "y": y - area.y})
        }
        Action::ResizeBy { dw, dh: 0 } => {
            json!({"action": "window-modify-width-right", "delta": f64::from(*dw) / f64::from(area.width)})
        }
        Action::ResizeBy { dh, .. } => {
            json!({"action": "window-modify-height-down", "delta": f64::from(*dh) / f64::from(area.height)})
        }
        Action::Focus { window } => json!({"action": "window-focus", "window": window}),
        Action::FocusDir { dir } => {
            json!({ "action": format!("window-focus-{dir:?}").to_lowercase() })
        }
        Action::MoveTiled { dir } => {
            json!({ "action": format!("window-move-{dir:?}").to_lowercase() })
        }
        Action::ToggleFloating { window } => {
            json!({"action": "window-toggle-floating", "window": window})
        }
        Action::ShowDesktop => json!({"action": "workspace-toggle-show-desktop"}),
        Action::ColumnMoveToLast => json!({"action": "column-move-to-last"}),
        Action::ConsumeLeft => json!({"action": "window-consume-left"}),
        Action::SetWidth { fraction } => {
            json!({"action": "window-set-primary-extent", "fraction": fraction})
        }
    };
    json["cmd"] = "action".into();
    json
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logic::Dir;
    use serde_json::json;

    fn pair(replies: &str) -> (Conn, UnixStream) {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(replies.as_bytes()).unwrap();
        (Conn::from_stream(ours).unwrap(), theirs) // keep the peer open
    }

    #[test]
    fn runtime_path_joins_xdg_runtime_dir() {
        let dir = env::var_os("XDG_RUNTIME_DIR");
        env::set_var("XDG_RUNTIME_DIR", "/run/user/1000");
        let path = runtime_path("x.json").unwrap();
        env::remove_var("XDG_RUNTIME_DIR");
        let unset = runtime_path("x.json");
        if let Some(dir) = dir {
            env::set_var("XDG_RUNTIME_DIR", dir);
        }
        assert_eq!(path, std::path::Path::new("/run/user/1000/x.json"));
        assert!(unset.is_err());
    }

    #[test]
    fn action_json_matches_umbriel() {
        let id = || "a".to_string();
        let cases = [
            (
                Action::MoveBy {
                    window: id(),
                    dx: -90,
                    dy: 3,
                },
                json!({"cmd": "action", "action": "window-move-by", "window": "a", "dx": -90, "dy": 3}),
            ),
            (
                Action::MoveTo {
                    window: id(),
                    x: 100,
                    y: 50,
                },
                json!({"cmd": "action", "action": "window-move-to", "window": "a", "anchor": "top_left", "x": 90, "y": 23}),
            ),
            (
                Action::ResizeBy { dw: -50, dh: 0 },
                json!({"cmd": "action", "action": "window-modify-width-right", "delta": -0.05}),
            ),
            (
                Action::ResizeBy { dw: 0, dh: 90 },
                json!({"cmd": "action", "action": "window-modify-height-down", "delta": 0.1}),
            ),
            (
                Action::Focus { window: id() },
                json!({"cmd": "action", "action": "window-focus", "window": "a"}),
            ),
            (
                Action::FocusDir { dir: Dir::Left },
                json!({"cmd": "action", "action": "window-focus-left"}),
            ),
            (
                Action::MoveTiled { dir: Dir::Down },
                json!({"cmd": "action", "action": "window-move-down"}),
            ),
            (
                Action::ToggleFloating { window: id() },
                json!({"cmd": "action", "action": "window-toggle-floating", "window": "a"}),
            ),
            (
                Action::ShowDesktop,
                json!({"cmd": "action", "action": "workspace-toggle-show-desktop"}),
            ),
            (
                Action::ColumnMoveToLast,
                json!({"cmd": "action", "action": "column-move-to-last"}),
            ),
            (
                Action::ConsumeLeft,
                json!({"cmd": "action", "action": "window-consume-left"}),
            ),
            (
                Action::SetWidth { fraction: 0.5 },
                json!({"cmd": "action", "action": "window-set-primary-extent", "fraction": 0.5}),
            ),
        ];
        for (action, expected) in cases {
            let area = Area {
                x: 10,
                y: 27,
                width: 1000,
                height: 900,
            };
            assert_eq!(to_json(&action, &area), expected);
        }
    }

    #[test]
    fn frame_follows_the_screen_refresh() {
        let output = r#""focused":true,"position":{"x":0,"y":0},"logical_size":{"height":1440,"width":2560},"usable_area":{"height":1413,"width":2560,"x":0,"y":27}"#;
        let modes = r#""modes":[{"current":false,"refresh_mhz":59951},{"current":true,"refresh_mhz":279961}]"#;
        let (mut conn, _server) = pair(&format!(
            "{{\"ok\":[{{{output},{modes}}}]}}\n{{\"ok\":[{{{output}}}]}}\n"
        ));
        assert_eq!(conn.frame().unwrap().as_micros(), 3571);
        assert_eq!(conn.frame().unwrap().as_micros(), 16666, "no mode: 60 Hz");
    }

    #[test]
    fn animate_sets_then_unsets_umbriel_config() {
        let (mut conn, server) = pair("{\"ok\":null}\n{\"ok\":null}\n");
        conn.animate("layers", false).unwrap();
        conn.animate("layers", true).unwrap();
        let mut sent = BufReader::new(server);
        let mut line = || {
            let mut line = String::new();
            sent.read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let key = "animation.layers.enabled";
        assert_eq!(line(), json!({"cmd": "config-set", "args": [key, "false"]}));
        assert_eq!(line(), json!({"cmd": "config-unset", "args": [key]}));
    }

    #[test]
    fn send_reports_first_error_and_reads_all_replies() {
        let (mut conn, _server) =
            pair("{\"event\":\"submap\"}\n{\"err\":\"unknown window: a\"}\n{\"ok\":null}\n");
        let actions = [
            Action::Focus { window: "a".into() },
            Action::FocusDir { dir: Dir::Up },
        ];
        assert_eq!(
            conn.send(&actions).unwrap_err().to_string(),
            "unknown window: a"
        );
        assert!(conn.reader.buffer().is_empty());
        conn.reader.get_ref().set_nonblocking(true).unwrap();
        assert_eq!(
            conn.reader
                .read_line(&mut String::new())
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn next_windows_skips_other_events() {
        let window = r#"{"id":"a","x":1,"y":2,"w":3,"h":4,"floating":false,"workspace":"DP-3:1","app_id":"kitty","title":"~","column":0,"row":0,"parent":"","fullscreen":false,"minimized":false}"#;
        let (mut conn, _server) = pair(&format!(
            "{{\"ok\":null}}\n{{\"event\":\"submap\",\"data\":\"\"}}\n{{\"event\":\"windows\",\"data\":[{window}]}}\n"
        ));
        let windows = conn.next_windows().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!((windows[0].id.as_str(), windows[0].column), ("a", 0));
    }

    #[test]
    fn tiling_width_leaves_out_the_gaps() {
        // measured: a column set to a fraction f is f × (usable width − 4 gaps) wide
        let output = r#"{"ok":[{"name":"DP-3","scale":1.0,"focused":true,"position":{"x":0,"y":0},"logical_size":{"height":1440,"width":2560},"usable_area":{"height":1413,"width":2560,"x":0,"y":27}}]}"#;
        let gap = r#"{"ok":{"override":false,"value":5}}"#;
        let (mut conn, _server) = pair(&format!("{output}\n{gap}\n"));
        assert_eq!(conn.tiling_width().unwrap(), 2540);
    }

    #[test]
    fn state_parses_umbriel_json() {
        let window = r#"{"active":true,"app_id":"vesktop","column":-1,"row":-1,"parent":"","fullscreen":false,"minimized":false,"floating":true,"focused":true,"h":1401,"id":"60be","output":"DP-3","pid":1830,"title":"Discord","w":1270,"workspace":"DP-3:1","x":645,"y":20}"#;
        let outputs = r#"{"ok":[{"focused":false,"position":{"x":2560,"y":0},"logical_size":{"height":1080,"width":1920},"usable_area":{"height":1080,"width":1920,"x":2560,"y":0}},{"focused":true,"name":"DP-3","position":{"x":0,"y":0},"logical_size":{"height":1440,"width":2560},"usable_area":{"height":1413,"width":2560,"x":0,"y":27}}]}"#;
        let workspaces = r#"{"ok":[{"focused":false,"id":"DP-3:2"},{"active":true,"focused":true,"id":"DP-3:1","layout":"scrolling"}]}"#;
        let (mut conn, _server) = pair(&format!("{{\"ok\":[{window}]}}\n{{\"ok\":{window}}}\n{{\"ok\":null}}\n{outputs}\n{workspaces}\n"));
        let expected = Window {
            id: "60be".into(),
            x: 645,
            y: 20,
            w: 1270,
            h: 1401,
            floating: true,
            workspace: "DP-3:1".into(),
            app_id: "vesktop".into(),
            title: "Discord".into(),
            column: -1,
            row: -1,
            ..Window::default()
        };
        assert_eq!(conn.windows().unwrap(), vec![expected.clone()]);
        assert_eq!(conn.focused_window().unwrap(), Some(expected));
        assert_eq!(conn.focused_window().unwrap(), None);
        assert_eq!(
            conn.screen().unwrap(),
            Screen {
                x: 0,
                y: 0,
                w: 2560,
                h: 1440
            }
        );
        assert_eq!(conn.active_workspace().unwrap(), "DP-3:1");
    }
}
