# Home Manager module: starts the daemon with the compositor, binds its keys
# and writes its config file. For Umbriel it needs Umbriel's own Home Manager
# module; for Hyprland it writes ~/.config/hypr/infinite-desktop.lua, loaded
# with require("infinite-desktop") from hyprland.lua.
self: {
  config,
  options,
  lib,
  pkgs,
  ...
}: let
  cfg = config.programs.infinite-desktop;
  exe = "${cfg.package}/bin/infinite-desktop";
  arrows = mods: command:
    map (key: {
      inherit mods key;
      command = "${command} ${lib.toLower key}";
    }) ["Left" "Right" "Up" "Down"];
  binds = lib.optionals cfg.keybinds.enable (
    arrows "Mod" "navigate"
    ++ arrows "Mod+Shift" "move"
    ++ arrows "Mod+Ctrl" "resize"
    ++ lib.optionals cfg.keybinds.moveTiled (arrows "Mod+Alt" "move-tiled")
    ++ [
      {
        mods = "Mod";
        key = "D";
        command = "toggle";
      }
      {
        mods = "Mod";
        key = "G";
        command = "spread";
      }
    ]
  );
  # "Mod+Shift" → "SUPER + SHIFT"
  hyprlandMods = lib.replaceStrings ["Mod" "Shift" "Ctrl" "Alt" "+"] ["SUPER" "SHIFT" "CTRL" "ALT" " + "];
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
      type = lib.types.enum ["umbriel" "hyprland"];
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
        description = "Bind Mod+arrows (navigate), Mod+Shift+arrows (move), Mod+Ctrl+arrows (resize), Mod+D (toggle) and Mod+G (spread).";
      };
      moveTiled = lib.mkEnableOption "Mod+Alt+arrows to move the focused window (move-tiled)";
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
            hl.bind("${hyprlandMods b.mods} + ${lib.toLower b.key}", hl.dsp.exec_cmd("${exe} ${b.command}"))
          '')
          binds;
      };
    }
    # only with Umbriel's module, so that Hyprland users need not have it
    (lib.optionalAttrs (options ? programs.umbriel) (lib.mkIf (cfg.compositor == "umbriel") {
      programs.umbriel.settings = {
        general.autostart = ["${exe} daemon"];
        keybinds = lib.listToAttrs (map (b: lib.nameValuePair "${b.mods}+${b.key}" "spawn ${exe} ${b.command}") binds);
      };
    }))
  ]);
}
