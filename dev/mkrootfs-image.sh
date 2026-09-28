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
LOADER_CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/tf790/ld-musl-armhf.so.1"

# mtd2: 0x00324000-0x00f44000, and the device's writer expects a full-size image.
CAPACITY=12713984
CAPACITY_KB=12416

STOCK=""
OUT=""
CLIENT="$DEFAULT_CLIENT"
LOADER=""
ENV_FILE=""
DROP_VENDOR_UI=0

die() { echo "mkrootfs-image: $*" >&2; exit 1; }

usage() {
    cat <<'EOF'
usage: mkrootfs-image.sh --stock STOCK-ROOTFS.bin --out NEW.mtd2.img [options]

  --stock FILE     mtd2 dump from your own unit:  dd if=/dev/mtdblock2 of=stock.bin bs=1024
  --out FILE       full-size mtd2 image to write back
  --client PATH    ARM client binary (default: the release build)
  --loader PATH    musl loader to ship (default: the one dev/sd-card.sh cached)
  --env FILE       settings file to install as /etc/tf790.env (mode 600)
  --drop-vendor-ui also remove the recorder UI and the projection libraries — exactly what the
                   vendor's own upgrade payload omits. Frees ~5 MB, loses phone projection.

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
        --drop-vendor-ui) DROP_VENDOR_UI=1; shift ;;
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

# A squashfs starts with "hsqs"; anything else is not a rootfs dump.
magic=$(dd if="$STOCK" bs=4 count=1 status=none | tr -d '\0')
[ "$magic" = "hsqs" ] || die "$STOCK is not a squashfs image (is that really an mtd2 dump?)"

if [ -z "$LOADER" ]; then
    LOADER="$LOADER_CACHE"
    [ -f "$LOADER" ] || die "no loader cached; run nix run .#sd-card once, or pass --loader"
fi
[ -f "$LOADER" ] || die "loader not found: $LOADER"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/tf790-rootfs.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
ROOT="$WORK/root"

echo "== extracting $STOCK"
# The device nodes in the image cannot be created without root; that warning is expected and
# the rest of the extraction is complete.
unsquashfs -no-progress -ignore-errors -no-exit-code -d "$ROOT" "$STOCK" 2>&1 \
    | grep -v 'could not create character device' || true

[ -e "$ROOT/usr/lib/eyesee-mpp/libhwdisplay.so" ] \
    || echo "warning: libhwdisplay.so is missing — the client needs it for the display layer" >&2

if [ "$DROP_VENDOR_UI" = 1 ]; then
    echo "== dropping the recorder UI and the projection libraries (as the vendor's OTA does)"
    rm -f "$ROOT/usr/bin/sdvcam" "$ROOT/usr/bin/gocsdk" "$ROOT/usr/bin/mdnsd" \
          "$ROOT/usr/sbin/wpa_supplicant" "$ROOT/usr/sbin/hostapd" "$ROOT/usr/sbin/udhcpd"
    rm -f "$ROOT"/usr/lib/eyesee-mpp/libzlink.so "$ROOT"/usr/lib/eyesee-mpp/libzlink-main.so \
          "$ROOT"/usr/lib/eyesee-mpp/libzjcarlife.so "$ROOT"/usr/lib/eyesee-mpp/libzjAirPlay.so \
          "$ROOT"/usr/lib/eyesee-mpp/libzbt-main.so "$ROOT"/usr/lib/eyesee-mpp/libAudioStream.so \
          "$ROOT"/usr/lib/eyesee-mpp/libAirPlaySupport.so "$ROOT"/usr/lib/eyesee-mpp/libAirPlay.so
fi

echo "== installing the client"
mkdir -p "$ROOT/usr/lib/tf790" "$ROOT/etc"
cp "$CLIENT" "$ROOT/usr/bin/tf790-media-client"
cp "$LOADER" "$ROOT/usr/lib/tf790/ld-musl-armhf.so.1"
if [ -n "$ENV_FILE" ]; then
    cp "$ENV_FILE" "$ROOT/etc/tf790.env"
    chmod 600 "$ROOT/etc/tf790.env"
fi

# sdvcam is the vendor's own hook point for "your app is the UI", so it is where the client goes.
# It owns the display layer itself, so no vendor layer-init is run.
cat > "$ROOT/usr/bin/sdvcam" <<'EOF'
#!/bin/sh
# Replaced by mkrootfs-image.sh: starts the media client instead of the vendor UI.
export LD_LIBRARY_PATH=/usr/lib/eyesee-mpp:/usr/lib:/lib
# Sourcing does NOT export; the client reads its settings from the environment.
if [ -r /etc/tf790.env ]; then
    set -a
    . /etc/tf790.env
    set +a
fi
exec /usr/lib/tf790/ld-musl-armhf.so.1 /usr/bin/tf790-media-client --watch-fbdev
EOF
chmod 755 "$ROOT/usr/bin/sdvcam"

echo "== packing"
mksquashfs "$ROOT" "$WORK/rootfs.squashfs" -noappend -all-root -comp xz -b 262144 >/dev/null

size=$(wc -c < "$WORK/rootfs.squashfs")
if [ "$size" -gt "$CAPACITY" ]; then
    cat >&2 <<EOF
mkrootfs-image: the image is $size bytes but the partition holds $CAPACITY.
The vendor tree plus this client does not fit. Either drop the recorder UI and the projection
libraries (--drop-vendor-ui), or install from the SD card instead (dev/sd-card.sh), which needs
no space in flash at all.
EOF
    exit 1
fi

echo "== padding to the partition size"
cp "$WORK/rootfs.squashfs" "$OUT"
head -c $((CAPACITY - size)) /dev/zero | tr '\0' '\377' >> "$OUT"
[ "$(wc -c < "$OUT")" = "$CAPACITY" ] || die "padding produced $(wc -c < "$OUT") bytes, expected $CAPACITY"

echo
echo "image:    $OUT"
echo "size:     $(wc -c < "$OUT") bytes (squashfs $size of $CAPACITY)"
echo "sha256:   $(sha256sum "$OUT" | cut -d' ' -f1)"
echo
echo "Write it with:  nix run .#sd-card -- --device /dev/sdX --firmware $OUT"
echo "The card flashes mtd2 with the vendor's own writer on boot, then reboots. Keep a copy of"
echo "your stock image:  dd if=/dev/mtdblock2 of=stock.bin bs=1024  ($CAPACITY_KB KB)"
