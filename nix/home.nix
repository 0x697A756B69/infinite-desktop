# Home Manager module: starts the daemon with the compositor, binds its keys
# and writes its config file. For Umbriel it needs Umbriel's own Home Manager
# module; for Hyprland it writes ~/.config/hypr/infinite-desktop.lua, loaded
# with require("infinite-desktop") from hyprland.lua; for niri it writes
# ~/.config/niri/infinite-desktop.kdl, included at the end of config.kdl; for
# sway it writes ~/.config/sway/infinite-desktop, included at the end of its
# config (by itself with Home Manager's sway module); for mango it writes
# ~/.config/mango/infinite-desktop.conf, sourced at the top of its config; for
# labwc it needs Home Manager's labwc module, which writes rc.xml and autostart;
# for Plasma it installs and enables the KWin script, starts the bridge and the
# daemon with the session and binds the keys in kglobalshortcutsrc.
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
  has = compositor: lib.elem compositor cfg.compositor;
  # "Mod+Shift+Left" → "Meta+Shift+Left": Mod and Super are Meta, a letter in capitals
  plasmaCombo = combo: let
    parts = lib.splitString "+" combo;
    mods = map (s:
      if s == "Mod" || s == "Super"
      then "Meta"
      else s) (lib.init parts);
    key = lib.last parts;
  in
    lib.concatStringsSep "+" (mods
      ++ [
        (
          if lib.stringLength key == 1
          then lib.toUpper key
          else key
        )
      ]);
  # "navigate left" → "infinite-desktop-navigate-left.desktop"
  plasmaEntry = command: "infinite-desktop-${lib.replaceStrings [" "] ["-"] command}.desktop";
  kwriteconfig = lib.getExe' pkgs.kdePackages.kconfig "kwriteconfig6";
  autostart = name: command: ''
    [Desktop Entry]
    Type=Application
    Name=${name}
    Exec=${command}
    OnlyShowIn=KDE;
    X-KDE-autostart-phase=1
  '';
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
      type = let
        one = lib.types.enum ["umbriel" "hyprland" "niri" "sway" "mango" "labwc" "plasma"];
      in
        lib.types.coercedTo one lib.singleton (lib.types.listOf one);
      default = ["umbriel"];
      example = ["umbriel" "plasma"];
      description = "Where to start the daemon and bind the keys: one compositor, or several for several sessions.";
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
      xdg.configFile."hypr/infinite-desktop.lua" = lib.mkIf (has "hyprland") {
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
      xdg.configFile."niri/infinite-desktop.kdl" = lib.mkIf (has "niri") {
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
    (lib.mkIf (has "sway") {
      xdg.configFile."sway/infinite-desktop".text =
        ''
          # infinite-desktop: end your sway config with include ~/.config/sway/infinite-desktop
          exec ${exe} daemon
        ''
        + lib.concatMapStrings (b: "bindsym ${swayCombo b.combo} exec ${exe} ${b.command}\n") binds;
    })
    (lib.mkIf (has "mango") {
      xdg.configFile."mango/infinite-desktop.conf".text =
        ''
          # infinite-desktop: start your mango config with source=~/.config/mango/infinite-desktop.conf
          exec_once=${exe} daemon
        ''
        + lib.concatMapStrings (b: "bind=${mangoCombo b.combo},spawn,${exe} ${b.command}\n") binds;
    })
    # Home Manager's sway module writes the config: the include goes at its end
    (lib.optionalAttrs (options ? wayland.windowManager.sway) (lib.mkIf (has "sway") {
      wayland.windowManager.sway.extraConfig = lib.mkAfter "include ~/.config/sway/infinite-desktop";
    }))
    # labwc has no include: through Home Manager's labwc module, last so
    # that our keys replace the ones bound before
    (lib.optionalAttrs (options ? wayland.windowManager.labwc) (lib.mkIf (has "labwc") {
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
    (lib.mkIf (has "plasma") {
      xdg.dataFile =
        {
          "kwin/scripts/infinite-desktop".source = "${cfg.package}/share/kwin/scripts/infinite-desktop";
        }
        # a hidden application for each key: Plasma binds keys to applications
        // lib.listToAttrs (map (b:
          lib.nameValuePair "applications/${plasmaEntry b.command}" {
            text = ''
              [Desktop Entry]
              Type=Application
              Name=infinite-desktop ${b.command}
              Exec=${exe} ${b.command}
              NoDisplay=true
            '';
          })
        binds);
      xdg.configFile."autostart/infinite-desktop-kwin-bridge.desktop".text =
        autostart "infinite-desktop KWin bridge" "${exe} kwin-bridge";
      xdg.configFile."autostart/infinite-desktop.desktop".text =
        autostart "infinite-desktop" "${exe} daemon";
      # KWin's own keys on the same combinations are unbound first, then ours
      # bound; KWin reads both at login
      home.activation.infiniteDesktopPlasma = lib.hm.dag.entryAfter ["writeBoundary"] (let
        file = "${config.xdg.configHome}/kglobalshortcutsrc";
        combos = lib.concatMapStringsSep "|" (b: plasmaCombo b.combo) binds;
      in
        ''
          run ${kwriteconfig} --file kwinrc --group Plugins --key infinite-desktopEnabled true
          if [ -f ${file} ]; then
            run ${lib.getExe pkgs.gawk} -i inplace -v combos=${lib.escapeShellArg combos} '
              BEGIN { n = split(combos, c, "|"); for (i = 1; i <= n; i++) ours[c[i]] = 1 }
              /^\[/ { group = $0 }
              group !~ /infinite-desktop-/ && /^[^#[].*=/ {
                key = substr($0, 1, index($0, "=") - 1)
                value = substr($0, index($0, "=") + 1)
                comma = index(value, ",")
                active = comma ? substr(value, 1, comma - 1) : value
                rest = comma ? substr(value, comma) : ""
                n = split(active, alt, "\t"); kept = ""
                for (i = 1; i <= n; i++) if (!(alt[i] in ours)) kept = kept (kept == "" ? "" : "\t") alt[i]
                if (kept != active) $0 = key "=" (kept == "" ? "none" : kept) rest
              }
              { print }' ${file}
          fi
        ''
        + lib.concatMapStrings (b: ''
          run ${kwriteconfig} --file kglobalshortcutsrc --group services --group ${plasmaEntry b.command} --key _launch ${lib.escapeShellArg (plasmaCombo b.combo)}
        '')
        binds);
    })
    # only with Umbriel's module, so that Hyprland users need not have it
    (lib.optionalAttrs (options ? programs.umbriel) (lib.mkIf (has "umbriel") {
      programs.umbriel.settings = {
        general.autostart = ["${exe} daemon"];
        keybinds = lib.listToAttrs (map (b: lib.nameValuePair b.combo "spawn ${exe} ${b.command}") binds);
      };
    }))
  ]);
}
