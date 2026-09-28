#!/usr/bin/env bash
# Build the SD-card payload that runs this client on a unit that still has vendor firmware.
#
# The card is a FAT32 superfloppy (no partition table): the vendor's S01app mounts the whole
# device and executes /mnt/extsd/debug1 as root at boot, and /mnt/extsd/sdvcam *instead of* the
# vendor UI. Nothing here touches flash unless --firmware is given, which puts a rootfs image on
# the card for the device to write itself.
#
# Needs mtools and curl (both come from `nix develop`, or `nix run .#sd-card`).
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd -- "$SCRIPT_DIR/.." && pwd)
DEFAULT_CLIENT="$REPO/target/armv7-unknown-linux-musleabihf/release/tf790-media-controller"

# The stock musl loader is too old for a binary built today (`getrandom`), so the client is
# executed through a loader shipped beside it. Alpine's is MIT-licensed.
ALPINE_VERSION=3.24.2
LOADER_URL="https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/armv7/alpine-minirootfs-${ALPINE_VERSION}-armv7.tar.gz"
LOADER_PATH_IN_TARBALL=./lib/ld-musl-armhf.so.1
CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/tf790"
LOADER_CACHE="$CACHE_DIR/ld-musl-armhf.so.1"

# mtd2: 0x00324000-0x00f44000. A rootfs image has to be exactly this size.
ROOTFS_CAPACITY=12713984
ROOTFS_CAPACITY_KB=12416

SIZE_MB=128
IMAGE=""
DEVICE=""
CLIENT="$DEFAULT_CLIENT"
LOADER=""
FIRMWARE=""
HOST_CONFIG=""
TOKEN=""
CERT=""
USB_HOST="quic://192.168.77.2:8765"
WIFI_HOST=""
TRANSPORT="usb"

die() { echo "sd-card: $*" >&2; exit 1; }

usage() {
    cat <<'EOF'
usage: sd-card.sh (--image FILE | --device /dev/sdX) [options]

  --image FILE        build a card image at FILE (no root needed)
  --device DEV        build the image, then write it to DEV (needs root; it is erased)
  --size MB           card size when building an image (default 128; the card also keeps a
                      12.4 MB backup of your firmware)
  --client PATH       ARM client binary (default: the release build)
  --loader PATH       musl loader to ship (default: cached, else downloaded from Alpine)
  --firmware FILE     full-size mtd2 rootfs image: the device writes it on boot, then reboots
  --host-config DIR   where the media host keeps its token and certificate
                      (default: ~/.config/tf790). Its token and certificate fingerprint are put
                      on the card, so the panel can authenticate to it.
  --token TOKEN       media host token            (default: none, the UI starts unpaired)
  --cert SHA256       host certificate fingerprint (64 hex characters)
  --usb-host URL      media host over the USB link (default quic://192.168.77.2:8765)
  --wifi-host URL     media host over the LAN      (default: none)
  --transport usb|wifi  which endpoint to start with (default usb)

On the first boot the card also backs up the stock firmware and the licensed projection
libraries onto itself, so the unit can always be put back.

The card always gets debug1 (the USB link), sdvcam (the launcher), client, loader and
client.env — short names, because FAT 8.3 is what the vendor's own hooks use. Without
--firmware the unit boots into the client and nothing is written to flash.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --image)     IMAGE=${2:?}; shift 2 ;;
        --device)    DEVICE=${2:?}; shift 2 ;;
        --size)      SIZE_MB=${2:?}; shift 2 ;;
        --client)    CLIENT=${2:?}; shift 2 ;;
        --loader)    LOADER=${2:?}; shift 2 ;;
        --firmware)  FIRMWARE=${2:?}; shift 2 ;;
        --host-config) HOST_CONFIG=${2:?}; shift 2 ;;
        --token)     TOKEN=${2:?}; shift 2 ;;
        --cert)      CERT=${2:?}; shift 2 ;;
        --usb-host)  USB_HOST=${2:?}; shift 2 ;;
        --wifi-host) WIFI_HOST=${2:?}; shift 2 ;;
        --transport) TRANSPORT=${2:?}; shift 2 ;;
        -h|--help)   usage; exit 0 ;;
        *)           die "unknown argument: $1 (try --help)" ;;
    esac
done

[ -n "$IMAGE" ] || [ -n "$DEVICE" ] || die "pass --image or --device (try --help)"
[ -z "$IMAGE" ] || [ -z "$DEVICE" ] || die "pass either --image or --device, not both"

for tool in mformat mcopy mdir curl tar dd; do
    command -v "$tool" >/dev/null || die "missing tool: $tool (use nix develop, or nix run .#sd-card)"
done

# The media host is the thing that owns the token and the certificate, so read them from it unless
# the caller is giving those values by hand. The fingerprint is derived here: which certificate a
# client pins is the client's business, not the host's.
if [ -z "$HOST_CONFIG" ]; then
    candidate="${XDG_CONFIG_HOME:-$HOME/.config}/tf790"
    [ -d "$candidate" ] && HOST_CONFIG="$candidate"
fi
if [ -z "$TOKEN" ] && [ -n "$HOST_CONFIG" ] && [ -f "$HOST_CONFIG/token" ]; then
    TOKEN=$(tr -d '\n' < "$HOST_CONFIG/token")
fi
if [ -z "$CERT" ] && [ -n "$HOST_CONFIG" ] && [ -f "$HOST_CONFIG/cert.pem" ]; then
    command -v openssl >/dev/null || die "openssl is needed to read the host's certificate"
    CERT=$(openssl x509 -in "$HOST_CONFIG/cert.pem" -outform DER | sha256sum | cut -d' ' -f1)
fi
[ -z "$TOKEN" ] || [ -n "$HOST_CONFIG" ] || true

[ -f "$CLIENT" ] || die "client not found: $CLIENT (build it with nix run .#build-arm)"
[ -x "$CLIENT" ] || die "client is not executable: $CLIENT"

if [ -n "$CERT" ] && [ "${#CERT}" -ne 64 ]; then
    die "--cert must be the 64-character SHA-256 of the host certificate's DER bytes"
fi

if [ -n "$FIRMWARE" ]; then
    [ -f "$FIRMWARE" ] || die "firmware image not found: $FIRMWARE"
    actual=$(wc -c < "$FIRMWARE")
    [ "$actual" = "$ROOTFS_CAPACITY" ] \
        || die "firmware image is $actual bytes; a full mtd2 image is $ROOTFS_CAPACITY"
fi

# ------------------------------------------------------------------ the loader
if [ -z "$LOADER" ]; then
    LOADER="$LOADER_CACHE"
    if [ ! -f "$LOADER" ]; then
        echo "== fetching the Alpine musl loader ($ALPINE_VERSION)"
        mkdir -p "$CACHE_DIR"
        curl -sSL "$LOADER_URL" | tar -xzO "$LOADER_PATH_IN_TARBALL" > "$LOADER.part"
        [ -s "$LOADER.part" ] || die "the loader was not found in $LOADER_URL"
        mv "$LOADER.part" "$LOADER"
    fi
fi
[ -f "$LOADER" ] || die "loader not found: $LOADER"

# ------------------------------------------------------------------ the card image
if [ -n "$DEVICE" ]; then
    IMAGE=$(mktemp "${TMPDIR:-/tmp}/tf790-card.XXXXXX.img")
    trap 'rm -f "$IMAGE"' EXIT
    # The image is written with dd, so the card only has to be at least this big. It is kept
    # small on purpose: the payload is ~22 MB and there is no reason to build a whole card image.
    device_mb=$(( $(blockdev --getsize64 "$DEVICE" 2>/dev/null || echo 0) / 1048576 ))
    [ "$device_mb" -ge "$SIZE_MB" ] || die "$DEVICE is ${device_mb} MB, smaller than --size $SIZE_MB MB"
fi

echo "== building a ${SIZE_MB} MB FAT32 superfloppy at $IMAGE"
rm -f "$IMAGE"
dd if=/dev/zero of="$IMAGE" bs=1M count="$SIZE_MB" status=none
# mformat writes the filesystem at sector 0 — a superfloppy, which is what S01app mounts.
mformat -i "$IMAGE" -F -v TF790 -T $((SIZE_MB * 2048))

# ------------------------------------------------------------------ payload
WORK=$(mktemp -d "${TMPDIR:-/tmp}/tf790-card.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

# The link: device mode, complete the vendor's empty gadget, address usb0. Never blocks, so the
# rest of the boot continues. With --firmware it first writes the rootfs and reboots.
{
    echo '#!/bin/sh'
    echo '# Runs as root at boot from the SD card. Logs to /mnt/extsd/debug1.log.'
    echo 'exec >>/mnt/extsd/debug1.log 2>&1'
    # shellcheck disable=SC2016  # $(cat …) is for the generated script, not for this one
    echo 'echo "=== debug1 $(cat /proc/uptime) ==="'
    echo
    if [ -n "$FIRMWARE" ]; then
        cat <<EOF
IMG=/mnt/extsd/newroot.img
if [ -f "\$IMG" ]; then
    echo "writing \$IMG to mtd2"
    # The vendor's own writer erases, writes, then reads back and compares with retries.
    if [ -x /usr/bin/lt_image.sh ]; then
        /usr/bin/lt_image.sh rootfs "\$IMG" $ROOTFS_CAPACITY_KB || { echo "FLASH FAILED - not rebooting"; exit 1; }
    else
        dd if="\$IMG" of=/dev/mtdblock2 bs=1024 || { echo "FLASH FAILED - not rebooting"; exit 1; }
        sync
    fi
    echo "flash done, rebooting"
    reboot
    exit 0
fi

EOF
    fi
    # Back up the things that are hard or impossible to get back, onto the card, on the first
    # boot — before anything in this project has changed the unit.
    cat <<'EOF'
if [ ! -f /mnt/extsd/stock-rootfs.bin ]; then
    echo "backing up the stock rootfs (12.4 MB)"
    dd if=/dev/mtdblock2 of=/mnt/extsd/stock-rootfs.bin bs=1024
fi

# The licensed projection libraries are not in any firmware download, and losing them is silent:
# the unit still boots, it just never projects a phone again.
if [ ! -d /mnt/extsd/keep ]; then
    echo "backing up the projection libraries"
    mkdir -p /mnt/extsd/keep
    for f in /usr/lib/eyesee-mpp/libzlink.so /usr/lib/eyesee-mpp/libzlink-main.so \
             /usr/lib/eyesee-mpp/libzjcarlife.so /usr/lib/eyesee-mpp/libzjAirPlay.so \
             /usr/lib/eyesee-mpp/libzbt-main.so /usr/lib/eyesee-mpp/libAudioStream.so \
             /usr/lib/eyesee-mpp/libAirPlaySupport.so /usr/lib/eyesee-mpp/libAirPlay.so \
             /usr/bin/sdvcam /usr/bin/gocsdk /usr/bin/mdnsd \
             /usr/sbin/wpa_supplicant /usr/sbin/hostapd /usr/sbin/udhcpd; do
        [ -f "$f" ] && cp "$f" /mnt/extsd/keep/
    done
fi

EOF
    cat <<'EOF'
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
echo "link up: $(ip -4 addr show usb0 2>/dev/null | grep inet)"
EOF
} > "$WORK/debug1"

# The launcher: S01app runs this instead of the vendor UI.
cat > "$WORK/sdvcam" <<'EOF'
#!/bin/sh
# Replaces the vendor UI. Runs the media client from the card.
export LD_LIBRARY_PATH=/usr/lib/eyesee-mpp:/usr/lib:/lib
# Sourcing does NOT export; the client reads its settings from the environment.
if [ -r /mnt/extsd/client.env ]; then
    set -a
    . /mnt/extsd/client.env
    set +a
fi
exec /mnt/extsd/loader /mnt/extsd/client --watch-fbdev
EOF

cat > "$WORK/client.env" <<EOF
# Panel client settings, written by dev/sd-card.sh.
TF790_USB_HOST=$USB_HOST
EOF
[ -z "$WIFI_HOST" ] || echo "TF790_WIFI_HOST=$WIFI_HOST" >> "$WORK/client.env"
cat >> "$WORK/client.env" <<EOF
TF790_TRANSPORT=$TRANSPORT
TF790_HOST=$USB_HOST
EOF
if [ -n "$TOKEN" ]; then
    echo "TF790_TOKEN=$TOKEN" >> "$WORK/client.env"
else
    echo "# TF790_TOKEN=            # start the media host, or set this by hand" >> "$WORK/client.env"
fi
if [ -n "$CERT" ]; then
    echo "TF790_QUIC_CERT_SHA256=$CERT" >> "$WORK/client.env"
else
    echo "# TF790_QUIC_CERT_SHA256= # the fingerprint the media host's certificate has" >> "$WORK/client.env"
fi

for f in debug1 sdvcam; do chmod 755 "$WORK/$f"; done
chmod 644 "$WORK/client.env"

mcopy -i "$IMAGE" -o "$WORK/debug1"     ::debug1
mcopy -i "$IMAGE" -o "$WORK/sdvcam"     ::sdvcam
mcopy -i "$IMAGE" -o "$WORK/client.env" ::client.env
mcopy -i "$IMAGE" -o "$CLIENT"          ::client
mcopy -i "$IMAGE" -o "$LOADER"          ::loader
if [ -n "$FIRMWARE" ]; then
    echo "== copying the rootfs image (this is the slow part)"
    mcopy -i "$IMAGE" -o "$FIRMWARE"    ::newroot.img
fi

echo
echo "== card contents"
mdir -i "$IMAGE" ::

if [ -n "$DEVICE" ]; then
    [ "$(id -u)" = 0 ] || die "writing $DEVICE needs root (sudo --preserve-env=PATH $0 ...)"
    echo
    echo "== writing $DEVICE — this erases it"
    dd if="$IMAGE" of="$DEVICE" bs=4M conv=fsync status=progress
    sync
    echo "== done"
else
    echo
    echo "== image ready: $IMAGE"
    echo "   write it with:  sudo dd if=$IMAGE of=/dev/sdX bs=4M conv=fsync"
fi
