//! `infinite-desktop setup`: writes a file of ours that the compositor's
//! config includes, with the daemon's startup line and our keys commented
//! out, and adds the include line if it is missing. The user's own config
//! gets that one line and nothing else; the keys are changed by hand.

mod hyprland;
mod mango;
mod niri;
mod ui;
mod umbriel;

use crate::config;
use std::env;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// Given the user's config and our marker, the config with the include, why it
/// cannot be added, or None to add it at the top or the end.
type Insert = fn(&str, &str) -> Option<Result<String, String>>;

/// What `setup` needs to know about one compositor.
pub struct Target {
    pub name: &'static str,
    /// The user's config and our file, under `$XDG_CONFIG_HOME`.
    pub main: &'static str,
    pub ours: &'static str,
    pub comment: &'static str,
    /// The lines that include our file, after our marker line.
    pub include: &'static str,
    /// Include at the top of the user's config rather than at the end.
    pub at_top: bool,
    /// Our file's text after the header: the daemon at startup, then
    /// `BINDS`, commented out.
    pub render: fn(exe: &str) -> String,
    /// Places the include itself.
    pub insert: Option<Insert>,
    /// A warning about the user's config once ours is in place.
    pub warn: Option<fn(main: &str, exe: &str) -> Option<String>>,
    pub reload: &'static str,
}

const TARGETS: [&Target; 4] = [
    &hyprland::TARGET,
    &niri::TARGET,
    &mango::TARGET,
    &umbriel::TARGET,
];

/// Our keys, all with Super: the key as XKB names it, the command.
pub const BINDS: [(&str, &str); 6] = [
    ("Left", "navigate left"),
    ("Right", "navigate right"),
    ("Up", "navigate up"),
    ("Down", "navigate down"),
    ("d", "toggle"),
    ("g", "spread"),
];

const MARKER: &str =
    "infinite-desktop: added by `infinite-desktop setup`, removed by `setup --remove`";
/// Ends a marker whose line had no newline before it in the user's config:
/// `remove_include` takes that newline away again.
pub const GLUED: &str = " (joined to the line above)";
const HELP: &str =
    "usage: infinite-desktop setup [--compositor hyprland|niri|mango|umbriel] [--remove] [--force]";
/// The daemon's config.json when there is none: the pan keys, to change by hand.
const SETTINGS: &str = "{\n  \"pan\": [\"super\", \"alt\"]\n}\n";

/// Runs setup; an error names the log, setup.log.
pub fn run(args: &[&str]) -> io::Result<()> {
    run_logged(args).map_err(|e| {
        let log = crate::log::dir().join("setup.log");
        io::Error::other(format!("{e} (log: {})", ui::path(&log)))
    })
}

fn run_logged(args: &[&str]) -> io::Result<()> {
    let (mut forced, mut remove, mut force) = (None, false, false);
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--remove" => remove = true,
            "--force" => force = true,
            "--compositor" => forced = Some(*args.next().ok_or_else(|| io::Error::other(HELP))?),
            _ => return Err(io::Error::other(HELP)),
        }
    }
    if Path::new("/etc/NIXOS").exists() && !force {
        return Err(io::Error::other(
            "on NixOS, set the keys with the Home Manager module's \
             programs.infinite-desktop.keybinds options (--force runs setup anyway)",
        ));
    }
    let target = match forced {
        Some(name) => TARGETS.iter().find(|t| t.name == name).ok_or_else(|| {
            io::Error::other(format!("unknown compositor {name}; {}", supported()))
        })?,
        None => detect().ok_or_else(|| {
            io::Error::other(format!(
                "no compositor found; {}, or pass --compositor",
                supported()
            ))
        })?,
    };
    if remove {
        return uninstall(target, &config::dir());
    }
    let exe = env::current_exe()?.display().to_string();
    install(target, &config::dir(), &exe)
}

fn access_warnings() {
    let events: Vec<_> = fs::read_dir("/dev/input")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
        .collect();
    if events.is_empty() {
        crate::log::line("/dev/input: no event device");
        ui::warn(
            "no keyboard or mouse in /dev/input: the daemon will not see the pan or Super+drag",
        );
    } else if !events.iter().any(|e| fs::File::open(e.path()).is_ok()) {
        crate::log::line("/dev/input: no event device readable");
        ui::warn("the daemon cannot read /dev/input: join the input group, then log in again");
        ui::note("  sudo usermod -aG input $USER");
    }
    let load = "  echo uinput | sudo tee /etc/modules-load.d/uinput.conf";
    match fs::OpenOptions::new().write(true).open("/dev/uinput") {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            crate::log::line("/dev/uinput: missing");
            ui::warn(
                "no /dev/uinput (Super+drag at the edge): load the uinput module, now and at boot",
            );
            ui::note("  sudo modprobe uinput");
            ui::note(load);
        }
        Err(e) => {
            crate::log::line(&format!("/dev/uinput: {e}"));
            ui::warn("the daemon cannot open /dev/uinput (Super+drag at the edge): give it to the input group, then reboot");
            ui::note(
                r#"  echo 'KERNEL=="uinput", GROUP="input", MODE="0660", OPTIONS+="static_node=uinput"' | sudo tee /etc/udev/rules.d/60-infinite-desktop.rules"#,
            );
            ui::note(load);
        }
    }
}

fn supported() -> String {
    let names: Vec<&str> = TARGETS.iter().map(|t| t.name).collect();
    format!("setup knows {}", names.join(", "))
}

fn detect() -> Option<&'static Target> {
    let set = |var| env::var_os(var).is_some_and(|v| !v.is_empty());
    let desktop = env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_lowercase();
    let name = if set("HYPRLAND_INSTANCE_SIGNATURE") {
        "hyprland"
    } else if set("NIRI_SOCKET") {
        "niri"
    } else if set("MANGO_INSTANCE_SIGNATURE") || desktop.contains("mango") {
        "mango"
    } else if desktop.contains("umbriel") {
        "umbriel"
    } else {
        return None;
    };
    TARGETS.into_iter().find(|t| t.name == name)
}

/// Writes our file and config.json unless they exist, then the include, all
/// under `dir` (`$XDG_CONFIG_HOME`).
fn install(target: &Target, dir: &Path, exe: &str) -> io::Result<()> {
    let (main, ours, json) = paths(target, dir);
    let text = fs::read_to_string(&main).map_err(|e| {
        io::Error::other(format!(
            "{}: {e}; setup includes its keys from this file, so it must exist",
            main.display()
        ))
    })?;
    ui::header(target.name);
    access_warnings();
    if ours.exists() {
        ui::ok(&format!("{} kept as it is", ui::path(&ours)));
    } else {
        let c = target.comment;
        let body = format!(
            "{c} {MARKER}\n\
             {c} To turn a key on, remove the \"{c} \" in front of its line; change the key as you like.\n\
             {c} The pan keys are in {}.\n{}",
            ui::path(&json),
            (target.render)(exe)
        );
        if let Some(parent) = ours.parent() {
            fs::create_dir_all(parent)?;
        }
        write(&ours, &body)?;
        ui::ok(&format!("daemon and keys written to {}", ui::path(&ours)));
    }
    if json.exists() {
        ui::ok(&format!("{} kept as it is", ui::path(&json)));
    } else {
        fs::create_dir_all(json.parent().unwrap_or(Path::new(".")))?;
        write(&json, SETTINGS)?;
        ui::ok(&format!("pan keys written to {}", ui::path(&json)));
    }
    let included = if has_include(target, &text) {
        ui::ok(&format!("{} already includes them", ui::path(&main)));
        true
    } else {
        match add_include(target, &text) {
            Ok(new) => {
                write(&main, &new)?;
                ui::ok(&format!("include added to {}", ui::path(&main)));
                true
            }
            Err(why) => {
                ui::warn(&format!("could not include them: {why}"));
                false
            }
        }
    };
    if let Some(warning) = target.warn.and_then(|warn| warn(&text, exe)) {
        ui::warn(&warning);
    }
    if included {
        println!();
        ui::note(&format!(
            "The keys are off: turn them on in {}.\n{}\nThe daemon starts with your next session; to start it now: {exe} daemon &",
            ui::path(&ours),
            target.reload
        ));
    }
    Ok(())
}

/// The user's config, our file and the daemon's config.json.
fn paths(target: &Target, dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (
        dir.join(target.main),
        dir.join(target.ours),
        dir.join("infinite-desktop/config.json"),
    )
}

fn write(path: &Path, text: &str) -> io::Result<()> {
    fs::write(path, text).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))
}

/// `word` as one shell word: as is when it needs no quotes.
pub fn sh(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// `key` with its first letter in capitals, as niri and Umbriel spell it.
pub fn capital(key: &str) -> String {
    let mut chars = key.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn marker(target: &Target) -> String {
    format!("{} {MARKER}", target.comment)
}

/// Whether the config includes our file: our lines, or the user's own include.
fn has_include(target: &Target, text: &str) -> bool {
    let line = target.include.lines().last().unwrap_or_default();
    text.lines()
        .any(|l| l.trim().starts_with(&marker(target)) || l.trim() == line)
}

fn add_include(target: &Target, text: &str) -> Result<String, String> {
    let marker = marker(target);
    if let Some(placed) = target.insert.and_then(|insert| insert(text, &marker)) {
        return placed;
    }
    Ok(if target.at_top {
        format!("{marker}\n{}\n{text}", target.include)
    } else if text.is_empty() || text.ends_with('\n') {
        format!("{text}{marker}\n{}\n", target.include)
    } else {
        format!("{text}\n{marker}{GLUED}\n{}\n", target.include)
    })
}

/// The config without our marker and the lines we put after it: the include
/// lines, or our file's name alone in a list.
fn remove_include(target: &Target, text: &str) -> String {
    let marker = marker(target);
    let file = Path::new(target.ours).file_name().unwrap_or_default();
    let entry = format!("{:?},", file.to_string_lossy());
    let ours =
        |line: &str| line.trim() == entry || target.include.lines().any(|l| l == line.trim());
    let mut out = String::new();
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        if !line.trim_end().starts_with(&marker) {
            out.push_str(line);
            continue;
        }
        for _ in target.include.lines() {
            if lines.next_if(|l| ours(l)).is_none() {
                break;
            }
        }
        if line.trim_end().ends_with(GLUED) && out.ends_with('\n') {
            out.pop();
        }
    }
    out
}
/// Deletes our file and the include; config.json stays, the user's now.
fn uninstall(target: &Target, dir: &Path) -> io::Result<()> {
    let (main, ours, _) = paths(target, dir);
    match fs::remove_file(&ours) {
        Ok(()) => println!("Removed {}.", ours.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => println!("{} was not there.", ours.display()),
        Err(e) => return Err(io::Error::other(format!("{}: {e}", ours.display()))),
    }
    let text = fs::read_to_string(&main).unwrap_or_default();
    let without = remove_include(target, &text);
    if without != text {
        write(&main, &without)?;
        println!("Removed the include from {}.", main.display());
    } else if has_include(target, &text) {
        println!(
            "{} includes it with a line of yours: remove it yourself.",
            main.display()
        );
    }
    println!("{}", target.reload);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_gives_back_the_config_exactly() {
        for target in TARGETS {
            for text in ["", "a\nb\n", "a\nb"] {
                let added = add_include(target, text).unwrap();
                assert!(has_include(target, &added));
                assert_eq!(remove_include(target, &added), text, "{}", target.name);
            }
        }
    }

    #[test]
    fn remove_keeps_what_follows_an_edited_include() {
        let text = format!(
            "{}\ninclude \"other.kdl\"\nbinds {{}}\n",
            marker(&niri::TARGET)
        );
        assert_eq!(
            remove_include(&niri::TARGET, &text),
            "include \"other.kdl\"\nbinds {}\n"
        );
    }

    #[test]
    fn a_users_own_include_counts() {
        let text = "x\ninclude optional=true \"infinite-desktop.kdl\"\n";
        assert!(has_include(&niri::TARGET, text));
        assert_eq!(
            remove_include(&niri::TARGET, text),
            text,
            "not ours to remove"
        );
    }

    #[test]
    fn quotes_only_the_words_that_need_it() {
        assert_eq!(sh("/usr/bin/infinite-desktop"), "/usr/bin/infinite-desktop");
        assert_eq!(sh("/home/a b/it's"), r"'/home/a b/it'\''s'");
    }

    #[test]
    fn install_keeps_what_is_there_and_remove_gives_it_back() {
        let dir = env::temp_dir().join(format!("infinite-desktop-setup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("niri")).unwrap();
        let config = "binds {\n    Mod+D { spawn \"fuzzel\"; }\n}";
        let (main, ours, json) = paths(&niri::TARGET, &dir);
        fs::write(&main, config).unwrap();

        install(&niri::TARGET, &dir, "/bin/i").unwrap();
        let written = fs::read_to_string(&ours).unwrap();
        assert!(written.contains("\n    // Super+D { spawn \"/bin/i\" \"toggle\"; }\n"));
        assert_eq!(fs::read_to_string(&json).unwrap(), SETTINGS);
        let included = fs::read_to_string(&main).unwrap();
        assert!(included.starts_with(config) && has_include(&niri::TARGET, &included));

        // edited by hand: run again, nothing of it changes
        fs::write(&ours, "edited").unwrap();
        fs::write(&json, "{}").unwrap();
        install(&niri::TARGET, &dir, "/bin/i").unwrap();
        assert_eq!(fs::read_to_string(&ours).unwrap(), "edited");
        assert_eq!(fs::read_to_string(&json).unwrap(), "{}");
        assert_eq!(fs::read_to_string(&main).unwrap(), included);

        uninstall(&niri::TARGET, &dir).unwrap();
        assert!(!ours.exists());
        assert_eq!(fs::read_to_string(&main).unwrap(), config);
        assert_eq!(fs::read_to_string(&json).unwrap(), "{}", "the user's now");
        fs::remove_dir_all(&dir).unwrap();
    }
}
