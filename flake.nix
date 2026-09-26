{
  description = "TF790 media controller build environment";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      nixpkgs,
      fenix,
      ...
    }:
    let
      target = "armv7-unknown-linux-musleabihf";
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;

      outputsForSystem = forAllSystems (
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          rust = fenix.packages.${system};
          zig = pkgs.zig_0_16;
          toolchain = rust.combine [
            rust.stable.cargo
            rust.stable.clippy
            rust.stable.rustc
            rust.stable.rustfmt
            rust.targets.${target}.stable.rust-std
          ];

          mkZigWrapper =
            name: subcommand:
            pkgs.writeShellApplication {
              inherit name;
              runtimeInputs = [ zig ];
              text = ''
                args=()
                for arg in "$@"; do
                  case "$arg" in
                    --target=arm-unknown-linux-musleabihf|-Wl,-O1) ;;
                    *) args+=("$arg") ;;
                  esac
                done
                exec zig ${subcommand} -target arm-linux-musleabihf "''${args[@]}"
              '';
            };
          armCc = mkZigWrapper "tf790-arm-cc" "cc";
          armCxx = mkZigWrapper "tf790-arm-cxx" "c++";
          armAr = pkgs.writeShellApplication {
            name = "tf790-arm-ar";
            runtimeInputs = [ zig ];
            text = ''exec zig ar "$@"'';
          };

          buildArm = pkgs.writeShellApplication {
            name = "build-arm";
            runtimeInputs = [
              toolchain
              pkgs.stdenv.cc
              zig
              pkgs.cmake
              pkgs.gnumake
              pkgs.perl
              pkgs.pkg-config
              armCc
              armCxx
              armAr
            ];
            text = ''
              export CARGO_BUILD_TARGET=${target}
              export CC_armv7_unknown_linux_musleabihf=${armCc}/bin/tf790-arm-cc
              export CXX_armv7_unknown_linux_musleabihf=${armCxx}/bin/tf790-arm-cxx
              export AR_armv7_unknown_linux_musleabihf=${armAr}/bin/tf790-arm-ar
              export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=${armCc}/bin/tf790-arm-cc
              export RUSTFLAGS='-C link-self-contained=no -C target-feature=-crt-static -C link-arg=-dynamic'

              exec cargo build --locked --workspace --release
            '';
          };
        in
        {
          app = {
            type = "app";
            program = "${buildArm}/bin/build-arm";
            meta.description = "Build the ARMv7 TF790 release binary";
          };
          devShell = pkgs.mkShell {
            packages = [
              toolchain
              pkgs.stdenv.cc
              zig
              pkgs.cmake
              pkgs.gnumake
              pkgs.perl
              pkgs.pkg-config
            ];
          };
        }
      );
    in
    {
      apps = forAllSystems (system: {
        default = outputsForSystem.${system}.app;
        build-arm = outputsForSystem.${system}.app;
      });

      devShells = forAllSystems (system: {
        default = outputsForSystem.${system}.devShell;
      });
    };
}
