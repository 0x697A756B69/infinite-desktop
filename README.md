# infinite-desktop

**One big desktop instead of workspaces.** Your floating windows live on an infinite 2D canvas: hold two keys and move the mouse to pan around it, scroll to zoom out and see everything at once.

Works on **Hyprland** (0.57+), **niri** and **mango** (patched builds provided by the flake) and **Umbriel**. The running compositor is detected on its own.

https://github.com/user-attachments/assets/8d316cc2-74d7-48ac-a9f2-d14f8dc0cf6d

## What you can do

| Keys | What happens |
|---|---|
| **Super+Alt + mouse** | Pan the canvas. Let go while moving and it glides on. |
| **Super+Alt + wheel** | Zoom out to see every window, down to 1/16. Grab a window there to move it. |
| **Super + drag** | Move a window. Windows in the way slide aside, and it snaps next to its neighbours. |
| **Mod + arrows** | Jump to the nearest window in that direction. |
| **Mod+D** | Tile the canvas into columns, and back. |
| **Mod+G** | Scatter all windows in a loose cloud around the focused one. |

New apps that open on a canvas land on a free spot and the view glides to them.

<details>
<summary><b>More detail on each gesture</b></summary>

- **Pan**: the canvas follows the mouse pixel for pixel. While panning, the compositor sees no clicks or motion. Fullscreen and maximized windows stay put.
- **Zoom out**: the first notch fits every window on screen, each further notch goes a step further or closer. Windows are shown as snapshots over your wallpaper; panning still works, faster the further out you are. Press on a snapshot to carry that window while the rest pans. Letting go of the keys zooms back in where you panned to.
- **Drag**: pushed against a screen edge, the view zooms out (not on Hyprland) so you can carry the window further. Covered windows slide aside by `gap` pixels and slide back once their spot is free. Dropped within 30 px of a neighbour (or over it), the window snaps 5 px from it and lines up with its nearest edge.
- **`toggle`**: columns left to right, windows above one another in the same column; running it again puts every window back where it was on the canvas.
- **`spread`**: the focused window goes to the center, the others head off in random directions and stop at the first free spot.

</details>

## Install

Build it with `cargo build --release` (or `nix build`). Your user must be in the `input` group: the daemon reads `/dev/input/event*` and opens `/dev/uinput`.

Then, from your session:

```sh
infinite-desktop setup
```

It asks nothing. It writes a small file next to your compositor config with the daemon's startup line and the keys **commented out**, so nothing clashes with your rice. Open it, uncomment the keys you want, reload. `setup --remove` undoes everything.

<details>
<summary><b>Compositor notes</b> (patches, quirks)</summary>

- **Hyprland**: nothing to patch. If you use `ecosystem.enforce_permissions`, allow screencopy: `hl.permission("<path>/infinite-desktop", "screencopy", "allow")`.
- **niri**: needs niri from git with a patch, provided as `packages.niri`. When you zoom out, windows briefly move to a workspace named `infinite-desktop`.
- **mango**: needs a patch, provided as `packages.mango`. Panning turns mango's animations off and back on, and runs at 60 fps since mango does not report the refresh rate.
- **Umbriel**: build it with a patch that lets floating windows leave the screen. If your `config.toml` has its own `autostart` list, add the daemon to it.

</details>

<details>
<summary><b>Setup by hand</b></summary>

Start `infinite-desktop daemon` with your session (optional argument: pan speed, e.g. `1.6`), then bind:

| Keys | Command |
|---|---|
| Mod+arrows | `infinite-desktop navigate left\|right\|up\|down` |
| Mod+D | `infinite-desktop toggle` |
| Mod+G | `infinite-desktop spread` |

</details>

<details>
<summary><b>NixOS / Home Manager</b></summary>

On NixOS, `setup` stops and points here. Set `hardware.uinput.enable = true;` and add your user to `input` and `uinput`. For niri or mango, use the patched package: `programs.niri.package = infinite-desktop.packages.${system}.niri;` (same for `mango`).

```nix
imports = [ inputs.infinite-desktop.homeModules.default ];

programs.infinite-desktop = {
  enable = true;
  compositor = "hyprland";      # or "niri", "mango"; Umbriel by default
  settings.speed = 1.6;         # written to config.json
  keybinds.modifier = "Alt";    # optional, replaces Mod everywhere
  # keybinds.toggle = "Mod+T";  keybinds.spread = null;  keybinds.directions = ["h" "l" "k" "j"];
};
```

The module writes the daemon and keys to a file your compositor config must load:

| Compositor | Line to add | Where |
|---|---|---|
| Hyprland | `require("infinite-desktop")` | `hyprland.lua` |
| niri | `include optional=true "infinite-desktop.kdl"` | **last** line of `config.kdl` |
| mango | `source=~/.config/mango/infinite-desktop.conf` | **first** line of the config |

`keybinds.enable = false` lets you bind the keys yourself.

</details>

## Tested with

| Rice | Compositor |
|---|---|
| [Noctalia](https://github.com/noctalia-dev/noctalia-shell) (the author's daily setup) | Umbriel |
| [caelestia](https://github.com/caelestia-dots/shell), [end-4](https://github.com/end-4/dots-hyprland) | Hyprland |
| [DankMaterialShell](https://github.com/AvengeMedia/DankMaterialShell) | niri |
| [mango-config](https://github.com/DreamMaoMao/mango-config) | mango |

Install notes and key clashes for each: [RICES.md](RICES.md) (in French).

## Configuration

Optional, in `~/.config/infinite-desktop/config.json`:

```json
{ "speed": 1.6, "gap": 30, "pan": ["super", "alt"] }
```

| Key | Meaning | Default |
|---|---|---|
| `speed` | Pan speed | `1.0` |
| `gap` | Space kept between windows (0–1000) | `30` |
| `pan` | Keys held to pan, among `super`, `alt`, `ctrl`, `shift`; `[]` turns it off | `["super", "alt"]` |

To invert the pan, write `inverse` to `$XDG_RUNTIME_DIR/infinite-desktop-state`.

## Something went wrong?

Logs are in `~/.local/state/infinite-desktop/`: `daemon.log`, `commands.log`, `setup.log`. Attach them to the issue with your compositor and its version.

<details>
<summary><b>For developers</b></summary>

A Rust port of [hyprland-infinitie-desktop-v2](https://github.com/sarodscommits/hyprland-infinitie-desktop-v2) (Python, Hyprland only).

![Architecture](docs/architecture.svg)

Source: [`docs/architecture.puml`](docs/architecture.puml), rendered with `nix run nixpkgs#plantuml -- -tsvg docs/architecture.puml`.

- `main` dispatches to the `daemon` (long-running), the one-shot `commands` or `setup`.
- `logic` is pure and tested against cases captured from the original Python (`tests/cases/*.json`, regenerated by `tests/capture.py`).
- At rest the daemon sleeps on input events and `inotify`; it only talks to the compositor during a gesture.

```sh
nix develop
cargo test
```

</details>

## License

MIT
