# Installing and updating the TF790

| Path | Where the client lives | What changes | Card needed |
|---|---|---|---|
| [A. Test card](#a--run-from-the-sd-card) | On the card | Runs instead of the recorder. Pairing, Wi-Fi and display settings can persist in the overlay. | Every boot |
| [B. Legacy overlay launcher](#b--start-it-from-the-overlay-persistently) | On the card | Also shadows the vendor launcher. **Not recommended.** | Every boot |
| [C. Firmware](#c--replace-the-firmware) | In `mtd2` | Replaces the only root filesystem. The usual build removes the recorder and phone projection. | First install; later optional [OTA](#updates-over-usb-or-wi-fi) |

[Start with A](start-here.md). Save the stock backup on your PC before considering C.
Treat cards, images and settings as private: they may contain the host token or network password.

## What has to exist on the device

- `/dev/fb0` is the display buffer. The client writes to it directly.
- `/usr/lib/eyesee-mpp/libhwdisplay.so` is the vendor's display library. The client opens it
  by absolute path with `dlopen`. It is in the vendor rootfs, so leave it alone.
- A **musl loader new enough for `getrandom`**. The stock `/lib/ld-musl-armhf.so.1` is a symlink to
  the vendor `libc.so` and is too old: a client built today fails with
  `Error relocating …: getrandom: symbol not found`. Both helpers ship a loader beside the binary
  and execute the client through it. **Never replace the system loader.** The rest of the firmware
  links against it. Alpine's is MIT-licensed and comes from
  [`alpine-minirootfs-<ver>-armv7.tar.gz`](https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/armv7/)
  (`lib/ld-musl-armhf.so.1`, ~540 KB).
- A network path to the media host: [the USB link](device-access.md#the-pc-side) puts the device
  at `192.168.77.1` and the PC at `192.168.77.2`, which is what the examples assume.

The host side is Linux and drives players over MPRIS: [README](../README.md#what-it-runs-on).
The settings the client itself reads are in [configuration](configuration.md#connection-settings).

## A · Run from the SD card

First [start the host](start-here.md#1-run-the-media-host) and
[identify and unmount the card](start-here.md#2-build-the-client-and-write-the-card).
The second command **erases the whole card**. Omit `--wifi` and its argument for USB only.

```sh
nix run .#build-arm
nix run .#sd-card -- --device /dev/sdX --wifi "$HOME/wifi.txt"
```

The card helper reads the host's token and
certificate out of `~/.config/tf790`, and derives the fingerprint from the certificate itself.
`--host-config DIR` reads them from somewhere else, and `--token` / `--cert` / `--usb-host` /
`--wifi-host` set the values by hand. `--wifi FILE` puts Wi-Fi credentials on the card as
`wifi.txt` and, unless `--wifi-host` says otherwise, records this PC's LAN address as the panel's
[Wi-Fi endpoint](configuration.md#the-wi-fi-link). Without credentials the helper
**stops** rather than build a card that can never connect; `--unpaired` asks for that card on
purpose.

`/dev/sdX` is your card reader, and **it gets erased**. It is checked before anything is written: a
non-removable device or one with mounted filesystems is refused. `--force-device`
overrides the first check, never the second. `--image card.img` builds the image without touching
a device, which is also how to look at what it would write. Everything else is in `--help`.

The card ends up with:

| File | Why |
|---|---|
| `debug1` | runs synchronously at boot, backs up the existing rootfs and available projection files, then brings up USB Ethernet. It does not start a shell |
| `sdvcam` | the launcher that runs **instead of** the vendor UI via the vendor's own hook |
| `client` | the client binary |
| `loader` | the musl loader the client is executed through |
| `client.env` | the settings above |
| `fonts` | the fonts given with `--font`, [for titles in other scripts](configuration.md#titles-in-other-scripts) |
| `wifi.sh` | joins the network from `wifi.txt` and remembers it on the unit |
| `wifi.txt` | your network, copied in by `--wifi`; the unit keeps its own copy, so the card does not need it after the first boot |

Short names on purpose: the vendor's own hooks are 8.3, and FAT long-name support is one more
thing to get wrong for nothing.

Boot with the card in: [start here, step 3](start-here.md#3-boot-it-then-take-the-backup-off-the-card).

**Revert:** power off, pull the card and boot. The original UI returns on stock firmware;
[settings saved in the overlay](configuration.md#connection-settings) remain.

**Costs:** the recorder and the vendor UI do not start (they are the thing being replaced).
Projection still starts on its own about 8 seconds later, but both want the one display layer, so
expect contention rather than cooperation.

## B · Start it from the overlay, persistently

**Legacy setup only.** Don't install a launcher in the overlay. The old workaround of
shadowing `/usr/bin/sdvcam` with a script that runs `/mnt/extsd/sdvcam` still needs the card,
prevents normal cardless startup and can loop when the card launcher tries to fall back.

If you previously installed this workaround, remove **only your custom launcher** at
`/overlay/upperdir/usr/bin/sdvcam` before trying to boot without a card or installing firmware.
A normal test card does not create that file.

## C · Replace the firmware

This replaces the **only** root filesystem (`mtd2`). There is no second slot or automatic
rollback. Read [recovery](recovery.md) first and use stable external power. Once installed,
the client can run without a card.

### Build the image

[Back up first](recovery.md#back-up-first). Copy your own stock `stock-rootfs.bin`, `keep/` and
paired `client.env` from the test card to a private directory. The commands below assume that
directory is `$HOME/tf790`. They build an OTA-capable image; omit `--ota` for a card-updated
install. Keep the resulting image.

```sh
nix run .#build-arm
nix run .#rootfs-image -- --stock "$HOME/tf790/stock-rootfs.bin" --out "$HOME/tf790/installed.mtd2.img" \
    --env "$HOME/tf790/client.env" --drop-vendor-ui --ota
```

The firmware comes from your unit, not a vendor update package. `--drop-vendor-ui` removes
the recorder UI, projection libraries and access point tools to fit the 12,713,984-byte partition.
The Wi-Fi client is kept, so the installed unit can [join a saved network](configuration.md#the-wi-fi-link).

`--env` installs your settings as `/etc/tf790.env` (mode 600 because it holds the token). That file is
also where `TF790_WIFI_HOST` goes if the panel should reach the host over Wi-Fi; a `client.env`
written by the card helper is the same format and can be passed straight in.

The launcher replaces `/usr/bin/sdvcam`. A paired card can update the overlay settings later
without changing the image. For `--ota`, the Linux Nix helper runs the packaged client and
loader under `qemu-arm` to check the update screen. Build only from binaries and a dump you trust.

### Flash it

**This erases the card. Booting it starts installation automatically, without a touchscreen
prompt.** Use the same host credentials and [check the card device](start-here.md#2-build-the-client-and-write-the-card)
again. Unlike the test card, it contains `newroot.img`.

```sh
nix run .#sd-card -- --device /dev/sdX --firmware "$HOME/tf790/installed.mtd2.img"
```

If you customized the test card's `client.env`, copy that trusted file back to the new card
before booting. Otherwise the new launcher can save its generated defaults over your custom
[overlay settings](configuration.md#connection-settings). Safely eject the card.

Boot with that card in, on stable external power. `debug1` backs up the **current** rootfs,
brings up USB and checks that the rootfs backup is readable and the `keep/` directory exists.
Check the contents of your original backup yourself: missing source files are skipped.
MD5 checks the **source image on the card**. The installer writes `mtd2` and compares flash
directly against that image byte for byte, making up to three attempts. **The screen may appear stuck
on the boot logo while the firmware is being written; this is normal.** Leave the power and card
in place and wait for the unit to restart itself. `debug1` records `WRITING`, `FAILED`, or
`VERIFIED` in `flash.txt` on the card. On success it removes `newroot.img` and restarts; on
failure it does not restart and leaves the image on the card. **Remove it before another boot**
if you do not want another attempt. USB appearing or disappearing is not proof of success.

Once the new UI appears after that automatic restart, power the unit off, remove the card, and
start it again yourself. With the card out, the UI must come from the flashed firmware rather
than the card's `sdvcam` launcher. You can also read `flash.txt` and `debug1.log` on your PC:
`VERIFIED` means the bytes in the flash chip matched the image, but does **not** prove the
flashed client starts. Cards built before `--verify-copy` existed could say so for a bad write,
because the kernel answered the check from memory: build the card again before you flash.
Keep the original stock backup on the PC; a backup taken from a previously flashed unit is
not stock firmware.

### Verify

With the card removed, boot the unit. The panel must show the client and the host must log
`client authenticated` for **this boot**. A working screen with the card inserted only proves
the card launcher works, not the permanent install.

If the screen remains on the boot logo, do not flash again blindly. The flashed launcher's log
is in volatile `/tmp/client.log` and needs a separate diagnostic route if the cardless boot
fails.

### Updates over USB or Wi-Fi

**Only for a panel already flashed with `--ota`, running without the boot card.** Older firmware
and normal card sessions cannot be updated this way. There is no SSH, Telnet, shell or new port:
the panel connects to its usual PC, verifies the pinned certificate and authenticates with its
token. USB means the [USB network link](device-access.md#the-pc-side), not storage mode.

1. Use stable external power or a powered hub. Keep the original stock backup off the unit.
   **This overwrites the only rootfs. A power cut can require a hardware programmer.**
2. Build from the image you installed, or its verified backup. This keeps the original stock
   identity and built-in settings. Pass any extra `--font` arguments again.

   ```sh
   nix run .#build-arm
   nix run .#rootfs-image -- --stock "$HOME/tf790/installed.mtd2.img" \
       --out "$HOME/tf790/next.mtd2.img" --ota --drop-vendor-ui
   ```

3. Stop the normal host first (`systemctl --user stop media-host` if installed as a service).
   Run the updated host with the **same credentials and bind settings**, with only the intended
   panel connected and its screen on. The first compatible authenticated panel gets the only
   offer. Be ready at the touchscreen: the prompt lasts 60 seconds.

   ```sh
   nix run .#media-host -- --update "$HOME/tf790/next.mtd2.img"
   ```

4. The panel checks the complete image in RAM, including its SHA-256 checksum and the target
   derived from the stock dump and baked-in `client.env`. The PC saves a fresh backup of the
   installed rootfs in `backups/` inside its configuration directory (normally
   `~/.config/tf790/backups/`), syncs it and checks it again. **Both images can contain the
   pairing token**; keep them private. The checksums detect damage, not who built the image.
5. Compare the **first 16 hex digits** of the offered image's SHA-256 with the panel. If they
   match and power is stable, hold **Hold to install** for two seconds and release. Cancel, a
   60-second timeout, or losing the connection before confirmation leaves flash untouched.
   A retry needs a new `--update` invocation. There is no command to approve remotely.
6. Keep power connected. Once writing starts the PC is no longer needed. The panel checks every
   byte with direct reads before starting the hardware reset timer. If **Firmware verified**
   remains on screen after 30 seconds, power-cycle manually. If a write fails the panel tries to
   restore the old bytes from RAM; if even that cannot be verified, it does **not** reboot.
   See [recovery](recovery.md#the-recovery-ladder). The overlay with Wi-Fi and display settings is
   not rewritten.

Wait for the panel to reconnect and check playback. A host log of approval is **not** proof of
a successful write or boot. The host continues serving media; if you normally use the service,
stop the foreground host and restart the service. Keep the new image as the input to your next
build. A different stock base or baked-in configuration requires a card. To opt out, set
`TF790_OTA=0` in the [panel environment](configuration.md#connection-settings), not the touchscreen UI.

If the panel still boots and connects, you can explicitly offer a **previous matching OTA image**
using the same procedure. This is another full write, not automatic rollback. A stock dump is
not an OTA image. See [failure cases](recovery.md#the-in-place-write-honestly).

## Without Nix

Run the Bash helpers from the repository root. Besides coreutils, the card helper uses
mtools, OpenSSL, util-linux and iproute2 on Linux. The image helper needs squashfs-tools;
`--ota` also requires `qemu-arm`. The loader download needs curl, tar and gzip.

- [`dev/sd-card.sh`](../dev/sd-card.sh) builds the FAT32 superfloppy with `mformat`/`mcopy`
  (mtools), either in an image file or directly on the chosen device.
- [`dev/mkrootfs-image.sh`](../dev/mkrootfs-image.sh): `unsquashfs` → install → `mksquashfs
  -comp xz -b 262144` → pad to exactly 12,713,984 bytes.
- Both helpers use [`dev/loader.sh`](../dev/loader.sh) to fetch the pinned loader with `curl`
  and `tar` and replace a cached copy of another version.

The manual commands are in the scripts, in order, with the reasoning next to each one.
[development](development.md#building) covers the toolchain either way.

## Reverting

- **A:** Power off and remove the test card.
- **B:** Remove the custom overlay launcher first; removing just the card is not enough.
- **C:** Write `stock-rootfs.bin` back to `mtd2` the same way you wrote the new image, or restore
  a full-chip dump with a programmer: [the recovery ladder](recovery.md#the-recovery-ladder).
