//! What the daemon and the commands ask of a compositor, and the one in use.

pub mod hyprland;
pub mod labwc;
pub mod mango;
pub mod niri;
pub mod umbriel;

use crate::logic::{Action, Screen, Window};
use std::env;
use std::ffi::OsString;
use std::io::{self, BufRead};
use std::path::PathBuf;
use std::time::Duration;

pub trait Compositor {
    fn windows(&mut self) -> io::Result<Vec<Window>>;
    fn focused_window(&mut self) -> io::Result<Option<Window>>;
    fn active_workspace(&mut self) -> io::Result<String>;
    fn screen(&mut self) -> io::Result<Screen>;
    /// Time between two frames of the focused screen.
    fn frame(&mut self) -> io::Result<Duration>;
    /// How wide a column of the focused screen would be at a fraction of 1.
    fn tiling_width(&mut self) -> io::Result<i32>;
    /// Turns one of the compositor's animations off, or back to what the
    /// user's config says.
    fn animate(&mut self, animation: Animation, on: bool) -> io::Result<()>;
    /// Sends every action at once, returns the first error.
    fn send(&mut self, actions: &[Action]) -> io::Result<()>;
    /// Every window, at the next change to any of them: on a `watch` connection.
    fn next_windows(&mut self) -> io::Result<Vec<Window>>;
    /// Gives the windows that just floated their size on the canvas, by id,
    /// when the compositor forgets it while they tile.
    fn restore_sizes(&mut self, _sizes: &[(String, i32, i32)]) -> io::Result<()> {
        Ok(())
    }
    /// Whether a window that floats again lands where and as the compositor
    /// puts it (mango centres them all, Hyprland gives them its own size)
    /// rather than where it was tiled.
    fn centres_floats(&self) -> bool {
        false
    }
    /// Whether it can capture a window off screen, for the zoomed-out view.
    fn captures_offscreen(&self) -> bool {
        true
    }
    /// What the compositor draws around a window and a capture leaves out.
    fn decoration(&mut self) -> io::Result<Decoration> {
        Ok(Decoration::default())
    }
    /// How opaque the compositor draws `window`, from 0 to 1.
    fn opacity(&mut self, _window: &Window) -> io::Result<f64> {
        Ok(1.0)
    }
}

/// Rounded corners, a border and a shadow, for the snapshots of the
/// zoomed-out view to look like the windows: none by default.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Decoration {
    pub rounding: f64,
    pub power: f64, // of the corner curve: 2 is a circle
    pub border: f64,
    pub active: [u8; 4], // premultiplied, in the bytes order of ARGB8888: b, g, r, a
    pub inactive: [u8; 4],
    pub shadow: Option<Shadow>,
}

/// The shadow around a window, fading out over `range` pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Shadow {
    pub range: f64,
    pub power: f64, // of the fade: higher hugs the window closer
    pub offset: (f64, f64),
    pub active: [u8; 4], // premultiplied, like the border colors
    pub inactive: [u8; 4],
    pub linear: bool, // premultiplied in linear light by the compositor, then sRGB again
}

/// Animations that would lag behind the daemon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Animation {
    Moves,  // windows moving: the pan
    Layers, // layer surfaces showing up: the zoomed-out view
}

/// Picks the compositor in use: Hyprland, niri, mango, labwc, else Umbriel.
macro_rules! pick {
    ($f:ident) => {
        if hyprland::Conn::running() {
            Box::new(hyprland::Conn::$f()?) as Box<dyn Compositor>
        } else if niri::Conn::running() {
            Box::new(niri::Conn::$f()?)
        } else if mango::Conn::running() {
            Box::new(mango::Conn::$f()?)
        } else if labwc::Conn::running() {
            Box::new(labwc::Conn::$f()?)
        } else {
            Box::new(umbriel::Conn::$f()?)
        }
    };
}

/// The name of the compositor in use, as `pick!` finds it.
pub fn name() -> &'static str {
    if hyprland::Conn::running() {
        "hyprland"
    } else if niri::Conn::running() {
        "niri"
    } else if mango::Conn::running() {
        "mango"
    } else if labwc::Conn::running() {
        "labwc"
    } else {
        "umbriel"
    }
}

/// A connection to the compositor in use.
pub fn open() -> io::Result<Box<dyn Compositor>> {
    Ok(pick!(open))
}

/// A connection that hears of every change to the windows.
pub fn watch() -> io::Result<Box<dyn Compositor>> {
    Ok(pick!(watch))
}

/// The environment variable `name`, or an error saying it is not set.
pub fn env_var(name: &str) -> io::Result<OsString> {
    env::var_os(name).ok_or_else(|| io::Error::other(format!("{name} is not set")))
}

/// `name` in $XDG_RUNTIME_DIR, private to the user and cleared at logout.
pub fn runtime_path(name: &str) -> io::Result<PathBuf> {
    Ok(PathBuf::from(env_var("XDG_RUNTIME_DIR")?).join(name))
}

/// Time between two frames at `hz`, kept within 30–500 Hz.
pub fn frame_at(hz: f64) -> Duration {
    Duration::from_secs_f64(1.0 / hz.clamp(30.0, 500.0))
}

/// A line, its bytes not UTF-8 replaced (an X11 title may be Latin-1); at the
/// end, an error naming the connection `who`.
pub fn read_line(reader: &mut impl BufRead, who: &str) -> io::Result<String> {
    let mut bytes = Vec::new();
    if reader.read_until(b'\n', &mut bytes)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("{who} closed the connection"),
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
