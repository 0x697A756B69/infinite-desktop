# infinite-desktop

An infinite 2D canvas of floating windows for the Umbriel, Hyprland (0.57 or later), niri (from git, patched), mango (0.18 or later, patched) and labwc (0.20, patched) Wayland compositors. Instead of switching workspaces, you pan around one big desktop. The compositor is found by itself: Hyprland when `HYPRLAND_INSTANCE_SIGNATURE` is set, then niri when `NIRI_SOCKET` is set, then mango when `MANGO_INSTANCE_SIGNATURE` is set, then labwc when `LABWC_SOCK` is set, Umbriel otherwise.

It is a Rust port of [hyprland-infinitie-desktop-v2](https://github.com/sarodscommits/hyprland-infinitie-desktop-v2), originally written in Python for Hyprland.

## What it does

A small daemon watches your keyboards and mice and moves the floating windows of the active workspace:

- **Super+Alt + mouse**: pan the whole canvas. The canvas follows the mouse pixel for pixel and stops when it stops. While panning, the mouse belongs to the daemon, so the compositor sees no clicks or motion. Fullscreen and maximized windows stay put.
- **Super+Alt + wheel**: zoom out to see more of the canvas: the first notch fits every window on screen, each further notch goes a step further or closer, down to 1/16. Each window is shown as a snapshot, scaled by the compositor around the screen center, over your wallpaper (the real windows hide meanwhile); panning still works, faster the further out you are. Letting go of the keys zooms back in where you panned to.
- **New windows on a canvas**: when every window of a workspace floats, an app that opens there tiled is floated onto a free spot of the canvas, and the canvas glides to bring it to the middle of the screen. Dialogs and fullscreen windows are left alone.
- **Super+click drag**: the compositor moves the window. Pushed against a screen edge, it makes the canvas scroll the other way on its own while it stays there, slowly at first, then faster.

The rest are one-shot commands, meant to be bound to keys:

| Command | Effect |
|---|---|
| `navigate <dir>` | Focus the nearest window in that direction and pan it to the center |
| `move <dir>` | Move the focused floating window; at the screen edge the canvas scrolls instead |
| `move-tiled <dir>` | Same for a floating window, the compositor's own move for a tiled one |
| `resize <dir>` | Grow (`right`, `down`) or shrink (`left`, `up`) the focused floating window |
| `toggle` | Tile the workspace the way its canvas stands: columns left to right, windows above one another in the same column, each column as wide as its widest window (windows already tiled go at the end); or put the windows back where they were on the canvas (windows tiled since go on free spots) |
| `spread` | Float every window of the workspace and scatter them in a loose random cloud around the focused one, which goes to the center: each window heads off in a random direction and stops at the first free spot, between `gap` and twice `gap` pixels from the others |

`<dir>` is `left`, `right`, `up` or `down`.

## Install

With Nix:

```sh
nix build
```

or use the flake's `packages.default` from your system configuration. Without Nix, `cargo build --release` works too.

The daemon reads `/dev/input/event*` directly, so your user must be in the `input` group. It also opens `/dev/uinput` for a virtual mouse (Super+drag at the edge), which many distributions keep for root: `setup` says how to give it to the `input` group, and on NixOS `hardware.uinput.enable = true;` gives it to the `uinput` group, which your user then joins.

On Umbriel: Umbriel keeps at least a quarter of every floating window on screen, which stops the canvas at its edges. Build Umbriel with a patch that lifts that limit (the author's is `floating-offscreen.patch` in their NixOS configuration).

On Hyprland: nothing to patch, floating windows may leave the screen. Hyprland only captures windows that are on screen, so when you zoom out the daemon briefly covers the screen with a still of itself and brings the other windows in to capture them, then puts them back. If you set `ecosystem.enforce_permissions`, allow it: `hl.permission("<path to>/infinite-desktop", "screencopy", "allow")`. When you tile with `toggle`, the workspace switches to the scrolling layout, as on Umbriel.

On niri: you need niri from git with a patch, both provided by this flake as `packages.niri`. Released niri (26.04) cannot capture a single window, and it keeps floating windows on screen and moves them when the screen's free area changes; the patch lets them leave the screen and keeps their positions fixed. On NixOS: `programs.niri.package = infinite-desktop.packages.${system}.niri;`. When you zoom out, the floating windows go briefly to a workspace named `infinite-desktop`, so you may see it appear in your bar; if the daemon dies meanwhile, it brings them back when it starts again.

On mango: mango puts back on the edge of the screens a floating window that leaves them entirely, so this flake provides it with a patch as `packages.mango`, which lets a window moved by command leave them (one dragged with the mouse still stays in reach) and keeps a config reload from bringing them back (the daemon turns animations off and on through it). On NixOS: `programs.mango.package = infinite-desktop.packages.${system}.mango;`. `toggle` switches the tag to mango's scroller layout, as on Umbriel, each column as wide as it was on the canvas in proportion (of the screen less mango's default struts and gaps), the windows that overlapped stacked in one column. mango centres a window that floats again and forgets its size: going back to the canvas, the daemon gives each window its size and place again, or the place and size it had tiled when the canvas kept none. The zoomed-out view hides the floating windows on mango's special tag (tag 0) and brings them back after, or when the daemon starts again if it died meanwhile; a floating window you put on the special tag yourself comes back with them. mango does not tell the refresh rate, so the pan runs at 60 frames a second. While it pans, the daemon turns mango's animations off, then back to the `animations` and `layer_animations` lines of `~/.config/mango/config.conf` (mango's defaults without them; a `config.toml` or a sourced file is not read).

On labwc: labwc has no way to be driven from outside, so this flake provides it with a patch as `packages.labwc`: a control socket whose path is in `$LABWC_SOCK` (one request per line, a JSON line back: `windows`, `state`, `run <id> <Action> [key=value ...]` with any labwc action and its rc.xml arguments, `watch`). On NixOS: `programs.labwc.package = infinite-desktop.packages.${system}.labwc;`. labwc stacks windows and tiles them only by snapping them to the edges of a screen, so `toggle` snaps the canvas's windows to the focused screen from left to right: one alone in the middle, otherwise the left ones in the left half and the others in the right one, two or more in a half sharing it from top to bottom in its upper and lower quarters (more than four windows stack in the quarters); going back, labwc gives each window the place and size it had. `move-tiled` swaps two snapped windows, or snaps the window to that edge when no window is there. The zoomed-out view minimizes the floating windows and brings them back after, or when the daemon starts again if it died meanwhile. labwc does not animate.

## Setup on other distributions

Run `infinite-desktop setup` from your session. It finds the compositor (Hyprland, niri, mango or Umbriel; `--compositor <name>` forces one), then asks for each function's keys: you press them (hold the modifiers and press an arrow or the key; for the pan, hold the modifiers and let go). Setup reads the keyboards as the daemon does, grabbed meanwhile so that neither the compositor nor the terminal acts on them, and names the keys with the compositor's layout. Enter leaves a function off, Backspace turns it off, Escape stops; with `--type`, or when the keyboards cannot be read, you type the keys instead, as `Super+Shift` or `Super+D`. When your config already binds a key, it says what the compositor does with the two and lets you pick another key, keep it anyway or leave the function off. It writes the daemon's startup line and the keys to a file of its own (`~/.config/hypr/infinite-desktop.lua`, `niri/infinite-desktop.kdl`, `mango/infinite-desktop.conf` or `umbriel/infinite-desktop.toml`) and the pan keys to `config.json`, then adds one include line, marked by a comment, to your config. Your config is not otherwise touched. Run it again to change the keys (Enter keeps the one shown); `infinite-desktop setup --remove` deletes the file and the include line. On Umbriel, an `autostart` list in your `config.toml` replaces the one in the included file: setup tells you to add the daemon to it. On NixOS, setup stops: use the Home Manager module below.

## Setup with Home Manager

The flake has a Home Manager module. With Umbriel, import it next to Umbriel's own module:

```nix
imports = [ inputs.infinite-desktop.homeModules.default ];

programs.infinite-desktop = {
  enable = true;
  settings.speed = 1.6;        # written to config.json, see Configuration
  # keybinds.moveTiled = "Mod+Alt"; # off by default
};
```

It starts the daemon with Umbriel and binds the keys below. Set `keybinds.enable = false` to bind them yourself.

The keys are options too. `keybinds.modifier` replaces Mod everywhere; `navigate`, `move`, `resize` and `moveTiled` take the modifiers for their arrows; `toggle` and `spread` take a whole key combination; `null` leaves a command unbound. Mod in these values follows `modifier`:

```nix
# everything on Alt, for example when Hyprland already uses Super+arrows
programs.infinite-desktop.keybinds.modifier = "Alt";

# or only move what clashes
programs.infinite-desktop.keybinds = {
  toggle = "Mod+T";
  spread = null;
};
```

With `modifier = "Alt"`, `moveTiled = "Mod+Alt"` becomes Alt+Alt+arrows: give it other keys, such as `"Super+Alt"`.

On a keyboard without arrows, `keybinds.directions` replaces them, in the order left, right, up, down: `directions = ["h" "l" "k" "j"];` as in vim.

With Hyprland, add `compositor = "hyprland";`: the module then writes `~/.config/hypr/infinite-desktop.lua` (the daemon at start and the keys), which you load from your `hyprland.lua`:

```lua
require("infinite-desktop")
```

With niri, add `compositor = "niri";`: the module writes `~/.config/niri/infinite-desktop.kdl` (the daemon at start and the keys). End your `config.kdl` with:

```kdl
include optional=true "infinite-desktop.kdl"
```

It has to be the last line: includes apply in order, so the daemon's animation settings win over yours, and a key you already bound is replaced by ours. With niri-flake, `programs.niri.settings` has no way to add this line: write the config as a string in `programs.niri.config`, ending with it.

With mango, add `compositor = "mango";`: the module writes `~/.config/mango/infinite-desktop.conf` (the daemon at start and the keys). Start your mango config with:

```
source=~/.config/mango/infinite-desktop.conf
```

It has to come first: mango keeps the first binding of a key, so a key you already bound is replaced by ours (`mango -p` warns of the conflict). mango's own Home Manager module adds `extraConfig` after `settings`: put the line at the top of a config written as a string in `settings`.

With labwc, add `compositor = "labwc";` and enable Home Manager's labwc module (`wayland.windowManager.labwc.enable = true;`): labwc has no include, so the module adds the daemon to its `autostart` and the keys at the end of `rc.keyboard.keybind`, where they replace a key you already bound (such as labwc's default W-Left). Home Manager then writes `~/.config/labwc/rc.xml` itself.

## Setup by hand

Start the daemon with your session, for example from Umbriel's autostart, Hyprland's `hyprland.start` event niri's `spawn-at-startup`, mango's `exec_once` or labwc's `autostart`. The optional argument is the pan speed:

```sh
infinite-desktop daemon 1.6
```

Then bind the commands in your compositor:

| Keys | Command |
|---|---|
| Mod+arrows | `infinite-desktop navigate <dir>` |
| Mod+Shift+arrows | `infinite-desktop move <dir>` |
| Mod+Ctrl+arrows | `infinite-desktop resize <dir>` |
| Mod+D | `infinite-desktop toggle` |
| Mod+G | `infinite-desktop spread` |
| Mod+Alt+arrows (optional) | `infinite-desktop move-tiled <dir>` |

For example `"Mod+Left" = "spawn infinite-desktop navigate left";` in Umbriel's keybinds, `hl.bind("SUPER + left", hl.dsp.exec_cmd("infinite-desktop navigate left"))` in `hyprland.lua`, `Mod+Left { spawn "infinite-desktop" "navigate" "left"; }` in niri's `binds`, `bind=SUPER,Left,spawn,infinite-desktop navigate left` in mango's, or `<keybind key="W-Left"><action name="Execute" command="infinite-desktop navigate left"/></keybind>` in labwc's `rc.xml`.

## Configuration

Everything is optional. `~/.config/infinite-desktop/config.json` (or under `$XDG_CONFIG_HOME`):

```json
{
  "speed": 1.6,
  "step": 90,
  "gap": 30,
  "pan": ["super", "alt"]
}
```

- `speed`: pan speed, used when the daemon gets no argument. Default `1.0`.
- `step`: pixels per `move` or `resize`. Default `90`.
- `gap`: smallest space between windows laid out by `spread`, `toggle` and new windows on a canvas, from 0 to 1000; each window gets up to twice that. Default `30`.
- `pan`: keys held together to pan, among `super`, `alt`, `ctrl` and `shift`. It needs at least one key besides `super`, since Super alone is the drag; `[]` turns the pan off. Default `["super", "alt"]`.

An unknown key or a bad value is reported with the file name, and the command stops.

To invert the pan direction, write `inverse` to `$XDG_RUNTIME_DIR/infinite-desktop-state`. It is read at the start of each pan.

## How it stays light

At rest the daemon does nothing: it sleeps until an input event arrives, and notices new devices through `inotify` rather than polling. It only talks to Umbriel during a gesture, over its socket. While panning it runs one step per screen refresh and turns off Umbriel's window-move animation, then gives it back.

## Development

```sh
nix develop
cargo test
python3 tests/capture.py   # regenerate tests/cases/*.json from the original Python
```

`capture.py` expects a checkout of the original project's `scripts/` in `~/Projets/infinitie-desktop-python/repo/scripts`.

The tests in `tests/cases/` are captured from the original scripts, so the port is checked against what they actually did.

## Something went wrong

Each part of infinite-desktop keeps a log in `~/.local/state/infinite-desktop/` (`$XDG_STATE_HOME` when set), with the time in UTC and the version on its first line:

- `daemon.log`: the daemon, written anew each time it starts: the compositor it found, its settings, the keyboards and mice it reads, and every error.
- `commands.log`: one line per command (`navigate`, `toggle`…) and how it ended; past 256 KiB its older half goes.
- `setup.log`: the last `setup`: the keymap, the keyboards grabbed, each key read and each answer.

When something does not work, attach these files to the issue, with the compositor and its version.

## License

MIT
