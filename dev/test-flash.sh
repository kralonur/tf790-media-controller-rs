#!/usr/bin/env bash
# Run the script that backs up and flashes a unit, taken from a real card image, against files.
#
# It writes the only root filesystem a unit has, so it must never write without a good backup, never
# call a bad write good, and never restart into one. Runs without root and touches no device. What
# this cannot show is that --verify-copy reads past the kernel's memory: files here are not mounted
# flash.
set -euo pipefail

DEV_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CLIENT=${1:-"$DEV_DIR/../target/debug/tf790-media-controller"}
[ -x "$CLIENT" ] || { echo "client not found: $CLIENT (cargo build -p media-controller)" >&2; exit 1; }
# Not in /tmp, which is often kept in memory, where a direct read may not be possible.
mkdir -p "$DEV_DIR/../target"
WORK=$(mktemp -d "$(cd "$DEV_DIR/../target" && pwd)/flash-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
CAPACITY=12713984
FAILED=0

mkdir "$WORK/bin" "$WORK/sys" "$WORK/pristine"
# The unit executes the client through a loader; here the loader just executes it.
printf '#!/bin/sh\nexec "$@"\n' > "$WORK/loader"
# A debug build is mostly debug information, and too large for a small card.
strip -o "$WORK/client" "$CLIENT"
{ printf hsqs; head -c $((CAPACITY - 4)) /dev/urandom; } > "$WORK/old.img"
{ printf hsqs; head -c $((CAPACITY - 4)) /dev/urandom; } > "$WORK/new.img"
bash "$DEV_DIR/sd-card.sh" --image "$WORK/card.img" --size 64 --client "$WORK/client" --loader "$WORK/loader" \
    --unpaired --firmware "$WORK/new.img" > "$WORK/build.log" 2>&1 || { cat "$WORK/build.log"; exit 1; }
mcopy -s -n -i "$WORK/card.img" ::/ "$WORK/pristine/"
chmod +x "$WORK/pristine/loader" "$WORK/pristine/client"
sed -i "s#/mnt/extsd#$WORK/card#g; s#/dev/mtdblock2#$WORK/flash#g; s#/sys/#$WORK/sys/#g; s# /usr/# $WORK/unit/usr/#g" \
    "$WORK/pristine/debug1"

for tool in mount ifconfig sync; do printf '#!/bin/sh\n' > "$WORK/bin/$tool"; done
printf '#!/bin/sh\necho reboot >> "%s/reboots"\n' "$WORK" > "$WORK/bin/reboot"
# Copies like dd, then damages what was written while $WORK/faults counts down.
cat > "$WORK/bin/dd" <<EOF2
#!/bin/sh
for argument; do case "\$argument" in of=*) out=\${argument#of=} ;; esac; done
echo "\$out" >> "$WORK/writes"
$(command -v dd) "\$@" conv=notrunc 2>/dev/null || exit
read -r left target < "$WORK/faults"
[ "\$out" = "\$target" ] && [ "\$left" -gt 0 ] || exit 0
echo "\$((left - 1)) \$target" > "$WORK/faults"
printf 'damage' | $(command -v dd) of="\$out" bs=1 seek=7000000 conv=notrunc 2>/dev/null
EOF2
chmod +x "$WORK"/bin/*

start() { # [FAULTS TARGET]: a stock unit and a new card in it
    rm -rf "$WORK/card" "$WORK/unit" "$WORK/writes" "$WORK/reboots"
    mkdir -p "$WORK/unit/usr/lib/eyesee-mpp"
    echo library > "$WORK/unit/usr/lib/eyesee-mpp/libzlink.so"
    cp -r "$WORK/pristine" "$WORK/card"
    cp "$WORK/old.img" "$WORK/flash"
    echo "${1:-0} ${2:+$WORK/$2}" > "$WORK/faults"
    touch "$WORK/writes" "$WORK/reboots"
}

# A client that reports an I/O error for the backup. The path is its second argument after its name.
# shellcheck disable=SC2016  # for the generated script
unreadable_backup() {
    printf '#!/bin/sh\ncase "$4" in *stock-rootfs.*) exit 1 ;; esac\n' > "$WORK/card/loader"
}

# NAME old|new|damaged FLASH.TXT reboot|stay good|none: what the flash holds, what the card says,
# whether the unit restarts, and whether the card holds a backup
check() {
    local name=$1 flash=$2 status=$3 restart=$4 backup=$5 problem="" actual
    PATH="$WORK/bin:$PATH" sh "$WORK/card/debug1" || true
    actual=damaged
    ! cmp -s "$WORK/flash" "$WORK/old.img" || actual=old
    ! cmp -s "$WORK/flash" "$WORK/new.img" || actual=new
    [ "$actual" = "$flash" ] || problem+="the flash is $actual, not $flash; "
    actual=$(cut -d: -f1 "$WORK/card/flash.txt" 2>/dev/null) || actual=""
    [ "$actual" = "$status" ] || problem+="flash.txt says '$actual', not '$status'; "
    [ -s "$WORK/reboots" ] && actual=reboot || actual=stay
    [ "$actual" = "$restart" ] || problem+="$actual instead of $restart; "
    actual=none
    [ ! -e "$WORK/card/stock-rootfs.bin" ] || actual=bad
    ! cmp -s "$WORK/card/stock-rootfs.bin" "$WORK/old.img" || actual=good
    [ "$actual" = "$backup" ] || problem+="the backup is $actual, not $backup; "
    # An image that stays on the card is flashed again at the next start.
    if [ "$status" = VERIFIED ] && [ -e "$WORK/card/newroot.img" ]; then
        problem+="the image is still on the card; "
    fi
    if [ -n "$problem" ]; then
        echo "FAILED  $name: ${problem%; }"
        sed 's/^/        /' "$WORK/card/debug1.log"
        FAILED=1
    else
        echo "ok      $name"
    fi
}

start;                               check "good flash" new VERIFIED reboot good
                                     rm "$WORK/reboots"
                                     check "next start with the card left in" new VERIFIED stay good
start 1 flash;                       check "first write is bad" new VERIFIED reboot good
start 9 flash;                       check "every write is bad" damaged FAILED stay good
start 9 card/stock-rootfs.part;      check "the card spoils the backup" old FAILED stay none
start; printf x | dd of="$WORK/card/newroot.img" bs=1 seek=5000000 conv=notrunc status=none
                                     check "the image on the card is damaged" old FAILED stay good
start; truncate -s 1000 "$WORK/card/newroot.img"
                                     check "the image on the card is cut short" old FAILED stay good
start; printf '#!/bin/sh\nexit 127\n' > "$WORK/card/loader"
                                     check "the client does not run on this unit" old FAILED stay none
start; echo short > "$WORK/card/stock-rootfs.bin"
                                     check "an old backup is incomplete" old FAILED stay bad
start; unreadable_backup
                                     check "the backup cannot be read back" old FAILED stay none
                                     [ -e "$WORK/card/stock-rootfs.unchecked" ] || { echo "FAILED  the unchecked backup is gone"; FAILED=1; }
cp "$WORK/pristine/loader" "$WORK/card/loader"
                                     check "an unchecked backup still blocks the next start" old FAILED stay none
start; cp "$WORK/old.img" "$WORK/card/stock-rootfs.bin"
unreadable_backup
                                     check "an old backup cannot be read any more" old FAILED stay good
start; chmod 000 "$WORK/unit/usr/lib/eyesee-mpp/libzlink.so"
                                     check "the libraries cannot be backed up" old FAILED stay good
start; rm "$WORK/card/newroot.img";  check "no firmware on the card" old "" stay good

exit "$FAILED"
