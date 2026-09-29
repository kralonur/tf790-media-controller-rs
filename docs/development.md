# Building, previews, screenshots, and the dev sandbox

How the device was opened up in the first place — root from the firmware's own SD-card hooks, the
USB link, the shell, and the display takeover: [reverse engineering](reverse-engineering.md).

## Building

**Nix is not mandatory** — the build is ordinary Cargo with a cross target, and the helpers are
plain shell. It is, however, the shortest way to have the exact toolchain and the card/image tools
without installing anything, which is why the commands here assume it.

Install Nix with flakes enabled, then from the repository root:

```sh
nix run            # or: nix run .#build-arm
```

The flake pins Rust and Zig, configures Cargo's ARM compiler and linker, and builds the client
for `armv7-unknown-linux-musleabihf`. The binary lands in
`target/armv7-unknown-linux-musleabihf/release/tf790-media-controller`.

`nix develop` gives an interactive shell with the same toolchain, plus `mtools`,
`squashfs-tools`, `python3`, `curl` and shellcheck — the tools the card and image helpers use.
Those helpers are plain shell and run outside Nix as long as those tools are on your `PATH`;
[installing](installing.md#without-nix) covers what each one does.

`nix run` builds the ARM client only. The host runs on this machine, so it is an ordinary native
build:

```sh
nix run .#media-host          # or: cargo run --release -p media-host
```

The cross-build itself does not verify anything on the panel or against a live host.

## Previews

The preview modes render the design canvas at 1600×600 and touch no hardware:

```sh
cargo run --release -- --preview playing /tmp/playing.ppm
cargo run --release -- --preview settings /tmp/settings.ppm
cargo run --release -- --preview playing /tmp/artwork.ppm /path/to/cover.png
```

Modes are `empty`, `playing`, `offline` and `settings`; the optional cover is a PNG. Body text is
Fira Sans (built into Iced); the bundled fonts are Noto Sans Bold for titles and an icon-font
subset (`TF790 Icons`) for the transport and status glyphs. `media-controller/assets/OFL-LICENSE.txt`
carries the bundled license text.

There are also live modes that talk to a host: `--connect <output.ppm>` renders after the first
state, and `--watch <output.ppm>` keeps updating the file. Both accept the stdin commands listed
in [configuration](configuration.md#stdin-commands).

## Screenshots

A screenshot is the panel's own framebuffer, not a render. Dump the first of the two mapped
buffers and reassemble it — the display engine scans the buffer transposed and vertically
flipped, so the raw 1600×600×4 dump is read as a 600×1600 image:

```sh
# on the device: exactly one 1600x600x4 frame
/bin/busybox dd if=/dev/fb0 of=/tmp/fb.raw bs=3840 count=1000

# on the host
magick -size 600x1600 -depth 8 BGRA:/tmp/fb.raw -transpose -flip panel.png
```

Reading the file back needs a shell on the device: the stock busybox has no `httpd`, `nc` or
`base64`, so the dump comes back over the device's TCP shell server on port 2323 (see
[device access](device-access.md)). A capture shows whatever is on the panel at that moment.

## USB dev sandbox (Linux)

Talking to the device needs its USB network link, and doing that the obvious way leaves marks on
the host: NetworkManager profiles, routes, firewall rules. The sandbox avoids all of that by
putting the interface in a network namespace, so deleting the namespace undoes everything.

```sh
nix develop
sudo --preserve-env=PATH ./dev/net-up.sh                       # create it
sudo --preserve-env=PATH ./dev/net-status.sh                   # what is up, anything leaking?
sudo --preserve-env=PATH ./dev/net-exec.sh COMMAND [ARGS...]   # run a host command inside it
sudo --preserve-env=PATH ./dev/net-down.sh                     # remove it
```

The namespace uses the debug-link addresses: device `192.168.77.1`, host `192.168.77.2`. While it
is active the USB interface is out of the host namespace, so NetworkManager cannot manage it. No
host routes, firewall rules or NAT are created, and nothing on the device is configured.

`net-exec.sh` runs your command as your normal user inside the namespace, which matters for a
media host: it needs your session D-Bus, and root cannot authenticate to it.

Every one of those commands needs root, because `ip netns` needs `CAP_SYS_ADMIN` — including
entering the namespace. `--preserve-env=PATH` keeps the dev shell's `ip`, `nft` and friends on the
path, since `sudo` resets it.
