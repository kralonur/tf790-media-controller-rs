# TF790 media controller

A touchscreen media remote for the **TF790 / OBDPEAK K2** dashcam panel. It turns the 1600×600
screen into a now-playing display and remote control for a media host on your PC — artwork, seek,
transport, volume, and a settings panel for brightness and which link to use.

It runs on the **stock vendor firmware**. Nothing needs reflashing: the panel boots it from a
microSD card, and pulling the card gives you the dashcam back. An optional
[permanent install](docs/installing.md#c--replace-the-firmware) runs without a card, but replaces
the vendor UI and can require removing the recording/projection stack to fit in flash.

![Panel playing a track over the USB link](pictures/tf790-panel-shot.png)

![Panel with the settings popover open over the Wi-Fi link](pictures/tf790-panel-shot-2.png)

*Both captured from the panel's own framebuffer on a real unit.*

![The unit itself, running the client over Wi-Fi with the settings popover open](pictures/tf790-real-life-shot.webp)

*And the unit itself — the same screen photographed, over the Wi-Fi link, with the settings popover
open.*

## What it does

- **Now playing** — title, artist, album, playback status, and album art streamed from the host.
- **Transport** — previous, play/pause, next, disabled when the host says a track cannot be skipped.
- **Seek and position** — drag to seek, live position and duration.
- **Host volume** — slider, percentage, and mute, mirrored from the host's own state. Controls
  are disabled when PipeWire or `wpctl` is unavailable; playback control still works.
- **Settings** — display brightness, and a selector for the USB or Wi-Fi endpoint.
- **Artwork-driven colour** — the accent colour and the backdrop gradient come from the cover art,
  so the panel changes character with the music.
- **Touch and the power button** — capacitive touch on the panel; the physical power button toggles
  the backlight. Playback continues while the screen is off, without rendering frames.
- **Two links** — USB (CDC-NCM) or Wi-Fi, switchable from the panel, over QUIC with a pinned
  certificate and a shared token.
- **Connection handling** — automatic reconnects, visible command errors without disconnecting,
  and bounded messages, artwork, and command queues.
- **Multiple panels** — up to eight concurrent host connections share the selected player.

## What it runs on

| | |
|---|---|
| Device | TF790 / OBDPEAK K2 — Allwinner V533 (sun8iw19p1), 256 MB RAM |
| Panel | 1600×600, transposed scanout, Goodix capacitive touch |
| Firmware | stock **Tina 3.5.1 / kernel 4.9.118** |
| Renderer | Iced's TinySkia software renderer, writing `/dev/fb0` directly |
| Host side | Linux, driving players over **MPRIS** with PipeWire's `wpctl` for volume |

**Linux only, so far**: the panel needs the Linux framebuffer and `evdev`, the host needs the
session D-Bus, so nothing here has been tried on macOS or Windows. Media control goes through
MPRIS — the D-Bus interface players expose — which also means the media host has to run inside
your desktop session, as your user. A user service needs access to that session's D-Bus; running
it as root or an unrelated system service is not equivalent.

## Start here

**[→ docs/start-here.md](docs/start-here.md)** — what you need, the backup that happens first, and
the commands that put the panel on your PC. About 15 minutes, and nothing is written to the device
unless you later choose to make it permanent.

## Back to stock

**[→ docs/recovery.md](docs/recovery.md)** — restoring the vendor firmware, what to back up, what
hangs or bricks the unit, and the way back to a working device.

## How it was opened up

**[→ docs/reverse-engineering.md](docs/reverse-engineering.md)** — the firmware's own SD-card hooks
that hand out root, the USB-NCM link and shell on a device with no networking tools, and how the
display was taken over from userspace.

## Repository layout

| Crate | What it is |
|---|---|
| `media-model` | player and playback state |
| `media-protocol` | shared client/server JSON messages |
| `media-client` | QUIC transport, certificate pinning, artwork, reconnecting sessions |
| `media-controller` | the panel application: the Iced UI, framebuffer output, touch input, previews |
| `media-host` | the PC side, a program of its own: MPRIS players, the QUIC server, artwork, credentials |

Build instructions, hardware-free previews, and the focused regression checks are in
[development](docs/development.md). Cross-compilation and native benchmarks alone do not verify
panel behaviour or performance on the device.

Both halves are here: `media-host` runs on your PC and serves whatever is playing, and the panel
application connects to it. [`nix run .#media-host`](docs/start-here.md#1-run-the-media-host) starts
the PC side.

## License

MIT — see [LICENSE](LICENSE). The bundled fonts are under the SIL Open Font License;
`media-controller/assets/OFL-LICENSE.txt` carries the text.
