# Getting a root shell on a stock TF790

The vendor firmware runs a file from the SD card **as root at boot**. Only use cards you
trust. The normal media-controller card uses this hook for backup and USB networking;
it does not provide an interactive shell.

You only need this page if you want to *look around* the device or drive it from a PC. The
[SD-card install path](installing.md#a--run-from-the-sd-card) needs none of it.

## The autostart hooks

`/etc/init.d/S01app` mounts the SD card and executes files from it. There are more hooks than
is obvious, and they are worth knowing:

| Path on the card | What it does |
|---|---|
| `/mnt/extsd/debug1` | **run as root at boot**, synchronously |
| `/mnt/extsd/sdvcam` | **replaces `/usr/bin/sdvcam`**, so your program becomes the UI |
| `/mnt/extsd/gocsdk` | replaces `/usr/bin/gocsdk` |
| `/mnt/extsd/zlink/lib/` | prepended to `LD_LIBRARY_PATH` for **library interposition** |
| `/mnt/extsd/core.exe*` | `core_pattern` target; crashes dump the card |

The relevant fragment of `S01app`:

```sh
if [ -z "$(grep '\<vfat\>' /proc/mounts)" ]; then
    /bin/mount -t vfat /dev/mmcblk0 /mnt/extsd 2>/dev/null
    if [ -f "/mnt/extsd/debug1" ]; then
        /mnt/extsd/debug1
    fi
fi
```

Because `debug1` runs **synchronously**, a script that blocks also holds back the rest of the
boot. The [normal card](installing.md) finishes the backup and any requested flash
operation before starting the UI.

Two caveats:

- **First boot ignores the hooks.** `S01app` checks `/overlay/.firstboot` and always starts the
  stock app once, consuming the ISP calibration files on the card. Boot once with the card in,
  then reboot.
- **The card is not automounted.** `mdev.conf` points at `/usr/bin/hotplug.sh`, whose entire
  body sits inside a heredoc comment. The only mount is the whole-disk one above.

## The card must be a FAT32 superfloppy

No partition table. A card with an MBR fails the kernel's sanity check on sector 0 and the
whole-disk mount never happens, so the hook is never seen:

```sh
sudo umount /dev/sdX* 2>/dev/null
sudo mkfs.vfat -F 32 -I -n TF790 /dev/sdX     # whole device, not /dev/sdX1
```

The device mounts it with `fmask=0022,dmask=0022`, so files land as mode 0755 and an
extensionless script named `debug1` **is** executable.

## Bootstrap: two files on the card

The [normal card](installing.md#a--run-from-the-sd-card) sets up USB Ethernet and starts the
media client, **not** a shell server. The examples here describe the earlier development setup.
For the current network setup see [the card helper](../dev/sd-card.sh).

### 1. `debug1`: bring up the USB link

The kernel has only `ncm` and `mass_storage` gadget functions (no `acm`, no `ecm`, no `rndis`),
so this is CDC-NCM Ethernet, not a serial port. The vendor's `S50usb` creates the gadget
**empty**, and an empty gadget can never bind, so the job is to *complete* it. This kernel
refuses a second gadget (`Out of memory`), so never build a rival `g1`.

```sh
#!/bin/sh
# /mnt/extsd/debug1 runs as root at boot. Completes the vendor's empty USB gadget as
# CDC-NCM and addresses the device at 192.168.77.1. Does not block, so the rest of the
# boot continues.
exec >>/mnt/extsd/debug1.log 2>&1
echo "=== debug1 $(cat /proc/uptime) ==="

# Device mode. This persists across power cycles, so it is asserted every boot.
echo usb_device > /sys/devices/platform/soc/usbc0/otg_role 2>/dev/null

G=/sys/kernel/config/usb_gadget/g1
mkdir -p "$G/strings/0x409" "$G/configs/c.1/strings/0x409" 2>/dev/null
echo 0x1d6b > "$G/idVendor"      # Linux Foundation
echo 0x0104 > "$G/idProduct"     # Multifunction Composite Gadget
echo tf790  > "$G/strings/0x409/serialnumber"
echo tf790  > "$G/strings/0x409/manufacturer"
echo "tf790 ncm" > "$G/strings/0x409/product"
echo tf790  > "$G/configs/c.1/strings/0x409/configuration"
echo 0xc0   > "$G/configs/c.1/bmAttributes"
echo 250    > "$G/configs/c.1/MaxPower"

[ -d "$G/functions/ncm.usb0" ] || mkdir "$G/functions/ncm.usb0" 2>/dev/null
[ -L "$G/configs/c.1/ncm.usb0" ] || ln -s "$G/functions/ncm.usb0" "$G/configs/c.1/" 2>/dev/null

if [ -z "$(cat "$G/UDC" 2>/dev/null)" ]; then
    udc=$(ls /sys/class/udc 2>/dev/null | head -1)
    [ -n "$udc" ] && echo "$udc" > "$G/UDC"
fi

ip addr add 192.168.77.1/24 dev usb0 2>/dev/null
ip link set usb0 up 2>/dev/null
```

Everything `debug1` prints goes to `/mnt/extsd/debug1.log`, and the launcher that replaces the
vendor UI writes `/mnt/extsd/client.log`. Read both when something does not work.

### 2. A shell server (optional)

The stock busybox has **no `telnetd`, `httpd`, `nc`, `wget`, `base64`, `head` or `xxd`**, so
there is no built-in way in. Any statically linked ARM binary that turns TCP port **2323** into
`/bin/sh` will do; the reference is a ~450 KB static musl Rust binary. Add a line to `debug1`:

```sh
cp /mnt/extsd/tf790-shell /tmp/ && /tmp/tf790-shell 2323 &
```

### The PC side

The interface loses its address every time the gadget re-enumerates (on every device
reboot). Re-run this each time, or use a NetworkManager profile that does it for you:

```sh
sudo ip addr add 192.168.77.2/24 dev <the interface the unit created>
sudo ip link set <the same interface> up
ping -c2 192.168.77.1
```

The device is at `192.168.77.1`, the PC at `192.168.77.2`. `ping` is the only trustworthy
liveness test. See [recovery](recovery.md#the-usb-gadget-outlives-the-kernel).

## Getting files onto the device

No `wget`, no `curl`, no `nc`, no `tftp`, no `/dev/tcp`. The only network tools are `ping` and
`traceroute6`. The way in is to write the file through the shell itself, with `printf` and
POSIX octal escapes, verifying md5 at both ends. Any `pushfile`-style script works; 512-byte
chunks keep it reliable on this shell, and a 9 MB binary takes a few seconds.

## If USB is not an option

The vendor firmware is a WiFi **access point** (`TF790-xxxx` at `192.168.10.1`), which is the
wrong direction for talking to a PC. Two alternatives:

- **Station mode.** The vendor ships helpers under `/etc/firmware/` for AP/station/direct
  modes; put the device on your own network and talk to it there.
- **Your own AP.** The WiFi module (`8733bs.ko`) plus `hostapd` with `driver=nl80211` works,
  so a bootstrap script can stand up a second AP and reach the device at its own address. Leave
  the vendor's AP alone if you also want the stock app to keep working.

## Before you start

The USB network setup does not replace the root filesystem. Formatting erases the card,
and a custom boot script can make permanent changes. Read [recovery](recovery.md) first:

- [Power](recovery.md#power-prefer-a-charger-over-a-pc-port): external power is recommended; a
  PC port can brown out during the stock boot.
- [Things that hang or brick the unit](recovery.md#things-that-hang-or-brick-the-unit): the
  framebuffers and debug commands to leave alone, and why.
