# TF790 media controller

Turn a **TF790 / OBDPEAK K2** dashcam into a 1600×600 touchscreen remote for your Linux desktop.
Music stays on the PC. The panel shows the cover, follows the lyrics and lets you control your
players over **USB or Wi-Fi**.

**[Start with a microSD card](docs/start-here.md)** · [See it on hardware](#what-it-runs-on) · [Configure the host](docs/configuration.md) · [Update firmware](#firmware-updates) · [Recover](docs/recovery.md)

![Sonora with a Switch to Firefox button above the cover and playback controls](pictures/tf790-player-preview.webp)

*Tap **Switch to Firefox** to switch directly. With three or more players, [pick one from the list](pictures/tf790-players-preview.webp).*

## Start here

**Try it without replacing the vendor firmware.** The [first-boot guide](docs/start-here.md)
walks through pairing, preparing a spare card and saving the original firmware on your PC.
Writing the card **erases it**. Keep the card, settings and backups private: they can contain
pairing or Wi-Fi credentials.

| How you run it | What changes | How to go back |
|---|---|---|
| [From microSD](docs/installing.md#a--run-from-the-sd-card) | The client runs instead of the recorder. The unit can remember pairing, Wi-Fi and display settings in its writable overlay. | Power off and remove the card. On stock firmware the vendor UI returns; saved settings remain. |
| [Installed in flash](docs/installing.md#c--replace-the-firmware) | Boots without a card. The usual build removes the recorder and phone projection to fit. Build with `--ota` for later updates. | Restore your own stock backup. There is **no automatic rollback**. |

**No panel yet?** From the repository root, [build a preview](docs/development.md#previews) with Rust or inside `nix develop`:

```sh
cargo run --locked -p media-controller -- --preview playing /tmp/tf790.ppm
```

## What it does

- **Playback:** Follow the active MPRIS player or pick one. Play, pause, skip, seek, shuffle and
  repeat where supported. Up to eight connections share the host's player selection.
- **Volume:** Adjust or mute the PC's output with PipeWire's `wpctl`. Without it, playback still works.
- **Artwork and [timed lyrics](docs/configuration.md#lyrics):** The cover sets the screen colours.
  Tap the microphone for synced lyrics from the player or a neighbouring `.lrc` file. Downloading
  remote covers and looking up lyrics online are [separate opt-ins](docs/configuration.md#host-settings).
- **Display:** In **Settings → Screensaver**, turn the [idle clock](docs/configuration.md#the-clock)
  off or choose 1, 5, 10 or 30 minutes. The timeout and brightness survive a restart. The power
  key toggles the backlight without pausing playback.
- **Connection:** With both links configured, switch in Settings or let the panel fail over.
  On a LAN that allows multicast, [mDNS finds the paired PC](docs/configuration.md#when-the-pcs-address-changes)
  after its IPv4 address changes. The panel still checks the pinned certificate before sending its token.

| Synced lyrics | Brightness, screensaver and connection |
|:---:|:---:|
| [![Current lyric and two upcoming lines above the playback controls](pictures/tf790-lyrics-preview.webp)](pictures/tf790-lyrics-preview.webp) | [![Settings with the five-minute screensaver selected between brightness and connection controls](pictures/tf790-settings-preview.webp)](pictures/tf790-settings-preview.webp) |
| **Idle clock** | **Firmware confirmation** |
| [![Clock, date and last track in the cover colours](pictures/tf790-clock-preview.webp)](pictures/tf790-clock-preview.webp) | [![Firmware prompt with a sample checksum, Cancel and Hold to install](pictures/tf790-update-preview.webp)](pictures/tf790-update-preview.webp) |

*These 1600×600 views and the player above were rendered under ARM emulation with the panel's
fonts. Playback and lyrics use a test host; the other views use [preview mode](docs/development.md#previews).
The checksum in the example is a placeholder.*

## What it runs on

![A physical TF790 running the client over Wi-Fi with Settings open](pictures/tf790-real-life-shot.webp)

*Photo of the unit. Earlier framebuffer captures: [USB playback](pictures/tf790-panel-shot.png) · [Wi-Fi settings](pictures/tf790-panel-shot-2.png).*

- **Panel tested:** Allwinner V533, 256 MB RAM, Goodix touch, Tina 3.5.1 / Linux 4.9.118.
  Iced's TinySkia renderer writes directly to `/dev/fb0`.
- **PC:** Linux with an MPRIS player. Run `nix run .#media-host` as your desktop user, not root,
  so it can reach your session D-Bus. It can also [start at login](docs/start-here.md#start-it-at-login).
- **Network:** the panel connects to the host over QUIC (UDP 8765 by default). Use
  [USB Ethernet](docs/configuration.md#the-usb-link) or a [trusted LAN](docs/configuration.md#the-wi-fi-link).
  Discovery uses UDP 5353; a direct connection doesn't need it.

## Firmware updates

The first permanent install uses a card built with `--firmware` and **flashes automatically on
boot**. After that, an `--ota` build running without the card can accept
[updates over USB or Wi-Fi](docs/installing.md#updates-over-usb-or-wi-fi). Each offer requires
an explicit `media-host --update IMAGE` on the paired PC.

**Tested on a TF790:** we installed an earlier UI update over Wi-Fi, checked the PC backup
against the previous image and confirmed the panel restarted, reconnected and showed the change.

The panel stages a matching image in RAM. The PC saves and verifies the old image **before** the
panel asks for approval. Compare the first 16 SHA-256 digits with the host log, then hold for
two seconds and release. Cancelling or losing the connection before confirmation leaves the
installed image alone.

**Keep power connected through restart.** The panel overwrites its only root filesystem. It
checks the write and tries to restore the old bytes on a write error, but a power cut can leave
it unable to run the SD recovery hook. [What to do if an update fails](docs/recovery.md#the-in-place-write-honestly).

## Development

| Crate | Responsibility |
|---|---|
| [`media-host`](media-host) | Desktop players, volume, covers, lyrics, pairing and update offers |
| [`media-client`](media-client) | Discovery, pinned QUIC sessions, reconnects and firmware transfer |
| [`media-controller`](media-controller) | Touch UI, framebuffer, previews and on-device installation |
| [`media-protocol`](media-protocol) | Shared messages, framing, discovery and firmware checks |

[Build and test](docs/development.md) · [Check a build on hardware](docs/device-check.md) · [Board photos and reverse engineering](docs/reverse-engineering.md)

## License

[MIT](LICENSE) for the project code. The [bundled fonts](media-controller/assets) identify their
license as the [SIL Open Font License 1.1](https://openfontlicense.org/open-font-license-official-text/).
