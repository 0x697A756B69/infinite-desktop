use serde::Deserialize;
use std::ffi::{c_char, c_ulong, CString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_WHEEL: u16 = 8;
const KEY_A: u16 = 30;
const KEY_Z: u16 = 44;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_RIGHTSHIFT: u16 = 54;
pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const BTN_LEFT: u16 = 272;

/// A modifier key, one bit each; left and right share it.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Modifier {
    Super = 1,
    Alt = 2,
    Ctrl = 4,
    Shift = 8,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Keyboard,
    Mouse,
}

pub fn classify(key_caps: &str, rel_caps: &str) -> Option<Kind> {
    let key = |code| has(key_caps, code);
    if has(rel_caps, REL_X) && has(rel_caps, REL_Y) && key(BTN_LEFT) {
        Some(Kind::Mouse)
    } else if key(KEY_A)
        && key(KEY_Z)
        && key(KEY_LEFTSHIFT)
        && (key(KEY_LEFTMETA) || key(KEY_RIGHTMETA))
    {
        Some(Kind::Keyboard)
    } else {
        None
    }
}

// Bitmap from /sys: hex 64-bit words, most significant first.
fn has(caps: &str, bit: u16) -> bool {
    caps.split_whitespace()
        .rev()
        .nth(bit as usize / 64)
        .and_then(|w| u64::from_str_radix(w, 16).ok())
        .is_some_and(|w| w >> (bit % 64) & 1 == 1)
}

pub fn scan() -> Vec<(PathBuf, Kind)> {
    let dir = match fs::read_dir("/sys/class/input") {
        Ok(dir) => dir,
        Err(e) => {
            crate::log::error(&format!("/sys/class/input: {e}"));
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for entry in dir.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| n.starts_with("event")) else {
            continue;
        };
        // our own mouse: grabbed, its click would never reach the compositor
        let own = fs::read_to_string(entry.path().join("device/name"));
        if own.is_ok_and(|n| n.trim() == CLICKER_NAME) {
            continue;
        }
        let caps = entry.path().join("device/capabilities");
        let read = |f| fs::read_to_string(caps.join(f)).unwrap_or_default();
        if let Some(kind) = classify(&read("key"), &read("rel")) {
            found.push((PathBuf::from("/dev/input").join(name), kind));
        }
    }
    found
}

extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, path: *const c_char, mask: u32) -> i32;
    fn ioctl(fd: i32, request: c_ulong, ...) -> i32;
}

/// Readable each time a node of `dir` changes attributes (udev has set it up)
/// or disappears.
pub fn watch(dir: &Path) -> io::Result<File> {
    const IN_ATTRIB: u32 = 0x4;
    const IN_DELETE: u32 = 0x200;
    const IN_CLOEXEC: i32 = 0o2000000;
    let path = CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: plain syscalls; the fd is checked, then owned by the File.
    unsafe {
        let fd = inotify_init1(IN_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = File::from_raw_fd(fd);
        if inotify_add_watch(fd, path.as_ptr(), IN_ATTRIB | IN_DELETE) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(file)
    }
}

/// While grabbed, only this process reads the device: the compositor sees none of its events.
pub fn grab(device: &File, on: bool) -> io::Result<()> {
    const EVIOCGRAB: c_ulong = 0x4004_4590;
    // SAFETY: the fd stays open as long as `device`; EVIOCGRAB takes an int.
    if unsafe { ioctl(device.as_raw_fd(), EVIOCGRAB, i32::from(on)) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether a key of `device` is down now, so that a grab does not keep its
/// release from the compositor.
pub fn any_key_down(device: &File) -> io::Result<bool> {
    let mut keys = [0u8; 96]; // KEY_MAX / 8 + 1
                              // _IOC(_IOC_READ, 'E', 0x18, len): EVIOCGKEY
    const EVIOCGKEY: c_ulong = 2 << 30 | 96 << 16 | 0x45 << 8 | 0x18;
    // SAFETY: the buffer is as long as the size the request gives.
    if unsafe { ioctl(device.as_raw_fd(), EVIOCGKEY, keys.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(keys.iter().any(|&b| b != 0))
}

const CLICKER_NAME: &str = "infinite-desktop click";

/// A mouse of our own, made once: its click ends the compositor's drag of a
/// window once the real mouse is grabbed, since the compositor never sees that
/// one's button come up. A click of the same mouse would be ignored by libinput,
/// for a button it never saw go down.
pub struct Clicker(File);

impl Clicker {
    pub fn new() -> io::Result<Clicker> {
        const UI_SET_EVBIT: c_ulong = 0x4004_5564;
        const UI_SET_KEYBIT: c_ulong = 0x4004_5565;
        const UI_SET_RELBIT: c_ulong = 0x4004_5566;
        const UI_DEV_CREATE: c_ulong = 0x5501;
        const BUS_VIRTUAL: u16 = 6;
        let mut file = OpenOptions::new().write(true).open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        // a pointer for libinput: its button then counts as the mouse's
        for (request, bit) in [
            (UI_SET_EVBIT, EV_KEY),
            (UI_SET_KEYBIT, BTN_LEFT),
            (UI_SET_EVBIT, EV_REL),
            (UI_SET_RELBIT, REL_X),
            (UI_SET_RELBIT, REL_Y),
        ] {
            // SAFETY: the fd stays open as long as `file`; these take an int.
            if unsafe { ioctl(fd, request, i32::from(bit)) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // struct uinput_user_dev: name[80], then bustype, vendor, product and
        // version, ff_effects_max, and four arrays of 64 ints for the axes
        let mut dev = [0u8; 80 + 8 + 4 + 4 * 64 * 4];
        dev[..CLICKER_NAME.len()].copy_from_slice(CLICKER_NAME.as_bytes());
        dev[80..82].copy_from_slice(&BUS_VIRTUAL.to_ne_bytes());
        file.write_all(&dev)?;
        // SAFETY: as above; UI_DEV_CREATE takes no argument.
        if unsafe { ioctl(fd, UI_DEV_CREATE) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Clicker(file)) // gone with the fd
    }

    /// Moves the pointer by `value` along `axis`, REL_X or REL_Y.
    pub fn nudge(&mut self, axis: u16, value: i32) -> io::Result<()> {
        let mut events = event(EV_REL, axis, value).to_vec();
        events.extend(event(EV_SYN, 0, 0));
        self.0.write_all(&events)
    }

    /// The left button down and up, where the pointer is.
    pub fn click(&mut self) -> io::Result<()> {
        let mut events = Vec::new();
        for value in [1, 0] {
            events.extend(event(EV_KEY, BTN_LEFT, value));
            events.extend(event(EV_SYN, 0, 0));
        }
        self.0.write_all(&events)
    }
}

/// The time left at zero: the kernel stamps it.
fn event(ty: u16, code: u16, value: i32) -> [u8; 24] {
    let mut buf = [0u8; 24];
    buf[16..18].copy_from_slice(&ty.to_ne_bytes());
    buf[18..20].copy_from_slice(&code.to_ne_bytes());
    buf[20..24].copy_from_slice(&value.to_ne_bytes());
    buf
}

// struct input_event on 64-bit systems: 16 bytes of timeval, then type, code, value.
const _: () = assert!(
    std::mem::size_of::<usize>() == 8,
    "input_event layout assumes 64 bits"
);
pub fn parse_event(buf: &[u8; 24]) -> (u16, u16, i32) {
    (
        u16::from_ne_bytes([buf[16], buf[17]]),
        u16::from_ne_bytes([buf[18], buf[19]]),
        i32::from_ne_bytes([buf[20], buf[21], buf[22], buf[23]]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn classify_real_keyboard() {
        let key = "1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe";
        assert_eq!(classify(key, "0"), Some(Kind::Keyboard));
    }

    #[test]
    fn classify_real_mouse() {
        assert_eq!(classify("1f0000 0 0 0 0", "1943"), Some(Kind::Mouse));
    }

    #[test]
    fn classify_mouse_without_left_button_is_none() {
        assert_eq!(classify("1e0000 0 0 0 0", "1943"), None);
    }

    #[test]
    fn classify_keyboard_without_super_is_none() {
        let key = "1000000000007 ff9f207ac14057ff 9ebeffdfffefffff fffffffffffffffe";
        assert_eq!(classify(key, "0"), None);
    }

    #[test]
    fn classify_consumer_control_is_none() {
        let key = "733eff 0 0 483ffff17aff32d bfd4444600000000 1 130c730b17c000 267bfad9415fed 9e168000004400 10000002";
        assert_eq!(classify(key, "1040"), None);
    }

    #[test]
    fn watch_wakes_on_chmod() {
        let dir = std::env::temp_dir().join(format!("infinite-desktop-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let node = dir.join("event0");
        fs::write(&node, "").unwrap();
        let mut watch = watch(&dir).unwrap();
        fs::set_permissions(&node, fs::Permissions::from_mode(0o600)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(watch.read(&mut [0; 4096]).unwrap()));
        let woke = rx.recv_timeout(std::time::Duration::from_secs(2));
        fs::remove_dir_all(&dir).unwrap();
        assert!(woke.expect("no inotify event within 2 s") > 0);
    }

    #[test]
    fn parse_event_reads_type_code_value() {
        // Left Super pressed, as read on a little-endian machine.
        let mut buf = [0u8; 24];
        buf[16..24].copy_from_slice(&[0x01, 0x00, 0x7d, 0x00, 0x01, 0x00, 0x00, 0x00]);
        assert_eq!(parse_event(&buf), (EV_KEY, KEY_LEFTMETA, 1));
    }
}
