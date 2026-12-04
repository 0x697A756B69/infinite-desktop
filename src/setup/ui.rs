//! How setup looks in a terminal: colours, a ✓ line per answer, the keys
//! held drawn as they change. Plain text when the output is no terminal or
//! NO_COLOR is set.

use std::env;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::OnceLock;

pub fn styled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none())
}

fn paint(code: &str, text: &str) -> String {
    if styled() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn bold(text: &str) -> String {
    paint("1", text)
}

pub fn dim(text: &str) -> String {
    paint("2", text)
}

pub fn green(text: &str) -> String {
    paint("32", text)
}

pub fn yellow(text: &str) -> String {
    paint("33", text)
}

pub fn cyan(text: &str) -> String {
    paint("1;36", text)
}

pub fn header(compositor: &str) {
    println!();
    println!(
        "  {}  {}",
        bold("infinite-desktop setup"),
        dim(&format!("· {compositor}"))
    );
    println!("  {}", dim(&"─".repeat(44)));
}

/// The question being asked, on a line of its own.
pub fn question(name: &str, what: &str, shown: &str) {
    println!("  {} {}  {}  {}", cyan("▸"), cyan(name), what, dim(shown));
}

/// Redraws the line under the question.
pub fn live(text: &str) {
    if styled() {
        print!("\r\x1b[2K    {text}");
        let _ = io::stdout().flush();
    }
}

/// Erases the current line and the `above` lines over it.
pub fn erase(above: usize) {
    if styled() {
        print!("\r\x1b[2K{}", "\x1b[1A\x1b[2K".repeat(above));
        let _ = io::stdout().flush();
    }
}

/// The answer to a question: its value, or off.
pub fn done(name: &str, value: Option<&str>) {
    match value {
        Some(value) => println!("  {} {name:<11} {}", green("✓"), bold(value)),
        None => println!("  {} {name:<11} {}", dim("·"), dim("off")),
    }
}

pub fn ok(text: &str) {
    println!("  {} {text}", green("✓"));
}

pub fn warn(text: &str) {
    println!("  {} {text}", yellow("⚠"));
}

pub fn note(text: &str) {
    for line in text.lines() {
        println!("  {}", dim(line));
    }
}

/// A path with the home folder as `~`.
pub fn path(path: &Path) -> String {
    let home = env::var_os("HOME").filter(|h| !h.is_empty());
    match home.and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// `$XDG_STATE_HOME/infinite-desktop/setup.log` (else `~/.local/state`),
/// written anew by each run: what setup saw and did, to find a bug with.
pub fn log_path() -> std::path::PathBuf {
    let state = env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| Path::new(&h).join(".local/state")))
        .unwrap_or_default();
    state.join("infinite-desktop/setup.log")
}

/// One line in the log; nothing when it cannot be written.
pub fn log(text: &str) {
    use std::fs::{self, File};
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};
    static FILE: OnceLock<Option<Mutex<File>>> = OnceLock::new();
    if cfg!(test) {
        return;
    }
    let file = FILE.get_or_init(|| {
        let path = log_path();
        fs::create_dir_all(path.parent()?).ok()?;
        File::create(path).ok().map(Mutex::new)
    });
    if let Some(Ok(mut file)) = file.as_ref().map(Mutex::lock) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let _ = writeln!(
            file,
            "{}.{:03} {text}",
            now.as_secs() % 86400,
            now.subsec_millis()
        );
    }
}
