//! Umbriel: `config.toml` includes our file in `[include.optional]`. Umbriel
//! applies the including file last, so the user's own keys win.

use super::Target;

pub const TARGET: Target = Target {
    name: "umbriel",
    main: "umbriel/config.toml",
    ours: "umbriel/infinite-desktop.toml",
    comment: "#",
    include: "[include.optional]\nfiles = [\"infinite-desktop.toml\"]",
    at_top: false,
    render,
    insert: Some(insert),
    warn: Some(warn),
    reload: "Umbriel reloads its config by itself.",
};

fn render(exe: &str) -> String {
    let exe = super::sh(exe);
    // TOML strings, escaped as Rust escapes them
    let mut out = format!(
        "[general]\nautostart = [{:?}]\n\n[keybinds]\n",
        format!("{exe} daemon")
    );
    for (key, command) in super::BINDS {
        let spawn = format!("spawn {exe} {command}");
        out += &format!("# \"Super+{}\" = {spawn:?}\n", super::capital(key));
    }
    out
}

/// TOML cannot declare `[include.optional]` twice: when config.toml has one,
/// our file goes first in its `files`, which the line after the marker names.
fn insert(main: &str, marker: &str) -> Option<Result<String, String>> {
    let cannot = || {
        Err(
            "add \"infinite-desktop.toml\" to the files of [include.optional] in config.toml"
                .into(),
        )
    };
    let lines: Vec<&str> = main.split_inclusive('\n').collect();
    let header = |l: &str| l.split('#').next().unwrap_or_default().trim() == "[include.optional]";
    let Some(start) = lines.iter().position(|l| header(l)) else {
        // a dotted include.optional.files would clash with our table too
        return main
            .lines()
            .any(|l| l.trim_start().starts_with("include.optional"))
            .then(cannot);
    };
    let mut section = lines[start + 1..]
        .iter()
        .take_while(|l| !l.trim_start().starts_with('['));
    let Some(i) = section
        .position(|l| l.split('=').next().is_some_and(|key| key.trim() == "files"))
        .map(|i| start + 1 + i)
    else {
        return Some(cannot());
    };
    let Some(open) = lines[i].find('[') else {
        return Some(cannot());
    };
    let (head, rest) = lines[i].split_at(open + 1);
    let entry = "\"infinite-desktop.toml\",\n";
    let placed = if rest.trim().is_empty() {
        format!("{head}{rest}{marker}\n{entry}")
    } else {
        format!("{head}\n{marker}{}\n{entry}{rest}", super::GLUED)
    };
    Some(Ok(lines[..i].concat() + &placed + &lines[i + 1..].concat()))
}

/// `autostart` is a plain list: the one in config.toml replaces ours.
fn warn(main: &str, exe: &str) -> Option<String> {
    main.lines().any(|l| l.trim_start().starts_with("autostart")).then(|| {
        format!("config.toml sets its own autostart, which replaces ours: add \"{exe} daemon\" to it")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_daemon_and_the_keys_commented_out() {
        let text = render("/bin/i");
        assert!(text.starts_with("[general]\nautostart = [\"/bin/i daemon\"]\n\n[keybinds]\n"));
        assert!(text.contains("\n# \"Super+D\" = \"spawn /bin/i toggle\"\n"));
    }

    #[test]
    fn warns_about_autostart_and_an_existing_include() {
        assert!(warn("[general]\nautostart = [\"x\"]\n", "/bin/i").is_some());
        assert!(warn("# autostart = [\"x\"]\n", "/bin/i").is_none());
        assert!(
            insert("[include]\nfiles = []\n", "#m").is_none(),
            "added at the end"
        );
        assert!(insert("include.optional.files = []\n", "#m")
            .unwrap()
            .is_err());
        assert!(insert("[include.optional]\n[general]\nfiles = []\n", "#m")
            .unwrap()
            .is_err());
    }

    #[test]
    fn goes_first_in_an_existing_list_and_leaves_it_as_it_was() {
        let one_line = "[include.optional] # x\nfiles = [\"a.toml\"]\n[general]\n";
        let several = "[include.optional]\nfiles = [\n  \"a.toml\",\n]\n";
        for text in [one_line, several, "a = 1\n[include.optional]\nfiles = []"] {
            let added = super::super::add_include(&TARGET, text).unwrap();
            assert!(added.contains("\n\"infinite-desktop.toml\",\n"), "{added}");
            assert!(super::super::has_include(&TARGET, &added));
            assert_eq!(super::super::remove_include(&TARGET, &added), text);
        }
        let added = super::super::add_include(&TARGET, one_line).unwrap();
        assert!(
            added.starts_with("[include.optional] # x\nfiles = [\n# infinite-desktop"),
            "{added}"
        );
    }
}
