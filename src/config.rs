use crate::input::Modifier;
use serde::Deserialize;
use std::env;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub speed: f64,
    pub step: i32,
    /// Pixels between windows laid out by `spread`.
    pub gap: i32,
    /// Keys held together to pan the canvas.
    pub pan: Vec<Modifier>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            speed: 1.0,
            step: 90,
            gap: 30,
            pan: vec![Modifier::Super, Modifier::Alt],
        }
    }
}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn dir() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_default()
}

/// `$XDG_CONFIG_HOME/infinite-desktop/config.json`; a missing file gives the defaults.
pub fn load() -> io::Result<Config> {
    let path = dir().join("infinite-desktop/config.json");
    match fs::read_to_string(&path) {
        Ok(text) => parse(&text).map_err(|e| io::Error::other(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e),
    }
}

fn parse(text: &str) -> io::Result<Config> {
    let config: Config = serde_json::from_str(text)?;
    if !(1..=10_000).contains(&config.step) {
        return Err(io::Error::other("step must be between 1 and 10000"));
    }
    if !(0..=1000).contains(&config.gap) {
        return Err(io::Error::other("gap must be between 0 and 1000"));
    }
    if !(config.speed > 0.0 && config.speed.is_finite()) {
        return Err(io::Error::other("speed must be positive"));
    }
    // Super alone is Super+click, the drag; no key at all turns the pan off
    if !config.pan.is_empty() && config.pan.iter().all(|&m| m == Modifier::Super) {
        return Err(io::Error::other("pan needs a key besides super"));
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_gives_defaults() {
        let c = parse("{}").unwrap();
        assert_eq!((c.speed, c.step, c.gap), (1.0, 90, 30));
    }

    #[test]
    fn keys_override_defaults() {
        let c = parse(r#"{"speed": 1.6, "step": 50}"#).unwrap();
        assert_eq!((c.speed, c.step), (1.6, 50));
    }

    #[test]
    fn typo_or_bad_step_is_an_error() {
        assert!(parse(r#"{"sped": 2}"#).is_err());
        assert!(parse(r#"{"step": 0}"#).is_err());
        assert!(parse(r#"{"step": 2000000000}"#).is_err());
        assert!(parse(r#"{"speed": 0}"#).is_err());
        assert!(parse(r#"{"speed": 1e999}"#).is_err());
        assert!(parse(r#"{"gap": -1}"#).is_err());
        assert!(parse(r#"{"gap": 5000}"#).is_err());
    }

    #[test]
    fn pan_keys_default_to_super_alt() {
        assert_eq!(parse("{}").unwrap().pan, [Modifier::Super, Modifier::Alt]);
        let c = parse(r#"{"pan": ["super", "shift"]}"#).unwrap();
        assert_eq!(c.pan, [Modifier::Super, Modifier::Shift]);
        assert!(parse(r#"{"pan": ["hyper"]}"#).is_err());
        assert!(parse(r#"{"pan": []}"#).unwrap().pan.is_empty(), "pan off");
        assert!(
            parse(r#"{"pan": ["super"]}"#).is_err(),
            "super alone is the drag"
        );
    }
}
