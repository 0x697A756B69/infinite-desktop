//! `infinite-desktop setup`: asks for each key, writes a file of ours that the
//! compositor's config includes, and adds the include line if it is missing.
//! The user's own config gets that one line and nothing else.

mod capture;
mod hyprland;
mod keys;
mod mango;
mod niri;
mod ui;
mod umbriel;

use crate::config;
use capture::{Answer, Ask, Keys, Typed, Want};
use keys::{Combo, ARROWS, SUPER, VIM};
use serde_json::{json, Map, Value};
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
    /// Our file's text after the header: the daemon at startup, then the keys.
    pub render: fn(exe: &str, binds: &[(Combo, String)]) -> String,
    /// The keys the user's config already binds, ours aside; None when
    /// they cannot be read.
    pub bound: fn(main: &Path) -> Option<Vec<Combo>>,
    /// What the compositor does when the user's config binds the same key.
    pub duplicate: &'static str,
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

/// Name, what it does, whether the arrows complete it, an example.
const FUNCTIONS: [(&str, &str, bool, &str); 6] = [
    ("navigate", "focus the nearest window", true, "Super"),
    ("move", "move the focused window", true, "Super+Shift"),
    ("resize", "resize the focused window", true, "Super+Ctrl"),
    (
        "move-tiled",
        "move the focused window among the tiles",
        true,
        "Super+Alt",
    ),
    (
        "toggle",
        "switch between canvas and tiling",
        false,
        "Super+D",
    ),
    ("spread", "spread the windows apart", false, "Super+G"),
];

const MARKER: &str =
    "infinite-desktop: added by `infinite-desktop setup`, removed by `setup --remove`";
/// Ends a marker whose line had no newline before it in the user's config:
/// `remove_include` takes that newline away again.
pub const GLUED: &str = " (joined to the line above)";
const HELP: &str =
    "usage: infinite-desktop setup [--compositor hyprland|niri|mango|umbriel] [--remove] [--force] [--type]";

/// Runs setup; an error names the log, setup.log.
pub fn run(args: &[&str]) -> io::Result<()> {
    run_logged(args).map_err(|e| {
        let log = crate::log::dir().join("setup.log");
        io::Error::other(format!("{e} (log: {})", ui::path(&log)))
    })
}

fn run_logged(args: &[&str]) -> io::Result<()> {
    let (mut forced, mut remove, mut force, mut typed) = (None, false, false, false);
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--remove" => remove = true,
            "--force" => force = true,
            "--type" => typed = true,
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
    let exe = env::current_exe()?.display().to_string();
    if remove {
        return uninstall(target, &config::dir());
    }
    let keys = if typed { None } else { Some(Keys::open()) };
    match keys {
        Some(Ok(mut keys)) => install(target, &config::dir(), &exe, &mut keys),
        other => {
            if let Some(Err(e)) = other {
                crate::log::line(&format!("keyboard: {e}"));
                println!("Cannot read the keyboard ({e}): type the keys instead.");
            }
            install(target, &config::dir(), &exe, &mut Typed(io::stdin().lock()))
        }
    }
}

/// Says how to give the daemon what it opens: the keyboards and mice in
/// /dev/input (the pan, Super+drag) and /dev/uinput (its virtual mouse,
/// Super+drag at the edge). Many distributions keep uinput for root.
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

/// Asks for the keys, then writes our file, the pan and the include, all
/// under `dir` (`$XDG_CONFIG_HOME`).
fn install(target: &Target, dir: &Path, exe: &str, input: &mut impl Ask) -> io::Result<()> {
    let (main, ours, json) = paths(target, dir);
    let text = fs::read_to_string(&main).map_err(|e| {
        io::Error::other(format!(
            "{}: {e}; setup includes its keys from this file, so it must exist",
            main.display()
        ))
    })?;
    // before any question: nothing the answers would be lost to
    let mut settings = read_settings(&json)?;
    if !has_include(target, &text) {
        fs::OpenOptions::new()
            .append(true)
            .open(&main)
            .map_err(|e| io::Error::other(format!("{}: {e}", main.display())))?;
    }
    let previous = fs::read_to_string(&ours).ok();
    let comment = target.comment;
    let kept = |name: &str| previous.as_deref().and_then(|t| saved(t, comment, name));
    ui::header(target.name);
    access_warnings();
    ui::note(input.help());
    println!();
    let mut bound = (target.bound)(&main).unwrap_or_else(|| {
        ui::warn(&format!(
            "could not read the keys {} binds: conflicts are not checked",
            target.name
        ));
        Vec::new()
    });
    let before = kept("dirs").and_then(|d| saved_dirs(&d));
    let dirs = ask_dirs(before, input)?;
    ui::done("directions", Some(&keys::directions(&dirs)));
    crate::log::line(&format!("directions = {dirs:?}"));
    let (mut binds, mut answers) = (Vec::new(), vec![format!("dirs={}", dirs.join(","))]);
    for (name, what, arrows, example) in FUNCTIONS {
        let before = kept(name).and_then(|c| Combo::parse(&c, !arrows).ok());
        let to = arrows.then_some(&dirs);
        let answer = ask_bind(target, name, what, before, example, to, &bound, input)?;
        let shown = answer.as_ref().map(|c| match arrows {
            true => format!("{c} + {}", keys::directions(&dirs)),
            false => c.to_string(),
        });
        ui::done(name, shown.as_deref());
        crate::log::line(&format!("{name} = {shown:?}"));
        let Some(combo) = answer else {
            continue;
        };
        let commands: Vec<(Combo, String)> = if arrows {
            dirs.iter()
                .zip(ARROWS)
                .map(|(key, a)| (combo.with(key), format!("{name} {}", a.to_lowercase())))
                .collect()
        } else {
            vec![(combo.clone(), name.to_string())]
        };
        bound.extend(commands.iter().map(|(c, _)| c.clone()));
        binds.extend(commands);
        answers.push(format!("{name}={combo}"));
    }
    // the pan as it was before the first run, for --remove
    let pan_before = kept("pan-before").unwrap_or_else(|| pan_text(settings.get("pan")));
    let pan = ask_pan(pan_combo(settings.get("pan")), input)?;
    ui::done("pan", pan.as_ref().map(Combo::to_string).as_deref());
    println!();
    let names: Vec<String> = pan.map_or(vec![], |c| c.mod_names().map(str::to_lowercase).collect());
    settings.insert("pan".into(), json!(names));
    answers.push(format!("pan-before={pan_before}"));

    let body = format!(
        "{comment} {MARKER}\n{comment} keys: {}\n{}",
        answers.join(" "),
        (target.render)(exe, &binds)
    );
    if let Some(parent) = ours.parent() {
        fs::create_dir_all(parent)?;
    }
    write(&ours, &body)?;
    write_settings(&json, &settings)?;
    ui::ok(&format!("keys written to {}", ui::path(&ours)));
    ui::ok(&format!("pan written to {}", ui::path(&json)));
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
            "{}\nThe daemon starts with your next session; to start it now: {exe} daemon &",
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

/// Asks until the answer is a key that is free or kept anyway.
#[allow(clippy::too_many_arguments)]
fn ask_bind(
    target: &Target,
    name: &str,
    what: &str,
    before: Option<Combo>,
    example: &str,
    dirs: Option<&[String; 4]>,
    bound: &[Combo],
    input: &mut impl Ask,
) -> io::Result<Option<Combo>> {
    let shown = before
        .as_ref()
        .map_or(format!("e.g. {example}"), |c| format!("now {c}"));
    let want = dirs.map_or(Want::Key, Want::Arrows);
    loop {
        let combo = match input.combo(name, what, &shown, want)? {
            Answer::Keep => return Ok(before),
            Answer::Off => return Ok(None),
            Answer::Combo(combo) => combo,
        };
        let keys: Vec<Combo> = match dirs {
            Some(dirs) => dirs.iter().map(|d| combo.with(d)).collect(),
            None => vec![combo.clone()],
        };
        let taken: Vec<String> = keys
            .iter()
            .filter(|k| bound.contains(k))
            .map(Combo::to_string)
            .collect();
        if taken.is_empty() {
            return Ok(Some(combo));
        }
        ui::warn(&format!(
            "{name}: {} already bound ({})",
            taken.join(", "),
            target.duplicate
        ));
        let choice = input.choice("    (a) another key  (b) keep anyway  (c) turn it off [a]: ")?;
        ui::erase(2);
        match choice.as_str() {
            "b" => return Ok(Some(combo)),
            "c" => return Ok(None),
            _ => {}
        }
    }
}

/// The four direction keys (left, right, up, down): the arrows, vim's, or
/// four of the user's, for keyboards without arrows.
fn ask_dirs(before: Option<[String; 4]>, input: &mut impl Ask) -> io::Result<[String; 4]> {
    let owned = |keys: [&str; 4]| keys.map(String::from);
    let before = before.unwrap_or_else(|| owned(ARROWS));
    let shown = format!("now {}", keys::directions(&before));
    ui::question(
        "directions",
        "for navigate, move, resize, move-tiled",
        &shown,
    );
    loop {
        let choice = input.choice(
            "    (a) arrows ←→↑↓  (v) vim H/L/K/J  (o) your own four keys [Enter keeps]: ",
        )?;
        ui::erase(2);
        match choice.as_str() {
            "" => return Ok(before),
            "a" => return Ok(owned(ARROWS)),
            "v" => return Ok(owned(VIM)),
            "o" => {}
            _ => {
                ui::question(
                    "directions",
                    "for navigate, move, resize, move-tiled",
                    &shown,
                );
                continue;
            }
        }
        let mut dirs: Vec<String> = Vec::new();
        for side in ["left", "right", "up", "down"] {
            loop {
                let key = match input.combo(side, "direction key, pressed alone", "", Want::Bare)? {
                    Answer::Combo(Combo { key: Some(key), .. }) => key,
                    _ => continue,
                };
                if dirs.contains(&key) {
                    ui::warn("already taken by another direction");
                    continue;
                }
                dirs.push(key);
                break;
            }
        }
        return Ok([0, 1, 2, 3].map(|i| dirs[i].clone()));
    }
}

/// Direction keys saved as `h,l,k,j`.
fn saved_dirs(text: &str) -> Option<[String; 4]> {
    let keys: Vec<String> = text
        .split(',')
        .map(|k| keys::key_name(k).map(String::from))
        .collect::<Option<_>>()?;
    keys.try_into().ok()
}

/// The pan modifiers, None when the pan is off; `before` is config.json's.
fn ask_pan(before: Option<Combo>, input: &mut impl Ask) -> io::Result<Option<Combo>> {
    let shown = before
        .as_ref()
        .map_or("e.g. Super+Alt".to_string(), |c| format!("now {c}"));
    loop {
        match input.combo(
            "pan",
            "held while moving the mouse",
            &shown,
            Want::Modifiers,
        )? {
            Answer::Keep => return Ok(before),
            Answer::Off => return Ok(None),
            Answer::Combo(c) if c.mods == SUPER => {
                ui::warn("Super alone is the drag: add another modifier")
            }
            Answer::Combo(c) => return Ok(Some(c)),
        }
    }
}

/// The value saved for `name` in our file's `keys:` line.
fn saved(text: &str, comment: &str, name: &str) -> Option<String> {
    let prefix = format!("{comment} keys:");
    let line = text.lines().find_map(|l| l.strip_prefix(&prefix))?;
    line.split_whitespace()
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
        .map(String::from)
}

/// config.json's settings; none when it does not exist.
fn read_settings(path: &Path) -> io::Result<Map<String, Value>> {
    let error = |e: String| io::Error::other(format!("{}: {e}", path.display()));
    match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str(&text).map_err(|e| error(e.to_string()))? {
            Value::Object(settings) => Ok(settings),
            _ => Err(error("not a JSON object".into())),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(error(e.to_string())),
    }
}

/// Writes config.json, or deletes it when nothing is left in it.
fn write_settings(path: &Path, settings: &Map<String, Value>) -> io::Result<()> {
    if settings.is_empty() {
        return match fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    write(path, &(serde_json::to_string_pretty(settings)? + "\n"))
}

/// config.json's pan as modifiers; None when it is off or not set.
fn pan_combo(pan: Option<&Value>) -> Option<Combo> {
    let names = pan?.as_array()?.iter().filter_map(Value::as_str);
    let mods = names.fold(0, |bits, name| bits | keys::modifier(name).unwrap_or(0));
    (mods != 0).then_some(Combo { mods, key: None })
}

/// config.json's pan in our `keys:` line: `unset`, `off` or the modifiers.
fn pan_text(pan: Option<&Value>) -> String {
    match (pan, pan_combo(pan)) {
        (None, _) => "unset".into(),
        (_, None) => "off".into(),
        (_, Some(combo)) => combo.to_string(),
    }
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

/// Deletes our file and the include, and puts config.json's pan back as it
/// was before the first run.
fn uninstall(target: &Target, dir: &Path) -> io::Result<()> {
    let (main, ours, json) = paths(target, dir);
    let previous = fs::read_to_string(&ours).ok();
    match fs::remove_file(&ours) {
        Ok(()) => println!("Removed {}.", ours.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => println!("{} was not there.", ours.display()),
        Err(e) => return Err(io::Error::other(format!("{}: {e}", ours.display()))),
    }
    if let Some(pan) = previous.and_then(|t| saved(&t, target.comment, "pan-before")) {
        let mut settings = read_settings(&json)?;
        match pan.as_str() {
            "unset" => settings.remove("pan"),
            "off" => settings.insert("pan".into(), json!([])),
            mods => {
                let combo = Combo::parse(mods, false).map_err(io::Error::other)?;
                let names: Vec<String> = combo.mod_names().map(str::to_lowercase).collect();
                settings.insert("pan".into(), json!(names))
            }
        };
        write_settings(&json, &settings)?;
        println!("Put the pan back as it was in {}.", json.display());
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

/// Lines from `main` and from the files it includes, read by `include`
/// (which gives the included paths of a line), ours left out.
fn with_includes(main: &Path, include: fn(&str) -> Vec<String>) -> Vec<String> {
    let mut seen = Vec::new();
    let mut todo = vec![main.to_path_buf()];
    let mut lines = Vec::new();
    while let Some(path) = todo.pop() {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if seen.contains(&path) || name.starts_with("infinite-desktop") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let dir = path.parent().unwrap_or(Path::new("/"));
        for line in text.lines() {
            todo.extend(include(line).iter().map(|p| dir.join(expand(p))));
        }
        lines.extend(text.lines().map(String::from));
        seen.push(path);
    }
    lines
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(path),
    }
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
    fn reads_back_the_answers() {
        let text = "-- marker\n-- keys: navigate=Super toggle=Super+D pan-before=off\n";
        assert_eq!(saved(text, "--", "toggle").as_deref(), Some("Super+D"));
        assert_eq!(saved(text, "--", "pan-before").as_deref(), Some("off"));
        assert_eq!(saved(text, "--", "pan"), None);
        assert_eq!(saved(text, "--", "move"), None);
    }

    #[test]
    fn quotes_only_the_words_that_need_it() {
        assert_eq!(sh("/usr/bin/infinite-desktop"), "/usr/bin/infinite-desktop");
        assert_eq!(sh("/home/a b/it's"), r"'/home/a b/it'\''s'");
    }

    #[test]
    fn a_taken_key_asks_what_to_do() {
        let ask = |answers: &str, arrows, bound: &[Combo]| {
            ask_bind(
                &niri::TARGET,
                "q",
                "",
                None,
                "",
                arrows,
                bound,
                &mut Typed(answers.as_bytes()),
            )
            .unwrap()
        };
        let d = Combo::parse("Super+D", true).unwrap();
        let bound = [d.clone()];
        assert_eq!(ask("Super+D\nb\n", None, &bound), Some(d));
        assert_eq!(
            ask("Super+D\na\nsuper+x\n", None, &bound),
            Some(Combo::parse("Super+X", true).unwrap())
        );
        assert_eq!(ask("Super+D\nc\n", None, &bound), None);
        let left = [keys::bound(SUPER, "Left")];
        assert_eq!(
            ask("bad\nSuper\nb\n", Some(&ARROWS.map(String::from)), &left),
            Some(Combo::parse("Super", false).unwrap())
        );
    }

    #[test]
    fn enter_keeps_and_dash_turns_off() {
        let before = Combo::parse("Super", false).unwrap();
        let ask = |answers: &str, before: Option<Combo>| {
            ask_bind(
                &niri::TARGET,
                "q",
                "",
                before,
                "",
                Some(&ARROWS.map(String::from)),
                &[],
                &mut Typed(answers.as_bytes()),
            )
        };
        assert_eq!(
            ask("\n", Some(before.clone())).unwrap(),
            Some(before.clone())
        );
        assert_eq!(ask("-\n", Some(before)).unwrap(), None);
        assert!(ask("", None).is_err());
    }

    #[test]
    fn install_run_again_and_remove() {
        let dir = env::temp_dir().join(format!("infinite-desktop-setup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("niri")).unwrap();
        fs::create_dir_all(dir.join("infinite-desktop")).unwrap();
        let config = "binds {\n    Mod+D { spawn \"fuzzel\"; }\n}";
        let settings = "{\n  \"step\": 50,\n  \"pan\": [\"super\", \"shift\"],\n  \"gap\": 10\n}\n";
        let (main, ours, json) = paths(&niri::TARGET, &dir);
        fs::write(&main, config).unwrap();
        fs::write(&json, settings).unwrap();

        // toggle on Super+D, taken: another key; Enter keeps config.json's pan
        let answers = "v\nSuper\n\n\n\nSuper+D\na\nSuper+T\n\n\n";
        install(
            &niri::TARGET,
            &dir,
            "/bin/i",
            &mut Typed(answers.as_bytes()),
        )
        .unwrap();
        let written = fs::read_to_string(&ours).unwrap();
        assert!(written.contains("Super+H { spawn \"/bin/i\" \"navigate\" \"left\"; }"));
        assert!(written.contains("dirs=h,l,k,j"));
        assert!(written.contains("Super+T { spawn \"/bin/i\" \"toggle\"; }"));
        assert!(written.contains("pan-before=Super+Shift"));
        assert!(fs::read_to_string(&main).unwrap().starts_with(config));

        // again: Enter keeps everything but the pan, turned off
        install(
            &niri::TARGET,
            &dir,
            "/bin/i",
            &mut Typed("\n\n\n\n\n\n\n-\n".as_bytes()),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&ours).unwrap().lines().nth(1),
            written.lines().nth(1)
        );
        let off = fs::read_to_string(&json).unwrap();
        assert!(
            off.contains("\"pan\": []") && off.find("step") < off.find("gap"),
            "{off}"
        );

        uninstall(&niri::TARGET, &dir).unwrap();
        assert!(!ours.exists());
        assert_eq!(fs::read_to_string(&main).unwrap(), config);
        let back: Value = serde_json::from_str(&fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(back, serde_json::from_str::<Value>(settings).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }
}
