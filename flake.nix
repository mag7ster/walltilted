{
  description = "Lightweight Wayland wallpaper carousel for Noctalia";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs }: let
    systems = [ "x86_64-linux" "aarch64-linux" ];
    eachSystem = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
  in {
    packages = eachSystem (pkgs: rec {
      default = walltilted;
      walltilted = pkgs.stdenv.mkDerivation rec {
        pname = "walltilted";
        version = "0.1.0";
        src = pkgs.fetchurl {
          url = "https://github.com/mag7ster/walltilted/releases/download/v${version}/walltilted-v${version}-linux-${pkgs.stdenv.hostPlatform.parsed.cpu.name}.tar.gz";
          hash = {
            x86_64-linux = "sha256-HclmZ9dOoWeQIA5rzP9WWlm9qZ69bIL+pyKI1bisQ6Q=";
            aarch64-linux = "sha256-L6X+hxE5sjqTztX+WadhtG707Ma3Ilt5OqW4MMEH4Tc=";
          }.${pkgs.stdenv.hostPlatform.system};
        };
        nativeBuildInputs = [ pkgs.autoPatchelfHook pkgs.makeWrapper ];
        buildInputs = [ pkgs.wayland pkgs.libxkbcommon pkgs.stdenv.cc.cc.lib ];
        installPhase = ''
          runHook preInstall
          install -Dm755 walltilted "$out/bin/walltilted"
          runHook postInstall
        '';
        postFixup = ''wrapProgram "$out/bin/walltilted" --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath [ pkgs.libGL pkgs.wayland pkgs.libxkbcommon ]}'';
      };
      walltilted-source = pkgs.rustPlatform.buildRustPackage {
        pname = "walltilted";
        version = "0.1.0";
        src = nixpkgs.lib.cleanSource self;
        cargoLock.lockFile = ./Cargo.lock;
        nativeBuildInputs = [ pkgs.pkg-config pkgs.makeWrapper ];
        buildInputs = [ pkgs.wayland pkgs.libxkbcommon pkgs.libGL ];
        postFixup = ''wrapProgram $out/bin/walltilted --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath [ pkgs.libGL pkgs.wayland pkgs.libxkbcommon ]}'';
      };
    });
    devShells = eachSystem (pkgs: {
      default = pkgs.mkShell {
        packages = with pkgs; [ cargo rustc rust-analyzer rustfmt clippy pkg-config wayland libxkbcommon libGL ];
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.wayland pkgs.libxkbcommon pkgs.libGL ];
      };
    });
    homeManagerModules.default = { config, lib, pkgs, ... }: let
      cfg = config.programs.walltilted;
      format = pkgs.formats.toml {};
    in {
      options.programs.walltilted = {
        enable = lib.mkEnableOption "wallpaper carousel";
        package = lib.mkOption { type = lib.types.package; default = self.packages.${pkgs.stdenv.hostPlatform.system}.default; };
        settings = lib.mkOption {
          default = {};
          description = "Wallpaper carousel configuration.";
          type = lib.types.submodule {
            options = {
              wallpaper_dir = lib.mkOption { type = lib.types.str; default = "${config.home.homeDirectory}/Pictures/wallpapers"; };
              monitor = lib.mkOption { type = lib.types.nullOr lib.types.str; default = null; };
              card_width = lib.mkOption { type = lib.types.ints.between 64 600; default = 180; };
              animation_ms = lib.mkOption { type = lib.types.ints.between 0 5000; default = 380; };
            };
          };
        };
      };
      config = lib.mkIf cfg.enable {
        home.packages = [ cfg.package ];
        xdg.configFile."walltilted/config.toml".source = format.generate "walltilted.toml" (lib.filterAttrs (_: value: value != null) cfg.settings);
      };
    };
  };
}
