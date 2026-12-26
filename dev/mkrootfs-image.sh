#!/usr/bin/env bash
# Build a full-size mtd2 rootfs image that boots this client, from the stock rootfs of YOUR unit.
#
# Nothing vendor-specific is redistributed: the image is made from a dump you take off your own
# device, so it matches your firmware revision and keeps the licensed libraries that are not in
# any firmware package.
#
# Needs unsquashfs and mksquashfs (both come from `nix develop`, or `nix run .#rootfs-image`).
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd -- "$SCRIPT_DIR/.." && pwd)
DEFAULT_CLIENT="$REPO/target/armv7-unknown-linux-musleabihf/release/tf790-media-controller"

# mtd2: 0x00324000-0x00f44000, and the device's writer expects a full-size image.
CAPACITY=12713984

STOCK=""
OUT=""
CLIENT="$DEFAULT_CLIENT"
LOADER=""
ENV_FILE=""
FONTS=()
DROP_VENDOR_UI=0
OTA=0

die() { echo "mkrootfs-image: $*" >&2; exit 1; }
# shellcheck source=dev/fonts.sh
. "$SCRIPT_DIR/fonts.sh"
# shellcheck source=dev/loader.sh
. "$SCRIPT_DIR/loader.sh"

usage() {
    cat <<'EOF'
usage: mkrootfs-image.sh --stock STOCK-ROOTFS.bin --out NEW.mtd2.img [options]

  --stock FILE     mtd2 dump from your own unit:  dd if=/dev/mtdblock2 of=stock.bin bs=1024
  --out FILE       full-size mtd2 image to write back
  --client PATH    ARM client binary (default: the release build)
  --loader PATH    musl loader to ship (default: cached, else downloaded from Alpine)
  --env FILE       settings file to install as /etc/tf790.env (mode 600)
  --ota            enable paired updates on installed firmware. Runs the supplied ARM client
                   and loader under qemu-arm to verify startup; use only trusted binaries.
  --font FILE      font for titles the panel cannot show otherwise, such as Arabic (.ttf, .otf or
                   .ttc; may be repeated). About 2 MB are left for fonts, so a full Chinese or
                   Japanese one only fits on a card
  --drop-vendor-ui also remove the recorder UI and projection libraries, just as the vendor's
                   upgrade payload does. Frees ~5 MB, loses phone projection.
                   wpa_supplicant is kept: it is what joins the panel to a Wi-Fi network.

The stock image is extracted, the client is installed as /usr/bin/tf790-media-client, and
/usr/bin/sdvcam becomes a launcher for it, so the unit boots into this client instead of the
vendor UI. Everything else in your firmware is left alone.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --stock)          STOCK=${2:?}; shift 2 ;;
        --out)            OUT=${2:?}; shift 2 ;;
        --client)         CLIENT=${2:?}; shift 2 ;;
        --loader)         LOADER=${2:?}; shift 2 ;;
        --env)            ENV_FILE=${2:?}; shift 2 ;;
        --font)           FONTS+=("${2:?}"); shift 2 ;;
        --drop-vendor-ui) DROP_VENDOR_UI=1; shift ;;
        --ota)            OTA=1; shift ;;
        -h|--help)        usage; exit 0 ;;
        *)                die "unknown argument: $1 (try --help)" ;;
    esac
done

[ -n "$STOCK" ] || die "pass --stock (try --help)"
[ -n "$OUT" ] || die "pass --out (try --help)"
for tool in unsquashfs mksquashfs; do
    command -v "$tool" >/dev/null || die "missing tool: $tool (use nix develop, or nix run .#rootfs-image)"
done

[ -f "$STOCK" ] || die "stock rootfs not found: $STOCK"
[ -f "$CLIENT" ] || die "client not found: $CLIENT (build it with nix run .#build-arm)"
check_fonts "${FONTS[@]}"

# A squashfs starts with "hsqs"; anything else is not a rootfs dump.
magic=$(dd if="$STOCK" bs=4 count=1 status=none | tr -d '\0')
[ "$magic" = "hsqs" ] || die "$STOCK is not a squashfs image (is that really an mtd2 dump?)"

if [ -z "$LOADER" ]; then
    fetch_loader
    LOADER="$LOADER_CACHE"
fi
[ -f "$LOADER" ] || die "loader not found: $LOADER"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/tf790-rootfs.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
ROOT="$WORK/root"

echo "== extracting $STOCK"
# The device nodes in the image cannot be created without root, which unsquashfs reports as a
# non-fatal error (status 2). Any other error means the dump is damaged, and a unit flashed with
# whatever could still be extracted would not boot.
status=0
unsquashfs -no-progress -d "$ROOT" "$STOCK" >/dev/null 2>"$WORK/unsquashfs.log" || status=$?
if grep -v 'could not create character device' "$WORK/unsquashfs.log" >&2 \
    || { [ "$status" != 0 ] && [ "$status" != 2 ]; }; then
    die "$STOCK did not extract cleanly (unsquashfs status $status): take the dump again"
fi

[ -e "$ROOT/usr/lib/eyesee-mpp/libhwdisplay.so" ] \
    || echo "warning: libhwdisplay.so is missing. The client needs it for the display layer." >&2

# Preserve the base ID when the input is a backup of a previous build. An OTA
# image must match both this stock dump and the installed client.env.
base_id="$ROOT/usr/lib/tf790/stock.sha256"
if [ "$OTA" = 0 ]; then
    rm -f "$base_id"
elif [ ! -f "$base_id" ]; then
    mkdir -p "$ROOT/usr/lib/tf790"
    sha256sum < "$STOCK" | cut -d' ' -f1 > "$base_id"
fi

# A dump of a unit that was flashed before holds an earlier version of all this. Its sdvcam is the
# launcher, and the vendor UI, if it is still there, is sdvcam.vendor.
if [ -e "$ROOT/usr/bin/tf790-media-client" ]; then
    echo "== this dump already holds the client; replacing it (this is not a stock firmware)"
    rm -rf "$ROOT/usr/bin/sdvcam" "$ROOT/usr/lib/tf790/fonts"
    [ ! -f "$ROOT/usr/bin/sdvcam.vendor" ] || mv "$ROOT/usr/bin/sdvcam.vendor" "$ROOT/usr/bin/sdvcam"
fi

if [ "$DROP_VENDOR_UI" = 1 ]; then
    echo "== dropping the recorder UI and the projection libraries (as the vendor's OTA does)"
    # wpa_supplicant is kept: it is the only Wi-Fi client that matches this firmware, and it is
    # what joins the panel to a network.
    rm -f "$ROOT/usr/bin/sdvcam" "$ROOT/usr/bin/gocsdk" "$ROOT/usr/bin/mdnsd" \
          "$ROOT/usr/sbin/hostapd" "$ROOT/usr/sbin/udhcpd"
    rm -f "$ROOT"/usr/lib/eyesee-mpp/libzlink.so "$ROOT"/usr/lib/eyesee-mpp/libzlink-main.so \
          "$ROOT"/usr/lib/eyesee-mpp/libzjcarlife.so "$ROOT"/usr/lib/eyesee-mpp/libzjAirPlay.so \
          "$ROOT"/usr/lib/eyesee-mpp/libzbt-main.so "$ROOT"/usr/lib/eyesee-mpp/libAudioStream.so \
          "$ROOT"/usr/lib/eyesee-mpp/libAirPlaySupport.so "$ROOT"/usr/lib/eyesee-mpp/libAirPlay.so
fi

echo "== installing the client"
mkdir -p "$ROOT/usr/lib/tf790" "$ROOT/etc"
cp "$CLIENT" "$ROOT/usr/bin/tf790-media-client"
cp "$LOADER" "$ROOT/usr/lib/tf790/ld-musl-armhf.so.1"
# Wi-Fi is started by the launcher from the credentials in /overlay, so the script that does it
# ships in the image as well.
cp "$SCRIPT_DIR/tf790-wifi.sh" "$ROOT/usr/bin/tf790-wifi"
chmod 755 "$ROOT/usr/bin/tf790-wifi"
# Both are executed: the loader runs the client, so it is not a library here. A squashfs keeps the
# mode it is given, unlike the FAT card where the mount supplies one.
chmod 755 "$ROOT/usr/bin/tf790-media-client" "$ROOT/usr/lib/tf790/ld-musl-armhf.so.1"
if [ "${#FONTS[@]}" -gt 0 ]; then
    mkdir -p "$ROOT/usr/lib/tf790/fonts"
    n=0
    for font in "${FONTS[@]}"; do
        n=$((n + 1))
        cp "$font" "$ROOT/usr/lib/tf790/fonts/$n.${font##*.}"
        chmod 644 "$ROOT/usr/lib/tf790/fonts/$n.${font##*.}"
    done
fi
if [ -n "$ENV_FILE" ]; then
    cp "$ENV_FILE" "$ROOT/etc/tf790.env"
    chmod 600 "$ROOT/etc/tf790.env"
fi

# sdvcam is the vendor's own hook point for "your app is the UI", so it is where the client goes.
# It owns the display layer itself, so no vendor layer-init is run. The vendor UI is kept aside as
# sdvcam.vendor, which the launcher falls back to unless --drop-vendor-ui removed it.
if [ -f "$ROOT/usr/bin/sdvcam" ]; then
    mv "$ROOT/usr/bin/sdvcam" "$ROOT/usr/bin/sdvcam.vendor"
fi
cat > "$ROOT/usr/bin/sdvcam" <<'EOF'
#!/bin/sh
# Written by mkrootfs-image.sh: brings up the USB link and starts the media client instead of the
# vendor UI. There is no card or shell, so log to /tmp/client.log on tmpfs.
# The root filesystem is a read-only squashfs.
exec >>/tmp/client.log 2>&1
echo "=== sdvcam $(cat /proc/uptime) ==="
export LD_LIBRARY_PATH=/usr/lib/eyesee-mpp:/usr/lib:/lib
# A unit with no settings still boots and shows DISCONNECTED; these placeholders cannot connect.
export TF790_HOST=quic://127.0.0.1:8765
export TF790_TOKEN=unpaired
export TF790_QUIC_CERT_SHA256=0000000000000000000000000000000000000000000000000000000000000000
# Keep the panel's display settings on the unit's writable partition.
mkdir -p /overlay/tf790 2>/dev/null
export TF790_BRIGHTNESS_FILE=/overlay/tf790/brightness
export TF790_CLOCK_FILE=/overlay/tf790/clock-minutes
# Titles in scripts that the client's own fonts lack: the fonts given to the builder, or else the one
# font the firmware has, which knows a little Arabic, Hebrew, Thai and Japanese.
export TF790_FONT_DIR=/usr/lib/tf790/fonts
[ -d "$TF790_FONT_DIR" ] || export TF790_FONT_DIR=/data/res/font
# Sourcing does NOT export; the client reads its settings from the environment.
if [ -r /etc/tf790.env ]; then
    set -a
    . /etc/tf790.env
    set +a
fi

# Only the installed launcher may offer touchscreen-confirmed firmware updates.
if [ -s /usr/lib/tf790/stock.sha256 ] && [ ! -e /mnt/extsd/debug1 ]; then
    export TF790_OTA=${TF790_OTA:-1}
else
    unset TF790_OTA
fi

# The vendor firmware creates an empty USB gadget and leaves it to the UI to finish, so without
# this the panel has no network at all and can never reach the host. This is the same block the
# card's debug1 embeds: keep the two in step.
echo usb_device > /sys/devices/platform/soc/usbc0/otg_role 2>/dev/null
mount -t configfs none /sys/kernel/config 2>/dev/null
G=/sys/kernel/config/usb_gadget/g1
mkdir "$G" 2>/dev/null
mkdir -p "$G/strings/0x409" "$G/configs/c.1/strings/0x409"
echo 0x1d6b > "$G/idVendor"      # Linux Foundation
echo 0x0104 > "$G/idProduct"     # Multifunction Composite Gadget
echo tf790  > "$G/strings/0x409/serialnumber"
echo tf790  > "$G/strings/0x409/manufacturer"
echo "tf790 ncm" > "$G/strings/0x409/product"
echo tf790  > "$G/configs/c.1/strings/0x409/configuration"
echo 0xc0   > "$G/configs/c.1/bmAttributes"
echo 250    > "$G/configs/c.1/MaxPower"
[ -d "$G/functions/ncm.usb0" ] || mkdir "$G/functions/ncm.usb0"
[ -e "$G/configs/c.1/ncm.usb0" ] || ln -s "$G/functions/ncm.usb0" "$G/configs/c.1/"
if [ -z "$(cat "$G/UDC" 2>/dev/null)" ]; then
    # No `head` on this busybox, so take the first UDC with a loop.
    for d in /sys/class/udc/*; do
        [ -e "$d" ] || continue
        echo "${d##*/}" > "$G/UDC"
        break
    done
fi
# The interface is named after whichever function the kernel bound.
for n in usb0 ncm0 usb1 rndis0; do
    [ -d "/sys/class/net/$n" ] || continue
    ifconfig "$n" 192.168.77.1 netmask 255.255.255.0 up
    echo "link up: $n $(ifconfig "$n" 2>/dev/null | grep 'inet addr')"
    break
done

# Wi-Fi, from a wifi.txt on a card in the slot or from what the unit already remembers. In the
# background, because joining a network can take half a minute and the client reconnects by itself.
[ -x /usr/bin/tf790-wifi ] && /usr/bin/tf790-wifi /mnt/extsd &

# The display comes up as part of the boot, so the first attempt can arrive before the framebuffer
# or the touch device exists.
uptime_s() { read -r up _ < /proc/uptime; echo "${up%.*}"; }
attempt=0
while [ "$attempt" -lt 5 ]; do
    attempt=$((attempt + 1))
    started=$(uptime_s)
    /usr/lib/tf790/ld-musl-armhf.so.1 /usr/bin/tf790-media-client --watch-fbdev
    status=$?
    echo "attempt $attempt: client exited with status $status"
    [ "$status" -eq 0 ] && break
    # One that ran for a minute did start, so a crash after that is not a failed attempt.
    [ $(($(uptime_s) - started)) -lt 60 ] || attempt=0
    sleep 3
done

# Nothing here can be pulled out like a card, so never give up on the panel: hand it to the vendor
# UI if this image kept one, and otherwise keep trying.
if [ -x /usr/bin/sdvcam.vendor ]; then
    echo "handing the panel back to the vendor UI"
    exec /usr/bin/sdvcam.vendor >/dev/null 2>&1
fi
echo "no vendor UI in this image; retrying every 30 seconds"
while :; do
    sleep 30
    /usr/lib/tf790/ld-musl-armhf.so.1 /usr/bin/tf790-media-client --watch-fbdev
    echo "client exited with status $?"
done
EOF
chmod 755 "$ROOT/usr/bin/sdvcam"

echo "== packing"
mksquashfs "$ROOT" "$WORK/rootfs.squashfs" -noappend -all-root -comp xz -b 262144 >/dev/null

size=$(wc -c < "$WORK/rootfs.squashfs")
if [ "$size" -gt "$CAPACITY" ]; then
    cat >&2 <<EOF
mkrootfs-image: the image is $size bytes but the partition holds $CAPACITY.
The vendor tree plus this client does not fit. Either drop the recorder UI and the projection
libraries (--drop-vendor-ui), leave out large fonts (--font), or install from the SD card instead (dev/sd-card.sh), which needs
no space in flash at all.
EOF
    exit 1
fi

echo "== padding to the partition size"
# An OTA image has a short footer *outside* SquashFS. Before stamping it, run
# the packed loader and client together and require a full 1600 x 600 preview.
footer=""
if [ "$OTA" = 1 ]; then
    [ "$size" -le $((CAPACITY - 136)) ] || die "no room for OTA checksum"
    [ -s "$ROOT/etc/tf790.env" ] && [ -x "$ROOT/etc/init.d/S01app" ] &&
        [ -e "$ROOT/usr/lib/eyesee-mpp/libhwdisplay.so" ] || die "OTA needs client.env and the TF790 boot files"
    command -v qemu-arm >/dev/null || die "--ota needs qemu-arm (use nix run .#rootfs-image on Linux)"
    echo "== testing packed ARM client and loader"
    unsquashfs -no-progress -d "$WORK/check" "$WORK/rootfs.squashfs" \
        usr/bin/tf790-media-client usr/lib/tf790/ld-musl-armhf.so.1 >/dev/null
    timeout 30 env -i LANG=C.UTF-8 "$(command -v qemu-arm)" -cpu cortex-a7 \
        "$WORK/check/usr/lib/tf790/ld-musl-armhf.so.1" "$WORK/check/usr/bin/tf790-media-client" \
        --preview update "$WORK/test.ppm" && [ "$(wc -c < "$WORK/test.ppm")" = 2880016 ] \
        || die "the installed client did not render the update prompt; refusing OTA build"
    target=$(cat "$base_id" "$ROOT/etc/tf790.env" | sha256sum | cut -d' ' -f1)
    footer="TF790v1:$target"
fi
# The image contains the panel's private pairing credentials.
install -m 600 "$WORK/rootfs.squashfs" "$OUT"
padding=$((CAPACITY - size))
if [ -n "$footer" ]; then padding=$((padding - 136)); fi
head -c "$padding" /dev/zero | tr '\0' '\377' >> "$OUT"
if [ -n "$footer" ]; then
    printf '%s' "$footer" >> "$OUT"
    checksum=$(sha256sum < "$OUT" | cut -d' ' -f1)
    printf '%s' "$checksum" >> "$OUT"
    echo "OTA target: $target"
fi
[ "$(wc -c < "$OUT")" = "$CAPACITY" ] || die "padding produced $(wc -c < "$OUT") bytes, expected $CAPACITY"

echo
echo "image:    $OUT"
echo "size:     $(wc -c < "$OUT") bytes (squashfs $size of $CAPACITY)"
echo "sha256:   $(sha256sum "$OUT" | cut -d' ' -f1)"
echo
echo "Write it with:  nix run .#sd-card -- --device /dev/sdX --firmware $OUT"
echo "The card verifies mtd2 by reading it back before restarting. Keep your original"
echo "stock image off the device; a later dump may already contain your modified firmware."
if [ -n "$footer" ]; then
    echo "Already running a matching --ota build? Offer it once with: media-host --update $OUT"
    echo "Compare the SHA-256 prefix on the panel and keep power connected. See docs/installing.md."
fi
