//! Hyprland (0.57 and later), over its two sockets: requests on
//! `.socket.sock` (one connection each, Lua for actions), events on
//! `.socket2.sock`.

use super::{Animation, Compositor};
use crate::logic::{Action, Dir, Screen, Window};
use serde::Deserialize;
use serde_json::Value;
use std::env;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// Where the floating windows wait while the zoomed-out view shows.
const STASH: &str = "special:infinite-desktop";

pub struct Conn {
    sockets: PathBuf,
    events: Option<BufReader<UnixStream>>, // on a `watch` connection
    turned_off: Vec<(Animation, Leaf)>,    // as they were before
    listed: bool,                          // `next_windows` gave the first list
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Client {
    stable_id: String,
    at: [i32; 2],
    size: [i32; 2],
    floating: bool,
    workspace: Named,
    class: String,
    title: String,
    fullscreen: i32,
    mapped: bool,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Monitor {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: f64,
    transform: i32,
    refresh_rate: f64,
    focused: bool,
    reserved: [i32; 4], // left, top, right, bottom
}

#[derive(Deserialize, Clone)]
struct Leaf {
    name: String,
    overridden: bool,
    bezier: String,
    enabled: bool,
    speed: f64,
    style: String,
}

impl Conn {
    /// Whether Hyprland is the compositor in use.
    pub fn running() -> bool {
        env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
    }

    pub fn open() -> io::Result<Conn> {
        let signature = env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .map_err(|_| io::Error::other("HYPRLAND_INSTANCE_SIGNATURE is not set"))?;
        Ok(Conn {
            sockets: super::runtime_path("hypr")?.join(signature),
            events: None,
            turned_off: Vec::new(),
            listed: false,
        })
    }

    pub fn watch() -> io::Result<Conn> {
        let mut conn = Conn::open()?;
        let events = UnixStream::connect(conn.sockets.join(".socket2.sock"))?;
        conn.events = Some(BufReader::new(events));
        Ok(conn)
    }

    /// One request, one connection: Hyprland answers and hangs up.
    fn request(&self, request: &str) -> io::Result<String> {
        let mut socket = UnixStream::connect(self.sockets.join(".socket.sock"))?;
        socket.write_all(request.as_bytes())?;
        let mut reply = String::new();
        socket.read_to_string(&mut reply)?;
        Ok(reply)
    }

    fn json(&self, what: &str) -> io::Result<Value> {
        Ok(serde_json::from_str(&self.request(&format!("j/{what}"))?)?)
    }

    /// Runs Lua: anything but `ok` is a problem (a failed dispatch answers a
    /// warning, the others still run).
    fn eval(&self, code: &str) -> io::Result<()> {
        let reply = self.request(&format!("eval {code}"))?;
        match reply.trim() {
            "ok" => Ok(()),
            problem => Err(io::Error::other(
                problem.lines().next().unwrap_or_default().to_string(),
            )),
        }
    }

    fn monitor(&self) -> io::Result<Monitor> {
        focused_monitor(self.json("monitors")?)
    }
}

impl Compositor for Conn {
    /// Hyprland copies a window only while it overlaps its screen.
    fn captures_offscreen(&self) -> bool {
        false
    }

    fn windows(&mut self) -> io::Result<Vec<Window>> {
        windows_from(self.json("clients")?)
    }

    fn focused_window(&mut self) -> io::Result<Option<Window>> {
        let active = self.json("activewindow")?;
        if active.get("stableId").is_none() {
            return Ok(None); // nothing focused: an empty object
        }
        Ok(windows_from(Value::Array(vec![active]))?.pop())
    }

    fn active_workspace(&mut self) -> io::Result<String> {
        let workspace: Named = serde_json::from_value(self.json("activeworkspace")?)?;
        Ok(workspace.name)
    }

    fn screen(&mut self) -> io::Result<Screen> {
        Ok(screen_of(&self.monitor()?))
    }

    fn frame(&mut self) -> io::Result<Duration> {
        Ok(frame_of(&self.monitor()?))
    }

    fn tiling_width(&mut self) -> io::Result<i32> {
        let gaps = first_gap(&self.json("getoption general:gaps_out")?);
        Ok(tiling_width_of(&self.monitor()?, gaps))
    }

    fn animate(&mut self, animation: Animation, on: bool) -> io::Result<()> {
        let leaf = leaves(animation)[0];
        let animations = self.json("animations")?;
        if on {
            let at = self.turned_off.iter().position(|(a, _)| *a == animation);
            let own = at.map(|i| self.turned_off.swap_remove(i).1);
            return match restore(animation, animations, own.as_ref())? {
                Some(code) => self.eval(&code),
                None => Ok(()),
            };
        }
        let (all, _beziers): (Vec<Leaf>, Value) = serde_json::from_value(animations)?;
        if let Some(own) = all.into_iter().find(|l| l.name == leaf && l.enabled) {
            self.turned_off.push((animation, own));
        }
        self.eval(&format!(
            r#"hl.animation({{ leaf = "{leaf}", enabled = false }})"#
        ))
    }

    fn send(&mut self, actions: &[Action]) -> io::Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        let needs_workspace = |a: &Action| matches!(a, Action::Columns | Action::ShowDesktop);
        let workspace = if actions.iter().any(needs_workspace) {
            self.active_workspace()?
        } else {
            String::new() // unused by the other actions
        };
        let code: Vec<String> = actions.iter().map(|a| lua(a, &workspace)).collect();
        self.eval(&code.join("\n"))
    }

    /// The first call answers at once: the list to start from.
    fn next_windows(&mut self) -> io::Result<Vec<Window>> {
        if self.listed {
            let events = self
                .events
                .as_mut()
                .ok_or_else(|| io::Error::other("not watching"))?;
            loop {
                // bytes: a title need not be valid UTF-8
                let mut line = Vec::new();
                if events.read_until(b'\n', &mut line)? == 0 {
                    return Err(io::Error::other("hyprland closed the connection"));
                }
                if changes_windows(String::from_utf8_lossy(&line).trim_end()) {
                    break;
                }
            }
        }
        self.listed = true;
        self.windows()
    }

    /// Those on the stash: `ShowDesktop` alone would hide the others instead.
    fn show_hidden(&mut self) -> io::Result<()> {
        if self.windows()?.iter().any(|w| w.workspace == STASH) {
            self.send(&[Action::ShowDesktop])?;
        }
        Ok(())
    }
}

fn windows_from(clients: Value) -> io::Result<Vec<Window>> {
    let clients: Vec<Client> = serde_json::from_value(clients)?;
    let windows = clients.into_iter().filter(|c| c.mapped).map(|c| Window {
        id: c.stable_id,
        x: c.at[0],
        y: c.at[1],
        w: c.size[0],
        h: c.size[1],
        floating: c.floating,
        workspace: c.workspace.name,
        app_id: c.class,
        title: c.title,
        fullscreen: c.fullscreen != 0,
        ..Window::default()
    });
    Ok(windows.collect())
}

fn focused_monitor(monitors: Value) -> io::Result<Monitor> {
    let monitors: Vec<Monitor> = serde_json::from_value(monitors)?;
    monitors
        .into_iter()
        .find(|m| m.focused)
        .ok_or_else(|| io::Error::other("no focused monitor"))
}

/// In logical pixels, like the windows: Hyprland gives the mode's pixels.
fn screen_of(m: &Monitor) -> Screen {
    let (w, h) = (f64::from(m.width) / m.scale, f64::from(m.height) / m.scale);
    let (w, h) = if m.transform % 2 == 1 { (h, w) } else { (w, h) };
    Screen {
        x: m.x,
        y: m.y,
        w: w.round() as i32,
        h: h.round() as i32,
    }
}

fn frame_of(m: &Monitor) -> Duration {
    Duration::from_secs_f64(1.0 / m.refresh_rate.clamp(30.0, 500.0))
}

/// The screen's width less what bars reserve and the outer gaps.
fn tiling_width_of(m: &Monitor, gaps_out: i32) -> i32 {
    screen_of(m).w - m.reserved[0] - m.reserved[2] - 2 * gaps_out
}

/// The first of the four values of a gaps option.
fn first_gap(option: &Value) -> i32 {
    let css = option["css"].as_str().unwrap_or_default();
    css.split_whitespace()
        .next()
        .and_then(|g| g.parse().ok())
        .unwrap_or(0)
}

/// The leaf the daemon turns off, then the ones it inherits from.
fn leaves(animation: Animation) -> [&'static str; 3] {
    match animation {
        Animation::Moves => ["windowsMove", "windows", "global"],
        Animation::Layers => ["layersIn", "layers", "global"],
    }
}

/// Lua that turns the leaf back on as the user had it: `own`, its settings
/// before the daemon turned it off, else those of its nearest set ancestor
/// (a daemon that died left it off); none if it is on already.
fn restore(
    animation: Animation,
    animations: Value,
    own: Option<&Leaf>,
) -> io::Result<Option<String>> {
    let [leaf, parents @ ..] = leaves(animation);
    let (all, _beziers): (Vec<Leaf>, Value) = serde_json::from_value(animations)?;
    if all.iter().any(|l| l.name == leaf && l.enabled) {
        return Ok(None);
    }
    let ancestor = || {
        parents
            .iter()
            .find_map(|p| all.iter().find(|l| l.name == *p && l.overridden))
    };
    let mut fields = format!("leaf = \"{leaf}\", enabled = true");
    if let Some(from) = own.filter(|l| l.overridden).or_else(ancestor) {
        fields = format!(
            "leaf = \"{leaf}\", enabled = {}, speed = {}",
            from.enabled, from.speed
        );
        // a spring shows no bezier: it cannot be read back, Hyprland's default goes
        for (key, value) in [("bezier", &from.bezier), ("style", &from.style)] {
            if !value.is_empty() {
                fields += &format!(", {key} = \"{value}\"");
            }
        }
    }
    Ok(Some(format!("hl.animation({{ {fields} }})")))
}

/// Lua for one action; `workspace` is the active one.
fn lua(action: &Action, workspace: &str) -> String {
    let window = |id: &str| format!(r#"window = "stableid:{id}""#);
    let dir = |d: &Dir| match d {
        Dir::Left => "l",
        Dir::Right => "r",
        Dir::Up => "u",
        Dir::Down => "d",
    };
    let dispatch = |d: String| format!("hl.dispatch({d})");
    match action {
        Action::MoveBy { window: id, dx, dy } => dispatch(format!(
            "hl.dsp.window.move({{ {}, x = {dx}, y = {dy}, relative = true }})",
            window(id)
        )),
        Action::MoveTo { window: id, x, y } => dispatch(format!(
            "hl.dsp.window.move({{ {}, x = {x}, y = {y}, relative = false }})",
            window(id)
        )),
        // Hyprland resizes a floating window about its centre: move it back
        Action::ResizeBy { dw, dh } => format!(
            "{} {}",
            dispatch(format!(
                "hl.dsp.window.resize({{ x = {dw}, y = {dh}, relative = true }})"
            )),
            dispatch(format!(
                "hl.dsp.window.move({{ x = {}, y = {}, relative = true }})",
                dw / 2,
                dh / 2
            ))
        ),
        Action::Focus { window: id } => dispatch(format!("hl.dsp.focus({{ {} }})", window(id))),
        Action::FocusDir { dir: d } => {
            dispatch(format!(r#"hl.dsp.focus({{ direction = "{}" }})"#, dir(d)))
        }
        Action::MoveTiled { dir: d } => dispatch(format!(
            r#"hl.dsp.window.move({{ direction = "{}" }})"#,
            dir(d)
        )),
        Action::ToggleFloating { window: id } => dispatch(format!(
            r#"hl.dsp.window.float({{ {}, action = "toggle" }})"#,
            window(id)
        )),
        Action::Columns => {
            format!(r#"hl.workspace_rule({{ workspace = {workspace:?}, layout = "scrolling" }})"#)
        }
        // hides the floating windows of the workspace, or brings them back
        Action::ShowDesktop => format!(
            r#"do
  local stash, back = {{}}, {{}}
  for _, w in ipairs(hl.get_windows()) do
    if w.workspace.name == "{STASH}" then back[#back + 1] = w
    elseif w.workspace.name == {workspace:?} and w.floating then stash[#stash + 1] = w end
  end
  local moving, to = stash, "{STASH}"
  if #back > 0 then moving, to = back, {workspace:?} end
  for _, w in ipairs(moving) do
    hl.dispatch(hl.dsp.window.move({{ window = "stableid:" .. w.stable_id, workspace = to, follow = false }}))
  end
end"#
        ),
        // `swapcol r` on the last column wraps round: count the swaps
        Action::ColumnMoveToLast => r#"do
  local a = hl.get_active_window()
  local last = a.layout.column.index
  for _, w in ipairs(hl.get_windows()) do
    if w.workspace.name == a.workspace.name and w.layout and w.layout.column then
      last = math.max(last, w.layout.column.index)
    end
  end
  for _ = a.layout.column.index + 1, last do hl.dispatch(hl.dsp.layout("swapcol r")) end
end"#
            .to_string(),
        Action::ConsumeLeft => dispatch(r#"hl.dsp.layout("consume_or_expel prev")"#.to_string()),
        Action::SetWidth { fraction } => {
            dispatch(format!(r#"hl.dsp.layout("colresize {fraction}")"#))
        }
    }
}

/// Whether a line from the event socket can mean a window came, went or
/// floated.
fn changes_windows(line: &str) -> bool {
    let event = line.split(">>").next().unwrap_or_default();
    matches!(
        event,
        "openwindow" | "closewindow" | "changefloatingmode" | "movewindowv2"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logic::{Action, Dir, Screen, Window};
    use serde_json::json;

    #[test]
    fn windows_come_from_clients() {
        let clients = json!([
            {"address": "0x1", "stableId": "18000002", "at": [-6000, 4000], "size": [636, 701],
             "floating": true, "workspace": {"id": 1, "name": "1"}, "class": "kitty",
             "title": "~", "fullscreen": 0, "mapped": true},
            {"address": "0x2", "stableId": "18000003", "at": [21, 21], "size": [594, 324],
             "floating": false, "workspace": {"id": 1, "name": "1"}, "class": "zen",
             "title": "web", "fullscreen": 2, "mapped": true},
            {"address": "0x3", "stableId": "18000004", "at": [0, 0], "size": [0, 0],
             "floating": false, "workspace": {"id": -1, "name": ""}, "class": "",
             "title": "", "fullscreen": 0, "mapped": false}
        ]);
        let windows = windows_from(clients).unwrap();
        assert_eq!(
            windows[0],
            Window {
                id: "18000002".into(),
                x: -6000,
                y: 4000,
                w: 636,
                h: 701,
                floating: true,
                workspace: "1".into(),
                app_id: "kitty".into(),
                title: "~".into(),
                ..Window::default()
            }
        );
        assert!(windows[1].fullscreen && !windows[1].floating);
        assert_eq!(windows.len(), 2, "unmapped windows left out");
    }

    #[test]
    fn screen_is_logical_and_rates_are_clamped() {
        let monitors = json!([
            {"x": 2560, "y": 0, "width": 1920, "height": 1080, "scale": 1.0, "transform": 0,
             "refreshRate": 60.0, "focused": false, "reserved": [0, 0, 0, 0]},
            {"x": 0, "y": 0, "width": 2560, "height": 1440, "scale": 2.0, "transform": 1,
             "refreshRate": 279.96, "focused": true, "reserved": [0, 30, 0, 0]}
        ]);
        let m = focused_monitor(monitors).unwrap();
        // rotated a quarter turn: width and height swap
        assert_eq!(
            screen_of(&m),
            Screen {
                x: 0,
                y: 0,
                w: 720,
                h: 1280
            }
        );
        assert_eq!(frame_of(&m).as_micros(), 3571);
        assert_eq!(tiling_width_of(&m, 20), 720 - 40);
    }

    #[test]
    fn actions_become_lua() {
        let id = || "18000002".to_string();
        let cases = [
            (
                Action::MoveBy {
                    window: id(),
                    dx: -90,
                    dy: 3,
                },
                r#"hl.dsp.window.move({ window = "stableid:18000002", x = -90, y = 3, relative = true })"#,
            ),
            (
                Action::MoveTo {
                    window: id(),
                    x: 100,
                    y: -50,
                },
                r#"hl.dsp.window.move({ window = "stableid:18000002", x = 100, y = -50, relative = false })"#,
            ),
            (
                Action::Focus { window: id() },
                r#"hl.dsp.focus({ window = "stableid:18000002" })"#,
            ),
            (
                Action::FocusDir { dir: Dir::Left },
                r#"hl.dsp.focus({ direction = "l" })"#,
            ),
            (
                Action::MoveTiled { dir: Dir::Down },
                r#"hl.dsp.window.move({ direction = "d" })"#,
            ),
            (
                Action::ToggleFloating { window: id() },
                r#"hl.dsp.window.float({ window = "stableid:18000002", action = "toggle" })"#,
            ),
            (
                Action::ConsumeLeft,
                r#"hl.dsp.layout("consume_or_expel prev")"#,
            ),
            (
                Action::SetWidth { fraction: 0.5 },
                r#"hl.dsp.layout("colresize 0.5")"#,
            ),
        ];
        for (action, dispatch) in cases {
            assert_eq!(
                lua(&action, "1"),
                format!("hl.dispatch({dispatch})"),
                "{action:?}"
            );
        }
    }

    #[test]
    fn resize_keeps_the_top_left_corner() {
        // Hyprland resizes a floating window about its centre
        assert_eq!(
            lua(&Action::ResizeBy { dw: 90, dh: 0 }, "1"),
            "hl.dispatch(hl.dsp.window.resize({ x = 90, y = 0, relative = true })) \
             hl.dispatch(hl.dsp.window.move({ x = 45, y = 0, relative = true }))"
        );
    }

    #[test]
    fn workspace_actions_name_the_active_one() {
        assert!(lua(&Action::Columns, "2").contains(r#"workspace = "2", layout = "scrolling""#));
        let show = lua(&Action::ShowDesktop, "2");
        assert!(show.contains(r#""special:infinite-desktop""#) && show.contains(r#""2""#));
        assert!(lua(&Action::ColumnMoveToLast, "1").contains(r#"swapcol r"#));
    }

    #[test]
    fn animations_come_back_from_the_nearest_set_ancestor() {
        let leaf = |name: &str, overridden, speed| {
            json!({"name": name, "overridden": overridden, "bezier": if overridden { "default" } else { "" },
                   "enabled": name != "windowsMove", "speed": speed, "style": ""})
        };
        let animations = json!([
            [
                leaf("windowsMove", true, 1.0), // left off by a daemon that died
                leaf("windows", false, 0.0),
                leaf("global", true, 8.0),
            ],
            []
        ]);
        assert_eq!(
            restore(Animation::Moves, animations.clone(), None)
                .unwrap()
                .unwrap(),
            r#"hl.animation({ leaf = "windowsMove", enabled = true, speed = 8, bezier = "default" })"#
        );
        // turned off by this daemon: back exactly as the user had it
        let own: Leaf = serde_json::from_value(json!({"name": "windowsMove", "overridden": true,
            "bezier": "mine", "enabled": true, "speed": 3.0, "style": ""}))
        .unwrap();
        assert_eq!(
            restore(Animation::Moves, animations, Some(&own))
                .unwrap()
                .unwrap(),
            r#"hl.animation({ leaf = "windowsMove", enabled = true, speed = 3, bezier = "mine" })"#
        );
        // on already: the user's settings are left alone
        let on = json!([[leaf("windows", true, 2.0), {"name": "windowsMove", "overridden": true,
            "bezier": "mine", "enabled": true, "speed": 3.0, "style": ""}], []]);
        assert_eq!(restore(Animation::Moves, on, None).unwrap(), None);
    }

    #[test]
    fn animations_come_back_without_empty_fields() {
        // a spring-driven ancestor shows no bezier: sending an empty one would fail
        let animations = json!([[
            {"name": "windows", "overridden": true, "bezier": "", "enabled": true, "speed": 4.79, "style": "popin 87%"}
        ], []]);
        assert_eq!(
            restore(Animation::Moves, animations, None)
                .unwrap()
                .unwrap(),
            r#"hl.animation({ leaf = "windowsMove", enabled = true, speed = 4.79, style = "popin 87%" })"#
        );
    }

    #[test]
    fn gaps_read_from_css() {
        let option = json!({"option": "general:gaps_out", "css": "20 20 20 20", "set": false});
        assert_eq!(first_gap(&option), 20);
    }

    #[test]
    fn window_events_ask_for_the_list_again() {
        for line in [
            "openwindow>>5aa9dd304c70,1,kitty,~",
            "closewindow>>5aa9dd304c70",
            "changefloatingmode>>5aa9dd304c70,1",
            "movewindowv2>>5aa9dd304c70,2,2",
        ] {
            assert!(changes_windows(line), "{line}");
        }
        for line in [
            "activewindowv2>>5aa9dd304c70",
            "windowtitlev2>>5aa9,~",
            "workspace>>2",
        ] {
            assert!(!changes_windows(line), "{line}");
        }
    }
}
