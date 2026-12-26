#!/usr/bin/env bash
# Build the SD-card payload that runs this client on a unit that still has vendor firmware.
#
# The card is a FAT32 superfloppy (no partition table): the vendor's S01app mounts the whole
# device and executes /mnt/extsd/debug1 as root at boot, and /mnt/extsd/sdvcam *instead of* the
# vendor UI. The launcher can save settings in the overlay. Only --firmware puts a rootfs
# image on the card for the device to write itself.
#
# Needs mtools and curl (both come from `nix develop`, or `nix run .#sd-card`).
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd -- "$SCRIPT_DIR/.." && pwd)
DEFAULT_CLIENT="$REPO/target/armv7-unknown-linux-musleabihf/release/tf790-media-controller"

# mtd2: 0x00324000-0x00f44000. A rootfs image has to be exactly this size.
ROOTFS_CAPACITY=12713984
ROOTFS_CAPACITY_KB=12416

SIZE_MB=128
SIZE_GIVEN=0
IMAGE=""
DEVICE=""
CLIENT="$DEFAULT_CLIENT"
LOADER=""
FIRMWARE=""
HOST_CONFIG=""
DEFAULT_HOST_CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/tf790"
HOST_CONFIG_GIVEN=0
BACKUP_DIR=""
DISCARD_BACKUP=0
FORCE_DEVICE=0
UNPAIRED=0
TOKEN=""
CERT=""
USB_HOST="quic://192.168.77.2:8765"
WIFI_HOST=""
WIFI_FILE=""
FONTS=()
TRANSPORT="usb"

die() { echo "sd-card: $*" >&2; exit 1; }
# shellcheck source=dev/fonts.sh
. "$SCRIPT_DIR/fonts.sh"
# shellcheck source=dev/loader.sh
. "$SCRIPT_DIR/loader.sh"

# The client only accepts quic://HOST:PORT, and a panel is a poor place to find out about a typo.
# These values also end up in a file the unit sources as root.
ENDPOINT_PATTERN='^quic://[][[:alnum:]._:-]+:[0-9]+$'
check_endpoint() {
    [[ "$2" =~ $ENDPOINT_PATTERN ]] || die "$1 must look like quic://HOST:PORT, not: $2"
}

usage() {
    cat <<'EOF'
usage: sd-card.sh (--image FILE | --device /dev/sdX) [options]

  --image FILE        build a card image at FILE (no root needed)
  --device DEV        format DEV in place (needs root; it is erased, but a firmware backup on it is
                      copied to this PC first)
  --backup-dir DIR    where that copy goes (default: ~/.local/share/tf790/backups)
  --discard-backup    erase the card even if the backup on it cannot be read or copied
  --size MB           filesystem size for --image (default 128; a card is formatted to its full
                      size). The card also keeps a 12.4 MB backup of your firmware
  --client PATH       ARM client binary (default: the release build)
  --loader PATH       musl loader to ship (default: cached, else downloaded from Alpine)
  --firmware FILE     full-size mtd2 rootfs image: the device writes it on boot, then reboots
  --host-config DIR   where the media host keeps its token and certificate
                      (default: ~/.config/tf790). Its token and certificate fingerprint are put
                      on the card, so the panel can authenticate to it.
  --force-device      allow a device that is not removable (a loop device, a disk image on a USB
                      enclosure). Formatting the wrong disk cannot be undone, so this is refused
                      by default.
  --unpaired          build a card with no credentials, for a panel that should show DISCONNECTED
                      (without this, a missing token stops the build: a card that cannot connect
                      looks exactly like a working one)
  --token TOKEN       media host token            (default: none, the UI starts unpaired)
  --cert SHA256       host certificate fingerprint (64 hex characters)
  --usb-host URL      media host over the USB link (default quic://192.168.77.2:8765)
  --wifi-host URL     media host over the LAN (default: this PC's LAN address when --wifi is
                      used, otherwise keep the unit's saved endpoint)
  --wifi FILE         put Wi-Fi credentials on the card as wifi.txt, so the panel joins that
                      network and remembers it: ssid=NAME and psk=PASSWORD, one per line. Also
                      records this PC's LAN address as the panel's Wi-Fi endpoint
  --transport usb|wifi  which endpoint to try first (default usb); the panel moves to the other one
                      by itself when this one does not answer
  --font FILE         font for titles the panel cannot show otherwise, such as Japanese or Arabic
                      (.ttf, .otf or .ttc; may be repeated)

On the first boot the card backs up the currently installed firmware and the licensed
projection libraries. On a previously flashed unit, that is NOT the stock firmware.

The card always gets debug1 (the USB link), sdvcam (the launcher), client, loader,
client.env and wifi.sh (Wi-Fi setup). These names follow the vendor's FAT 8.3 convention.
The unit remembers the network in wifi.txt (ssid=NAME, psk=PASSWORD). Without
--firmware the client runs from the card; settings can persist in the overlay, but
the vendor root filesystem is not replaced.
EOF
}

ORIGINAL_ARGS=("$@")

while [ $# -gt 0 ]; do
    case "$1" in
        --image)     IMAGE=${2:?}; shift 2 ;;
        --device)    DEVICE=${2:?}; shift 2 ;;
        --size)      SIZE_MB=${2:?}; SIZE_GIVEN=1; shift 2 ;;
        --client)    CLIENT=${2:?}; shift 2 ;;
        --loader)    LOADER=${2:?}; shift 2 ;;
        --firmware)  FIRMWARE=${2:?}; shift 2 ;;
        --host-config) HOST_CONFIG=${2:?}; HOST_CONFIG_GIVEN=1; shift 2 ;;
        --backup-dir) BACKUP_DIR=${2:?}; shift 2 ;;
        --discard-backup) DISCARD_BACKUP=1; shift ;;
        --force-device) FORCE_DEVICE=1; shift ;;
        --unpaired)  UNPAIRED=1; shift ;;
        --token)     TOKEN=${2:?}; shift 2 ;;
        --cert)      CERT=${2:?}; shift 2 ;;
        --usb-host)  USB_HOST=${2:?}; shift 2 ;;
        --wifi-host) WIFI_HOST=${2:?}; shift 2 ;;
        --wifi)      WIFI_FILE=${2:?}; shift 2 ;;
        --font)      FONTS+=("${2:?}"); shift 2 ;;
        --transport) TRANSPORT=${2:?}; shift 2 ;;
        -h|--help)   usage; exit 0 ;;
        *)           die "unknown argument: $1 (try --help)" ;;
    esac
done

[ -n "$IMAGE" ] || [ -n "$DEVICE" ] || die "pass --image or --device (try --help)"
[ -z "$IMAGE" ] || [ -z "$DEVICE" ] || die "pass either --image or --device, not both"
case "$TRANSPORT" in
    usb|wifi) ;;
    *) die "--transport must be usb or wifi, not: $TRANSPORT" ;;
esac
check_fonts "${FONTS[@]}"
if [ -n "$WIFI_FILE" ]; then
    [ -f "$WIFI_FILE" ] || die "wifi file not found: $WIFI_FILE"
    # Windows may put a byte order mark in front of the first line, which the unit skips too.
    sed '1s/^\xef\xbb\xbf//' "$WIFI_FILE" | grep -q '^ssid=[^[:cntrl:]]' || die "$WIFI_FILE has no ssid=NAME line (see --help)"
    # wpa_supplicant rejects the whole configuration over a passphrase WPA does not allow.
    psk=$(sed '1s/^\xef\xbb\xbf//' "$WIFI_FILE" | tr -d '\r' | sed -n '/^psk=/{s/^psk=//p;q;}')
    if [ -n "$psk" ] && [[ ! "$psk" =~ ^([[:print:]]{8,63}|[[:xdigit:]]{64})$ ]]; then
        die "the psk in $WIFI_FILE must be 8 to 63 characters, or 64 hex digits (empty for an open network)"
    fi
fi

# Default to the address this machine would use to reach the network the panel is joining. --wifi-host
# overrides it, and may be a name, which keeps working when the address changes.
if [ -n "$WIFI_FILE" ] && [ -z "$WIFI_HOST" ]; then
    lan_ip=$(ip route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p') || lan_ip=""
    if [ -n "$lan_ip" ]; then
        WIFI_HOST="quic://$lan_ip:8765"
        echo "== Wi-Fi endpoint: $WIFI_HOST (this PC's LAN address; --wifi-host overrides it)"
    else
        echo "== note: could not work out this PC's LAN address, so the panel's Wi-Fi endpoint" >&2
        echo "   stays unset; pass --wifi-host quic://<this-pc>:8765 to set it" >&2
    fi
fi

check_endpoint --usb-host "$USB_HOST"
[ -z "$WIFI_HOST" ] || check_endpoint --wifi-host "$WIFI_HOST"
[ "$TRANSPORT" != wifi ] || [ -n "$WIFI_HOST" ] \
    || die "--transport wifi needs an endpoint: pass --wifi-host quic://<this-pc>:8765, or --wifi FILE"

# ------------------------------------------------------------------ the loader
if [ -z "$LOADER" ]; then
    fetch_loader
    LOADER="$LOADER_CACHE"
fi
[ -f "$LOADER" ] || die "loader not found: $LOADER"

# The media host keeps its credentials in the home directory of the user who started it, and sudo
# resets HOME, so resolve that directory as that user and pass it to the privileged run.
# It is passed whether or not it exists, so the message about missing credentials names the
# directory that user would actually have, not root's.
if [ "$HOST_CONFIG_GIVEN" = 0 ]; then
    HOST_CONFIG="$DEFAULT_HOST_CONFIG"
fi

# A card is formatted in place rather than through an image: the payload is about 22 MB, so a
# card-sized image would only mean writing tens of gigabytes of zeros to a temporary file first.
if [ -n "$DEVICE" ]; then
    [ -b "$DEVICE" ] || die "$DEVICE is not a block device (check lsblk)"

    # This erases a device, so check what it is before asking for the rights to do it. Partitions
    # carry no removable flag of their own; the disk above them does.
    node=$(basename "$(readlink -f "$DEVICE")")
    disk=/sys/class/block/$node
    # The unit mounts the whole card, so a filesystem inside a partition would never be found.
    if [ -e "$disk/partition" ]; then
        whole=$(basename "$(dirname "$(readlink -f "$disk")")")
        die "$DEVICE is a partition, and the unit only reads whole cards: use /dev/$whole (this erases all of it)"
    fi
    [ -f "$disk/removable" ] || disk=$(dirname "$(readlink -f "$disk")")
    if [ "$FORCE_DEVICE" = 0 ] && [ "$(cat "$disk/removable" 2>/dev/null)" != 1 ]; then
        die "$DEVICE is not removable (${disk##*/}). Pass --force-device if that is deliberate"
    fi
    # Formatting a device that is in use corrupts whatever is on it, so refuse unless nothing on
    # it is mounted. lsblk reports the device and its partitions; an unmounted device is blank.
    command -v lsblk >/dev/null || die "lsblk is needed to check that $DEVICE is not in use"
    mounts=$(lsblk -nro MOUNTPOINT "$DEVICE" | tr -d ' ' | tr '\n' ' ')
    [ -z "${mounts// /}" ] || die "$DEVICE is in use, mounted at ${mounts% }: unmount it first"
    if [ "$(id -u)" != 0 ]; then
        command -v sudo >/dev/null || die "formatting $DEVICE needs root, and sudo is not installed"
        echo "== $DEVICE needs root to format; re-running under sudo"
        escalated=("${ORIGINAL_ARGS[@]}" --loader "$LOADER")
        [ "$HOST_CONFIG_GIVEN" = 1 ] || escalated+=(--host-config "$HOST_CONFIG")
        # Made here, so that it belongs to this user and is not looked for in root's home.
        BACKUP_DIR=${BACKUP_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/tf790/backups}
        mkdir -p "$BACKUP_DIR" || die "cannot create $BACKUP_DIR"
        escalated+=(--backup-dir "$BACKUP_DIR")
        exec sudo --preserve-env=PATH,XDG_CACHE_HOME "${BASH_SOURCE[0]}" "${escalated[@]}"
    fi
    if [ "$SIZE_GIVEN" = 0 ]; then
        # From sysfs, which needs no privileges: `blockdev` on a device node answers "permission
        # denied" to a plain user, which reads like a zero-sized card.
        name=$(basename "$(readlink -f "$DEVICE")")
        sectors=$(cat "/sys/class/block/$name/size" 2>/dev/null) || sectors=""
        [ -n "$sectors" ] || die "cannot read the size of $DEVICE"
        SIZE_MB=$((sectors / 2048))
    fi
    [ "$SIZE_MB" -ge 64 ] || die "$DEVICE reports ${SIZE_MB} MB and the payload needs 64 MB or more. Is the card in the reader?"
fi

for tool in mformat mcopy mmd mdir mtype cmp curl tar dd; do
    command -v "$tool" >/dev/null || die "missing tool: $tool (use nix develop, or nix run .#sd-card)"
done

# The media host owns the token and the certificate, so read them from it unless the caller is
# giving those values by hand. The fingerprint is derived here: which certificate a client pins is
# the client's business, not the host's.
# An unpaired card may be meant for somebody else, so it must not get this PC's credentials.
[ "$UNPAIRED" = 0 ] || HOST_CONFIG=""
if [ -z "$TOKEN" ] && [ -n "$HOST_CONFIG" ] && [ -f "$HOST_CONFIG/token" ]; then
    # Without the space around it, as the host reads it.
    TOKEN=$(tr -d '\r\n' < "$HOST_CONFIG/token" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
fi
if [ -z "$CERT" ] && [ -n "$HOST_CONFIG" ] && [ -f "$HOST_CONFIG/cert.pem" ]; then
    command -v openssl >/dev/null || die "openssl is needed to read the host's certificate"
    CERT=$(openssl x509 -in "$HOST_CONFIG/cert.pem" -outform DER | sha256sum | cut -d' ' -f1)
fi

if [ -n "$TOKEN" ] && [ -n "$CERT" ]; then
    echo "== credentials: token and certificate fingerprint from ${HOST_CONFIG:-the given values}"
elif [ "$UNPAIRED" = 1 ]; then
    echo "== building an unpaired card: the panel will show DISCONNECTED"
else
    # Not a warning: a card with no credentials produces a panel that looks installed and never
    # connects, which is the hardest kind of failure to diagnose from the panel.
    die "no media host credentials in ${HOST_CONFIG:-$DEFAULT_HOST_CONFIG}. Start the host first (nix run .#media-host), or pass --unpaired for a card that shows DISCONNECTED"
fi

[ -f "$CLIENT" ] || die "client not found: $CLIENT (build it with nix run .#build-arm)"
[ -x "$CLIENT" ] || die "client is not executable: $CLIENT"

if [ -n "$CERT" ] && [[ ! "$CERT" =~ ^[[:xdigit:]]{64}$ ]]; then
    die "--cert must be the 64-character SHA-256 of the host certificate's DER bytes"
fi

if [ -n "$FIRMWARE" ]; then
    [ -f "$FIRMWARE" ] || die "firmware image not found: $FIRMWARE"
    actual=$(wc -c < "$FIRMWARE")
    [ "$actual" = "$ROOTFS_CAPACITY" ] \
        || die "firmware image is $actual bytes; a full mtd2 image is $ROOTFS_CAPACITY"
fi


# ------------------------------------------------------------------ the filesystem
TARGET="${DEVICE:-$IMAGE}"
if [ -z "$DEVICE" ]; then
    echo "== building a ${SIZE_MB} MB card image at $TARGET"
    rm -f "$TARGET"
    dd if=/dev/zero of="$TARGET" bs=1M count="$SIZE_MB" status=none
fi

# A card that has been in the unit holds the backup of its firmware and of the projection libraries,
# possibly the only one, and the unit may have been flashed since. So it leaves the card before the
# card is erased. Each different backup gets its own directory; one that is already here is not
# copied again.
#
# Copy what the listing of the card's root ($2) says is there to the directory $1. Everything that
# can be read is copied, but the result is a failure if anything could not be. debug1 calls a backup
# that it could not check stock-rootfs.unchecked.
copy_backup() {
    local file files status=0
    files=$(grep -i '^::/stock-rootfs\.\(bin\|unchecked\)' <<<"$2" | tr -d '\r') || files=""
    if grep -qi '^::/keep/' <<<"$2"; then
        files+=$'\n'$(mdir -/ -b -i "$TARGET" ::/keep | tr -d '\r') || status=1
    fi
    while read -r file; do
        case "$file" in ""|*/) continue ;; esac
        mkdir -p "$1/$(dirname "${file#::/}")" || return 1
        # mcopy reports success even when the disk it writes to is full, so compare with the card.
        if ! mcopy -n -i "$TARGET" "$file" "$1/${file#::/}" </dev/null \
            || ! mtype -i "$TARGET" "$file" </dev/null | cmp -s - "$1/${file#::/}"; then
            echo "   could not copy ${file#::/}" >&2
            status=1
        fi
    done <<<"$files"
    sync
    return "$status"
}
save_backup() {
    local part sum saved start marks listing
    if listing=$(mdir -b -i "$TARGET" ::/ 2>/dev/null); then
        grep -qi '^::/\(stock-rootfs\.\(bin\|unchecked\)\|keep/\)' <<<"$listing" || return 0
    else
        # A new card has no such filesystem, and neither has one with partitions. But a card made
        # here carries its label, and if that one cannot be read, neither can the backup on it.
        start=$(mktemp)
        dd if="$TARGET" of="$start" bs=512 count=64 status=none \
            || { rm -f "$start"; die "cannot read $TARGET; it was not erased"; }
        marks=$(grep -ac TF790 "$start") || marks=0
        rm -f "$start"
        [ "$marks" != 0 ] || return 0
        [ "$DISCARD_BACKUP" = 1 ] \
            || die "$TARGET is a card made by this script, but not all of its files can be read, so a firmware backup on it would be lost. It was not erased. Repair it (fsck.vfat), or pass --discard-backup"
        # One damaged directory is enough to get here, so there may still be something to save.
        listing=$'::/stock-rootfs.bin\n::/keep/'
    fi
    BACKUP_DIR=${BACKUP_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/tf790/backups}
    echo "== this card holds a firmware backup; copying it to $BACKUP_DIR"
    mkdir -p "$BACKUP_DIR" || die "cannot create $BACKUP_DIR; $TARGET was not erased"
    part=$(mktemp -d "$BACKUP_DIR/incomplete.XXXXXX") \
        || die "cannot write to $BACKUP_DIR; $TARGET was not erased"
    if ! copy_backup "$part" "$listing"; then
        if [ "$DISCARD_BACKUP" = 0 ]; then
            rm -rf "$part"
            die "could not copy the whole backup; $TARGET was not erased. Check that $BACKUP_DIR has room, or copy stock-rootfs.bin and keep off the card by hand. If the card is damaged and you can do without the backup, pass --discard-backup"
        fi
        find "$part" -depth -empty -delete
        if [ -d "$part" ]; then
            chmod 755 "$part"
            [ -z "${SUDO_UID:-}" ] || chown -R "$SUDO_UID:${SUDO_GID:-$SUDO_UID}" "$part"
            echo "   the backup is damaged; what could be read is in $part"
        else
            echo "   nothing of the backup could be read"
        fi
        return 0
    fi
    # An empty directory called keep is no backup.
    ! rmdir "$part" 2>/dev/null || return 0
    sum=$(cd "$part" && find . -type f -exec md5sum {} + | LC_ALL=C sort | md5sum)
    sum=${sum:0:8}
    for saved in "$BACKUP_DIR"/*-"$sum"; do
        # Not by its name alone: files may have been taken out of it since.
        diff -r "$part" "$saved" >/dev/null 2>&1 || continue
        rm -rf "$part"
        echo "   already saved as $saved"
        return 0
    done
    saved="$BACKUP_DIR/$(date +%Y-%m-%d)-$sum"
    [ ! -e "$saved" ] || saved="$BACKUP_DIR/$(date +%Y-%m-%d-%H%M%S)-$sum"
    chmod 755 "$part"
    [ -z "${SUDO_UID:-}" ] || chown -R "$SUDO_UID:${SUDO_GID:-$SUDO_UID}" "$part"
    mv "$part" "$saved" || die "could not name the backup $saved; $TARGET was not erased"
    echo "   saved as $saved"
}
[ -z "$DEVICE" ] || save_backup

# mformat writes the filesystem at sector 0, the superfloppy layout S01app mounts.
# -T is the size in 512-byte sectors.
echo "== formatting ${SIZE_MB} MB of FAT32 on $TARGET"
mformat -i "$TARGET" -F -v TF790 -T $((SIZE_MB * 2048))

# ------------------------------------------------------------------ payload
WORK=$(mktemp -d "${TMPDIR:-/tmp}/tf790-card.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
FIRMWARE_MD5=""
if [ -n "$FIRMWARE" ]; then
    FIRMWARE_MD5=$(md5sum < "$FIRMWARE")
    FIRMWARE_MD5=${FIRMWARE_MD5%% *}
fi

# Back up the current rootfs first, bring up the USB link, then (only with --firmware) write
# and verify the new rootfs. The link alone does not prove the client or flash succeeded.
{
    echo '#!/bin/sh'
    echo '# Runs as root at boot from the SD card. Logs to /mnt/extsd/debug1.log.'
    echo 'exec >>/mnt/extsd/debug1.log 2>&1'
    # shellcheck disable=SC2016  # $(cat …) is for the generated script, not for this one
    echo 'echo "=== debug1 $(cat /proc/uptime) ==="'
    echo
    # Back up the current rootfs before this card can change it. On a previously flashed unit
    # the dump is NOT stock; retain the original stock backup separately.
    cat <<'EOF'
# Is $2 really a copy of $1? Reading it back in here would only show what the kernel remembers of
# writing it, so the client compares what the card or the flash holds. 0: yes, 3: no, anything else:
# it could not be checked.
verify_copy() { /mnt/extsd/loader /mnt/extsd/client --verify-copy "$1" "$2"; }

# Each backup gets its final name only once it is complete, so one cut short by a power loss is
# taken again on the next boot instead of being mistaken for a good one. Without a good backup
# nothing is flashed, but the USB link still comes up: it is the way to find out what went wrong.
backup_ok=1
if [ ! -f /mnt/extsd/stock-rootfs.bin ] && [ -f /mnt/extsd/stock-rootfs.unchecked ]; then
    # Taking it again could replace a good backup by one of a firmware that was flashed since.
    echo "stock-rootfs.unchecked is there; copy it to a PC and delete it to take the backup again"
    backup_ok=0
elif [ ! -f /mnt/extsd/stock-rootfs.bin ]; then
    echo "backing up the current rootfs (12.4 MB)"
    if dd if=/dev/mtdblock2 of=/mnt/extsd/stock-rootfs.part bs=1024 count=12416; then
        sync
        verify_copy /dev/mtdblock2 /mnt/extsd/stock-rootfs.part
        checked=$?
    else
        checked=3
        echo "backup failed (is the card full?)"
    fi
    case "$checked" in
        0) mv /mnt/extsd/stock-rootfs.part /mnt/extsd/stock-rootfs.bin ;;
        3)
            echo "there is no good backup"
            rm -f /mnt/extsd/stock-rootfs.part
            backup_ok=0
            ;;
        *)
            # Still better than none, but not good enough to overwrite the original.
            echo "the backup could not be checked (status $checked); keeping it as stock-rootfs.unchecked"
            mv /mnt/extsd/stock-rootfs.part /mnt/extsd/stock-rootfs.unchecked
            backup_ok=0
            ;;
    esac
    sync
fi
if [ "$backup_ok" = 1 ] && [ "$(wc -c < /mnt/extsd/stock-rootfs.bin)" != 12713984 ]; then
    echo "stock-rootfs.bin has the wrong size; delete it to take the backup again"
    backup_ok=0
fi

# The licensed projection libraries are not in any firmware download, and losing them is silent:
# the unit still boots, it just never projects a phone again.
if [ ! -d /mnt/extsd/keep ]; then
    echo "backing up the projection libraries"
    mkdir -p /mnt/extsd/keep.part
    complete=1
    for f in /usr/lib/eyesee-mpp/libzlink.so /usr/lib/eyesee-mpp/libzlink-main.so \
             /usr/lib/eyesee-mpp/libzjcarlife.so /usr/lib/eyesee-mpp/libzjAirPlay.so \
             /usr/lib/eyesee-mpp/libzbt-main.so /usr/lib/eyesee-mpp/libAudioStream.so \
             /usr/lib/eyesee-mpp/libAirPlaySupport.so /usr/lib/eyesee-mpp/libAirPlay.so \
             /usr/bin/sdvcam /usr/bin/gocsdk /usr/bin/mdnsd \
             /usr/sbin/wpa_supplicant /usr/sbin/hostapd /usr/sbin/udhcpd; do
        [ -f "$f" ] || continue
        cp "$f" /mnt/extsd/keep.part/ || complete=0
    done
    sync
    if [ "$complete" = 1 ]; then
        mv /mnt/extsd/keep.part /mnt/extsd/keep
        sync
    else
        echo "projection library backup is incomplete (is the card full?); retrying on the next boot"
    fi
fi

EOF
    cat <<'EOF'
# The vendor UI sets this to usb_host for wired projection; device mode is what carries the link.
echo usb_device > /sys/devices/platform/soc/usbc0/otg_role 2>/dev/null

# configfs has to be mounted before the gadget exists, and the gadget itself is made by a single
# mkdir: configfs refuses to create a child of a directory that is not there yet, so `mkdir -p` on
# the subdirectories fails and every write below it fails with "nonexistent directory".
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
echo "gadget: role=$(cat /sys/devices/platform/soc/usbc0/otg_role 2>/dev/null) udc=$(cat "$G/UDC" 2>/dev/null) nets=$(ls /sys/class/net)"
EOF

if [ -n "$FIRMWARE" ]; then
    cat <<EOF
# The card records an explicit outcome. USB enumeration is NOT a flash-complete signal.
IMG=/mnt/extsd/newroot.img
STATUS=/mnt/extsd/flash.txt
if [ -f "\$IMG" ]; then
    flash_failed() {
        echo "FLASH FAILED - \$1; not rebooting"
        echo "FAILED: \$1" > "\$STATUS"
        sync
        exit 1
    }
    [ "\$backup_ok" = 1 ] || flash_failed "no good backup of the current rootfs"
    # It may be from an earlier start, and cards wear out.
    verify_copy /mnt/extsd/stock-rootfs.bin /mnt/extsd/stock-rootfs.bin \\
        || flash_failed "the backup on this card cannot be read"
    # The next start would complete a half-finished one with files of the new firmware.
    [ -d /mnt/extsd/keep ] || flash_failed "the projection libraries are not backed up"
    [ "\$(wc -c < "\$IMG")" = $ROOTFS_CAPACITY ] || flash_failed "wrong image size"
    # Taken on the PC when this card was built. Comparing the card only with itself would write a
    # damaged copy and then report it as verified.
    expected=$FIRMWARE_MD5
    checksum=\$(md5sum "\$IMG") || flash_failed "cannot read image"
    set -- \$checksum
    [ "\$1" = "\$expected" ] || flash_failed "the image on this card is damaged; build the card again"
    # Without this check nobody would know whether the unit still starts, so try it out first. It also
    # shows that the client on this card runs on this unit.
    verify_copy "\$IMG" "\$IMG" || flash_failed "cannot check a write on this unit; nothing was written"
    echo "WRITING: md5 \$expected" > "\$STATUS" || { echo "cannot write flash status; refusing to flash"; exit 1; }
    sync
    echo "writing \$IMG to mtd2"
    # Compare each attempt with what the flash holds, and never treat a failed write or read as good.
    verified=0
    for attempt in 1 2 3; do
        if dd if="\$IMG" of=/dev/mtdblock2 bs=1024 count=$ROOTFS_CAPACITY_KB && sync \\
            && verify_copy "\$IMG" /dev/mtdblock2; then
            verified=1
            break
        fi
        echo "attempt \$attempt: mtd2 does not hold \$IMG"
    done
    [ "\$verified" = 1 ] || flash_failed "mtd2 does not match the image"
    echo "flash verified: mtd2 matches \$IMG"
    # A card left in must not flash again on the next boot. Confirm removal before success.
    rm -f "\$IMG" && [ ! -e "\$IMG" ] || flash_failed "could not remove image from card"
    echo "VERIFIED: md5 \$expected; image removed" > "\$STATUS" || { echo "cannot record success; not rebooting"; exit 1; }
    sync
    reboot
    exit 0
fi

EOF
fi
} > "$WORK/debug1"

# The launcher: S01app runs this instead of the vendor UI.
cat > "$WORK/sdvcam" <<'EOF'
#!/bin/sh
# Replaces the vendor UI: S01app starts this instead of /usr/bin/sdvcam, in the background.
#
# Everything below is logged to the card, because there is no console to watch and a client that
# dies without a word looks exactly like a unit that never booted.
exec >>/mnt/extsd/client.log 2>&1
echo "=== sdvcam $(cat /proc/uptime) ==="
export LD_LIBRARY_PATH=/usr/lib/eyesee-mpp:/usr/lib:/lib
# A card with no host credentials is still a way to check the install: the client runs and shows
# DISCONNECTED. These are placeholders that cannot reach anything, and client.env overrides them.
export TF790_HOST=quic://127.0.0.1:8765
export TF790_TOKEN=unpaired
empty_pin=0000000000000000000000000000000000000000000000000000000000000000
export TF790_QUIC_CERT_SHA256=$empty_pin
unset TF790_WIFI_HOST
# Keep the panel's display settings on the unit's writable partition.
mkdir -p /overlay/tf790 2>/dev/null
export TF790_BRIGHTNESS_FILE=/overlay/tf790/brightness
export TF790_CLOCK_FILE=/overlay/tf790/clock-minutes
# Titles in scripts that the client's own fonts lack: the fonts given to the builder, or else the one
# font the firmware has, which knows a little Arabic, Hebrew, Thai and Japanese.
export TF790_FONT_DIR=/mnt/extsd/fonts
[ -d "$TF790_FONT_DIR" ] || export TF790_FONT_DIR=/data/res/font
# Sourcing does NOT export; the client reads its settings from the environment.
if [ -r /mnt/extsd/client.env ]; then
    set -a
    . /mnt/extsd/client.env
    set +a
fi

# A card session must never race debug1 for the rootfs or take a pending OTA offer.
unset TF790_OTA

# Read only the endpoint from the flashed unit, never source its old settings. A card with
# its own endpoint wins. Match the builder's ENDPOINT_PATTERN and check the port range.
inherited_wifi=""
if [ -z "$TF790_WIFI_HOST" ] && [ -r /etc/tf790.env ]; then
    saved_wifi=$(grep -E '^TF790_WIFI_HOST=quic://[][[:alnum:]._:-]+:[0-9]+$' /etc/tf790.env | tail -n 1)
    port=${saved_wifi##*:}
    if [ -n "$port" ] && [ "$port" -gt 0 ] && [ "$port" -le 65535 ]; then
        inherited_wifi=$saved_wifi
        export TF790_WIFI_HOST="${saved_wifi#TF790_WIFI_HOST=}"
    fi
fi

# The card's settings are written to the unit, so a token, certificate or address change is a card
# boot rather than a reflash. In a flashed unit /overlay/upperdir shadows the image's
# /etc/tf790.env; on stock firmware nothing reads it and it is simply kept for later.
# Only a change is written, and it is renamed into place: a unit that loses power halfway through
# must not be left with half a token.
SAVED=/overlay/upperdir/etc/tf790.env
# Incomplete pairing cards must not displace the working credentials.
paired() {
    case "$TF790_TOKEN" in
        unpaired|*[[:cntrl:]]*) return 1 ;;
        *[![:space:]]*) ;;
        *) return 1 ;;
    esac
    case "$TF790_QUIC_CERT_SHA256" in "$empty_pin"|*[![:xdigit:]]*) return 1 ;; esac
    [ "${#TF790_QUIC_CERT_SHA256}" -eq 64 ]
}
# Keep the card's settings (including manual changes such as TF790_FIND_HOST=0).
# Only the validated Wi-Fi endpoint can come from the old settings.
settings() {
    card=$(cat /mnt/extsd/client.env) || return 1
    printf '%s\n' "$card"
    [ -z "$inherited_wifi" ] || printf '%s\n' "$inherited_wifi"
}
if paired && updated=$(settings) && [ "$updated" != "$(cat "$SAVED" 2>/dev/null)" ] \
    && mkdir -p /overlay/upperdir/etc 2>/dev/null; then
    if (umask 077 && printf '%s\n' "$updated" > "$SAVED.new") && sync && mv "$SAVED.new" "$SAVED"; then
        sync
        echo "settings: written to the unit"
    else
        rm -f "$SAVED.new"
        echo "settings: could not be written to the unit"
    fi
fi

# Wi-Fi, from wifi.txt on this card or from what the unit already remembers. In the background,
# because joining a network can take half a minute and the client reconnects by itself.
[ -x /mnt/extsd/wifi.sh ] && /mnt/extsd/wifi.sh /mnt/extsd &

# The display comes up as part of the boot, so the first attempt can arrive before the
# framebuffer or the touch device exists. Try a few times before giving up on the card.
uptime_s() { read -r up _ < /proc/uptime; echo "${up%.*}"; }
attempt=0
while [ "$attempt" -lt 5 ]; do
    attempt=$((attempt + 1))
    started=$(uptime_s)
    /mnt/extsd/loader /mnt/extsd/client --watch-fbdev
    status=$?
    echo "attempt $attempt: client exited with status $status"
    [ "$status" -eq 0 ] && break
    # One that ran for a minute did start, so a crash after that is not a failed attempt.
    [ $(($(uptime_s) - started)) -lt 60 ] || attempt=0
    sleep 3
done

# Never leave the panel on the boot screen: without this, a client that cannot start means a unit
# that looks bricked until the card is pulled.
echo "handing the panel back to the vendor UI"
# The vendor UI is extremely noisy on stdout, and this log is here to explain the client.
exec /usr/bin/sdvcam >/dev/null 2>&1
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
    # The unit sources this file as root, so a token given by hand has to be quoted.
    echo "TF790_TOKEN=${TOKEN@Q}" >> "$WORK/client.env"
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

mcopy -i "$TARGET" -o "$WORK/debug1"     ::debug1
mcopy -i "$TARGET" -o "$WORK/sdvcam"     ::sdvcam
mcopy -i "$TARGET" -o "$WORK/client.env" ::client.env
mcopy -i "$TARGET" -o "$SCRIPT_DIR/tf790-wifi.sh" ::wifi.sh
[ -z "$WIFI_FILE" ] || mcopy -i "$TARGET" -o "$WIFI_FILE" ::wifi.txt
mcopy -i "$TARGET" -o "$CLIENT"          ::client
mcopy -i "$TARGET" -o "$LOADER"          ::loader
if [ "${#FONTS[@]}" -gt 0 ]; then
    mmd -i "$TARGET" ::fonts
    # Numbered, because the names on this card are kept to 8.3.
    n=0
    for font in "${FONTS[@]}"; do
        n=$((n + 1))
        mcopy -i "$TARGET" -o "$font" "::fonts/$n.${font##*.}"
    done
fi
if [ -n "$FIRMWARE" ]; then
    echo "== copying the rootfs image (this is the slow part)"
    mcopy -i "$TARGET" -o "$FIRMWARE"    ::newroot.img
fi

echo
echo "== card contents"
mdir -i "$TARGET" ::

if [ -n "$DEVICE" ]; then
    sync
    echo
    echo "== done: $DEVICE is ready"
else
    echo
    echo "== image ready: $IMAGE"
    echo "   write it with:  sudo dd if=$IMAGE of=/dev/sdX bs=4M conv=fsync"
fi
