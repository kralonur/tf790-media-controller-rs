# Building, previews, screenshots, and the dev sandbox

[Reverse engineering](reverse-engineering.md) covers how the device was opened up in the first place:
root from the firmware's own SD-card hooks, the USB link, the shell, and the display takeover.

## Building

**Nix is not mandatory.** The build is ordinary Cargo with a cross target, and the helpers are
plain shell. It is, however, the shortest way to have the exact toolchain and the card/image tools
without installing anything, which is why the commands here assume it.

Install Nix with flakes enabled, then from the repository root:

```sh
nix run            # or: nix run .#build-arm
```

The flake pins Rust and Zig, configures Cargo's ARM compiler and linker, and builds the client
for `armv7-unknown-linux-musleabihf`. The binary lands in
`target/armv7-unknown-linux-musleabihf/release/tf790-media-controller`.
The ARM build turns off AWS-LC's CPU-jitter seeding, which slows every start of the client; its
randomness comes from the kernel. The direct `tiny-skia` dependency must match the version the Iced renderer
uses. Iced 0.14 asks for 0.11, so `vendor/iced_tiny_skia` holds its renderer with that requirement
raised to 0.12. One change in the code, marked `TF790`, cuts every letter to the area it is drawn in:
stacked accents and tall scripts reach out of their line, and left remains where nothing repainted
them. Iced's development branch replaces this renderer with `vello_cpu`,
so moving to the release after 0.14 means porting the drawing code in `media-controller/src/app.rs`
and removing this copy and its `[patch.crates-io]` entry.

To move to a newer Rust, change `rustRelease` in `flake.nix`: the channel, and the hash of that
channel's manifest. `nix flake update` alone does not change it.

`nix develop` gives an interactive shell with the same toolchain, plus `mtools`,
`squashfs-tools`, `python3`, `curl` and shellcheck, the tools the card and image helpers use.
Those helpers are plain shell and run outside Nix as long as those tools are on your `PATH`;
[installing](installing.md#without-nix) covers what each one does.

`nix run` builds the ARM client only. The host runs on this machine, so it is an ordinary native
build:

```sh
nix run .#media-host          # or: cargo run --locked --release -p media-host
```

The Nix host package sees Git-tracked sources. To test a working tree with new, untracked
Rust modules, use the Cargo command inside `nix develop`. For an OTA offer append
`-- --update IMAGE` to either command; see [the installation checks](installing.md#updates-over-usb-or-wi-fi)
before doing so.

The cross-build itself does not verify anything on the panel or against a live host.

## Previews

The preview modes render the design canvas at 1600×600 and touch no hardware:

```sh
cargo run --locked -p media-controller -- --preview playing /tmp/playing.ppm
cargo run --locked -p media-controller -- --preview settings /tmp/settings.ppm /path/to/cover.png
cargo run --locked -p media-controller -- --preview update /tmp/update.ppm
```

Modes are `empty`, `playing`, `offline`, `players`, `settings`, `lyrics`, `clock` and `update`. All except `empty`
accept an optional PNG or JPEG. `update` shows a sample confirmation screen; it neither connects
nor writes firmware. To save a lossless WebP with ImageMagick:

```sh
magick /tmp/playing.ppm -strip -define webp:lossless=true playing.webp
```

Previews use the panel's compositing path, including colours picked from the cover. Each PPM
is a full redraw; [rendering tests](#validation) check partial repaints. Desktop fonts can hide
missing glyphs. Check new icons using only the fonts available on the target. `playing`
shows the two-player shortcut; `players` shows the five-player picker with its checkmark.

Body text is Fira Sans (built into Iced); the bundled fonts are Noto Sans Bold for titles and an icon-font
subset (`TF790 Icons`) for the transport and status glyphs. The subset holds only the glyphs in use:
a new icon has to be added to the font first, from the Nerd Fonts symbols at 1000/2048 of their size
and 60 units higher.

For a paired host, `--connect <output.ppm>` exits after the first state, which may arrive before
the cover or lyrics. Use `--watch <output.ppm>` to wait for them and try [stdin commands](configuration.md#stdin-commands).
The README playback and lyrics renders used the packaged ARM client under QEMU with two mock
MPRIS players on a private session bus. The picker, settings, clock and update panels use `--preview`.
These are not [framebuffer captures](#screenshots).

## Validation

```sh
cargo fmt --all -- --check
cargo check --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p media-protocol framing::tests
cargo test -p media-controller --test rendering
cargo test -p media-controller --test shutdown
cargo test -p media-controller --test failover
cargo test -p media-controller --test touchscreen
cargo test -p media-controller --bin tf790-media-controller
cargo test -p media-host --test end_to_end
```

These focused checks protect cancellation-safe/size-bounded framing, framebuffer colour and
incremental repaint correctness (including fractional scale, reconnects and slider drags), tiled
scanout mapping, saved display settings, lyrics and clock timing, moving between the USB and Wi-Fi
links, graceful SIGTERM with stdin left open, and real QUIC control, player selection, a player that
stops answering, lyrics, volume reports, failed covers and reconnection against mock MPRIS players on
a private D-Bus, and finding a host that has moved twice via loopback mDNS. The host check requires `dbus-daemon`; it does not
use or change the desktop's players, sound volume or saved credentials.

The `touchscreen` check runs the real `--watch-fbdev` program without a unit: `tests/fake_panel.c` is
compiled with `cc` and preloaded into it, and stands in for the framebuffer, the display engine, the
touchscreen and the power key. The test checks player switching, including a player that
disappears during a tap. It also restarts the client with its saved screensaver choice and
changes the timeout while disconnected.

The firmware tests use temporary files, never a block device or a hardware reset. Run
`cargo test -p media-host --test end_to_end firmware` for the one-shot transfer, authentication
and backup failures over loopback, and `cargo test -p media-controller --bin tf790-media-controller ota::`
for partition checks, simulated bad flash and direct readback. `--preview update output.ppm`
renders the confirmation screen without offering or installing anything.

The panel and the host are updated separately, so each has to work with an older version of the other.
New fields in the protocol are optional and have a default. A message the other side does not know
ends the connection, so it may only be sent after that side has shown that it understands it, as
`AuthRequest::lyrics` and `PlayerSnapshot::shuffle` do. `AuthRequest::jpeg` is there for the same
reason: an older panel shows only PNG and stops reading covers after an interrupted transfer. For
such a panel the host finishes the old cover even after a skip. If the write stalls and times out, it
ends the session so the panel reconnects and can receive covers again.

The `mixed_versions` check runs both programs on this PC. It watches the actual colours in the
panel's `--watch` output through sixty quick skips and a host restart, then pauses the mock player
from the panel. It runs separately because testing the host alone does not build the panel.

```sh
cargo build --locked -p media-controller
cargo test --locked --workspace --test end_to_end mixed_versions -- --ignored
```

CI runs that pair. Before updating one end, repeat the second command with
`TF790_TEST_PANEL=/path/to/old/tf790-media-controller` or `TF790_TEST_HOST=/path/to/old/media-host`
to test the other end at its previous version. Use native Linux binaries, not the ARM build.
Build an older panel with `cargo build --locked --release -p media-controller`: unlike the framebuffer,
`--watch` writes a full 1600×600 picture for each update. An unoptimized build can spend the whole
timeout drawing the skipped tracks on a busy PC.

The `hostile_input` check feeds the panel random titles, lyrics, numbers and clock times, and compares
the screen after each partial repaint with a full one. It is the same on every run; a failure names the
round. After a change to the view or to what is repainted, make a longer run:
`ROUNDS=800 cargo test --release -p media-controller --test hostile_input`. The debug build optimizes
the drawing libraries, because this check would take minutes otherwise.

`dev/test-card-backup.sh` rebuilds healthy and damaged card images with `dev/sd-card.sh` and checks
that the card is never erased before the firmware backup on it is safe. Run it after any change to that
script. It needs no root and touches no device.

`dev/test-launchers.sh` runs the launcher of the card and that of the firmware image with a client that
crashes, and checks that both hand over to the vendor UI at the same point. `dev/test-wifi.sh` does the
same for `wifi.txt`, as people write it.

`dev/test-flash.sh` takes `debug1` from a real card image and runs it against files: bad writes, a card
that spoils the backup, a damaged image, a client that does not run. It needs `cargo build -p
media-controller` first. It cannot show that `--verify-copy` reads the flash and not the kernel's
memory of it. That was checked in a virtual machine with a mounted squashfs on simulated flash, where
the earlier `dd` and `md5sum` check called a damaged write verified. To repeat it, use `nandsim` and an
image that is random up to its end: `mtdram` needs no erasing, so it hides that the `mtdblock` driver
holds back the last block until a flush. `BLKFLSBUF` is no way around the kernel's memory on the unit:
its 4.9 kernel lets the driver answer that without clearing anything.

`.github/workflows/ci.yml` runs all of this, shellcheck on `dev/`, and the ARM build with the
toolchain the flake pins.

The scanout copy uses 16×16 tiles. A native-memory comparison at 1600×600 measured approximately
0.61 ms/frame versus 1.23 ms/frame for the original strided loop (200 copies, optimized build).
This is not a TF790 measurement: memory mapping, cache behaviour and ARM code generation still
need verification on the device. Real touch, backlight ioctls, vendor-layer restoration and visual
scanout must also be checked on hardware before deployment: [checking a build on the
unit](device-check.md) is the list.

## Screenshots

For a capture from the actual unit, dump the first of the two mapped
buffers and reassemble it. The display engine scans the buffer transposed and vertically
flipped, so the raw 1600×600×4 dump is read as a 600×1600 image:

```sh
# on the device: exactly one 1600x600x4 frame
/bin/busybox dd if=/dev/fb0 of=/tmp/fb.raw bs=3840 count=1000

# on the host
magick -size 600x1600 -depth 8 BGRA:/tmp/fb.raw -transpose -flip panel.png
```

Copying the dump back requires separate device access. Neither the standard card nor the
installed client starts a shell server. Check the frame for private information before sharing it.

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

Every one of those commands needs root because `ip netns` requires `CAP_SYS_ADMIN` even
to enter the namespace. `--preserve-env=PATH` keeps the dev shell's `ip`, `nft` and friends on the
path, since `sudo` resets it.
