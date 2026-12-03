//! niri: `config.kdl` ends with an include of our file, so our keys replace
//! the ones bound before.

use super::keys::{self, Combo};
use super::{with_includes, Target};

pub const TARGET: Target = Target {
    name: "niri",
    main: "niri/config.kdl",
    ours: "niri/infinite-desktop.kdl",
    comment: "//",
    include: r#"include optional=true "infinite-desktop.kdl""#,
    at_top: false,
    render,
    bound: |main| Some(parse(&with_includes(main, included))),
    duplicate: "niri keeps ours, included last, and drops the other",
    insert: None,
    warn: None,
    reload: "niri reloads its config by itself.",
};

fn render(exe: &str, binds: &[(Combo, String)]) -> String {
    let mut out = format!("spawn-at-startup {exe:?} \"daemon\"\nbinds {{\n");
    for (combo, command) in binds {
        let args: Vec<String> = command.split(' ').map(|a| format!("{a:?}")).collect();
        out += &format!(
            "    {} {{ spawn {exe:?} {}; }}\n",
            combo.plus(),
            args.join(" ")
        );
    }
    // where the daemon turns niri's animations off
    out + "}\ninclude optional=true \"infinite-desktop-animations.kdl\"\n"
}

/// The path of an `include` line.
fn included(line: &str) -> Vec<String> {
    let line = line.trim();
    if !line.starts_with("include ") {
        return Vec::new();
    }
    line.rsplit('"')
        .nth(1)
        .map(String::from)
        .into_iter()
        .collect()
}

/// The keys of the `binds` sections: the first word of each line opening a block.
fn parse(lines: &[String]) -> Vec<Combo> {
    let (mut depth, mut in_binds) = (0i32, false);
    let mut out = Vec::new();
    for line in lines {
        let line = line.trim();
        // a block commented out with /- still counts its braces, and its
        // first word, /-Mod+Q, is no key
        if line.starts_with("//") {
            continue;
        }
        if depth == 0
            && (line == "binds" || line.starts_with("binds ") || line.starts_with("binds{"))
        {
            in_binds = true;
        } else if in_binds && depth == 1 && line.contains('{') {
            let word = line
                .split(|c: char| c.is_whitespace() || c == '{')
                .next()
                .unwrap_or_default();
            out.extend(keys::bound_plus(word));
        }
        depth += braces(line);
        if depth <= 0 {
            (depth, in_binds) = (0, false);
        }
    }
    out
}

/// The `{` less the `}` outside strings.
fn braces(line: &str) -> i32 {
    let (mut n, mut quoted, mut escaped) = (0, false, false);
    for c in line.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' if !quoted => n += 1,
            '}' if !quoted => n -= 1,
            _ => {}
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::keys::{SHIFT, SUPER};

    #[test]
    fn reads_the_binds_sections() {
        let text = r#"
input { keyboard { xkb { layout "fr"; } } }
binds {
    // Mod+X { spawn "x"; }
    Mod+Return hotkey-overlay-title="Terminal" { spawn "kitty"; }
    Mod+Shift+Left { move-column-left; }
    /-Mod+W {
        spawn "sh" "-c" "echo \"}\" }";
    }
    Mod+Q repeat=false {
        close-window;
    }
}
include "rice.kdl"
"#;
        let lines: Vec<String> = text.lines().map(String::from).collect();
        let got = parse(&lines);
        assert_eq!(
            got,
            [
                keys::bound(SUPER, "Return"),
                keys::bound(SUPER | SHIFT, "Left"),
                keys::bound(SUPER, "q")
            ]
        );
        assert_eq!(
            included(r#"include optional=true "rice.kdl""#),
            ["rice.kdl"]
        );
        assert!(included("spawn-at-startup \"x\"").is_empty());
    }

    #[test]
    fn writes_spawn_with_one_string_per_argument() {
        let combo = Combo::parse("Super", false).unwrap().with("Left");
        let text = render("/bin/i", &[(combo, "navigate left".into())]);
        assert!(text.contains("    Super+Left { spawn \"/bin/i\" \"navigate\" \"left\"; }\n"));
        assert!(text.starts_with("spawn-at-startup \"/bin/i\" \"daemon\"\n"));
    }
}
