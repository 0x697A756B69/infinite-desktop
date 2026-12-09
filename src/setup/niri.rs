//! niri: `config.kdl` ends with an include of our file, so our keys replace
//! the ones bound before.

use super::Target;

pub const TARGET: Target = Target {
    name: "niri",
    main: "niri/config.kdl",
    ours: "niri/infinite-desktop.kdl",
    comment: "//",
    include: r#"include optional=true "infinite-desktop.kdl""#,
    at_top: false,
    render,
    insert: None,
    warn: None,
    reload: "niri reloads its config by itself.",
};

fn render(exe: &str) -> String {
    let mut out = format!("spawn-at-startup {exe:?} \"daemon\"\nbinds {{\n");
    for (key, command) in super::BINDS {
        let args: Vec<String> = command.split(' ').map(|a| format!("{a:?}")).collect();
        out += &format!(
            "    // Super+{} {{ spawn {exe:?} {}; }}\n",
            super::capital(key),
            args.join(" ")
        );
    }
    // where the daemon turns niri's animations off
    out + "}\ninclude optional=true \"infinite-desktop-animations.kdl\"\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_spawn_with_one_string_per_argument() {
        let text = render("/bin/i");
        assert!(text.contains("    // Super+Left { spawn \"/bin/i\" \"navigate\" \"left\"; }\n"));
        assert!(text.contains("    // Super+D { spawn \"/bin/i\" \"toggle\"; }\n"));
        assert!(text.starts_with("spawn-at-startup \"/bin/i\" \"daemon\"\n"));
    }
}
