#[allow(dead_code)] // until the subcommands are wired
mod logic;

use std::process::ExitCode;

const USAGE: &str = "usage: infinite-desktop daemon [speed]
       infinite-desktop navigate|move|move-tiled|resize <left|right|up|down>
       infinite-desktop toggle";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let valid = match args.as_slice() {
        ["daemon"] | ["daemon", _] | ["toggle"] => true,
        ["navigate" | "move" | "move-tiled" | "resize", dir] => dir.parse::<logic::Dir>().is_ok(),
        _ => false,
    };
    if !valid {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }
    eprintln!("not implemented yet");
    ExitCode::FAILURE
}
