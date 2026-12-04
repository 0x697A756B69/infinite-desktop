//! The logs to send with a bug report, in `$XDG_STATE_HOME/infinite-desktop/`
//! (else `~/.local/state/infinite-desktop/`): `daemon.log`, written anew
//! when the daemon starts; `commands.log`, a line per command, its older
//! half dropped past 256 KiB; `setup.log`, written anew by each setup.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static FILE: OnceLock<Mutex<File>> = OnceLock::new();
const LIMIT: u64 = 256 * 1024;

pub fn dir() -> PathBuf {
    env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| Path::new(&h).join(".local/state")))
        .unwrap_or_default()
        .join("infinite-desktop")
}

/// Logs to `name` from now on: emptied first when `fresh`, else added to.
/// Without a log (no home, a read-only disk), lines are only dropped.
pub fn open(name: &str, fresh: bool) {
    let path = dir().join(name);
    let _ = fs::create_dir_all(dir());
    if !fresh {
        trim(&path);
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(!fresh)
        .truncate(fresh)
        .open(&path);
    if let Ok(file) = file {
        let _ = FILE.set(Mutex::new(file));
    }
}

/// Past the limit, keeps the newer half of the lines.
fn trim(path: &Path) {
    if fs::metadata(path).map_or(true, |m| m.len() <= LIMIT) {
        return;
    }
    if let Ok(text) = fs::read_to_string(path) {
        let lines: Vec<&str> = text.lines().collect();
        let kept = lines[lines.len() / 2..].join("\n") + "\n";
        let _ = fs::write(path, kept);
    }
}

/// A line in the log, after the time.
pub fn line(text: &str) {
    if let Some(Ok(mut file)) = FILE.get().map(Mutex::lock) {
        let _ = writeln!(file, "{} {text}", stamp());
    }
}

/// Something that went wrong: on stderr and in the log.
pub fn error(text: &str) {
    eprintln!("infinite-desktop: {text}");
    line(text);
}

/// Something worth knowing: on stderr and in the log.
pub fn note(text: &str) {
    eprintln!("{text}");
    line(text);
}

/// `2026-12-06 14:41:12.345Z`, in UTC.
fn stamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let (y, m, d) = civil((secs / 86400) as i64);
    let s = secs % 86400;
    format!(
        "{y}-{m:02}-{d:02} {:02}:{:02}:{:02}.{:03}Z",
        s / 3600,
        s / 60 % 60,
        s % 60,
        now.subsec_millis()
    )
}

/// The date of a day counted from 1970-01-01 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_from_days() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_428), (2025, 12, 6));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn trims_to_the_newer_half() {
        let path = env::temp_dir().join(format!("infinite-desktop-log-{}", std::process::id()));
        let text: String = (0..40_000).map(|i| format!("line {i}\n")).collect();
        fs::write(&path, &text).unwrap();
        trim(&path);
        let kept = fs::read_to_string(&path).unwrap();
        assert!(kept.starts_with("line 20000\n") && kept.ends_with("line 39999\n"));
        fs::remove_file(path).unwrap();
    }
}
