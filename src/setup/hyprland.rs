//! Hyprland's Lua config: `hyprland.lua` requires our file.

use super::keys::{self, Combo, ALT, CTRL, SHIFT, SUPER};
use super::Target;
use serde_json::Value;
use std::path::Path;
use std::process::Command;

pub const TARGET: Target = Target {
    name: "hyprland",
    main: "hypr/hyprland.lua",
    ours: "hypr/infinite-desktop.lua",
    comment: "--",
    include: r#"require("infinite-desktop")"#,
    at_top: false,
    render,
    bound,
    duplicate: "Hyprland runs both actions",
    insert: None,
    warn: None,
    reload: "Reload Hyprland's config: hyprctl reload",
};

fn render(exe: &str, binds: &[(Combo, String)]) -> String {
    // a Lua string of a shell command
    let exec = |command: &str| format!("{:?}", format!("{} {command}", super::sh(exe)));
    let mut out = format!(
        "hl.on(\"hyprland.start\", function () hl.exec_cmd({}) end)\n",
        exec("daemon")
    );
    for (combo, command) in binds {
        out += &format!(
            "hl.bind(\"{}\", hl.dsp.exec_cmd({}))\n",
            combo.hyprland(),
            exec(command)
        );
    }
    out
}

/// The running Hyprland's keys: None when it does not answer.
fn bound(_: &Path) -> Option<Vec<Combo>> {
    let out = Command::new("hyprctl")
        .args(["binds", "-j"])
        .output()
        .ok()?;
    parse(&out.stdout)
}

fn parse(json: &[u8]) -> Option<Vec<Combo>> {
    let Ok(Value::Array(binds)) = serde_json::from_slice(json) else {
        return None;
    };
    const BITS: [(u64, u8); 4] = [(1, SHIFT), (4, CTRL), (8, ALT), (64, SUPER)];
    binds
        .iter()
        .filter(|b| {
            !b["arg"]
                .as_str()
                .unwrap_or_default()
                .contains("infinite-desktop")
        })
        .filter_map(|b| {
            let mask = b["modmask"].as_u64()?;
            let mods = BITS
                .iter()
                .filter(|(m, _)| mask & m != 0)
                .fold(0, |bits, (_, bit)| bits | bit);
            Some(keys::bound(mods, b["key"].as_str()?))
        })
        .collect::<Vec<_>>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_hyprctl_binds_ours_aside() {
        let json = br#"[
            {"modmask": 64, "key": "Return", "arg": "kitty"},
            {"modmask": 65, "key": "left", "arg": "movewindow l"},
            {"modmask": 64, "key": "d", "arg": "/usr/bin/infinite-desktop toggle"}
        ]"#;
        let got = parse(json).unwrap();
        assert_eq!(
            got,
            [
                keys::bound(SUPER, "Return"),
                keys::bound(SUPER | SHIFT, "Left")
            ]
        );
        assert!(parse(b"not json").is_none());
    }

    #[test]
    fn writes_the_daemon_and_the_keys() {
        let combo = Combo::parse("Super+D", true).unwrap();
        let text = render("/bin/i", &[(combo, "toggle".into())]);
        assert_eq!(
            text,
            "hl.on(\"hyprland.start\", function () hl.exec_cmd(\"/bin/i daemon\") end)\n\
             hl.bind(\"SUPER + d\", hl.dsp.exec_cmd(\"/bin/i toggle\"))\n"
        );
        let spaced = render("/a b/i", &[]);
        assert!(
            spaced.contains(r#"hl.exec_cmd("'/a b/i' daemon")"#),
            "{spaced}"
        );
    }
}
