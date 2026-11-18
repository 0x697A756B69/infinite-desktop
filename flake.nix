{
  description = "Infinite 2D canvas of floating windows for the Umbriel compositor";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
  };

  outputs = inputs:
    inputs.flake-parts.lib.mkFlake {inherit inputs;} {
      systems = ["x86_64-linux"];

      flake.homeModules.default = import ./nix/home.nix inputs.self;

      perSystem = {pkgs, ...}: {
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

        devShells.default = pkgs.mkShell {
          packages = with pkgs; [cargo rustc clippy rustfmt rust-analyzer python3];
        };
      };
    };
}
