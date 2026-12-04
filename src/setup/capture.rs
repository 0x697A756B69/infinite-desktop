//! The answers to setup's questions: keys pressed, read from the keyboards as
//! the daemon reads them and grabbed meanwhile, so that neither the
//! compositor nor the terminal acts on them; or, with `--type`, typed.

use super::keys::{self, Combo, ALT, CTRL, SHIFT, SUPER};
use super::ui;
use crate::input::{self, Kind, EV_KEY};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::FileExt;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};

pub enum Answer {
    /// Enter: the key shown, or none on a first run.
    Keep,
    Off,
    Combo(Combo),
}

/// What completes a combination: one of the four direction keys (left,
/// right, up, down), a key, or nothing (the pan); or a key alone, as a
/// direction key.
#[derive(Clone, Copy, PartialEq)]
pub enum Want<'a> {
    Arrows(&'a [String; 4]),
    Key,
    Modifiers,
    Bare,
}

pub trait Ask {
    /// How to answer, shown once.
    fn help(&self) -> &'static str;
    /// Asks for `name` (`what` it does; `shown`, its key now or an example),
    /// and takes the question off the screen once answered.
    fn combo(&mut self, name: &str, what: &str, shown: &str, want: Want) -> io::Result<Answer>;
    /// A letter, or "" for Enter.
    fn choice(&mut self, question: &str) -> io::Result<String>;
}

/// Answers typed as `Super+Shift` or `Super+D`.
pub struct Typed<R>(pub R);

impl<R: BufRead> Ask for Typed<R> {
    fn help(&self) -> &'static str {
        "Type the keys as Super+Shift or Super+D.\n\
         Enter: keep the key shown (none on a first run) · -: turn it off"
    }

    fn combo(&mut self, name: &str, what: &str, shown: &str, want: Want) -> io::Result<Answer> {
        ui::question(name, what, shown);
        let mut lines = 1;
        let answer = loop {
            let text = line("    > ", &mut self.0)?;
            lines += 1;
            match text.as_str() {
                "" => break Answer::Keep,
                "-" => break Answer::Off,
                text if want == Want::Bare => match keys::key_name(text) {
                    Some(key) => {
                        break Answer::Combo(Combo {
                            mods: 0,
                            key: Some(key.into()),
                        })
                    }
                    None => {
                        ui::warn(&format!("unknown key: {text}"));
                        lines += 1;
                    }
                },
                text => match Combo::parse(text, want == Want::Key) {
                    Ok(combo) => break Answer::Combo(combo),
                    Err(e) => {
                        ui::warn(&e);
                        lines += 1;
                    }
                },
            }
        };
        ui::erase(lines);
        Ok(answer)
    }

    fn choice(&mut self, question: &str) -> io::Result<String> {
        line(question, &mut self.0)
    }
}

fn line(question: &str, input: &mut impl BufRead) -> io::Result<String> {
    print!("{question}");
    io::stdout().flush()?;
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Err(io::Error::other("setup cancelled, nothing written"));
    }
    Ok(line.trim().to_string())
}

const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;
const KEY_ENTER: u16 = 28;
const KEY_KPENTER: u16 = 96;
/// Up, left, right, down.
const ARROW_CODES: [(u16, &str); 4] = [(103, "Up"), (105, "Left"), (106, "Right"), (108, "Down")];
const MODIFIER_CODES: [(u16, u8); 8] = [
    (input::KEY_LEFTMETA, SUPER),
    (input::KEY_RIGHTMETA, SUPER),
    (input::KEY_LEFTALT, ALT),
    (input::KEY_RIGHTALT, ALT),
    (input::KEY_LEFTCTRL, CTRL),
    (input::KEY_RIGHTCTRL, CTRL),
    (input::KEY_LEFTSHIFT, SHIFT),
    (input::KEY_RIGHTSHIFT, SHIFT),
];

/// The keyboards, grabbed until dropped.
pub struct Keys {
    events: Receiver<(u16, i32)>,
    devices: Vec<File>,
    /// Each key's name in the compositor's keymap, by evdev code.
    names: HashMap<u16, String>,
    press: Press,
    /// Right Alt is AltGr in the keymap: a key for characters, no Alt for
    /// the compositor's shortcuts.
    altgr: bool,
    /// What the line under the question says, until a modifier goes down.
    said: Option<&'static str>,
}

impl Keys {
    pub fn open() -> io::Result<Keys> {
        let keymap = keymap()?;
        let names = names(&keymap);
        crate::log::line(&format!(
            "keymap: {} bytes, {} keys named, code 16 = {:?}",
            keymap.len(),
            names.len(),
            names.get(&16)
        ));
        let (tx, events) = mpsc::channel();
        let mut devices = Vec::new();
        for (path, _) in input::scan()
            .into_iter()
            .filter(|(_, kind)| *kind == Kind::Keyboard)
        {
            let opened = File::open(&path);
            crate::log::line(&format!(
                "keyboard {}: {:?}",
                path.display(),
                opened.as_ref().map(|_| "open")
            ));
            let Ok(device) = opened else {
                continue;
            };
            let reader = device.try_clone()?;
            let tx = tx.clone();
            thread::spawn(move || read(reader, tx));
            devices.push(device);
        }
        if devices.is_empty() {
            return Err(io::Error::other(
                "no keyboard can be read in /dev/input (the input group is needed)",
            ));
        }
        let altgr = names
            .get(&input::KEY_RIGHTALT)
            .is_some_and(|n| n == "ISO_Level3_Shift");
        let keys = Keys {
            events,
            devices,
            names,
            press: Press::default(),
            said: None,
            altgr,
        };
        settle(&keys.devices);
        for device in &keys.devices {
            input::grab(device, true)?;
        }
        crate::log::line(&format!("grabbed {} keyboards", keys.devices.len()));
        Ok(keys)
    }

    /// Key events until `step` gives an answer, the keys held drawn after
    /// each when `live` says what completes them.
    fn until<T>(
        &mut self,
        live: Option<Want>,
        mut step: impl FnMut(&mut Self, u16, bool) -> Step<T>,
    ) -> io::Result<T> {
        loop {
            let (code, value) = match self.events.recv_timeout(Duration::from_secs(120)) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    println!();
                    return Err(io::Error::other("no key for two minutes, setup stopped"));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("the keyboards went away"))
                }
            };
            crate::log::line(&format!("key {code} {value}"));
            if self.altgr && code == input::KEY_RIGHTALT {
                if value == 1 {
                    self.said = Some("AltGr is not Alt in shortcuts: use the left Alt");
                }
                if let Some(want) = live {
                    self.draw(want);
                }
                continue;
            }
            if value == 1 && MODIFIER_CODES.iter().any(|m| m.0 == code) {
                self.said = None;
            }
            match step(self, code, value == 1) {
                Step::Wait => {}
                Step::Say(text) => self.said = Some(text),
                Step::Done(answer) => return Ok(answer),
                Step::Cancel => {
                    println!();
                    return Err(io::Error::other("setup cancelled with Escape"));
                }
            }
            if let Some(want) = live {
                self.draw(want);
            }
        }
    }

    /// The line under the question: the modifiers held, what completes
    /// them, and the last thing to say.
    fn draw(&self, want: Want) {
        let held = Combo {
            mods: self.press.held,
            key: None,
        };
        let names = held.mod_names().collect::<Vec<_>>().join(" + ");
        let (held, rest) = match (names.is_empty(), want) {
            (_, Want::Bare) => (ui::dim("press the key…"), String::new()),
            (true, _) => (ui::dim("hold the keys…"), String::new()),
            (false, Want::Arrows(dirs)) => {
                (ui::bold(&names), format!(" + {}", keys::directions(dirs)))
            }
            (false, Want::Key) => (ui::bold(&names), " + _".into()),
            (false, Want::Modifiers) => (ui::bold(&names), "   let go to confirm".into()),
        };
        let said = self.said.map_or(String::new(), |text| {
            format!("   {}", ui::yellow(&format!("⚠ {text}")))
        });
        ui::live(&format!("{held}{}{said}", ui::dim(&rest)));
    }
}

impl Ask for Keys {
    fn help(&self) -> &'static str {
        "Hold the modifiers, then press an arrow or the key; for the pan, hold them and let go.\n\
         Enter: keep the key shown (none on a first run) · Backspace: turn it off · Esc: quit"
    }

    fn combo(&mut self, name: &str, what: &str, shown: &str, want: Want) -> io::Result<Answer> {
        ui::question(name, what, shown);
        self.press.most = 0;
        self.said = None;
        self.draw(want);
        let answer = self.until(Some(want), |keys, code, down| {
            let name = keys.names.get(&code).cloned();
            keys.press.step(want, code, down, name.as_deref())
        })?;
        ui::erase(1);
        Ok(answer)
    }

    fn choice(&mut self, question: &str) -> io::Result<String> {
        print!("{question}");
        io::stdout().flush()?;
        let answer = self.until(None, |keys, code, down| match code {
            _ if keys.press.track(code, down) || !down => Step::Wait,
            KEY_ESC => Step::Cancel,
            KEY_ENTER | KEY_KPENTER => Step::Done(String::new()),
            _ => Step::Done(keys.names.get(&code).cloned().unwrap_or_default()),
        })?;
        println!("{answer}");
        Ok(answer)
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        settle(&self.devices);
        for device in &self.devices {
            let _ = input::grab(device, false);
        }
        crate::log::line("keyboards released");
    }
}

/// Waits, a second at most, until no key is down: a grab or its end would
/// otherwise hide a release from the compositor, which would repeat the key.
fn settle(devices: &[File]) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1)
        && devices
            .iter()
            .any(|d| input::any_key_down(d).unwrap_or(false))
    {
        thread::sleep(Duration::from_millis(20));
    }
}

fn read(mut device: File, tx: Sender<(u16, i32)>) {
    let mut buf = [0u8; 24];
    while device.read_exact(&mut buf).is_ok() {
        let (ty, code, value) = input::parse_event(&buf);
        if ty == EV_KEY && value != 2 && tx.send((code, value)).is_err() {
            return;
        }
    }
}

enum Step<T> {
    Wait,
    Say(&'static str),
    Done(T),
    Cancel,
}

/// The modifiers held, and all those held since the question for the pan.
#[derive(Default)]
struct Press {
    held: u8,
    most: u8,
}

impl Press {
    /// One key going down or up; `name` is its name in the keymap.
    /// Follows the modifiers, whatever the question: false for another key.
    fn track(&mut self, code: u16, down: bool) -> bool {
        let Some(&(_, bit)) = MODIFIER_CODES.iter().find(|m| m.0 == code) else {
            return false;
        };
        if down {
            self.held |= bit;
            self.most |= bit;
        } else {
            self.held &= !bit;
        }
        true
    }

    fn step(&mut self, want: Want, code: u16, down: bool, name: Option<&str>) -> Step<Answer> {
        if self.track(code, down) {
            // the pan: every modifier held, once all are let go
            if !down && want == Want::Modifiers && self.held == 0 && self.most != 0 {
                return Step::Done(Answer::Combo(Combo {
                    mods: self.most,
                    key: None,
                }));
            }
            return Step::Wait;
        }
        if !down {
            return Step::Wait;
        }
        // the arrows by their code, should the keymap not name them
        let arrow = ARROW_CODES.iter().find(|a| a.0 == code).map(|a| a.1);
        let key = arrow.or_else(|| name.and_then(keys::key_name));
        let combo = |key: Option<&str>| Combo {
            mods: self.held,
            key: key.map(String::from),
        };
        match (code, self.held, want) {
            (KEY_ESC, _, _) => Step::Cancel,
            (KEY_ENTER | KEY_KPENTER, 0, _) => Step::Done(Answer::Keep),
            (KEY_BACKSPACE, 0, _) => Step::Done(Answer::Off),
            (_, _, Want::Modifiers) => {
                self.most = 0;
                Step::Say("only modifiers here: hold them, then let go")
            }
            (_, _, Want::Bare) => match key {
                Some(key) => Step::Done(Answer::Combo(combo(Some(key)))),
                None => Step::Say("setup does not know this key: pick another"),
            },
            (_, 0, _) => Step::Say("hold at least one modifier with it"),
            (_, _, Want::Arrows(dirs)) => match key.filter(|k| dirs.iter().any(|d| d == k)) {
                Some(_) => Step::Done(Answer::Combo(combo(None))),
                None => Step::Say("press a direction key while holding the modifiers"),
            },
            (_, _, Want::Key) => match key {
                Some(key) => Step::Done(Answer::Combo(combo(Some(key)))),
                None => Step::Say("setup does not know this key: pick another"),
            },
        }
    }
}

/// The compositor's keymap, as XKB text.
fn keymap() -> io::Result<String> {
    let conn = Connection::connect_to_env().map_err(io::Error::other)?;
    let (globals, mut queue) = registry_queue_init::<Keymap>(&conn).map_err(io::Error::other)?;
    let seat: wl_seat::WlSeat = globals
        .bind(&queue.handle(), 1..=7, ())
        .map_err(io::Error::other)?;
    let _keyboard = seat.get_keyboard(&queue.handle(), ());
    let mut keymap = Keymap(None);
    for _ in 0..3 {
        if let Some(text) = keymap.0.take() {
            return Ok(text);
        }
        queue.roundtrip(&mut keymap).map_err(io::Error::other)?;
    }
    keymap
        .0
        .ok_or_else(|| io::Error::other("the compositor sent no keymap"))
}

struct Keymap(Option<String>);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Keymap {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Keymap {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Keymap {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Keymap {
            format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
            fd,
            size,
        } = event
        {
            // from the start: the compositor may share one file, and its offset, among clients
            let mut text = vec![0; size as usize];
            if File::from(fd).read_exact_at(&mut text, 0).is_ok() {
                state.0 = Some(
                    String::from_utf8_lossy(&text)
                        .trim_end_matches('\0')
                        .to_string(),
                );
            }
        }
    }
}

/// A keysym by name, as most keymaps give it, or by number (`0x61`), as
/// Umbriel's does: named for the keys setup knows.
fn symbol(text: &str) -> String {
    let Some(number) = text
        .strip_prefix("0x")
        .and_then(|h| u32::from_str_radix(h, 16).ok())
    else {
        return text.to_string();
    };
    const PUNCTUATION: [(u32, &str); 13] = [
        (0x20, "space"),
        (0x27, "apostrophe"),
        (0x2c, "comma"),
        (0x2d, "minus"),
        (0x2e, "period"),
        (0x2f, "slash"),
        (0x3b, "semicolon"),
        (0x3d, "equal"),
        (0x5b, "bracketleft"),
        (0x5c, "backslash"),
        (0x5d, "bracketright"),
        (0x60, "grave"),
        (0xff0d, "Return"),
    ];
    const SPECIAL: [(u32, &str); 14] = [
        (0xff08, "BackSpace"),
        (0xff09, "Tab"),
        (0xff1b, "Escape"),
        (0xff50, "Home"),
        (0xff51, "Left"),
        (0xff52, "Up"),
        (0xff53, "Right"),
        (0xff54, "Down"),
        (0xff55, "Prior"),
        (0xff56, "Next"),
        (0xff57, "End"),
        (0xff63, "Insert"),
        (0xffff, "Delete"),
        (0xfe03, "ISO_Level3_Shift"),
    ];
    match number {
        0x30..=0x39 | 0x61..=0x7a => char::from(number as u8).to_string(),
        0x41..=0x5a => char::from(number as u8).to_ascii_lowercase().to_string(),
        0xffbe..=0xffc9 => format!("F{}", number - 0xffbe + 1),
        _ => PUNCTUATION
            .iter()
            .chain(&SPECIAL)
            .find(|p| p.0 == number)
            .map_or(text.to_string(), |p| p.1.to_string()),
    }
}

/// Each key's first symbol in an XKB keymap, by evdev code (XKB's less 8).
fn names(keymap: &str) -> HashMap<u16, String> {
    let mut codes = HashMap::new();
    for line in keymap.lines() {
        let line = line.trim().trim_end_matches(';');
        let (name, value) = match line.strip_prefix("alias ") {
            Some(alias) => match alias.split_once('=') {
                Some((name, target)) => (name, codes.get(target.trim()).copied()),
                None => continue,
            },
            None => match line.split_once('=') {
                Some((name, value)) => (name, value.trim().parse::<u16>().ok()),
                None => continue,
            },
        };
        let name = name.trim();
        if let (true, Some(code)) = (name.starts_with('<') && name.ends_with('>'), value) {
            codes.insert(name.to_string(), code);
        }
    }
    let mut names = HashMap::new();
    for part in keymap.split("key <").skip(1) {
        let Some((name, rest)) = part.split_once('>') else {
            continue;
        };
        let Some(&code) = codes.get(&format!("<{name}>")) else {
            continue;
        };
        // `symbols[1]= [ a, A ]`, or `[ a, A ]` alone
        let rest = rest
            .split_once("symbols[")
            .map_or(rest, |(_, r)| r.split_once("]=").map_or(r, |(_, r)| r));
        let Some(open) = rest.find('[') else { continue };
        let first = rest[open + 1..]
            .split([',', ']'])
            .next()
            .unwrap_or_default()
            .trim();
        if !first.is_empty() && code >= 8 {
            names.insert(code - 8, symbol(first));
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYMAP: &str = r#"xkb_keymap {
xkb_keycodes "(unnamed)" {
	minimum = 8;
	<ESC>                = 9;
	<AC01>               = 38;
	<AD01>               = 24;
	<AB01>               = 52;
	<AE01>               = 10;
	alias <QWER>         = <AD01>;
};
xkb_symbols "(unnamed)" {
	name[Group1]="French";
	key <ESC>                {	[          Escape ] };
	key <AE01>               {	[       ampersand,               1,     onesuperior ] };
	key <AD01>               {
		type= "FOUR_LEVEL_SEMIALPHABETIC",
		symbols[1]= [               a,               A,              ae,              AE ]
	};
	key <AC01>               {	[               q,               Q ] };
	key <AB01>               {	[               w,               W ] };
};
};"#;

    #[test]
    fn keysyms_by_number_are_named() {
        assert_eq!(symbol("0x61"), "a");
        assert_eq!(symbol("0x51"), "q");
        assert_eq!(symbol("0xff0d"), "Return");
        assert_eq!(symbol("0xffc1"), "F4");
        assert_eq!(symbol("0x2c"), "comma");
        assert_eq!(symbol("0xfe03"), "ISO_Level3_Shift");
        assert_eq!(symbol("0x26"), "0x26", "ampersand: not a key setup knows");
        assert_eq!(symbol("eacute"), "eacute");
    }

    #[test]
    fn names_keys_as_the_keymap_does() {
        let names = names(KEYMAP);
        // AZERTY: the key in QWERTY's Q place is A, the one in its A place is Q
        assert_eq!(names.get(&16).map(String::as_str), Some("a"));
        assert_eq!(names.get(&30).map(String::as_str), Some("q"));
        assert_eq!(names.get(&44).map(String::as_str), Some("w"));
        assert_eq!(names.get(&2).map(String::as_str), Some("ampersand"));
        assert_eq!(names.get(&1).map(String::as_str), Some("Escape"));
    }

    /// The answer to a run of (code, down) events.
    fn run(want: Want, events: &[(u16, bool)]) -> Vec<String> {
        let names = names(KEYMAP);
        let mut press = Press::default();
        events
            .iter()
            .filter_map(|&(code, down)| {
                match press.step(want, code, down, names.get(&code).map(String::as_str)) {
                    Step::Wait => None,
                    Step::Say(text) => Some(format!("say: {text}")),
                    Step::Done(Answer::Keep) => Some("keep".into()),
                    Step::Done(Answer::Off) => Some("off".into()),
                    Step::Done(Answer::Combo(c)) => Some(c.to_string()),
                    Step::Cancel => Some("cancel".into()),
                }
            })
            .collect()
    }

    fn arrows() -> [String; 4] {
        keys::ARROWS.map(String::from)
    }

    const SUPER_DOWN: (u16, bool) = (input::KEY_LEFTMETA, true);
    const SUPER_UP: (u16, bool) = (input::KEY_LEFTMETA, false);

    #[test]
    fn modifiers_and_an_arrow() {
        let shift = (input::KEY_LEFTSHIFT, true);
        assert_eq!(
            run(Want::Arrows(&arrows()), &[SUPER_DOWN, shift, (105, true)]),
            ["Super+Shift"]
        );
        assert_eq!(
            run(Want::Arrows(&arrows()), &[(105, true)]),
            ["say: hold at least one modifier with it"]
        );
        assert_eq!(
            run(Want::Arrows(&arrows()), &[SUPER_DOWN, (30, true)])[0],
            "say: press a direction key while holding the modifiers"
        );
    }

    #[test]
    fn direction_keys_of_ones_own_and_a_key_alone() {
        let vim = keys::VIM.map(String::from);
        let mut press = Press::default();
        press.step(Want::Arrows(&vim), input::KEY_LEFTMETA, true, None);
        let l = press.step(Want::Arrows(&vim), 38, true, Some("l"));
        assert!(matches!(
            l,
            Step::Done(Answer::Combo(Combo {
                mods: SUPER,
                key: None
            }))
        ));
        assert_eq!(
            run(Want::Arrows(&vim), &[SUPER_DOWN, (105, true)])[0],
            "say: press a direction key while holding the modifiers"
        );
        assert_eq!(run(Want::Bare, &[(30, true)]), ["Q"], "AZERTY Q, alone");
    }

    #[test]
    fn modifiers_and_a_key_named_by_the_layout() {
        assert_eq!(
            run(Want::Key, &[SUPER_DOWN, (16, true)]),
            ["Super+A"],
            "AZERTY A"
        );
        assert_eq!(
            run(Want::Key, &[SUPER_DOWN, (2, true)]),
            ["say: setup does not know this key: pick another"]
        );
    }

    #[test]
    fn modifiers_let_go_during_another_question_are_let_go() {
        let mut press = Press::default();
        press.step(Want::Key, input::KEY_LEFTMETA, true, None);
        // the conflict question reads the release
        assert!(press.track(input::KEY_LEFTMETA, false));
        assert!(matches!(
            press.step(Want::Key, KEY_ENTER, true, None),
            Step::Done(Answer::Keep)
        ));
    }

    #[test]
    fn enter_backspace_and_escape() {
        assert_eq!(run(Want::Key, &[(KEY_ENTER, true)]), ["keep"]);
        assert_eq!(
            run(Want::Arrows(&arrows()), &[(KEY_BACKSPACE, true)]),
            ["off"]
        );
        assert_eq!(
            run(Want::Modifiers, &[SUPER_DOWN, (KEY_ESC, true)]),
            ["cancel"]
        );
    }

    #[test]
    fn the_pan_is_every_modifier_held_once_let_go() {
        let alt = input::KEY_LEFTALT;
        let events = [SUPER_DOWN, (alt, true), (alt, false), SUPER_UP];
        assert_eq!(run(Want::Modifiers, &events), ["Super+Alt"]);
        let key = [SUPER_DOWN, (16, true), SUPER_UP, (alt, true), (alt, false)];
        assert_eq!(
            run(Want::Modifiers, &key),
            ["say: only modifiers here: hold them, then let go", "Alt"]
        );
    }
}
