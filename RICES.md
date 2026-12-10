# Using infinite-desktop with a rice

Rices bind many keys and run their own daemons, so some clash with
infinite-desktop. Below are the clashes found with each tested rice, how to
fix them, and how to install it with Nix. Found a problem with another rice?
Please open an issue.

## caelestia (Hyprland)

Needs Hyprland 0.57 or later: both caelestia and infinite-desktop use
`hyprland.lua`.

### Install with Nix

Flake inputs:

```nix
caelestia-shell = {
  url = "github:caelestia-dots/shell";
  inputs.nixpkgs.follows = "nixpkgs";
};
caelestia-dots = {
  url = "github:caelestia-dots/caelestia";
  flake = false;
};
```

NixOS: `programs.hyprland.enable = true;`, plus `foot`, `wl-clipboard`,
`cliphist`, `trash-cli` and `gammastep`, which caelestia starts.

Home Manager:

```nix
imports = [inputs.caelestia-shell.homeManagerModules.default];

programs.caelestia = {
  enable = true;
  cli.enable = true;
  systemd.enable = false; # caelestia's own config already starts the shell
};

# recursive = true gives real folders, so caelestia can write
# hypr/scheme/current.lua
xdg.configFile."hypr" = {
  source = "${inputs.caelestia-dots}/hypr";
  recursive = true;
};
xdg.configFile."caelestia/hypr-user.lua".text = ''require("infinite-desktop")'';

programs.infinite-desktop = {
  enable = true;
  compositor = "hyprland";
  keybinds.modifier = "Alt";
};
```

Once after the first login: `caelestia scheme set -n caelestia`.

caelestia loads `~/.config/caelestia/hypr-user.lua` last, which is where
`require("infinite-desktop")` goes. Its variables (terminal, browser…) are
overridden in `~/.config/caelestia/hypr-vars.lua`.

### Clashes

- caelestia takes Super+arrows, Super+Shift+arrows, Super+Alt+arrows and
  Super+D, so use `keybinds.modifier = "Alt"`. Apps then no longer get
  Alt+arrows and Alt+D (back, forward and address bar in a browser).
- Super+Alt+wheel sends the active window to the next or previous workspace,
  so zooming out makes windows vanish. Remove it from `kbMoveWinToWsNext` and
  `kbMoveWinToWsPrev` in `hypr-vars.lua`.
- The launcher opens when Super is released alone, even after other keys, so
  letting go of Super+Alt after zooming out opens it. Interrupt it on
  Super+Alt, without taking the keys:

  ```lua
  for _, key in ipairs({ "SUPER + ALT + ALT_L", "SUPER + ALT + SUPER_L" }) do
    hl.bind(key, hl.dsp.global("caelestia:launcherInterrupt"), { non_consuming = true })
  end
  ```

- The dotfiles force a `us` keyboard layout: set yours again in
  `hypr-user.lua`.

### Known limits

- A window larger than the screen gets a cut-off snapshot in the zoomed-out
  view: Hyprland 0.57 crops captures to the screen size.
- The zoomed-out view freezes the animated gradient border and does not
  reproduce the rice's shaders.
- On NixOS, caelestia's startup file runs a few Arch paths (polkit agent,
  geoclue agent) that fail harmlessly.

## end-4 / illogical-impulse (Hyprland)

Needs Hyprland 0.57 or later.

### Install with Nix

The dotfiles need their git submodules, or the shell fails to start
("qs.modules.common.widgets.shapes is not installed"):

```nix
end4-dots = {
  url = "git+https://github.com/end-4/dots-hyprland?submodules=1&shallow=1";
  flake = false;
};
```

- Packages: those listed in the repo's `sdata/dist-nix`. Use Quickshell from
  nixpkgs: the version end-4 pins does not build with Qt 6.12.
- `colors.lua`, `hyprlock/colors.conf` and `shellOverrides/main.lua` must be
  writable copies, since matugen rewrites them.

### Clashes

- end-4 binds Super+Alt+wheel. Unbind it in `custom/keybinds.lua`, then load
  infinite-desktop:

  ```lua
  hl.unbind("SUPER + ALT + mouse_up")
  hl.unbind("SUPER + ALT + mouse_down")
  require("infinite-desktop")
  ```

- end-4 uses Super for most keys: use `keybinds.modifier = "Alt"`.
- Changing the wallpaper in the shell runs `gsettings set` (GTK theme, color
  scheme), which affects the rest of your desktop too.

## DankMaterialShell (niri)

### Install with Nix

- Flake input `github:AvengeMedia/DankMaterialShell`, for its Home Manager
  shell module.
- niri from the infinite-desktop flake (`packages.niri`). DMS's own niri
  module is not used, as it requires niri-flake.
- `config.kdl`: start from DMS's embedded `niri.kdl`
  (`core/internal/config/embedded`) without systemd
  (`spawn-at-startup "dms" "run"`), set your keyboard layout, and add
  `include "infinite-desktop.kdl"` at the end.
- `~/.config/niri/dms/*.kdl` must be writable copies, since DMS rewrites them
  from its settings.

### Clashes

- DMS takes Super: use `keybinds.modifier = "Alt"`.

### Tips

- If another desktop also sets a default session (`mkDefault`), set
  `services.displayManager.defaultSession` yourself.

## mango-config (mango)

The official rice by mango's author (mangobar, swaync, rofi, foot, wlogout).

### Install with Nix

- Flake inputs: `github:DreamMaoMao/mango-config` (`flake = false`) and
  `github:mangowm/mangobar`.
- mango from the infinite-desktop flake (`packages.mango`). Without its patch,
  windows bunch up at the screen edge after zooming out or panning fast.
- The rice's config, with `source=~/.config/mango/infinite-desktop.conf` as
  the first line of `config.conf`. On NixOS, replace the Arch paths in
  `autostart.sh` (wlr portal, polkit agent) and run `patchShebangs` on the
  scripts.
- The workspace overview (`toggleworkspaceoverview`) needs mango from git; it
  is missing from mango 0.18.6.

### Clashes

mango keeps the first definition of a key, so comment these out in
`bind.conf`:

- Super+arrows (`viewtoleft`, `viewtoright`)
- Super+Shift+arrows (`move_client`)
- Super+Ctrl+arrows (`tagtoleft`, `tagtoright`)
- Super+G (`toggleglobal`)

Alt+arrows (`focusdir`) can be replaced by `infinite-desktop navigate` too.
