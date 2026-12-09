//! Hyprland's Lua config: `hyprland.lua` requires our file.

use super::Target;

pub const TARGET: Target = Target {
    name: "hyprland",
    main: "hypr/hyprland.lua",
    ours: "hypr/infinite-desktop.lua",
    comment: "--",
    include: r#"require("infinite-desktop")"#,
    at_top: false,
    render,
    insert: None,
    warn: None,
    reload: "Reload Hyprland's config: hyprctl reload",
};

fn render(exe: &str) -> String {
    // a Lua string of a shell command
    let exec = |command: &str| format!("{:?}", format!("{} {command}", super::sh(exe)));
    let mut out = format!(
        "hl.on(\"hyprland.start\", function () hl.exec_cmd({}) end)\n",
        exec("daemon")
    );
    for (key, command) in super::BINDS {
        out += &format!(
            "-- hl.bind(\"SUPER + {}\", hl.dsp.exec_cmd({}))\n",
            key.to_lowercase(),
            exec(command)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_daemon_and_the_keys() {
        let text = render("/bin/i");
        assert!(text.starts_with(
            "hl.on(\"hyprland.start\", function () hl.exec_cmd(\"/bin/i daemon\") end)\n"
        ));
        assert!(text.contains("\n-- hl.bind(\"SUPER + d\", hl.dsp.exec_cmd(\"/bin/i toggle\"))\n"));
        let spaced = render("/a b/i");
        assert!(
            spaced.contains(r#"hl.exec_cmd("'/a b/i' daemon")"#),
            "{spaced}"
        );
    }
}
