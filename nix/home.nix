# Home Manager module: starts the daemon with Umbriel, binds its keys and
# writes its config file. Needs Umbriel's own Home Manager module.
self: {
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.programs.infinite-desktop;
  run = args: "spawn ${cfg.package}/bin/infinite-desktop ${args}";
  arrows = mods: command:
    lib.mapAttrs' (key: dir: lib.nameValuePair "${mods}+${key}" (run "${command} ${dir}")) {
      Left = "left";
      Right = "right";
      Up = "up";
      Down = "down";
    };
in {
  options.programs.infinite-desktop = {
    enable = lib.mkEnableOption "the infinite canvas for Umbriel";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "infinite-desktop from its flake";
      description = "The infinite-desktop package.";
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

  config = lib.mkIf cfg.enable {
    home.packages = [cfg.package];
    xdg.configFile."infinite-desktop/config.json" = lib.mkIf (cfg.settings != {}) {
      text = builtins.toJSON cfg.settings;
    };
    programs.umbriel.settings = {
      general.autostart = ["${cfg.package}/bin/infinite-desktop daemon"];
      keybinds = lib.mkIf cfg.keybinds.enable (
        arrows "Mod" "navigate"
        // arrows "Mod+Shift" "move"
        // arrows "Mod+Ctrl" "resize"
        // lib.optionalAttrs cfg.keybinds.moveTiled (arrows "Mod+Alt" "move-tiled")
        // {
          "Mod+D" = run "toggle";
          "Mod+G" = run "spread";
        }
      );
    };
  };
}
