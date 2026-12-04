mod commands;
mod compositor;
mod config;
mod daemon;
mod input;
mod log;
mod logic;
mod overlay;
mod setup;

use std::process::ExitCode;

const USAGE: &str = "usage: infinite-desktop daemon [speed]
       infinite-desktop navigate|move|move-tiled|resize <left|right|up|down>
       infinite-desktop toggle|spread
       infinite-desktop setup [--compositor NAME] [--remove] [--force] [--type]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.first() {
        Some(&"daemon") => log::open("daemon.log", true),
        Some(&"setup") => log::open("setup.log", true),
        _ => log::open("commands.log", false),
    }
    log::line(&format!("{} {}", env!("CARGO_PKG_VERSION"), args.join(" ")));
    let result = match args.as_slice() {
        ["daemon"] => config::load().and_then(|c| daemon::run(c.speed, &c.pan, c.gap)),
        ["daemon", speed] => match speed.parse() {
            Ok(speed) => config::load().and_then(|c| daemon::run(speed, &c.pan, c.gap)),
            Err(_) => return usage(),
        },
        ["toggle"] => config::load().and_then(|c| commands::toggle(c.gap)),
        ["spread"] => config::load().and_then(|c| commands::spread(c.gap)),
        ["setup", rest @ ..] => setup::run(rest),
        [cmd @ ("navigate" | "move" | "move-tiled" | "resize"), dir] => match dir.parse() {
            Ok(dir) => config::load().and_then(|c| commands::with_dir(cmd, dir, c.step)),
            Err(_) => return usage(),
        },
        _ => return usage(),
    };
    match result {
        Ok(()) => {
            log::line("ok");
            ExitCode::SUCCESS
        }
        Err(e) => {
            log::error(&e.to_string());
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    log::line("usage error");
    eprintln!("{USAGE}");
    ExitCode::FAILURE
}
