{
  description = "Save and restore Hyprland, sway and niri sessions";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      each = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = each (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "hyprwake";
          version = (nixpkgs.lib.importTOML ./Cargo.toml).package.version;
          src = self;
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = [ pkgs.installShellFiles ];
          # Tests look at git, sqlite3 and the processes around them.
          nativeCheckInputs = [
            pkgs.gitMinimal
            pkgs.sqlite
            pkgs.procps
          ];
          postInstall = ''
            sh scripts/dist-files.sh $out/bin/hyprwake dist
            installManPage dist/man/*.1
            installShellCompletion dist/hyprwake.bash dist/_hyprwake dist/hyprwake.fish
          '';
          meta = {
            description = "Save and restore Hyprland, sway and niri sessions";
            homepage = "https://github.com/rumen-cholakov/hyprwake";
            license = nixpkgs.lib.licenses.mit;
            mainProgram = "hyprwake";
            platforms = systems;
          };
        };
      });

      devShells = each (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          packages = [
            pkgs.clippy
            pkgs.rustfmt
          ];
        };
      });
    };
}
