//! The key combinations `setup` asks for, typed as `Super+Shift` or
//! `Super+D`, and their spelling for each compositor.

use crate::input::Modifier;
use std::fmt;

pub const SUPER: u8 = Modifier::Super as u8;
pub const ALT: u8 = Modifier::Alt as u8;
pub const CTRL: u8 = Modifier::Ctrl as u8;
pub const SHIFT: u8 = Modifier::Shift as u8;

/// Display order of the modifiers.
const MODS: [(u8, &str); 4] = [
    (SUPER, "Super"),
    (CTRL, "Ctrl"),
    (ALT, "Alt"),
    (SHIFT, "Shift"),
];

/// Modifiers and, unless the arrows or the mouse complete it, a key named
/// as XKB names it (`d`, `Return`, `Left`).
#[derive(Clone, Debug, PartialEq)]
pub struct Combo {
    pub mods: u8,
    pub key: Option<String>,
}

pub const ARROWS: [&str; 4] = ["Left", "Right", "Up", "Down"];
/// H, J, K and L as left, right, up, down, as in vim.
pub const VIM: [&str; 4] = ["h", "l", "k", "j"];

/// Direction keys for display: `←→↑↓` for the arrows, else `H/L/K/J`.
pub fn directions(dirs: &[String; 4]) -> String {
    if dirs.iter().zip(ARROWS).all(|(d, a)| d == a) {
        "←→↑↓".into()
    } else {
        let names: Vec<String> = dirs
            .iter()
            .map(|d| {
                Combo {
                    mods: 0,
                    key: Some(d.clone()),
                }
                .plus()
            })
            .collect();
        names.join("/")
    }
}

impl Combo {
    /// `Super+Shift` (with `key` false) or `Super+D` (with `key` true).
    pub fn parse(text: &str, key: bool) -> Result<Combo, String> {
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let (mut mods, mut name) = (0, None);
        for (i, part) in parts.iter().enumerate() {
            match modifier(part) {
                Some(bit) if mods & bit != 0 => return Err(format!("{part} appears twice")),
                Some(bit) => mods |= bit,
                None if key && i == parts.len() - 1 => {
                    name = Some(key_name(part).ok_or_else(|| format!("unknown key: {part}"))?)
                }
                None if part.is_empty() => return Err("empty part between two +".into()),
                None => return Err(format!("not a modifier: {part}")),
            }
        }
        match (key, name, mods) {
            (true, None, _) => Err("missing the key after the modifiers, as in Super+D".into()),
            (_, _, 0) => Err("at least one modifier is needed".into()),
            (_, name, mods) => Ok(Combo {
                mods,
                key: name.map(String::from),
            }),
        }
    }

    /// The same modifiers with `key`.
    pub fn with(&self, key: &str) -> Combo {
        Combo {
            mods: self.mods,
            key: Some(key.to_string()),
        }
    }

    /// The modifiers' names, in display order.
    pub fn mod_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        MODS.iter()
            .filter(|(bit, _)| self.mods & bit != 0)
            .map(|&(_, name)| name)
    }

    /// `Super+Shift+Left`, the spelling niri and Umbriel read; letters in capitals.
    pub fn plus(&self) -> String {
        let mut parts: Vec<String> = self.mod_names().map(String::from).collect();
        parts.extend(self.key.as_deref().map(capital));
        parts.join("+")
    }

    /// `SUPER + SHIFT + left`, for Hyprland's `hl.bind`.
    pub fn hyprland(&self) -> String {
        let key = self.key.as_deref().map(str::to_lowercase);
        let mods = self.mod_names().map(str::to_uppercase);
        mods.chain(key).collect::<Vec<_>>().join(" + ")
    }

    /// `SUPER+SHIFT,Left`, for mango's `bind=`.
    pub fn mango(&self) -> String {
        let mods: Vec<String> = self.mod_names().map(str::to_uppercase).collect();
        let mods = mods.join("+");
        format!("{mods},{}", self.key.as_deref().unwrap_or_default())
    }
}

impl fmt::Display for Combo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.plus())
    }
}

/// The bit of a modifier, under the names the compositors give it; `Mod` is Super.
pub fn modifier(name: &str) -> Option<u8> {
    match name.to_lowercase().as_str() {
        "super" | "mod" | "win" | "logo" => Some(SUPER),
        "ctrl" | "control" => Some(CTRL),
        "alt" => Some(ALT),
        "shift" => Some(SHIFT),
        _ => None,
    }
}

/// The XKB name of a key `setup` accepts, whatever its case.
pub fn key_name(name: &str) -> Option<&'static str> {
    const NAMES: [&str; 26] = [
        "Left",
        "Right",
        "Up",
        "Down",
        "Return",
        "space",
        "Tab",
        "Escape",
        "BackSpace",
        "Delete",
        "Home",
        "End",
        "Insert",
        "Prior",
        "Next",
        "comma",
        "period",
        "slash",
        "semicolon",
        "minus",
        "equal",
        "grave",
        "apostrophe",
        "bracketleft",
        "bracketright",
        "backslash",
    ];
    const LETTERS: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
    const F: [&str; 12] = [
        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    ];
    let lower = name.to_lowercase();
    let alias = match lower.as_str() {
        "enter" => "return",
        "esc" => "escape",
        "pageup" | "page_up" => "prior",
        "pagedown" | "page_down" => "next",
        other => other,
    };
    if alias.len() == 1 {
        let i = LETTERS.find(alias)?;
        return Some(&LETTERS[i..=i]);
    }
    NAMES
        .iter()
        .chain(&F)
        .find(|n| n.eq_ignore_ascii_case(alias))
        .copied()
}

/// A key bound in the user's config, for comparison: our name when we know
/// the key, else its own name in lower case.
pub fn bound(mods: u8, key: &str) -> Combo {
    let key = key_name(key).map_or_else(|| key.to_lowercase(), String::from);
    Combo {
        mods,
        key: Some(key),
    }
}

/// `"a+b+c"` as a `bound` combination, or None when a part before the key is
/// no modifier.
pub fn bound_plus(text: &str) -> Option<Combo> {
    let (mods, key) = text.rsplit_once('+').unwrap_or(("", text));
    let mods = mods
        .split('+')
        .filter(|m| !m.is_empty())
        .try_fold(0, |bits, m| Some(bits | modifier(m)?))?;
    Some(bound(mods, key))
}

fn capital(key: &str) -> String {
    let mut chars = key.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_and_keys_in_any_case() {
        assert_eq!(
            Combo::parse("super+SHIFT", false),
            Ok(Combo {
                mods: SUPER | SHIFT,
                key: None
            })
        );
        assert_eq!(
            Combo::parse("Mod + d", true),
            Ok(Combo {
                mods: SUPER,
                key: Some("d".into())
            })
        );
        assert_eq!(
            Combo::parse("Super+enter", true).unwrap().key.as_deref(),
            Some("Return")
        );
        assert_eq!(
            Combo::parse("Ctrl+f5", true).unwrap().key.as_deref(),
            Some("F5")
        );
        assert_eq!(
            Combo::parse("Ctrl+PageUp", true).unwrap().key.as_deref(),
            Some("Prior")
        );
    }

    #[test]
    fn rejects_bad_combinations() {
        assert!(Combo::parse("Super+Super", false).is_err());
        assert!(Combo::parse("Super+D", false).is_err(), "no key for arrows");
        assert!(Combo::parse("Super", true).is_err(), "toggle needs a key");
        assert!(Combo::parse("Super+Hyper+D", true).is_err());
        assert!(Combo::parse("Super+XF86Foo", true).is_err());
        assert!(Combo::parse("Super++D", true).is_err());
        assert!(Combo::parse("D", false).is_err());
        assert!(
            Combo::parse("d", true).is_err(),
            "a bare key would take the letter"
        );
    }

    #[test]
    fn spells_each_compositor() {
        let c = Combo::parse("Shift+Super", false).unwrap().with("Left");
        assert_eq!(c.plus(), "Super+Shift+Left");
        assert_eq!(c.hyprland(), "SUPER + SHIFT + left");
        assert_eq!(c.mango(), "SUPER+SHIFT,Left");
        let d = Combo::parse("Super+Ctrl+d", true).unwrap();
        assert_eq!(d.plus(), "Super+Ctrl+D");
        assert_eq!(d.hyprland(), "SUPER + CTRL + d");
        assert_eq!(d.mango(), "SUPER+CTRL,d");
    }

    #[test]
    fn compares_bound_keys_by_name() {
        let ours = Combo::parse("Super+Return", true).unwrap();
        assert_eq!(bound_plus("Mod+enter"), Some(ours.clone()));
        assert_eq!(bound(SUPER, "RETURN"), ours);
        assert_eq!(
            bound_plus("Mod+XF86AudioMute").unwrap().key.as_deref(),
            Some("xf86audiomute")
        );
        assert_eq!(
            bound_plus("Mod"),
            Some(bound(0, "Mod")),
            "a modifier bound alone"
        );
        assert_eq!(bound_plus("Hyper+X"), None);
    }
}
