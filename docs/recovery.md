# Recovery and hazards

**If a firmware write is in progress or the panel says “Firmware update failed”, keep power
connected.** Check [the update status](#the-in-place-write-honestly) before trying a restart.
There is only one root filesystem. The SD boot hook lives inside it.

## Back up first

### The easy way: let the card do it

**The card built by `nix run .#sd-card` does this for you** on its first boot, before that card
writes any firmware: it writes `stock-rootfs.bin` and `keep/` onto the card itself. The filename
does not guarantee stock contents. On a previously flashed unit the card copies the current image.
Copy both to your PC afterwards. Check that `stock-rootfs.bin` is 12,713,984 bytes and that
`keep/` contains the expected files from your unit. Save the original separately: later backups
may no longer contain the recorder or projection libraries.

If verification cannot run, the backup may be named `stock-rootfs.unchecked` instead.
Do not rely on that copy for recovery. Save it separately and repeat the backup with a
known-good test card **without `--firmware`**. A failed or mismatched copy may leave no file.

Rebuilding a card erases it, so `sd-card --device` first copies a backup it finds there to
`~/.local/share/tf790/backups/`, one directory for each different backup, named after the day it was
copied. If anything could not be copied, the card is not erased unless you pass `--discard-backup`,
which then keeps what could be read in a directory called `incomplete.…`. The oldest one is the stock firmware, provided
that the unit had not been flashed before. Writing a card image with `dd` has no such check: copy the
backup off the card yourself first.

[OTA](installing.md#updates-over-usb-or-wi-fi) has a **separate** backup location. The PC
saves and rereads the currently installed rootfs in `backups/` under the host configuration
directory (normally `~/.config/tf790/backups/rootfs-*.img`). This is neither a factory image nor a
bootable fallback slot. Keep the files private: they can contain your pairing token.

Neither type of rootfs backup includes the writable overlay, which can hold pairing settings,
Wi-Fi credentials, brightness and the screensaver timeout.

### By hand, still without opening anything

Only if you already have a shell and an empty card mounted at `/mnt/extsd`. These commands
overwrite existing backup files. Never overwrite a known-good stock dump:

```sh
# the rootfs you are about to overwrite (12,416 KB)
dd if=/dev/mtdblock2 of=/mnt/extsd/stock-rootfs.bin bs=1024

# the licensed projection libraries (see the trap below)
mkdir -p /mnt/extsd/keep && cd /usr/lib/eyesee-mpp
cp libzlink.so libzlink-main.so libzjcarlife.so libzjAirPlay.so libzbt-main.so \
   libAudioStream.so libAirPlaySupport.so libAirPlay.so /mnt/extsd/keep/
cp /usr/bin/sdvcam /usr/bin/gocsdk /usr/bin/mdnsd /usr/sbin/wpa_supplicant \
   /usr/sbin/hostapd /usr/sbin/udhcpd /mnt/extsd/keep/
```

### Extra: a full-chip read (needs a programmer)

**This is the most complete backup there is**, and the only one that can bring back a broken boot
chain. It captures all 16 MB, including `uboot`, `env`, the boot logo, the overlay and
the rootfs. It is also the only one that requires **opening the unit** and a flash reader such as a
CH341A. You do not need to open the unit for a normal installation. For a programmer read,
disconnect the unit from power and verify that both the programmer supply and logic levels are
safe for the 3.3 V chip. Not all boards sold as CH341A have the same signal levels.

```sh
# Read the full XT25F128B, not just the rootfs.
flashrom -p ch341a_spi -r tf790-xt25f128b.bin
```

Take a second independent read and compare them before relying on a dump. See
[the recovery ladder](#the-recovery-ladder).

### Whatever you take, keep it off the device

A backup that only exists on the card inside the unit is not a backup: the card is inside the thing
you are about to change.

## The projection-library trap

The vendor's upgrade builder, `/usr/bin/lt_image.sh`, deliberately **deletes** these files
from the payload:

```
libzlink.so libzlink-main.so libzjcarlife.so libzjAirPlay.so libzbt-main.so
libAudioStream.so libAirPlaySupport.so libAirPlay.so
wpa_supplicant udhcpd hostapd sdvcam gocsdk mdnsd ping ping6
```

Do not rely on a vendor update to restore those files. The project's usual permanent build
(`--drop-vendor-ui`) deliberately removes the recorder, projection stack and access point tools
to make room, but keeps the Wi-Fi client. To restore the dashcam, use **your own original dump**.

## Power: prefer a charger over a PC port

The stock boot starts the recorder, the projection stack, `mdnsd`, `hostapd` and `udhcpd` at
once, and the inrush browns out a plain PC port. The unit may **restart every half second**.
That can look like a brick, but the firmware may be fine.

**Use external power.** If you prefer a single cable from the PC's USB port, lower the panel
brightness on the unit first. The backlight
is the largest load, and at low brightness a PC port is usually enough. This client remembers the
level and applies it when it starts, so it has to be lowered only once (a self-powered hub
sidesteps the question).

It remembers a high level just as well. If the unit resets each time this client appears, start it
on external power and lower the brightness there.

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
| Write `fb1`–`fb7` | They report `smem_start = 0` while claiming a size; writing one hangs the kernel. This client uses **`fb0`, the live display buffer**, which is safe to write. |
| Run `dispdbg` `switch` | Disables the display manager and hangs the kernel; only a power cycle recovers it. |
| Touch `uboot` or `env` | Breaking the boot chain loses Linux, the SD hook *and* the console at once. The SD hook lives inside the rootfs, so it cannot rescue you. |
| Fill the overlay | `/overlay` is 320 KB with ~152 KB free, and a full overlay can prevent boot. Scripts, not binaries. |
| Guess the `sunxi_dump/write` ABI | Reads (`dump`) are safe and useful; a wrong range write is a wild write. |
| Trust a USB-port power supply | See above. |

Recovering from the first two is a power cycle. Recovering from a broken `uboot`/`env` needs a
CH341A (or Allwinner FEL mode, unverified on V533).

The project saves the network in `/overlay/tf790/wifi.conf`, paired settings in
`/overlay/upperdir/etc/tf790.env`, brightness in `/overlay/tf790/brightness` and the screensaver
timeout in `/overlay/tf790/clock-minutes`. These files survive card removal and a rootfs
replacement. Credentials are stored in plaintext.

## The recovery ladder

1. **For a test-card issue only**, power off, remove the card and boot. On a stock unit the
   vendor interface should return. Do not apply this step to a failed or unfinished flash.
2. **If Linux still runs the SD hook**, a known-good test card without `--firmware` can run the
   client even if the installed UI fails. Check `debug1.log` and `client.log`. This card does not
   provide an independent boot system.
3. **To restore a bootable unit**, use the [card installer](installing.md#flash-it) with your
   verified original `stock-rootfs.bin` as the `--firmware` argument instead of the new image.
   The same power and verification rules apply. If the media client still works, a previous
   matching OTA build can also be [offered manually](installing.md#updates-over-usb-or-wi-fi).
4. **If the rootfs can no longer run the hook**, an SD card cannot rescue the unit. A hardware
   programmer may be required. Use a verified [full-chip dump](#extra-a-full-chip-read-needs-a-programmer)
   from this unit for a full-chip restore. A rootfs file is **not** a full-chip image. On the
   tested layout `mtd2` spans `0x00324000` through `0x00f43fff` inclusive. Verify the layout
   and your programmer's region-write requirements before attempting a partial restore.

## The in-place write, honestly

An OTA update does **not** resume at the last successful version. The PC backup is for manual
recovery. There is no second boot slot. Keep stable external power connected throughout.

| What happened | What to do |
|---|---|
| Transfer, compatibility check or PC backup failed; prompt cancelled or timed out | No write started. Correct the issue and make a fresh offer. |
| The connection dropped while **Installing firmware** was on screen | The panel already has both images in RAM. Leave power on and wait for the panel, not the host log. |
| **Update stopped** | Read the reason before dismissing it. If it says `previous firmware restored`, the panel verified the old image after a write error. Investigate before retrying. |
| **Firmware update failed** | Restoration could not be verified. **Do not reboot or unplug the unit.** Preserve the running state and arrange recovery. |
| **Firmware verified. Restarting…** | The panel checked the new bytes. If this exact screen remains for 30 seconds, power-cycle manually. Check for a fresh authenticated session and working controls. |
| Power failed during a write | The rootfs may be incomplete. Whether card recovery is possible depends on the SD hook still running. See the [recovery ladder](#the-recovery-ladder). |

For a **card installer**, use [the card's `flash.txt` and boot checks](installing.md#flash-it)
instead of the OTA screen messages. A boot logo alone is not evidence of a hang. Neither a USB
device appearing nor a cached `dd` read proves the write succeeded. The installer uses
`--verify-copy` and OTA uses direct reads (`O_DIRECT`) to compare the actual bytes.

## Symptoms and what they mean

| Symptom | Likely cause |
|---|---|
| ~0.5 s boot loop, card in or out | Brownout. Use external power, or drop the panel brightness and try again |
| Panel shows the vendor UI, not this client | `sdvcam` hook not seen: card not a FAT32 superfloppy, or the first-boot flag ran the stock app once. If `client.log` exists, the client ran and failed, and the launcher handed the panel back |
| `debug1` seems ignored | Same, plus: check `/mnt/extsd/debug1.log` |
| Device looks dead, no UI, no recording | A blocking `debug1` runs synchronously and holds up the boot |
| Vendor logo stays on screen | During a card install this can be normal: leave power connected. For a test card, check `debug1.log` and `client.log`. A permanent build with `--drop-vendor-ui` has no stock UI to fall back to |
| `DISCONNECTED` on the panel | The client is running fine, and the line at the bottom says what is wrong: no answer from the PC, another certificate, or a token the PC does not know. Without an answer over Wi-Fi, check that the [PC's firewall allows UDP 8765](configuration.md#the-wi-fi-link) and that the [host's credentials haven't changed](configuration.md#when-the-host-moves-or-is-regenerated) |
| `getrandom: symbol not found` | The loader is too old. See [what the client needs](installing.md#what-has-to-exist-on-the-device) |
| Client starts unpaired, `set TF790_HOST` | The launcher sourced the config without exporting it. Use `set -a` before sourcing it |
| `ping` fails but USB is enumerated | Check the USB address and boot status. Do not restart during an unverified flash |
