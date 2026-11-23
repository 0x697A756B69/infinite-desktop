//! What the daemon and the commands ask of a compositor, and the one in use.

pub mod hyprland;
pub mod kwin;
pub mod labwc;
pub mod mango;
pub mod niri;
pub mod sway;
pub mod umbriel;

use crate::logic::{Action, Screen, Window};
use crate::overlay::Overlay;
use std::env;
use std::io;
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
    /// Brings back the windows that a daemon killed while zoomed out left
    /// hidden, when the compositor can tell which they are.
    fn show_hidden(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// Gives the windows that just floated their size on the canvas, by id,
    /// when the compositor forgets it while they tile.
    fn restore_sizes(&mut self, _sizes: &[(String, i32, i32)]) -> io::Result<()> {
        Ok(())
    }
    /// Whether it can capture a window off screen, for the zoomed-out view.
    fn captures_offscreen(&self) -> bool {
        true
    }
    /// The zoomed-out view of `screen`: by default a layer of the daemon's
    /// own, see overlay.rs.
    fn zoom_view(&mut self, screen: Screen) -> io::Result<Box<dyn ZoomView>> {
        Ok(Box::new(Overlay::open(screen)?))
    }
}

/// The zoomed-out view, over the screen while it lasts.
pub trait ZoomView {
    /// A still of the screen under the snapshots, until they are shown.
    fn freeze(&mut self) -> io::Result<()>;
    /// Snapshots of them, from the bottom up.
    fn capture(&mut self, windows: &[Window]) -> io::Result<()>;
    /// The snapshots at their place, over the real windows.
    fn show(&mut self) -> io::Result<()>;
    /// The canvas at `scale`, after the windows moved by `dx`, `dy`.
    fn frame(&mut self, scale: f64, dx: i32, dy: i32) -> io::Result<()>;
    /// Gone once what was asked of the compositor so far is on screen.
    fn settle(&mut self) -> io::Result<()>;
}

/// Animations that would lag behind the daemon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Animation {
    Moves,  // windows moving: the pan
    Layers, // layer surfaces showing up: the zoomed-out view
}

/// A connection to the compositor in use: Hyprland when its instance is set,
/// else niri when its socket is, else sway when its socket is, else mango
/// when its socket is, else labwc when its socket is, else KWin under
/// Plasma, else Umbriel.
pub fn open() -> io::Result<Box<dyn Compositor>> {
    if hyprland::Conn::running() {
        return Ok(Box::new(hyprland::Conn::open()?));
    }
    if niri::Conn::running() {
        return Ok(Box::new(niri::Conn::open()?));
    }
    if sway::Conn::running() {
        return Ok(Box::new(sway::Conn::open()?));
    }
    if mango::Conn::running() {
        return Ok(Box::new(mango::Conn::open()?));
    }
    if labwc::Conn::running() {
        return Ok(Box::new(labwc::Conn::open()?));
    }
    if kwin::Conn::running() {
        return Ok(Box::new(kwin::Conn::open()?));
    }
    Ok(Box::new(umbriel::Conn::open()?))
}

/// A connection that hears of every change to the windows.
pub fn watch() -> io::Result<Box<dyn Compositor>> {
    if hyprland::Conn::running() {
        return Ok(Box::new(hyprland::Conn::watch()?));
    }
    if niri::Conn::running() {
        return Ok(Box::new(niri::Conn::watch()?));
    }
    if sway::Conn::running() {
        return Ok(Box::new(sway::Conn::watch()?));
    }
    if mango::Conn::running() {
        return Ok(Box::new(mango::Conn::watch()?));
    }
    if labwc::Conn::running() {
        return Ok(Box::new(labwc::Conn::watch()?));
    }
    if kwin::Conn::running() {
        return Ok(Box::new(kwin::Conn::watch()?));
    }
    Ok(Box::new(umbriel::Conn::watch()?))
}

/// `name` in $XDG_RUNTIME_DIR, private to the user and cleared at logout.
pub fn runtime_path(name: &str) -> io::Result<PathBuf> {
    let dir = env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    Ok(PathBuf::from(dir).join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_path_joins_xdg_runtime_dir() {
        let dir = env::var_os("XDG_RUNTIME_DIR");
        env::set_var("XDG_RUNTIME_DIR", "/run/user/1000");
        let path = runtime_path("x.json").unwrap();
        env::remove_var("XDG_RUNTIME_DIR");
        let unset = runtime_path("x.json");
        if let Some(dir) = dir {
            env::set_var("XDG_RUNTIME_DIR", dir);
        }
        assert_eq!(path, std::path::Path::new("/run/user/1000/x.json"));
        assert!(unset.is_err());
    }
}
