# Configuration and runtime behaviour

## Connection settings

The client reads these from its environment, and they live on the unit rather than being frozen in
the firmware. In order of precedence:

| Where | What it is |
|---|---|
| `/mnt/extsd/client.env` on a card | used directly when the client runs from the card |
| `/overlay/upperdir/etc/tf790.env` | the unit's own copy, written by the card's launcher on every card boot; it shadows the image's file |
| `/etc/tf790.env` in the image | what a freshly flashed unit starts with |

Changing any of them is therefore a card boot — put the new `client.env` on a card, which the card
helper writes for you — or an edit of the unit's file over a shell; neither needs a reflash. A
`wifi.txt` beside it changes just the network ([the Wi-Fi link](#the-wi-fi-link)). There is no
editor on the panel itself: the settings screen switches between configured endpoints and sets
brightness.

| Variable | Meaning |
|---|---|
| `TF790_HOST` | the media host, e.g. `quic://192.168.77.2:8765` |
| `TF790_TOKEN` | the shared token, which the host keeps in `~/.config/tf790/token` |
| `TF790_QUIC_CERT_SHA256` | the host certificate's **64-character SHA-256 fingerprint of its DER bytes** |
| `TF790_USB_HOST` / `TF790_WIFI_HOST` | the same host reached over two different links |
| `TF790_TRANSPORT` | `usb` or `wifi` — which endpoint to start with (default `wifi`) |
| `TF790_INPUT` | touch device (default `/dev/input/event0`) |
| `TF790_POWER_INPUT` | power key device (default `/dev/input/event1`) |
| `TF790_POSITION_INTERVAL_MS` | local position refresh period (default 500, minimum 100) |

The card builder fills in the token and fingerprint by itself. To set the fingerprint by hand:

```sh
openssl x509 -in ~/.config/tf790/cert.pem -outform DER | sha256sum
```

The client pins the certificate fingerprint and does not rely on the device clock for validation,
so a unit with no RTC and a 1970 clock still connects. `MEDIA_HOST`, `MEDIA_TOKEN` and
`MEDIA_CERT_SHA256` are accepted as legacy aliases.

With `TF790_USB_HOST` and `TF790_WIFI_HOST` both set, the settings panel offers a selector between
them; an unconfigured choice is disabled. Switching endpoints affects only the current session and
is not persisted — after a reboot the unit starts on `TF790_TRANSPORT` again. A single
`TF790_HOST` works without any of the per-transport variables.

In watch modes, missing or invalid connection settings show on the panel as `DISCONNECTED` with
a configuration error; brightness and local display controls remain usable. Bad tokens report
`unauthorized`, while unreachable endpoints time out and reconnect automatically. A rejected
playback command is shown without disconnecting the session. `--connect` reports a failure instead
of retrying indefinitely.

## The USB link

The unit's cable is the USB link: CDC-NCM, the unit at `192.168.77.1`, the PC at `192.168.77.2`,
and the panel dials the PC. Setting it up is a PC-side command plus a `ping` test, and the address
is lost on every device reboot — [device access](device-access.md#the-pc-side) has both, plus a
NetworkManager profile that keeps it. `TF790_USB_HOST` is this link's endpoint, and it needs no
firewall rule.

## The Wi-Fi link

The panel joins your network as a station and then reaches the host over the LAN. The credentials
go on the SD card root as `wifi.txt`, one setting per line:

```
ssid=my-network
psk=your-passphrase
```

Boot once with that card: the launcher installs the file as `/overlay/tf790/wifi.conf` (mode 600)
and joins the network. `/overlay` is the unit's writable JFFS2 partition, the same one both install
paths use, so the network is remembered on the unit — a permanent install joins it **with no card
at all**, and the SD-card install joins it whenever this client is running. A `wifi.txt` on the
card wins while it is there, so changing networks is the same edit and one boot. An empty `psk=`
means an open network; the credentials are plaintext, like any wpa_supplicant configuration.

`dev/sd-card.sh --wifi FILE` puts the file on the card and, unless `--wifi-host` overrides it,
records this PC's LAN address as the panel's Wi-Fi endpoint (`TF790_WIFI_HOST`); the image builder
takes it in the `--env` file. The panel is given one fixed address, so give the host PC a stable
one — a DHCP reservation or a static address — or this link breaks when it moves
([what to do if it does](#when-the-host-moves-or-is-regenerated)).

The host listens on UDP 8765 and the panel dials it, so this link needs that port open on the PC's
firewall; the USB link needs no rule, and the unit needs nothing either:

```sh
sudo firewall-cmd --permanent --add-port=8765/udp && sudo firewall-cmd --reload   # firewalld
sudo ufw allow 8765/udp                                                            # ufw
```

On nftables or iptables, add the equivalent inbound `udp dport 8765 accept` rule on the LAN
interface. `ss -lunp | grep 8765` shows what the host is actually listening on, and `TF790_BIND`
can narrow that to one address — do not narrow it to the USB address if the panel should also
reach it over Wi-Fi. A firewall that drops the packets looks exactly like a wrong address:
`DISCONNECTED` with `timed out`.

## When the host moves or is regenerated

Everything the panel needs — the host's address, the shared token and the certificate fingerprint —
is given to it at build time and then kept on the unit
([where](#connection-settings)). Change anything on the host side and the panel keeps trying the
old values and shows `DISCONNECTED` with a connection error, while the client itself runs fine.
An unreachable address times out; a rejected token or mismatched certificate reports an
authentication or certificate error.

| What changed | What the panel does | What to do |
|---|---|---|
| The PC's LAN address (DHCP lease moved) | The Wi-Fi endpoint stops connecting; the USB endpoint is unaffected, since that address did not change | Build the card again — `--wifi` re-derives the address — and boot the unit once with it |
| `~/.config/tf790` deleted, or the host started with new `TF790_TOKEN` / `TF790_QUIC_CERT` | The token or fingerprint no longer matches; the host does not log a successful authentication | Build the card again using the saved credentials in `~/.config/tf790` (`--host-config DIR` elsewhere). If the host uses environment overrides, supply matching `--token` / `--cert` values. Boot the unit once |
| The panel is taken to a different network | The panel joins whatever `wifi.txt` says and dials the same host address | If the host is not reachable there, give it an address on that network and set `TF790_WIFI_HOST` to it |

One card boot is enough, and it is permanent: the card's launcher writes its `client.env` to
`/overlay/upperdir/etc/tf790.env` on the unit, which shadows the image's copy from then on. Nothing
has to be reflashed, and the card comes straight back out. The same file can also be edited
directly over a shell — the card's `debug1` hook can give you one
([device access](device-access.md)) — and takes effect on the next boot. Rebuilding the image
(`--env`) is only worth doing when the firmware itself should carry the current values.

## Host settings

The media host is its own program (`nix run .#media-host`): it serves whatever is playing on this
machine to any client that authenticates. It needs nothing configured to start — on first run it
creates a token, a certificate and a key under `$XDG_CONFIG_HOME/tf790` (`~/.config/tf790`) and
keeps them there. Secret files are created with mode 600. An incomplete certificate/key pair or
an unreadable/empty saved token is reported rather than silently replacing the pinned identity.
It knows nothing about the screen on the other end; the panel's card builder is what reads those
files and puts them on a card.

| Variable | Meaning |
|---|---|
| `TF790_BIND` | address to listen on (default `0.0.0.0:8765`; narrow it to your USB or LAN address if you prefer) |
| `TF790_TOKEN` | shared token; generated and stored if unset |
| `TF790_QUIC_CERT` / `TF790_QUIC_KEY` | certificate and key PEM; generated and stored if unset |
| `TF790_CONFIG_DIR` | where those files live (default `$XDG_CONFIG_HOME/tf790`) |
| `TF790_STATE_INTERVAL_MS` | how often players are polled (default 500, minimum 100) |
| `TF790_FETCH_EXTERNAL_ARTWORK` | set to `1` to allow `http(s)` cover art. Off by default: it is a request to a third party triggered by whatever is playing. `file://` and inline `data:` art always work. When a cover cannot be shown, the host logs the reason |
| `RUST_LOG` | log level for the host (default `info`) |

Cover art is resized to the pixel size the client asks for when it connects — the panel derives
that from the geometry it found on the device, so the host keeps no size of its own. `dev/sd-card.sh`
reads the token and certificate out of `$XDG_CONFIG_HOME/tf790` and puts them on the card.

It reads players over **MPRIS** on your session D-Bus and sets volume through PipeWire's `wpctl`,
so it runs as your user inside your desktop session. Missing PipeWire or `wpctl` disables volume
controls, not playback control, and volume availability is retried automatically. If the session
bus goes away the host exits with an error, so whatever started it can start it again.

The panel follows whichever player is playing. The player on screen keeps its place while it plays,
and stays there when it is paused until another one starts. Tapping the player's name switches to
the next one and keeps it until it quits. `playerctld` is not listed, because it only mirrors
another player.

Up to eight concurrent connections share the same player selection; commands are serialized.
Authentication has a five-second deadline, including opening the control stream. Anyone with the
token can control your players, so treat it like a password.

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
- **Touch.** `/dev/input/event0` by default. Coordinates are mapped to logical panel space,
  including letterbox margins. Press/release edges are preserved even for a tap delivered in one
  device read; redundant queued motion is dropped.
- **Power button.** The `KEY_POWER` device is grabbed exclusively for as long as the client runs,
  which prevents a duplicate toggle from the vendor firmware. Pressing it turns the backlight off
  and restores the previous level on the next press. Playback and networking continue while the
  screen is off, without rasterizing frames; waking forces a full repaint. Touch does not wake it,
  and there is no inactivity timeout. A missing power-key device is a warning, not a startup failure.
- **Brightness.** If `/dev/disp` is present, the settings panel exposes display brightness and
  restores the value the hardware had when the process started — it is a per-session setting, not
  persisted across restarts.

What the binary needs on the device (the display library, the loader, the network path) is in
[installing](installing.md#what-has-to-exist-on-the-device).

## Command line

| Mode | What it does |
|---|---|
| `--help` / `-h` | show usage without opening hardware or connecting |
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

Invalid commands are shown as errors without terminating the watch process.

## Position updates

Playback position advances locally between host updates, using `TF790_POSITION_INTERVAL_MS`
(default 500 ms) as the repaint period, and is corrected whenever the host sends a new state. The
seek bar is repainted only in the region it occupies, which is what keeps dragging responsive on
this hardware. The host suppresses unchanged state frames, resynchronizes the playback clock every
30 seconds, and reacts to MPRIS changes and commands. Client keep-alives run every five seconds;
a broken link is noticed within 20 seconds. Control JSON is bounded to
64 KiB and artwork to 2,000,000 compressed bytes, with separate image-decoding limits.
