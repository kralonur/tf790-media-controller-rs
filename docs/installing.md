# Installing on a unit that still has vendor firmware

Three ways in, from "try it this evening" to "it is the firmware now". They differ in where the
binary lives, what survives, and how much you can break.

| | Binary lives | Vendor UI + recording | Phone projection | Flash writes | Card needed |
|---|---|---|---|---|---|
| **A** SD card | on the card | replaced | intact, contends for the display | none | yes, always |
| **B** Card + overlay | on the card | replaced | intact, contends for the display | ~1 KB in the overlay | yes, always |
| **C** Firmware | in `mtd2` | removed | removed | **12.4 MB, in place** | no |

Path **A** is the one to start with: it is reversible by pulling the card, and it is the path
[start here](start-here.md) walks through. Path **C** is the only one that needs no card, and the
only one that costs you the recorder and the projection stack.

## What has to exist on the device

- `/dev/fb0` — the display buffer, which the client writes directly.
- `/usr/lib/eyesee-mpp/libhwdisplay.so` — the vendor's display library, `dlopen`ed by absolute
  path. It is in the vendor rootfs, so leave it alone.
- A **musl loader new enough for `getrandom`**. The stock `/lib/ld-musl-armhf.so.1` is a symlink to
  the vendor `libc.so` and is too old: a client built today fails with
  `Error relocating …: getrandom: symbol not found`. Both helpers ship a loader beside the binary
  and exec through it — **never replace the system loader**, the rest of the firmware links
  against it. Alpine's is MIT-licensed and comes from
  [`alpine-minirootfs-<ver>-armv7.tar.gz`](https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/armv7/)
  (`lib/ld-musl-armhf.so.1`, ~540 KB).
- A network path to the media host: [the USB link](device-access.md#the-pc-side) puts the device
  at `192.168.77.1` and the PC at `192.168.77.2`, which is what the examples assume.

The host side is Linux and drives players over MPRIS: [README](../README.md#what-it-runs-on).
The settings the client itself reads are in [configuration](configuration.md#connection-settings).

## A — Run from the SD card

```sh
nix run .#sd-card -- --device /dev/sdX
```

With the media host running, that is the whole command: the card takes the host's token and
certificate out of `~/.config/tf790`, and derives the fingerprint from the certificate itself.
`--host-config DIR` reads them from somewhere else, and `--token` / `--cert` / `--usb-host` /
`--wifi-host` set the values by hand. Without credentials the helper **stops** rather than build a
card that can never connect; `--unpaired` asks for that card on purpose.

`/dev/sdX` is your card reader, and **it gets erased**. It is checked before anything is written: a
device that is not removable, or that has anything mounted on it, is refused — `--force-device`
overrides the first of those, never the second. `--image card.img` builds the image without touching
a device, which is also how to look at what it would write. Everything else is in `--help`.

The card ends up with:

| File | Why |
|---|---|
| `debug1` | backs up your firmware and the projection libraries on first boot, then brings up the USB link — as root, and without blocking the boot |
| `sdvcam` | the launcher — the vendor's own hook, run **instead of** the vendor UI |
| `client` | the client binary |
| `loader` | the musl loader the client is executed through |
| `client.env` | the settings above |

Short names on purpose: the vendor's own hooks are 8.3, and FAT long-name support is one more
thing to get wrong for nothing.

Boot with the card in: [start here, step 3](start-here.md#3-boot-it-then-take-the-backup-off-the-card).

**Revert:** power off, pull the card, boot. Nothing else changed.

**Costs:** the recorder and the vendor UI do not start (they are the thing being replaced).
Projection still starts on its own about 8 seconds later, but both want the one display layer, so
expect contention rather than cooperation.

## B — Start it from the overlay, persistently

Same card, but the device boots into the client **without needing the `debug1` hook** for the
launch. The stock rootfs is an overlayfs whose upper layer is a 320 KB JFFS2 partition with
roughly **152 KB free** — enough for a script, nowhere near enough for the binary, which is why it
stays on the card.

Shadow the vendor UI with a small script in the overlay:

```sh
cat > /overlay/upperdir/usr/bin/sdvcam <<'EOF'
#!/bin/sh
exec /mnt/extsd/sdvcam
EOF
chmod 755 /overlay/upperdir/usr/bin/sdvcam
```

Delete that file and the squashfs original reappears. Keep a note of what you shadowed — the
overlay is invisible from the front end, and a full one can stop the unit booting
([why](recovery.md#things-that-hang-or-brick-the-unit)).

## C — Replace the firmware

The client goes into `mtd2` and the unit needs no card at all.

### Build the image

Start from a dump of your own rootfs: the card writes one on its first boot, or you can take one
by hand — [back up first](recovery.md#back-up-first).

```sh
nix run .#rootfs-image -- --stock stock-rootfs.bin --out new-rootfs.mtd2.img \
    --env client.env --drop-vendor-ui
```

The image is built from **your own** rootfs, so nothing vendor-specific is redistributed and it
matches your firmware revision. `--drop-vendor-ui` removes the recorder UI and the projection
libraries — exactly what the vendor's own upgrade payload omits — and it is usually required: the
vendor tree plus a 9 MB client comes to **13.6 MB** against a 12.4 MB partition, so without it the
script stops and prints the numbers instead of producing an image that cannot be written.

`--env` installs your settings as `/etc/tf790.env` (mode 600 — it holds the token).

On a stock unit the launcher replaces `/usr/bin/sdvcam`, the vendor's own hook point for "your app
is the UI". An image can equally be wired into the boot sequence directly — the client does not
care how it is started, only that `/etc/tf790.env` is in its environment.

### Flash it

The card does the flashing, using the vendor's own writer — it erases, writes with `dd`, then
reads back and md5-compares with three retries:

```sh
nix run .#sd-card -- --device /dev/sdX --firmware new-rootfs.mtd2.img \
    --token '<token>' --cert <fingerprint>
```

Boot with that card in: `debug1` writes `mtd2`, refuses to reboot if the write fails, and reboots
when it is done. Then remove the card.

This is an **in-place write of the only rootfs**, with no A/B rollback — read
[recovery](recovery.md) before you run it. Keep the unit on external power, and keep
`stock-rootfs.bin` somewhere other than the device.

### Verify

```sh
# the client is running, started by the boot scripts, not by hand
for p in /proc/[0-9]*; do cat $p/cmdline 2>/dev/null | tr '\0' ' '; echo; done | grep media-client
```

The panel is the real test: it should show this client, not the vendor UI.

## Without Nix

The helpers are plain shell and do nothing clever — read them and run them with your own tools:

- [`dev/sd-card.sh`](../dev/sd-card.sh) — builds the FAT32 superfloppy with `mformat`/`mcopy`
  (mtools), fetches the loader with `curl` and `tar`, writes a device with `dd`.
- [`dev/mkrootfs-image.sh`](../dev/mkrootfs-image.sh) — `unsquashfs` → install → `mksquashfs
  -comp xz -b 262144` → pad to exactly 12,713,984 bytes.

The manual commands are in the scripts, in order, with the reasoning next to each one.
[development](development.md#building) covers the toolchain either way.

## Reverting

- **A / B** — remove the card, or delete the shadowing file from `/overlay/upperdir`. A power cycle
  is enough.
- **C** — write `stock-rootfs.bin` back to `mtd2` the same way you wrote the new image, or restore
  a full-chip dump with a programmer: [the recovery ladder](recovery.md#the-recovery-ladder).
