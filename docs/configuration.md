# Configuration and runtime behaviour

## Connection settings

The launcher exports the panel settings from a file. In order of precedence:

| Where | What it is |
|---|---|
| `/mnt/extsd/client.env` on a card | used directly when the client runs from the card |
| `/overlay/upperdir/etc/tf790.env` | the unit's own copy, updated by a paired card when its settings differ; it shadows the image's file. An unpaired card does not replace it |
| `/etc/tf790.env` in the image | used by the installed launcher if the overlay has no saved copy |

To change the active settings without reflashing, boot a paired test card with an updated
`client.env`. A [`wifi.txt`](#the-wi-fi-link) beside it sets the network. The touchscreen
settings let you switch between configured endpoints, adjust brightness and set the [screensaver](#the-clock).

| Variable | Meaning |
|---|---|
| `TF790_HOST` | the media host, e.g. `quic://192.168.77.2:8765`. A name works too, and is looked up again for every connection attempt |
| `TF790_TOKEN` | the shared token, which the host keeps in `~/.config/tf790/token` |
| `TF790_QUIC_CERT_SHA256` | the host certificate's **64-character SHA-256 fingerprint of its DER bytes** |
| `TF790_USB_HOST` / `TF790_WIFI_HOST` | the same host reached over two different links |
| `TF790_TRANSPORT` | which endpoint to start with: `usb` or `wifi`. The card helper writes `usb` unless told otherwise; the bare client defaults to `wifi` |
| `TF790_FIND_HOST` | `0` disables [mDNS discovery](#when-the-pcs-address-changes) on the panel; the configured address still works |
| `TF790_OTA` | `0` disables [update offers](installing.md#updates-over-usb-or-wi-fi); enabled only by a permanent `--ota` build, never the card launcher |
| `TF790_INPUT` | touch device (default `/dev/input/event0`) |
| `TF790_POWER_INPUT` | power key device (default `/dev/input/event1`) |
| `TF790_POSITION_INTERVAL_MS` | local position refresh period (default 500, minimum 100) |
| `TF790_FONT_DIR` | directory with extra fonts, [for titles in other scripts](#titles-in-other-scripts) |
| `TF790_CLOCK_AFTER_MINUTES` | idle time before the [clock](#the-clock) appears, unless a touchscreen choice is saved (default 5; `0` turns it off; fractional minutes allowed) |
| `TF790_CLOCK_FILE` | saved screensaver choice. Both launchers use `/overlay/tf790/clock-minutes`; unset or empty means changes last only until restart |
| `TF790_CLOCK_FORMAT` | `24` (default) or `12` |
| `TF790_BRIGHTNESS_FILE` | where the chosen brightness is kept. Both launchers set it to `/overlay/tf790/brightness`; without it the level is forgotten on restart |

The card builder fills in the token and fingerprint by itself. To set the fingerprint by hand:

```sh
openssl x509 -in ~/.config/tf790/cert.pem -outform DER | sha256sum
```

The client pins the certificate fingerprint and does not rely on the device clock for validation,
so a unit with no RTC and a 1970 clock still connects. `MEDIA_HOST`, `MEDIA_TOKEN` and
`MEDIA_CERT_SHA256` are accepted as legacy aliases.

With `TF790_USB_HOST` and `TF790_WIFI_HOST` both set, the panel starts on `TF790_TRANSPORT` and
moves to the other link by itself when that one does not answer, within two seconds for USB and five
for Wi-Fi, and back again if necessary. A link that worked and was lost is tried once more before
the panel moves on. The settings panel shows the link in use and can select either; an unconfigured
choice is disabled. The panel doesn't save your selection. After a reboot, the unit starts on
`TF790_TRANSPORT` again. If **either** per-link endpoint is set, the selected one must be configured.
`TF790_HOST` is used only when neither per-link endpoint is set.

In watch modes, missing or invalid connection settings show on the panel as `DISCONNECTED` with a
configuration error; brightness and local display controls remain usable. A wrong token reports
`unauthorized`, and a PC that does not answer is tried again and again. A rejected playback command
is shown without disconnecting the session. `--connect` reports a failure instead of retrying
indefinitely.

## The USB link

The unit's cable is the USB link: CDC-NCM, the unit at `192.168.77.1`, the PC at `192.168.77.2`,
and the panel dials the PC. Setting it up is a PC-side command plus a `ping` test, and the address
can be lost when the device reboots. [Device access](device-access.md#the-pc-side) has the commands.
For a permanent setup, configure the PC's USB network profile with that address. If the PC drops
incoming packets, allow UDP 8765 from `192.168.77.1` on that interface. No mDNS is needed for
`TF790_USB_HOST`.

## The Wi-Fi link

The panel joins your network as a station and then reaches the host over the LAN. The credentials
go on the SD card root as `wifi.txt`, one setting per line:

```
ssid=my-network
psk=your-passphrase
```

Boot once with that card: the launcher installs the file as `/overlay/tf790/wifi.conf` (mode 600)
and joins the network. `/overlay` is the unit's writable JFFS2 partition, the same one both install
paths use, so the network is remembered on the unit. A permanent install joins it **with no card
at all**, and the SD-card install joins it whenever this client is running. A `wifi.txt` on the
card wins while it is there, so changing networks is the same edit and one boot. An empty `psk=`
means an open network; the credentials are plaintext, like any wpa_supplicant configuration. Add a
line `hidden=yes` for a network that does not show its name. A password that WPA does not allow is
not used: the unit stays with the network it knew, and says so in `client.log` on the card.

`dev/sd-card.sh --wifi FILE` puts the file on the card and, unless `--wifi-host` overrides it,
records this PC's LAN address as the panel's Wi-Fi endpoint (`TF790_WIFI_HOST`); the image builder
takes it in the `--env` file. The PC may get another address later: [the panel finds
it](#when-the-pcs-address-changes). A name works too (`--wifi-host quic://my-pc.lan:8765`) and is
looked up each time the panel connects. Use a name that your router's DNS answers. The built-in
mDNS lookup finds the paired service, not arbitrary `.local` names. An update card with neither
`--wifi` nor `--wifi-host` keeps a saved Wi-Fi endpoint from the installed firmware.

Joining runs in the background: the panel comes up at once and connects when the network is there.

Allow inbound **UDP 8765** on the PC from the panel on your trusted LAN. No router port
forwarding is needed. `ss -lunp | grep 8765` shows where the host is listening; don't bind it
only to the USB address if you want Wi-Fi too.

With firewalld, check `firewall-cmd --get-active-zones` and the rules for the LAN interface's
zone. A stale source **or destination** IP rule can stop a paired panel reaching the PC after
DHCP changes, even if discovery works. On the same layer-2 network you can scope a rule to the
panel's Wi-Fi MAC instead. A MAC filter is not authentication; QUIC pairing still matters.
If a router separates the devices, the PC may see the router's MAC instead. A dropped packet
looks just like a wrong address: `DISCONNECTED` with `no answer from the PC`.

### When the PC's address changes

Use the updated **media host and panel** together. The PC advertises `_tf790._udp.local.` via
mDNS (DNS-SD). The panel tries its configured address first. If that doesn't connect within half
a second, it also looks for the paired host on the local network. It remembers the working address
in memory and looks again if it stops working. There is no need to find the panel's IP, edit the
card after DHCP changes or run Avahi. The host logs the panel's address as `client authenticated`.

- The service name includes a short prefix of the public certificate fingerprint. It contains
  no pairing token. Discovery only suggests addresses: the panel checks the **full** certificate
  fingerprint over QUIC before sending the token.
- Discovery uses private or link-local IPv4, and the configured QUIC port. It is for Wi-Fi or a
  single `TF790_HOST`, never the USB endpoint. The panel doesn't try every IP in the subnet.
- Allow mDNS (UDP 5353 multicast) on the trusted LAN as well as the media port. Guest isolation,
  different VLANs or multicast filtering can block discovery. Direct connections still work with
  an older host or if multicast is unavailable; use a stable IP or router-provided DNS name then.
- To opt out, set `TF790_FIND_HOST=0` on the panel to stop lookups or on the PC to stop advertising.
  Discovery only supplies an address. [Update offers](installing.md#updates-over-usb-or-wi-fi) require a paired session and an explicit host command.

## When the host moves or is regenerated

The panel receives the host's address, the shared token and the certificate fingerprint
at build time and keeps them on the unit ([where](#connection-settings)). A new
address it can [find by itself](#when-the-pcs-address-changes). Change the token or the certificate
on the host side and the panel keeps trying the old values and shows `DISCONNECTED` with a
connection error, while the client itself runs fine. The line at the bottom tells the cases apart:
no answer from the PC, another certificate than the one the panel was paired with, or a token that
the PC does not know.

| What changed | What the panel does | What to do |
|---|---|---|
| The PC's LAN address (DHCP lease moved) | The panel [looks for the PC](#when-the-pcs-address-changes) and connects to it. The USB endpoint is unaffected, since that address did not change | Nothing if mDNS works. Otherwise check the LAN firewall or use `--wifi-host` to set a stable address |
| `~/.config/tf790` deleted, or the host started with new `TF790_TOKEN` / `TF790_QUIC_CERT` | The token or fingerprint no longer matches; the host does not log a successful authentication | Build the card again using the saved credentials in `~/.config/tf790` (`--host-config DIR` elsewhere). If the host uses environment overrides, supply matching `--token` / `--cert` values. Boot the unit once |
| The panel is taken to a different network | The panel joins whatever `wifi.txt` says, and looks for the PC there | Bring the PC into the same network. If the panel does not find it, set `TF790_WIFI_HOST` to its address there |

For a permanent install, boot a **paired test card** once, then power off and remove it.
The launcher saves the card's settings in `/overlay/upperdir/etc/tf790.env` on the unit. They
override the image's built-in settings and survive [OTA updates](installing.md#updates-over-usb-or-wi-fi).
The card can inherit a saved Wi-Fi endpoint, but keep any other custom settings in `client.env`
yourself. An unpaired card won't replace the saved pairing. A card-only installation still
needs the card to run.

## Host settings

The media host is its own program (`nix run .#media-host`): it serves whatever is playing on this
machine to any client that authenticates. It needs no configuration to start. On first run it
creates a token, a certificate and a key under `$XDG_CONFIG_HOME/tf790` (`~/.config/tf790`) and
keeps them there. Secret files are created with mode 600. An incomplete certificate/key pair or
an unreadable/empty saved token is reported rather than silently replacing the pinned identity.
To have it running whenever you are logged in, [install it as a user
service](start-here.md#start-it-at-login).
The card builder copies the token and derives the public certificate fingerprint. The host's
private key stays on the PC.

| Variable | Meaning |
|---|---|
| `TF790_BIND` | address to listen on (default `0.0.0.0:8765`; narrow it to your USB or LAN address if you prefer) |
| `TF790_FIND_HOST` | set to `0` to stop advertising the media host via mDNS |
| `TF790_TOKEN` | shared token; generated and stored if unset |
| `TF790_QUIC_CERT` / `TF790_QUIC_KEY` | certificate and key PEM; generated and stored if unset |
| `TF790_CONFIG_DIR` | where those files live (default `$XDG_CONFIG_HOME/tf790`) |
| `TF790_STATE_INTERVAL_MS` | how often players are polled (default 500, minimum 100) |
| `TF790_FETCH_EXTERNAL_ARTWORK` | set to `1` to allow `http(s)` cover art. Off by default: it is a request to a third party triggered by whatever is playing. `file://` and inline `data:` art always work. When a cover cannot be shown, the host logs the reason; a failed download or a file that is not ready yet is tried again for about 20 seconds |
| `TF790_FETCH_LYRICS` | set to `1` to look for lyrics online. Off by default for the same reason as cover art: it tells a third party what you listen to. [Local lyrics](#lyrics) always work |
| `TF790_LYRICS_URL` | the library to ask (default `https://lrclib.net`); any server with the same interface works, such as one you host yourself |
| `RUST_LOG` | log level for the host (default `info`) |

Cover art is resized to the pixel size the client asks for when it connects. The panel derives
that size from the geometry it found on the device, so the host keeps no size of its own. Photos travel as
JPEG, which makes them several times smaller, and a cover that is still on its way when the next song
starts is given up, so that weak Wi-Fi is not kept busy with it. `dev/sd-card.sh` reads the token and
certificate out of `$XDG_CONFIG_HOME/tf790` and puts them on the card.

It reads players over **MPRIS** on your session D-Bus and sets volume through PipeWire's `wpctl`,
so it runs as your user inside your desktop session. Missing PipeWire or `wpctl` disables volume
controls, not playback control, and volume availability is retried automatically. Where `pactl` is
installed, the host learns from it when the volume changes; without it, the host polls `wpctl`
at the state interval while a panel is connected. If the session
bus goes away the host exits with an error, so whatever started it can start it again.

The panel follows whichever player is playing. The player on screen keeps its place while it plays,
and stays there when it is paused until another one starts.

The name at the top left is the current player. With two players, tap **Switch to** to
switch directly. With three or more, tap **Change player** and choose from the list.
A checkmark marks the current player. Tap outside the list to close it. Tapping the current
name also works as a shortcut to the same action.

Switching players doesn't start or pause playback. The host keeps your selection until that
player quits or stops answering.

`playerctld` is not listed because it only mirrors another player. A player that does not answer
within two seconds, such as one stopped with Ctrl-Z, is left out for ten seconds at a time so it
cannot slow down the others. If the selected player fails, the host looks for a replacement in
the same poll. A player that keeps its bus name but no longer offers controls is also left out
for ten seconds after a failed selection.

Up to eight concurrent connections share the same player selection; commands are serialized.
Authentication has a five-second deadline, including opening the control stream. Anyone with the
token can control your players, so treat it like a password.

## Lyrics

When there are timed lyrics for a track, a microphone button appears to the right of the controls. It
switches between the track's details and its lyrics, and stays as you left it for the tracks that
follow. The host looks in this order:

1. the player's own `xesam:asText`, if it is in LRC format;
2. an `.lrc` file beside the music (`song.lrc` for `song.flac`), if the player reports a `file://`
   address for the track;
3. [LRCLIB](https://lrclib.net), if you set `TF790_FETCH_LYRICS=1` on the host. The request holds the
   title, artist, album and length of the track, and is sent once a track has been on for a moment, so
   skipped ones are not looked up. Only a recording of the same length is accepted, and
   the last 32 answers are remembered until the host stops.

Tracks without a length, such as radio stations, are never looked up online: their position says
nothing about where the song is. Lyrics without times cannot follow the music and are not shown.

## The clock

Open **Settings → Screensaver** and tap **Off**, **1 min**, **5 min** (the default), **10 min**
or **30 min**. The choice takes effect immediately, even offline. **Off** keeps the player on
screen; it doesn't turn off the backlight.

The clock appears after the selected time without playback, a touch or a track change. The first
touch only wakes the player, so it cannot press a button by accident. Resuming playback also wakes
it. The panel uses the PC's local time and needs to connect once after each boot to learn it.
If the PC goes away later, the clock runs on.

Both launchers save the choice on the unit. It survives restarts and firmware updates and takes
precedence over `TF790_CLOCK_AFTER_MINUTES` in [`client.env`](#connection-settings). To use a
custom timeout instead, set that variable and clear `TF790_CLOCK_FILE=` in the same file. This
leaves the saved choice intact but ignores it and stops saving new choices. `TF790_CLOCK_FORMAT`
still controls the 12/24-hour display.

## Titles in other scripts

The client's own fonts cover Latin, Greek and Cyrillic. The stock firmware's one font adds Hebrew and
Thai, a few Japanese and Chinese characters, and Arabic without its joined letter forms. Anything
else appears as empty boxes, so give the card a font for the scripts you listen to:

```sh
nix run .#sd-card -- --device /dev/sdX --font NotoSansCJK-Bold.ttc --font NotoSansArabic-Bold.ttf
```

Any `.ttf`, `.otf` or `.ttc` file works. The fonts are read from the card as needed, so a large one
costs little memory. `nix run .#rootfs-image` takes the same option for a flashed unit, but only
about 2 MB fit there: enough for Arabic or Devanagari, not for a complete Chinese, Japanese or Korean
font. With your own fonts present, the firmware's is not used.

## Runtime behaviour

```sh
LD_LIBRARY_PATH="/usr/lib/eyesee-mpp${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    ./tf790-media-controller --watch-fbdev
```

- **Display.** The client `dlopen`s `/usr/lib/eyesee-mpp/libhwdisplay.so`, saves the active
  display-layer parameters, routes channel 2 / layer 0 to `fb0`, and restores the saved parameters
  on a graceful shutdown, including SIGTERM from a service manager.
- **Storage.** Pairing, network and display settings can persist in the writable overlay.
  Only the [firmware installer or an approved update](installing.md#c--replace-the-firmware)
  replaces the root filesystem. For display output, write only `fb0`; the other framebuffers
  on this device are not usable and writing them hangs the kernel.
- **Touch.** `/dev/input/event0` by default. Coordinates are mapped to logical panel space,
  including letterbox margins. Press/release edges are preserved even for a tap delivered in one
  device read; redundant queued motion is dropped. If the track changes during a seek, lift your
  finger and start again. A volume drag, on the other hand, belongs to the PC and continues even if
  the player changes. If the touch or power-key device stops working, the panel retries every two
  seconds.
- **Power button.** The `KEY_POWER` device is grabbed exclusively for as long as the client runs,
  which prevents a duplicate toggle from the vendor firmware. Pressing it turns the backlight off
  and restores the previous level on the next press. Playback and networking continue while the
  screen is off, without rasterizing frames; waking forces a full repaint. Touch does not wake it.
  The panel never turns the backlight off by itself; the optional [screensaver](#the-clock) shows the time.
  If the power key is missing at startup, touch still works and the panel keeps looking for the key.
- **Brightness.** If `/dev/disp` is present, the settings panel exposes display brightness. The
  level is stored when the finger lifts and applied again as soon as the client starts; until then
  the unit uses the firmware's own level, which is also what a graceful shutdown puts back.

What the binary needs on the device (the display library, the loader, the network path) is in
[installing](installing.md#what-has-to-exist-on-the-device).

## Command line

| Mode | What it does |
|---|---|
| `--help` / `-h` | show usage without opening hardware or connecting |
| `--watch-fbdev` | run on the panel: framebuffer output plus touchscreen input |
| `--verify-copy <source> <copy>` | compare a copy with its source by what its disk returns, not the kernel's memory of it: exit status 0 if they are the same, 3 if not, 1 if it could not be checked |
| `--fbdev <empty\|playing>` | render a fixture state to the panel |
| `--preview <mode> <out.ppm> [cover.png]` | render a fixture state to a PPM file, no hardware |
| `--connect <out.ppm>` | connect to the host and render the first state |
| `--watch <out.ppm>` | connect and keep writing the rendered state |

## Stdin commands

In `--watch` and `--watch-fbdev`, stdin accepts:

```
toggle              play/pause
previous  next      skip
shuffle  repeat     change the player's setting, if it has one
lyrics              show or hide the lyrics
mute                toggle host mute
volume <0-100>      set host volume
seek <0-100>        seek to a percentage
```

Invalid commands are shown as errors without terminating the watch process.

## Position updates

Playback position advances locally between host updates, using `TF790_POSITION_INTERVAL_MS`
(default 500 ms) as the repaint period, and is corrected whenever the host sends a new state. The
seek bar is repainted only in the region it occupies, which is what keeps dragging responsive on
this hardware. When a panel connects, the host asks the players for a fresh state without waiting
for the next poll. It suppresses unchanged state frames, resynchronizes the playback clock every
30 seconds, and reacts to MPRIS changes and commands. A seek on the PC while paused shows up at the
next poll even if the player sent no signal. Client keep-alives run every five seconds;
a broken link is noticed within 20 seconds. Control JSON is bounded to
64 KiB and artwork to 2,000,000 compressed bytes, with separate image-decoding limits. The original of
a cover may have up to 32 MiB and 8192 pixels per side.
