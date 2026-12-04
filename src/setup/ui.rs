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
