{
  description = "arks for Git - native Rust Git-compatible revision CLI, daemon, forge client, and self-hosted server";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs supportedSystems (system: f nixpkgs.legacyPackages.${system});
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
      version = cargoToml.workspace.package.version;
    in
    {
      packages = forAllSystems (pkgs: rec {
        arks = pkgs.rustPlatform.buildRustPackage {
          pname = "arks";
          inherit version;
          src = self;

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          cargoBuildFlags = [ "-p" "arks" ];
          # Sandbox builds disable loopback networking required by integration tests;
          # run full test suites via `nix develop` + `cargo test`.
          doCheck = false;

          meta = with pkgs.lib; {
            description = "Native Rust Git-compatible revision CLI, daemon, forge client, and self-hosted server";
            homepage = "https://modootoday.github.io/arks/";
            license = with licenses; [ asl20 mit ];
            mainProgram = "arks";
            platforms = platforms.unix;
          };
        };

        default = arks;
      });

      apps = forAllSystems (pkgs: rec {
        arks = {
          type = "app";
          program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.arks}/bin/arks";
        };
        default = arks;
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            rustc
            cargo
            clippy
            rustfmt
            python3
          ];
        };
      });
    };
}
