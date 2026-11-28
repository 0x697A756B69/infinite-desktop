# Rices testés avec le bureau infini

Notes d'installation, rice par rice. Elles serviront ensuite à la rubrique
« rices » du README (bugs connus, conflits de raccourcis).

## caelestia (Hyprland), sous NixOS

État : testé le 2026-12-04 ; déplacement de la toile et dézoom à retravailler.

### Ce qu'il faut

- Hyprland 0.57 ou plus récent : caelestia et le bureau infini utilisent tous
  les deux `hyprland.lua`. nixpkgs unstable fournit 0.57.2 (décembre 2026).
- Le shell : flake `github:caelestia-dots/shell`, qui fournit le module Home
  Manager `homeManagerModules.default` (shell Quickshell et CLI `caelestia`).
- Les dotfiles : dépôt `github:caelestia-dots/caelestia`, sans flake. Seul le
  dossier `hypr/` est utilisé ; le reste (fish, foot, btop…) est facultatif.

### Installation

Inputs du flake :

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

NixOS : `programs.hyprland.enable = true;`, plus `foot`, `wl-clipboard`,
`cliphist`, `trash-cli` et `gammastep`, que lance `execs.lua`.

Home Manager :

```nix
imports = [inputs.caelestia-shell.homeManagerModules.default];

programs.caelestia = {
  enable = true;
  cli.enable = true;
  systemd.enable = false; # voir « Pièges »
};

# recursive = true : de vrais dossiers, pour que caelestia puisse écrire
# hypr/scheme/current.lua
xdg.configFile."hypr" = {
  source = "${inputs.caelestia-dots}/hypr";
  recursive = true;
};
xdg.configFile."caelestia/hypr-vars.lua".text = ''return { terminal = "kitty" }'';
xdg.configFile."caelestia/hypr-user.lua".text = ''require("infinite-desktop")'';

programs.infinite-desktop = {
  enable = true;
  compositor = "hyprland";
  keybinds.modifier = "Alt";
};
```

Une seule fois après le premier démarrage, comme le fait l'installeur de
caelestia : `caelestia scheme set -n caelestia`.

### Comment le bureau infini se branche

`hyprland.lua` de caelestia charge à la fin `~/.config/caelestia/hypr-user.lua`
(`require("hypr-user")`) : c'est là qu'on met `require("infinite-desktop")`.
Le fichier `~/.config/hypr/infinite-desktop.lua` vient du module Home Manager
du bureau infini (démon au démarrage et raccourcis). Les variables de caelestia
(terminal, navigateur…) se surchargent dans `~/.config/caelestia/hypr-vars.lua`.

### Conflits de raccourcis

caelestia prend Super+flèches (focus), Super+Maj+flèches (déplacer),
Ctrl+Super+←/→ (espace précédent/suivant), Super+Alt+flèches (redimensionner)
et Super+D (espace « communication »), soit tous les raccourcis par défaut du
bureau infini. Solution retenue : `keybinds.modifier = "Alt"`. Côté caelestia,
seul Alt+Tab utilise Alt ; mais Alt+flèches et Alt+D ne parviennent plus aux
applications (dans un navigateur : page précédente ou suivante, barre
d'adresse).

Lanceur : caelestia l'ouvre au relâchement de Super seul, et rien n'annule
l'ouverture quand une autre touche a été pressée entre-temps. Relâcher
Super+Alt après un dézoom ouvrait donc le lanceur, et un dézoom lancé pendant
qu'il était ouvert ne faisait rien. Le shell prévoit pourtant un signal
`caelestia:launcherInterrupt`, mais ses dotfiles ne l'envoient jamais. Il
suffit de l'envoyer sur Super+Alt, sans prendre la touche :

```lua
for _, key in ipairs({ "SUPER + ALT + ALT_L", "SUPER + ALT + SUPER_L" }) do
  hl.bind(key, hl.dsp.global("caelestia:launcherInterrupt"), { non_consuming = true })
end
```

### Pièges

- caelestia lie Super+Alt+molette à « envoyer la fenêtre sur l'espace
  suivant/précédent » (`kbMoveWinToWsNext`/`Prev`) : pendant le dézoom, chaque
  cran envoyait aussi la fenêtre active ailleurs (fenêtres qui disparaissent).
  Retiré de ces raccourcis dans `hypr-vars.lua`.
- Pendant le dézoom, les fenêtres ne quittent plus leur espace (déplacées
  loin hors écran) : la barre de caelestia ne voit plus l'espace se vider et
  ne s'anime plus. Les animations du rice ne sont plus coupées, sauf celle
  du déplacement des fenêtres pendant le geste ; la vue a sa propre règle de
  calque sans animation.
- Le service systemd du shell suit `graphical-session.target` : avec un autre
  bureau sur la même machine (Umbriel + Noctalia ici), il démarrerait aussi
  là-bas. `execs.lua` lance déjà `caelestia shell -d` sous Hyprland, donc
  `systemd.enable = false`.
- `execs.lua` lance des chemins Arch (`/usr/lib/polkit-gnome/…`,
  `/usr/lib/geoclue-2.0/demos/agent`) qui n'existent pas sous NixOS : ces
  lignes échouent sans gravité.
- Le flou derrière les miniatures passe par `ext-background-effect-v1`, que
  Hyprland n'applique qu'à la surface principale d'un calque, jamais à ses
  sous-surfaces. Une ancienne règle de calque `ignore_alpha` sur le nom
  `infinite-desktop` l'annulait : Hyprland fusionne les règles de même nom et
  on ne peut pas effacer une propriété à chaud. Une session neuve suffit.
- Une fenêtre agrandie au-delà de l'écran donne une miniature tronquée :
  Hyprland 0.57 coupe sa capture à la taille de l'écran
  (`src/render/pass/Pass.cpp`). Limite connue ; l'agrandissement reste libre
  comme dans le Python.
- Limites du dézoom : bordure dégradée animée figée, shaders du rice non
  reproduits, flou demandé aussi pour une fenêtre que le rice ne floute pas.
- Le module `programs.infinite-desktop` n'accepte qu'un compositeur : pendant
  le test sur ~/nixos (`compositor = lib.mkForce "hyprland"`), Umbriel n'a plus
  le démon ni les raccourcis.

### Résultat du test

Testé le 2026-12-04, clavier passé en fr (`kb_layout = "us"` dans les
dotfiles de caelestia, corrigé dans `hypr-user.lua`).

- Déplacement de la toile (Super+Alt + souris) : fonctionne, mais moins fluide
  qu'avec Umbriel, et le ressenti (inertie, vitesse) n'est pas le même.
- Dézoom (Super+Alt + molette) : premier essai, gros déchirements et fenêtres
  qui disparaissaient. Repris le 2026-12-04 : une seule image propre à
  l'entrée, barre intacte, opacité, ombres et flou du rice reproduits, texte
  net une fois le zoom arrêté. Validé par l'utilisateur.
- Glisser une fenêtre (Super + clic) : correct.
- Nouvelles fenêtres : rien à signaler.
- Raccourcis Alt (navigate, move, resize, toggle, spread) : rien à signaler.

## end-4 / illogical-impulse (Hyprland), sous NixOS

État : validé le 2026-12-05 (shell, lanceur au relâchement de Super, dézoom
et déplacement de la toile avec Alt).

### Ce qu'il faut

- Hyprland 0.57 ou plus récent (configuration en Lua).
- Les dotfiles : dépôt `end-4/dots-hyprland`, **avec ses sous-modules git**.
  Sans eux, le dossier `quickshell/ii/modules/common/widgets/shapes` manque et
  le shell ne démarre pas (« qs.modules.common.widgets.shapes is not
  installed »). Input du flake :

  ```nix
  end4-dots = {
    url = "git+https://github.com/end-4/dots-hyprland?submodules=1&shallow=1";
    flake = false;
  };
  ```

- Paquets : ceux de `sdata/dist-nix` du dépôt. Quickshell de nixpkgs : la
  version épinglée par end-4 ne compile pas avec Qt 6.12.
- `colors.lua`, `hyprlock/colors.conf` et `shellOverrides/main.lua` doivent
  être des copies modifiables (matugen les réécrit).

### Conflits avec le bureau infini

- end-4 lie Super + Alt + molette : le délier dans `custom/keybinds.lua`
  (`hl.unbind("SUPER + ALT + mouse_up")`, idem `mouse_down`), puis
  `require("infinite-desktop")`.
- Modificateur du bureau infini utilisé : Alt.
- Changer de fond d'écran dans le shell lance des `gsettings set`
  (gtk-theme, color-scheme) qui touchent le reste du bureau.

## DankMaterialShell (niri), sous NixOS

État : validé le 2026-12-05 (DMS démarre, raccourcis DMS avec Super, bureau
infini avec Alt, clavier azerty).

### Ce qu'il faut

- Input du flake : `github:AvengeMedia/DankMaterialShell` (module
  home-manager de DMS pour le shell).
- niri du flake du bureau infini (patché pour les fenêtres flottantes hors
  écran). Le module niri de DMS n'est pas utilisé : il exige niri-flake.
- `config.kdl` : le `niri.kdl` embarqué de DMS
  (`core/internal/config/embedded`), version sans systemd
  (`spawn-at-startup "dms" "run"` et bloc `environment` comme
  `transformNiriConfigForNonSystemd`), `xkb { layout "fr" }`, et
  `include "infinite-desktop.kdl"` à la fin.
- `~/.config/niri/dms/*.kdl` (binds, colors, layout, alttab, animations,
  input) doivent être des copies modifiables : DMS les réécrit depuis ses
  réglages.

### Conflits avec le bureau infini

- DMS prend Super : le bureau infini passe sur Alt (Alt+flèches,
  Alt+Maj+flèches).

### Pièges

- niri et Plasma posent chacun une session par défaut (`mkDefault`) : forcer
  `services.displayManager.defaultSession`.
- Noctalia ne démarre pas sous niri (son autostart porte `OnlyShowIn=KDE`),
  donc pas de double barre.
- Après un retour dans niri, un démon `infinite-desktop` de la session
  précédente peut rester en vie (socket niri mort) : sans effet, mais à tuer.

## mango-config (mango), sous NixOS

État : validé le 2026-12-05 (rice officiel de l'auteur de mango : mangobar,
swaync, rofi, foot, wlogout ; bureau infini avec Super et Alt, clavier azerty).

### Ce qu'il faut

- Inputs du flake : `github:DreamMaoMao/mango-config` (`flake = false`) et
  `github:mangowm/mangobar`.
- mango du flake du bureau infini (`packages.mango`, patché : une fenêtre
  flottante peut quitter les écrans, et ni `updatemons` ni le rechargement de
  la config ne la ramènent au bord).
- La config du dépôt, en lecture seule, avec
  `source=~/.config/mango/infinite-desktop.conf` en première ligne de
  `config.conf`, `xkb_rules_layout=fr`, les variables fcitx retirées et les
  chemins Arch d'`autostart.sh` remplacés (portail wlr, agent polkit), puis
  `patchShebangs` sur les scripts.

### Conflits avec le bureau infini

- mango garde la première définition d'un raccourci : commenter dans
  `bind.conf` Super+flèches (`viewtoleft`, `viewtoright`), Super+Maj+flèches
  (`move_client`), Super+Ctrl+flèches (`tagtoleft`, `tagtoright`) et Super+G
  (`toggleglobal`).
- Alt+flèches (`focusdir`) : remplacés par `infinite-desktop navigate`, comme
  Super+flèches.
- Alt+\ (`togglefloating`) : en azerty, même touche qu'Alt+8 (tag 8).

### Pièges

- La vue d'ensemble des espaces (`toggleworkspaceoverview`) n'existe pas dans
  mango 0.18.6 (nixpkgs) : le rice suit la version git.
- mango et Plasma posent chacun une session par défaut : forcer
  `services.displayManager.defaultSession`.
- `setoption` (animations pendant le dézoom) recharge toute la config : sans
  le patch, les fenêtres se regroupent au bord après un dézoom ou un pan
  rapide.

## nwg-shell (sway), sous NixOS : écarté

Testé le 2026-12-05 (nwg-shell assemblé à partir de ses briques nixpkgs, config
sway du skel de l'installeur). sway n'a aucune animation, par conception : le
pan reste fluide, mais l'ouverture, la fermeture et le passage en tuiles sont
instantanés. Éliminatoire : la prise en charge de sway est retirée du projet.
