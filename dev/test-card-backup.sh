#!/usr/bin/env bash
# Rebuild healthy and damaged cards with sd-card.sh and check that a backup on them is never lost.
#
# A card may hold the only copy of a unit's firmware, and sd-card.sh erases it. Runs without root and
# touches no device: the cards are files, and the only thing changed in the script is that check.
set -euo pipefail

DEV_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/tf790-card-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
CARD="$WORK/card.img"
FAILED=0

mkdir "$WORK/repo" "$WORK/bin" "$WORK/keep"
cp -r "$DEV_DIR" "$WORK/repo/dev"
# shellcheck disable=SC2016  # the variable is in the other script
sed -i 's/\[ -b "\$DEVICE" \]/[ -f "$DEVICE" ]/' "$WORK/repo/dev/sd-card.sh"
# shellcheck disable=SC2016
grep -q '\[ -f "\$DEVICE" \]' "$WORK/repo/dev/sd-card.sh" \
    || { echo "sd-card.sh has changed: cannot run it on a file" >&2; exit 1; }
# Nothing is mounted, and the script is run as root, as far as it can tell.
printf '#!/bin/sh\n' > "$WORK/bin/lsblk"
printf '#!/bin/sh\necho 0\n' > "$WORK/bin/id"
printf '#!/bin/sh\n' > "$WORK/client"
printf 'loader\n' > "$WORK/loader"
chmod +x "$WORK/bin/lsblk" "$WORK/bin/id" "$WORK/client"
head -c 12713984 /dev/urandom > "$WORK/stock-rootfs.bin"
for name in libzlink.so sdvcam "with space.so"; do
    head -c 70000 /dev/urandom > "$WORK/keep/$name"
done

number() { od -An -tu"$2" -j"$1" -N"$2" "$CARD" | tr -d ' '; }                # OFFSET BYTES
put() { printf '%b' "$2" | dd of="$CARD" bs=1 seek="$1" conv=notrunc status=none; }  # OFFSET ESCAPES

blank() { rm -f "$CARD"; truncate -s 64M "$CARD"; }
card() { # firmware keep, in the order they are written
    local item
    blank
    mformat -i "$CARD" -F -v TF790 -T 131072
    for item in "$@"; do
        case "$item" in
            firmware) mcopy -i "$CARD" "$WORK/stock-rootfs.bin" :: ;;
            keep) mcopy -s -i "$CARD" "$WORK/keep" :: ;;
            empty-keep) mmd -i "$CARD" ::keep ;;
        esac
    done
}
# The first file on a card starts at cluster 3. Cut it off after a few clusters, in both FATs.
cut_first_file() {
    local reserved size
    reserved=$(number 14 2)
    size=$(number 36 4)
    put $((reserved * 512 + 4 * 6)) '\0\0\0\0'
    put $(((reserved + size) * 512 + 4 * 6)) '\0\0\0\0'
}
# Point the directory at a cluster that does not exist.
lose_keep() {
    local entry
    entry=$(grep -abo -m1 'KEEP       ' "$CARD" | head -1 | cut -d: -f1)
    put $((entry + 20)) '\377\017'
    put $((entry + 26)) '\360\377'
}

# NAME erased|untouched "WHAT MUST BE SAVED" [OPTIONS...]
check() {
    local name=$1 outcome=$2 saved=$3 before after actual="" item problem=""
    shift 3
    [ "${KEEP_BACKUPS:-0}" = 1 ] || rm -rf "$WORK/backups"
    before=$(md5sum < "$CARD")
    PATH="$WORK/bin:$PATH" bash "$WORK/repo/dev/sd-card.sh" --device "$CARD" --force-device --size 64 \
        --client "$WORK/client" --loader "$WORK/loader" --unpaired --backup-dir "$WORK/backups" "$@" \
        > "$WORK/log" 2>&1 || true
    after=$(md5sum < "$CARD")
    if [ "$before" = "$after" ]; then
        [ "$outcome" = untouched ] || problem="the card was not rebuilt"
    else
        [ "$outcome" = erased ] || problem="THE CARD WAS ERASED"
    fi
    for item in "$WORK"/backups/*/; do
        cmp -s "$WORK/stock-rootfs.bin" "$item/stock-rootfs.bin" && actual+="firmware "
        cmp -s "$WORK/stock-rootfs.bin" "$item/stock-rootfs.unchecked" && actual+="unchecked "
        diff -r "$WORK/keep" "$item/keep" >/dev/null 2>&1 && actual+="keep "
    done
    [ "${actual% }" = "$saved" ] || problem+="${problem:+; }saved '${actual% }' instead of '$saved'"
    if [ -n "$problem" ]; then
        echo "FAILED  $name: $problem"
        sed 's/^/        /' "$WORK/log"
        FAILED=1
    else
        echo "ok      $name"
    fi
}

blank;                               check "new card" erased ""
card;                                check "own card without a backup" erased ""
card empty-keep;                     check "empty keep directory" erased ""
card firmware;                       check "firmware" erased "firmware"
card keep;                           check "libraries" erased "keep"
card firmware keep;                  check "firmware and libraries" erased "firmware keep"
card firmware keep; cut_first_file;  check "damaged firmware" untouched ""
                                     check "damaged firmware, discarded" erased "keep" --discard-backup
card firmware keep; lose_keep;       check "damaged libraries" untouched ""
                                     check "damaged libraries, discarded" erased "firmware" --discard-backup
card firmware keep; put 11 '\0\0\0'; check "damaged boot sector" untouched ""
                                     check "damaged boot sector, discarded" erased "" --discard-backup
card firmware;                       check "saved before" erased "firmware"
card firmware;                       rm "$WORK"/backups/*/stock-rootfs.bin
                                     KEEP_BACKUPS=1 check "saved before, but taken out since" erased "firmware"
card; mcopy -i "$CARD" "$WORK/stock-rootfs.bin" ::stock-rootfs.unchecked
                                     check "unchecked firmware" erased "unchecked"
# A PC disk without room: mcopy says that all is well, but the copy is short.
card firmware
# shellcheck disable=SC2016  # for the generated script
printf '#!/bin/sh\n%s "$@" || exit\nfor last; do :; done\n[ ! -f "$last" ] || truncate -s 1000 "$last"\n' \
    "$(command -v mcopy)" > "$WORK/bin/mcopy"
chmod +x "$WORK/bin/mcopy"
check "PC disk full" untouched ""

exit "$FAILED"
