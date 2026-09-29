# Recovery and hazards

Nothing here is exotic — the unit has no console and no boot menu, so the difference between a
five-minute fix and a bad evening is knowing which symptom means what. Read this before the
first flash write, not after.

## Back up first

### The easy way: let the card do it

**The card built by `nix run .#sd-card` does this for you** on its first boot, before that card
writes any firmware: it writes `stock-rootfs.bin` and `keep/` onto the card itself. The filename
does not guarantee stock contents — on a previously flashed unit it copies the current image.
Copy both to your PC afterwards. Keep the original backup off the card before rebuilding it.

Nothing has to be opened, and nothing is written to the unit. This covers everything this project
changes — the rootfs and the licensed projection libraries.

### By hand, still without opening anything

If you already have a root shell, or you are working on a unit that no longer boots the card's
payload:

```sh
# the rootfs you are about to overwrite (12,416 KB)
dd if=/dev/mtdblock2 of=/mnt/extsd/stock-rootfs.bin bs=1024

# the licensed projection libraries — see the trap below
mkdir -p /mnt/extsd/keep && cd /usr/lib/eyesee-mpp
cp libzlink.so libzlink-main.so libzjcarlife.so libzjAirPlay.so libzbt-main.so \
   libAudioStream.so libAirPlaySupport.so libAirPlay.so /mnt/extsd/keep/
cp /usr/bin/sdvcam /usr/bin/gocsdk /usr/bin/mdnsd /usr/sbin/wpa_supplicant \
   /usr/sbin/hostapd /usr/sbin/udhcpd /mnt/extsd/keep/
```

### Extra: a full-chip read (needs a programmer)

**This is the most complete backup there is**, and the only one that can bring back a broken boot
chain: it captures all 16 MB — `uboot`, `env`, the boot logo, the overlay, everything — not just
the rootfs. It is also the only one that requires **opening the unit** and a flash reader such as a
CH341A. Skip it without a second thought if that is not something you want to do: the two backups
above cover everything this project touches, and the unit is not opened for any install path.

```sh
# clip onto the SPI NOR: XT25F128B, 3.3 V, so no level shifter is needed. ~2 minutes.
flashrom -p ch341a_spi -r tf790-xt25f128b.bin
```

Writing it back is [step 4 of the recovery ladder](#the-recovery-ladder).

### Whatever you take, keep it off the device

A backup that only exists on the card inside the unit is not a backup: the card is inside the thing
you are about to change.

## The projection-library trap

`/usr/bin/lt_image.sh` — the vendor's own upgrade builder — deliberately **deletes** these from
the payload:

```
libzlink.so libzlink-main.so libzjcarlife.so libzjAirPlay.so libzbt-main.so
libAudioStream.so libAirPlaySupport.so libAirPlay.so
wpa_supplicant udhcpd hostapd sdvcam gocsdk mdnsd ping ping6
```

They are the licensed projection stack and the WiFi tooling, they are **not in any firmware
package**, and losing them is silent: the unit still boots and records, it simply no longer has
Android Auto, CarPlay, CarLife, HiCar, AirPlay or its own AP tooling. If you rebuild a rootfs,
build it from *your own* extracted stock image rather than from a firmware file you found, and
check those files are still there before flashing.

## Power: prefer a charger over a PC port

The stock boot starts the recorder, the projection stack, `mdnsd`, `hostapd` and `udhcpd` at
once, and the inrush browns out a plain PC port. The result is a **boot loop with roughly a
half-second cadence** — it looks like a brick and it is not one.

**External power is the recommendation.** If you want to run the unit from the PC's USB port
anyway — one cable instead of two — set the panel brightness low on the unit first. The backlight
is the largest load, and at low brightness a PC port is usually enough. This client does not
persist brightness across reboots, so lower it each session (or use a self-powered hub, which
sidesteps the question).

A tight reset loop is power, or something else driving the flash interface (a CH341A clip left
attached). It is **not** a software boot failure, and reflashing is not the first thing to reach
for.

## The USB gadget outlives the kernel

This one wastes the most time, because every obvious check passes:

```
$ lsusb | grep 1d6b
Bus 001 Device 014: ID 1d6b:0104 … Multifunction Composite Gadget    <- still there
$ ip -br addr show enp0s20f0u2
enp0s20f0u2  UP  192.168.77.2/24                                      <- still there
$ ping -c2 192.168.77.1
2 packets transmitted, 0 received, 100% packet loss                    <- the truth
$ ip neigh show | grep 192.168.77
192.168.77.1 dev enp0s20f0u2 INCOMPLETE                               <- the tell
```

The gadget is kernel-managed and the interface and address are host-side, so both survive the
guest kernel dying. **Ping first.** An `INCOMPLETE` ARP entry means the device is gone, not that
the network is misconfigured.

## Things that hang or brick the unit

| Do not | Because |
|---|---|
| Write `fb1`–`fb7` | They report `smem_start = 0` while claiming a size; writing one hangs the kernel. **`fb0` is the live display buffer and is safe** — it is what this client uses. |
| Run `dispdbg` `switch` | Disables the display manager and hangs the kernel; only a power cycle recovers it. |
| Touch `uboot` or `env` | Breaking the boot chain loses Linux, the SD hook *and* the console at once. The SD hook lives inside the rootfs, so it cannot rescue you. |
| Fill the overlay | `/overlay` is 320 KB with ~152 KB free, and a full overlay can prevent boot. Scripts, not binaries. |
| Guess the `sunxi_dump/write` ABI | Reads (`dump`) are safe and useful; a wrong range write is a wild write. |
| Trust a USB-port power supply | See above. |

Recovering from the first two is a power cycle. Recovering from a broken `uboot`/`env` needs a
CH341A (or Allwinner FEL mode, unverified on V533).

The one thing this project writes to `/overlay` is the Wi-Fi credentials:
`/overlay/tf790/wifi.conf`, a few hundred bytes, mode 600, plaintext.

## The recovery ladder

1. **Power cycle.** Nothing in the SD-card paths writes flash, and `otg_role`, the display
   state, `usb0` and the AP are all runtime-only. This clears almost everything.
2. **Boot with the card in** and a `debug1` that starts a shell — you are root again in seconds,
   with the stock firmware still intact underneath.
3. **Re-flash `mtd2`** from the shell, or from a card built with `--firmware`, using
   the image you backed up.
4. **Programmer.** `flashrom -p ch341a_spi -w <dump>.bin` — the unbrick path. The chip is an
   XT25F128B, 3.3 V, so no level shifter is needed. If you only need the rootfs back, write the
   12.4 MB region instead of the whole chip:

   ```sh
   printf '0x00324000:0x00f44000 rootfs\n' > /tmp/layout.txt   # start:end name
   flashrom -p ch341a_spi --layout /tmp/layout.txt -i rootfs -w stock-rootfs.bin
   ```

   Note the layout format: offsets first. The doc-style `name: start-end` is rejected.

## The in-place write, honestly

Flashing `mtd2` overwrites the only rootfs. There is no second copy and no automatic rollback.
A power loss mid-write leaves a unit that boots nothing, and the fix is step 3 or 4 above — which
means the flash is a mains-powered, cable-not-tripped, nobody-walking-past operation. Verify the
write by reading the partition back and comparing hashes **before** rebooting:

```sh
dd if=/tmp/new-rootfs.mtd2.img of=/dev/mtdblock2 bs=1024
sync
dd if=/dev/mtdblock2 of=/tmp/verify.bin bs=1024
md5sum /tmp/verify.bin          # compare with the image on the PC
```

## Symptoms and what they mean

| Symptom | Likely cause |
|---|---|
| ~0.5 s boot loop, card in or out | Brownout — use external power, or drop the panel brightness and try again |
| Panel shows the vendor UI, not this client | `sdvcam` hook not seen: card not a FAT32 superfloppy, or the first-boot flag ran the stock app once. If `client.log` exists, the client ran and failed, and the launcher handed the panel back |
| `debug1` seems ignored | Same, plus: check `/mnt/extsd/debug1.log` |
| Device looks dead, no UI, no recording | A blocking `debug1` — it runs synchronously and holds the boot |
| Stuck on the vendor boot screen | The client exited and nothing drew the UI: `client.log` on the card names the device it could not open. A card built from this repository hands the panel back to the vendor UI instead of leaving it there |
| `DISCONNECTED / timed out` on the panel | Token, endpoint or cert fingerprint wrong; the client is running fine. Over Wi-Fi, also check the PC's firewall allows UDP 8765 — [firewall](configuration.md#the-wi-fi-link) — and that the host's address or credentials did not change — [when the host moves](configuration.md#when-the-host-moves-or-is-regenerated) |
| `getrandom: symbol not found` | The loader is too old — [what the client needs](installing.md#what-has-to-exist-on-the-device) |
| Client starts unpaired, `set TF790_HOST` | The launcher sourced the config without exporting it — `set -a` |
| `ping` fails but USB is enumerated | Kernel is hung or the boot did not complete — power cycle |
