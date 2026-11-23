# Home Manager module: starts the daemon with the compositor, binds its keys
# and writes its config file. For Umbriel it needs Umbriel's own Home Manager
# module; for Hyprland it writes ~/.config/hypr/infinite-desktop.lua, loaded
# with require("infinite-desktop") from hyprland.lua; for niri it writes
# ~/.config/niri/infinite-desktop.kdl, included at the end of config.kdl; for
# sway it writes ~/.config/sway/infinite-desktop, included at the end of its
# config (by itself with Home Manager's sway module); for mango it writes
# ~/.config/mango/infinite-desktop.conf, sourced at the top of its config; for
# labwc it needs Home Manager's labwc module, which writes rc.xml and autostart.
self: {
  config,
  options,
  lib,
  pkgs,
  ...
}: let
  cfg = config.programs.infinite-desktop;
  exe = "${cfg.package}/bin/infinite-desktop";
  kb = cfg.keybinds;
  # each "Mod" in a key combination becomes keybinds.modifier
  withModifier = combo:
    lib.concatStringsSep "+" (map (s:
      if s == "Mod"
      then kb.modifier
      else s) (lib.splitString "+" combo));
  # bind: null leaves the command unbound
  bind = combo: command:
    lib.optional (combo != null) {
      combo = withModifier combo;
      inherit command;
    };
  arrows = mods: command:
    lib.concatMap (key: bind (lib.mapNullable (m: "${m}+${key}") mods) "${command} ${lib.toLower key}")
    ["Left" "Right" "Up" "Down"];
  binds = lib.optionals kb.enable (
    arrows kb.navigate "navigate"
    ++ arrows kb.move "move"
    ++ arrows kb.resize "resize"
    ++ arrows kb.moveTiled "move-tiled"
    ++ bind kb.toggle "toggle"
    ++ bind kb.spread "spread"
  );
  # "Mod+Shift+Left" → "SUPER + SHIFT + left": modifiers in capitals, the key in lower case
  hyprlandCombo = combo: let
    parts = lib.splitString "+" combo;
    mods = map (s:
      if s == "Mod"
      then "SUPER"
      else lib.toUpper s) (lib.init parts);
  in
    lib.concatStringsSep " + " (mods ++ [(lib.toLower (lib.last parts))]);
  # "Mod+D" → "Mod4+d": Mod is Mod4 (Super), a letter in lower case
  swayCombo = combo: let
    parts = lib.splitString "+" combo;
    mods = map (s:
      if s == "Mod"
      then "Mod4"
      else s) (lib.init parts);
    key = lib.last parts;
  in
    lib.concatStringsSep "+" (mods
      ++ [
        (
          if lib.stringLength key == 1
          then lib.toLower key
          else key
        )
      ]);
  # "Mod+Shift+Left" → "SUPER+SHIFT,Left": modifiers in capitals, NONE without any
  mangoCombo = combo: let
    parts = lib.splitString "+" combo;
    mods = map (s:
      if s == "Mod"
      then "SUPER"
      else lib.toUpper s) (lib.init parts);
  in "${if mods == [] then "NONE" else lib.concatStringsSep "+" mods},${lib.last parts}";
  # "Mod+Shift+Left" → "W-S-Left": Mod and Super are W, then S, C, A; a letter in lower case
  labwcCombo = combo: let
    parts = lib.splitString "+" combo;
    letters = {
      Mod = "W";
      Super = "W";
      Shift = "S";
      Ctrl = "C";
      Alt = "A";
    };
    key = lib.last parts;
  in
    lib.concatStringsSep "-" (map (s: letters.${s} or s) (lib.init parts)
      ++ [
        (
          if lib.stringLength key == 1
          then lib.toLower key
          else key
        )
      ]);
  combo = lib.types.nullOr lib.types.nonEmptyStr;
  comboOption = default: description:
    lib.mkOption {
      type = combo;
      inherit default;
      description = "${description} Mod stands for keybinds.modifier; null leaves it unbound.";
    };
in {
  options.programs.infinite-desktop = {
    enable = lib.mkEnableOption "the infinite canvas";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "infinite-desktop from its flake";
      description = "The infinite-desktop package.";
    };
    compositor = lib.mkOption {
      type = lib.types.enum ["umbriel" "hyprland" "niri" "sway" "mango" "labwc"];
      default = "umbriel";
      description = "Where to start the daemon and bind the keys.";
    };
    settings = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = {};
      example = {
        speed = 1.6;
        gap = 40;
      };
      description = "Written to ~/.config/infinite-desktop/config.json: speed, step, gap, pan (see the README).";
    };
    keybinds = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Bind the keys set by the other keybinds options; false binds none.";
      };
      modifier = lib.mkOption {
        type = lib.types.nonEmptyStr;
        default = "Mod";
        example = "Alt";
        description = ''
          Replaces Mod in every key combination below. Mod is Super on every
          compositor; with modifier = "Alt" and moveTiled = "Mod+Alt",
          move-tiled becomes Alt+Alt+arrows, so give it its own keys.
        '';
      };
      navigate = comboOption "Mod" "Modifiers for the arrows that focus the nearest window (navigate).";
      move = comboOption "Mod+Shift" "Modifiers for the arrows that move the focused window (move).";
      resize = comboOption "Mod+Ctrl" "Modifiers for the arrows that resize the focused window (resize).";
      moveTiled =
        comboOption null "Modifiers for the arrows that move the focused window among the tiles (move-tiled), for example Mod+Alt; true means Mod+Alt."
        // {
          # it was a boolean: true still means Mod+Alt
          type = lib.types.coercedTo lib.types.bool (on:
            if on
            then "Mod+Alt"
            else null)
          combo;
        };
      toggle = comboOption "Mod+D" "Key combination that switches between canvas and tiling (toggle).";
      spread = comboOption "Mod+G" "Key combination that spreads the windows apart (spread).";
    };
  };

  config = lib.mkIf cfg.enable (lib.mkMerge [
    {
      home.packages = [cfg.package];
      xdg.configFile."infinite-desktop/config.json" = lib.mkIf (cfg.settings != {}) {
        text = builtins.toJSON cfg.settings;
      };
      xdg.configFile."hypr/infinite-desktop.lua" = lib.mkIf (cfg.compositor == "hyprland") {
        text =
          ''
            -- infinite-desktop: load it with require("infinite-desktop") in hyprland.lua
            hl.on("hyprland.start", function () hl.exec_cmd("${exe} daemon") end)
          ''
          + lib.concatMapStrings (b: ''
            hl.bind("${hyprlandCombo b.combo}", hl.dsp.exec_cmd("${exe} ${b.command}"))
          '')
          binds;
      };
      xdg.configFile."niri/infinite-desktop.kdl" = lib.mkIf (cfg.compositor == "niri") {
        text =
          ''
            // infinite-desktop: end your config.kdl with include optional=true "infinite-desktop.kdl"
            spawn-at-startup "${exe}" "daemon"
            binds {
          ''
          + lib.concatMapStrings (b: "    ${b.combo} { spawn ${lib.concatMapStringsSep " " builtins.toJSON ([exe] ++ lib.splitString " " b.command)}; }\n")
          binds
          + ''
            }
            include optional=true "infinite-desktop-animations.kdl"
          '';
      };
    }
    (lib.mkIf (cfg.compositor == "sway") {
      xdg.configFile."sway/infinite-desktop".text =
        ''
          # infinite-desktop: end your sway config with include ~/.config/sway/infinite-desktop
          exec ${exe} daemon
        ''
        + lib.concatMapStrings (b: "bindsym ${swayCombo b.combo} exec ${exe} ${b.command}\n") binds;
    })
    (lib.mkIf (cfg.compositor == "mango") {
      xdg.configFile."mango/infinite-desktop.conf".text =
        ''
          # infinite-desktop: start your mango config with source=~/.config/mango/infinite-desktop.conf
          exec_once=${exe} daemon
        ''
        + lib.concatMapStrings (b: "bind=${mangoCombo b.combo},spawn,${exe} ${b.command}\n") binds;
    })
    # Home Manager's sway module writes the config: the include goes at its end
    (lib.optionalAttrs (options ? wayland.windowManager.sway) (lib.mkIf (cfg.compositor == "sway") {
      wayland.windowManager.sway.extraConfig = lib.mkAfter "include ~/.config/sway/infinite-desktop";
    }))
    # labwc has no include: through Home Manager's labwc module, last so
    # that our keys replace the ones bound before
    (lib.optionalAttrs (options ? wayland.windowManager.labwc) (lib.mkIf (cfg.compositor == "labwc") {
      wayland.windowManager.labwc = {
        autostart = ["${exe} daemon &"];
        rc.keyboard.keybind = lib.mkAfter (map (b: {
            "@key" = labwcCombo b.combo;
            action = {
              "@name" = "Execute";
              "@command" = "${exe} ${b.command}";
            };
          })
          binds);
      };
    }))
    # only with Umbriel's module, so that Hyprland users need not have it
    (lib.optionalAttrs (options ? programs.umbriel) (lib.mkIf (cfg.compositor == "umbriel") {
      programs.umbriel.settings = {
        general.autostart = ["${exe} daemon"];
        keybinds = lib.listToAttrs (map (b: lib.nameValuePair b.combo "spawn ${exe} ${b.command}") binds);
      };
    }))
  ]);
}
