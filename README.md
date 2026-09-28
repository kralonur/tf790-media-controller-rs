# TF790 media controller

A Rust workspace for a touchscreen media remote on the TF790 panel. It renders with Iced's TinySkia software renderer, writes directly to the Linux framebuffer, and communicates with a media host over pinned-certificate QUIC. The framebuffer client temporarily routes display scanout to fb0 and restores the saved layer parameters on shutdown; it does not alter flash configuration.

## Workspace

- `media-model`: player and playback state.
- `media-protocol`: shared client/server JSON messages.
- `media-client`: QUIC transport, certificate pinning, artwork reception, and reconnecting sessions.
- `iced-app`: Iced UI, framebuffer output, touchscreen input, and preview commands.

The media host is a separate service and is not included here.

## Local previews

The preview modes render the design canvas at 1600×600 and do not access hardware or connect to a host. Render one locally with:

```sh
cargo run --release -p iced-fbdev-experiment -- --preview playing /tmp/playing.ppm
cargo run --release -p iced-fbdev-experiment -- --preview settings /tmp/settings.ppm
cargo run --release -p iced-fbdev-experiment -- --preview playing /tmp/artwork.ppm /path/to/cover.png
```

Modes are `empty`, `playing`, `offline`, and `settings`. The optional cover must be a PNG. Body text uses the Fira Sans font built into Iced; bundled fonts are Noto Sans Bold for titles and an icon-font subset (`TF790 Icons`) for the transport and status glyphs. See `iced-app/assets/OFL-LICENSE.txt` for the bundled license text.

## Screenshots from the panel

Both images are read back from the live TF790, not rendered previews. The first shows playback over the USB link; the second shows the settings popover over Wi-Fi, where the accent colour follows the artwork.

![Panel playing a track over the USB link](tf790-panel-shot.png)

![Panel with the settings popover open over the Wi-Fi link](tf790-panel-shot-2.png)

To capture one, dump the first panel buffer on the device and reassemble it on the host. The display engine scans the buffer transposed and vertically flipped, so the raw 1600×600×4 dump is read as a 600×1600 image:

```sh
# on the device: exactly one 1600x600x4 frame from the first of two mapped buffers
/bin/busybox dd if=/dev/fb0 of=/tmp/fb.raw bs=3840 count=1000

# on the host
magick -size 600x1600 -depth 8 BGRA:/tmp/fb.raw -transpose -flip panel.png
```

The stock busybox has no `httpd`, `nc`, or `base64`, so the file is read back over the device's TCP shell server on port 2323. A capture shows whatever the panel is displaying at that moment.

## Connection and controls

Set these in the app process environment:

```sh
TF790_HOST=quic://PC_ADDRESS:8765
TF790_TOKEN=HOST_TOKEN
TF790_QUIC_CERT_SHA256=HOST_CERTIFICATE_SHA256
```

The certificate value is the 64-character SHA-256 fingerprint of the host certificate's DER bytes. The client pins this fingerprint and does not rely on the device clock for certificate validation. `MEDIA_HOST`, `MEDIA_TOKEN`, and `MEDIA_CERT_SHA256` remain supported as legacy aliases.

For separate network paths, set `TF790_USB_HOST` and/or `TF790_WIFI_HOST`; `TF790_TRANSPORT` selects `usb` or `wifi` and defaults to `wifi`. Unconfigured choices are disabled. Switching endpoints affects only the current session and is not persisted. A single `TF790_HOST` endpoint also works without the per-transport variables.

After deploying the ARM release binary, run the persistent framebuffer client on the TF790 with:

```sh
LD_LIBRARY_PATH="/usr/lib/eyesee-mpp${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" ./iced-fbdev-experiment --watch-fbdev
```

It takes the panel's visible resolution from `/dev/fb0` and scales the 1600×600 design canvas onto it, letterboxing when the aspect ratio differs, so other panel sizes work without layout changes. The app dynamically loads `/usr/lib/eyesee-mpp/libhwdisplay.so`, saves the active display-layer parameters, routes channel 2/layer 0 to fb0, and restores the saved parameters on graceful shutdown, including SIGTERM from a service manager. This requires the device's dynamic musl loader and `/usr/lib/eyesee-mpp` in `LD_LIBRARY_PATH`. Do not write flash. Touch input uses `/dev/input/event0` by default; override it with `TF790_INPUT`. The physical power button (`KEY_POWER`, `/dev/input/event1` by default; override with `TF790_POWER_INPUT`) toggles the LCD backlight off and restores its previous level on the next press. While the app runs, it exclusively grabs that key to prevent a duplicate vendor-firmware toggle. Playback and networking continue while the display is off; touchscreen input does not wake it, and there is no inactivity timeout. If `/dev/disp` is available, the Settings panel exposes display brightness and restores its original value when the process exits. The key grab and backlight toggle are verified on the unit.

`TF790_POSITION_INTERVAL_MS` sets the local playback-position refresh period. It defaults to 500 ms and must be at least 100 ms. The PPM modes are `--connect <output.ppm>` (render after the first state) and `--watch <output.ppm>` (keep updating the file). In `--watch` and `--watch-fbdev`, stdin accepts `toggle`, `previous`, `next`, `mute`, `volume <0-100>`, and `seek <0-100>`. The framebuffer mode also accepts touchscreen input.

## ARMv7 release build

Install Nix with flakes enabled. From the repository root, build the ARMv7 release binary with one command:

```sh
nix run
```

The flake pins Rust and Zig, configures Cargo's ARM compiler/linker settings, and builds the workspace for `armv7-unknown-linux-musleabihf`. The executable is written to `target/armv7-unknown-linux-musleabihf/release/iced-fbdev-experiment`. Use `nix develop` for an interactive development environment.

This cross-build does not verify behavior on the physical panel or against a live media host.

## Optional USB network sandbox (Linux)

On Linux, `nix develop` provides the tools for the TF790 CDC-NCM debug-link helpers. The namespace uses the existing debug-link addresses: TF790 `192.168.77.1`, host `192.168.77.2`. While active, the USB interface is moved out of the host network namespace, so NetworkManager cannot manage it. The sandbox creates no host routes, firewall rules, or NAT, and does not configure the device.

```sh
nix develop
sudo --preserve-env=PATH ./dev/net-up.sh
sudo --preserve-env=PATH ./dev/net-status.sh
sudo --preserve-env=PATH ./dev/net-exec.sh HOST_COMMAND [ARGS...]
sudo --preserve-env=PATH ./dev/net-down.sh
```

`net-exec.sh` runs the command inside the namespace as your normal user, useful for a host-side service listening at `192.168.77.2:8765`. `net-down.sh` returns the USB interface to the host. These root-only commands are never run by `nix run`; their dependencies are available only in the Linux development shell. The USB namespace path is verified against the physical device.
