# Configuration and runtime behaviour

## Connection settings

Set these in the app's environment — the card and image helpers write them into `client.env` /
`/etc/tf790.env` for you:

| Variable | Meaning |
|---|---|
| `TF790_HOST` | the media host, e.g. `quic://192.168.77.2:8765` |
| `TF790_TOKEN` | the shared token the host prints |
| `TF790_QUIC_CERT_SHA256` | the host certificate's **64-character SHA-256 fingerprint of its DER bytes** |
| `TF790_USB_HOST` / `TF790_WIFI_HOST` | the same host reached over two different links |
| `TF790_TRANSPORT` | `usb` or `wifi` — which endpoint to start with (default `wifi`) |
| `TF790_INPUT` | touch device (default `/dev/input/event0`) |
| `TF790_POWER_INPUT` | power key device (default `/dev/input/event1`) |
| `TF790_POSITION_INTERVAL_MS` | local position refresh period (default 500, minimum 100) |

The client pins the certificate fingerprint and does not rely on the device clock for validation,
so a unit with no RTC and a 1970 clock still connects. `MEDIA_HOST`, `MEDIA_TOKEN` and
`MEDIA_CERT_SHA256` are accepted as legacy aliases.

With `TF790_USB_HOST` and `TF790_WIFI_HOST` both set, the settings panel offers a selector between
them; an unconfigured choice is disabled. Switching endpoints affects only the current session and
is not persisted — after a reboot the unit starts on `TF790_TRANSPORT` again. A single
`TF790_HOST` works without any of the per-transport variables.

A missing or wrong token, endpoint or fingerprint shows on the panel as `DISCONNECTED` with
`timed out`. The interface itself keeps running, so a connection problem never looks like a broken
install.

## Host settings

The media host is its own program (`nix run .#media-host`): it serves whatever is playing on this
machine to any client that authenticates. It needs nothing configured to start — on first run it
creates a token, a certificate and a key under `$XDG_CONFIG_HOME/tf790` (`~/.config/tf790`) and
keeps them there. It knows nothing about the screen on the other end; the panel's card builder is
what reads those files and puts them on a card.

| Variable | Meaning |
|---|---|
| `TF790_BIND` | address to listen on (default `0.0.0.0:8765`; narrow it to your USB or LAN address if you prefer) |
| `TF790_TOKEN` | shared token; generated and stored if unset |
| `TF790_QUIC_CERT` / `TF790_QUIC_KEY` | certificate and key PEM; generated and stored if unset |
| `TF790_CONFIG_DIR` | where those files live (default `$XDG_CONFIG_HOME/tf790`) |
| `TF790_STATE_INTERVAL_MS` | how often players are polled (default 500, minimum 100) |
| `TF790_FETCH_EXTERNAL_ARTWORK` | set to `1` to allow `http(s)` cover art. Off by default: it is a request to a third party triggered by whatever is playing. `file://` and inline `data:` art always work |
| `RUST_LOG` | log level for the host (default `info`) |

Cover art is resized to the pixel size the client asks for when it connects — the panel derives
that from the geometry it found on the device, so the host keeps no size of its own. `dev/sd-card.sh`
reads the token and certificate out of `$XDG_CONFIG_HOME/tf790` and puts them on the card.

It reads players over **MPRIS** on your session D-Bus and sets volume through PipeWire's `wpctl`,
so it runs as your user inside your desktop session. Anyone with the token can control your players,
so treat it like a password.

## Runtime behaviour

```sh
LD_LIBRARY_PATH="/usr/lib/eyesee-mpp${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    ./tf790-media-controller --watch-fbdev
```

- **Display.** The client `dlopen`s `/usr/lib/eyesee-mpp/libhwdisplay.so`, saves the active
  display-layer parameters, routes channel 2 / layer 0 to `fb0`, and restores the saved parameters
  on a graceful shutdown — including SIGTERM from a service manager.
- **Flash.** The client does not touch flash configuration. Only `fb0` is written; the other
  framebuffers on this device are not usable and writing them hangs the kernel.
- **Touch.** `/dev/input/event0` by default. Coordinates are mapped to the design canvas, so
  hit-testing works at any panel scale.
- **Power button.** The `KEY_POWER` device is grabbed exclusively for as long as the client runs,
  which prevents a duplicate toggle from the vendor firmware. Pressing it turns the backlight off
  and restores the previous level on the next press. Playback and networking continue while the
  screen is off; touch does not wake it, and there is no inactivity timeout.
- **Brightness.** If `/dev/disp` is present, the settings panel exposes display brightness and
  restores the value the hardware had when the process started — it is a per-session setting, not
  persisted across restarts.

What the binary needs on the device (the display library, the loader, the network path) is in
[installing](installing.md#what-has-to-exist-on-the-device).

## Command line

| Mode | What it does |
|---|---|
| `--watch-fbdev` | run on the panel: framebuffer output plus touchscreen input |
| `--fbdev <empty\|playing>` | render a fixture state to the panel |
| `--preview <mode> <out.ppm> [cover.png]` | render a fixture state to a PPM file, no hardware |
| `--connect <out.ppm>` | connect to the host and render the first state |
| `--watch <out.ppm>` | connect and keep writing the rendered state |

## Stdin commands

In `--watch` and `--watch-fbdev`, stdin accepts:

```
toggle              play/pause
previous  next      skip
mute                toggle host mute
volume <0-100>      set host volume
seek <0-100>        seek to a percentage
```

## Position updates

Playback position advances locally between host updates, using `TF790_POSITION_INTERVAL_MS`
(default 500 ms) as the repaint period, and is corrected whenever the host sends a new state. The
seek bar is repainted only in the region it occupies, which is what keeps dragging responsive on
this hardware.
