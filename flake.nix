{
  description = "Infinite 2D canvas of floating windows for the Umbriel compositor";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    niri = {
      url = "github:YaLTeR/niri";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = inputs:
    inputs.flake-parts.lib.mkFlake {inherit inputs;} {
      systems = ["x86_64-linux"];

      flake.homeModules.default = import ./nix/home.nix inputs.self;

      perSystem = {
        pkgs,
        inputs',
        ...
      }: {
        packages.default = pkgs.rustPlatform.buildRustPackage {
          pname = "infinite-desktop";
          version = "0.1.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          meta = {
            description = "Infinite 2D canvas of floating windows for Umbriel";
            mainProgram = "infinite-desktop";
            license = pkgs.lib.licenses.mit;
            platforms = pkgs.lib.platforms.linux;
          };
        };

        # niri with floating windows allowed fully off-screen, in fixed pixels.
        packages.niri = inputs'.niri.packages.niri.overrideAttrs (o: {
          patches = (o.patches or []) ++ [
            ./nix/niri-floating-offscreen.patch
            # the dragged window keeps its position in the IPC, for edge pushes
            ./nix/niri-move-position.patch
          ];
        });

        # mango with floating windows allowed fully off-screen when moved by
        # command (still kept in reach when dragged with the mouse).
        packages.mango = pkgs.mango.overrideAttrs (o: {
          patches = (o.patches or []) ++ [./nix/mango-floating-offscreen.patch];
        });

        # labwc with a control socket at $LABWC_SOCK, for the daemon.
        packages.labwc = pkgs.labwc.overrideAttrs (o: {
          patches = (o.patches or []) ++ [./nix/labwc-ipc.patch];
        });

        devShells.default = pkgs.mkShell {
          packages = with pkgs; [cargo rustc clippy rustfmt rust-analyzer python3];
        };
      };
    };
}
