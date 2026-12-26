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
          # Named explicitly because fenix's own "stable" trails a new Rust release by days. The hash
          # is that of https://static.rust-lang.org/dist/channel-rust-<channel>.toml.
          rustRelease = {
            channel = "1.101.0";
            sha256 = "sha256-t1CsQqHaN+T3yycrJ5JtzP14MqXFAuxXBqS7nG4fRB8=";
          };
          hostRust = rust.toolchainOf rustRelease;
          zig = pkgs.zig_0_17;
          toolchain = rust.combine [
            hostRust.cargo
            hostRust.clippy
            hostRust.rustc
            hostRust.rustfmt
            (rust.targets.${target}.toolchainOf rustRelease).rust-std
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
          networkTools =
            if pkgs.stdenv.hostPlatform.isLinux then
              [
                pkgs.bash
                pkgs.coreutils
                pkgs.gawk
                pkgs.gnugrep
                pkgs.glibc.bin
                pkgs.iproute2
                pkgs.iputils
                pkgs.shellcheck
                pkgs.util-linux
              ]
            else
              [ ];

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
              # AWS-LC would otherwise also seed itself from CPU timing jitter, which delays every
              # start by about a second under emulation. The kernel's getrandom is enough.
              export AWS_LC_SYS_NO_JITTER_ENTROPY=1
              export RUSTFLAGS='-C link-self-contained=no -C target-feature=-crt-static -C link-arg=-dynamic'

              exec cargo build --locked --release -p media-controller
            '';
          };
          # The card and image helpers stay as plain shell scripts in dev/ so they can be read
          # and run without Nix; these wrappers only make sure the tools are present.
          devScript =
            name: script: runtimeInputs:
            pkgs.writeShellApplication {
              inherit name;
              runtimeInputs = [ pkgs.bash pkgs.coreutils pkgs.util-linux ] ++ runtimeInputs;
              text = ''
                target="''${PWD}/dev/${script}"
                if [ ! -x "$target" ]; then
                  echo "${name}: run this from the repository root (looked for $target)" >&2
                  exit 1
                fi
                exec "$target" "$@"
              '';
            };

          sdCard = devScript "sd-card" "sd-card.sh" (
            [
              pkgs.mtools
              pkgs.diffutils
              pkgs.curl
              pkgs.gnutar
              pkgs.openssl
            ]
            # `ip route get` is how --wifi works out this PC's LAN address for the panel.
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.iproute2 ]
          );
          rootfsImage = devScript "rootfs-image" "mkrootfs-image.sh" (
            [
              pkgs.squashfs-tools
              pkgs.curl
              pkgs.gnutar
              pkgs.gzip
            ]
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.qemu-user ]
          );

          # The host is its own program: it serves players on this machine and knows nothing about
          # the screen on the other end. A real package, so that it also runs without a clone and
          # can be installed.
          mediaHost =
            (pkgs.makeRustPlatform {
              cargo = toolchain;
              rustc = toolchain;
            }).buildRustPackage
              {
                pname = "media-host";
                version = "0.1.0";
                # Only what cargo reads, so that a change to the docs does not rebuild it.
                src = pkgs.lib.fileset.toSource {
                  root = ./.;
                  fileset = pkgs.lib.fileset.unions [
                    ./Cargo.toml
                    ./Cargo.lock
                    ./media-client
                    ./media-controller
                    ./media-host
                    ./media-protocol
                    ./vendor
                  ];
                };
                cargoLock.lockFile = ./Cargo.lock;
                cargoBuildFlags = [
                  "-p"
                  "media-host"
                ];
                # Nixpkgs asks for its own AWS-LC; build the bundled one, which is what the tests use.
                preBuild = "unset AWS_LC_SYS_USE_SYSTEM";
                # The tests need a D-Bus daemon and run in CI.
                doCheck = false;
                meta.mainProgram = "media-host";
              };
        in
        {
          inherit sdCard rootfsImage mediaHost;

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
              pkgs.mtools
              pkgs.diffutils
              pkgs.squashfs-tools
              pkgs.python3
              pkgs.curl
            ] ++ networkTools;
            shellHook = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
              echo "TF790 USB namespace tools (require sudo):"
              echo "  sudo --preserve-env=PATH ./dev/net-up.sh"
              echo "  sudo --preserve-env=PATH ./dev/net-status.sh"
              echo "  sudo --preserve-env=PATH ./dev/net-exec.sh COMMAND [ARGS...]"
              echo "  sudo --preserve-env=PATH ./dev/net-down.sh"
              echo
              echo "Card and image helpers:"
              echo "  nix run .#sd-card -- --help       build the SD-card payload"
              echo "  nix run .#rootfs-image -- --help  build a flashable mtd2 image"
              echo "  nix run .#media-host              run the media host (this machine)"
            '';
          };
        }
      );
    in
    {
      apps = forAllSystems (system: {
        default = outputsForSystem.${system}.app;
        build-arm = outputsForSystem.${system}.app;
        sd-card = {
          type = "app";
          program = "${outputsForSystem.${system}.sdCard}/bin/sd-card";
          meta.description = "Build the SD-card payload that runs this client on a stock TF790";
        };
        rootfs-image = {
          type = "app";
          program = "${outputsForSystem.${system}.rootfsImage}/bin/rootfs-image";
          meta.description = "Build a flashable mtd2 rootfs image from your unit's stock rootfs";
        };
        media-host = {
          type = "app";
          program = "${outputsForSystem.${system}.mediaHost}/bin/media-host";
          meta.description = "Run the media host: clients control the players on this machine";
        };
      });

      packages = forAllSystems (system: {
        media-host = outputsForSystem.${system}.mediaHost;
      });

      devShells = forAllSystems (system: {
        default = outputsForSystem.${system}.devShell;
      });
    };
}
