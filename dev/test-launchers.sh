#!/usr/bin/env bash
# Run both launchers, taken from a real card and a real firmware image, with a client that misbehaves.
#
# They are two copies that have to do the same, and a unit whose client does not start must end up
# with the vendor UI instead of looking dead. Runs without root and touches no device.
set -euo pipefail

DEV_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/tf790-launcher-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
FAILED=0

mkdir -p "$WORK/bin" "$WORK/stock/usr/bin" "$WORK/stock/lib" "$WORK/card" "$WORK/images"
printf '#!/bin/sh\n' > "$WORK/client"
# What the unit runs to start the client: it notes the settings, lets time pass and ends as planned.
cat > "$WORK/loader" <<'EOF2'
#!/bin/sh
echo "$TF790_TOKEN" >> @WORK@/starts
echo "${TF790_OTA-unset}" > @WORK@/ota
echo "$TF790_CLOCK_FILE" > @WORK@/clock-file
printf '%s\n' "$TF790_WIFI_HOST" > @WORK@/wifi-host
read -r seconds status < @WORK@/plan
sed -i 1d @WORK@/plan
[ -s @WORK@/plan ] || echo "$seconds $status" > @WORK@/plan
read -r now _ < @WORK@/uptime
echo "$((${now%.*} + seconds)).00 0" > @WORK@/uptime
exit "$status"
EOF2
printf '#!/bin/sh\necho vendor >> @WORK@/vendor\n' > "$WORK/stock/usr/bin/sdvcam"
# Nobody waits here, and a launcher that never gives up is stopped after a while.
# shellcheck disable=SC2016  # for the generated script
printf '#!/bin/sh\necho x >> @WORK@/sleeps\n[ "$(wc -l < @WORK@/sleeps)" -lt 20 ] || kill "$PPID"\n' > "$WORK/bin/sleep"
for tool in mount ifconfig sync; do printf '#!/bin/sh\n' > "$WORK/bin/$tool"; done
sed -i "s#@WORK@#$WORK#g" "$WORK/loader" "$WORK/stock/usr/bin/sdvcam" "$WORK/bin/sleep"
chmod +x "$WORK"/bin/* "$WORK/client" "$WORK/loader" "$WORK/stock/usr/bin/sdvcam"

quietly() { "$@" > "$WORK/build.log" 2>&1 || { cat "$WORK/build.log"; exit 1; }; }
mkdir "$WORK/config"
echo secret > "$WORK/config/token"
quietly bash "$DEV_DIR/sd-card.sh" --host-config "$WORK/config" --image "$WORK/card.img" --size 64 --client "$WORK/client" \
    --loader "$WORK/loader" --unpaired
mcopy -s -n -i "$WORK/card.img" ::/ "$WORK/card/"
# On a unit, the mount makes everything on a FAT card executable. Wi-Fi is not part of this.
printf '#!/bin/sh\n' > "$WORK/card/wifi.sh"
chmod +x "$WORK"/card/*
# An unpaired card holds nobody's credentials, not even if this PC has some.
if grep -q '^TF790_TOKEN\|^TF790_QUIC' "$WORK/card/client.env"; then
    echo "FAILED  an unpaired card holds credentials"
    FAILED=1
fi
quietly mksquashfs "$WORK/stock" "$WORK/stock.bin" -noappend -comp xz
# "again" and "again-dropped" are built from the dump of a unit that was flashed with "kept".
for image in kept dropped again again-dropped; do
    options=()
    stock="$WORK/stock.bin"
    case "$image" in *dropped) options=(--drop-vendor-ui) ;; esac
    case "$image" in again*) stock="$WORK/kept.img" ;; esac
    quietly bash "$DEV_DIR/mkrootfs-image.sh" --stock "$stock" --out "$WORK/$image.img" \
        --client "$WORK/client" --loader "$WORK/loader" "${options[@]}"
    quietly unsquashfs -no-progress -d "$WORK/images/$image" "$WORK/$image.img"
    printf '#!/bin/sh\n' > "$WORK/images/$image/usr/bin/tf790-wifi"
done

pin=$(printf '%064d' 1)
saved="$WORK/unit/overlay/upperdir/etc/tf790.env"
# NAME LAUNCHER STARTS VENDOR TOKEN PLAN...: how often the client is started, whether the vendor UI
# takes over, and the token the client is given. Each plan is "SECONDS STATUS" for one start; the
# last one is repeated.
check() {
    local name=$1 launcher=$2 starts=$3 vendor=$4 token=$5 root actual problem=""
    shift 5
    rm -rf "$WORK/unit" "$WORK/starts" "$WORK/vendor" "$WORK/sleeps"
    mkdir -p "$WORK/unit/mnt" "$WORK/unit/sys"
    case "$launcher" in
        card) root="$WORK/stock"; cp -r "$WORK/card" "$WORK/unit/mnt/extsd" ;;
        *) root="$WORK/images/$launcher" ;;
    esac
    cp -r "$root/." "$WORK/unit/"
    mkdir -p "$WORK/unit/etc"
    touch "$WORK/starts" "$WORK/vendor" "$WORK/sleeps"
    echo "20.00 0" > "$WORK/uptime"
    printf '%s\n' "$@" > "$WORK/plan"
    if [ "$token" != unpaired ]; then
        case "$launcher" in
            card)
                {
                    echo "TF790_TOKEN=${token@Q}"
                    echo "TF790_QUIC_CERT_SHA256=${card_pin-$pin}"
                    echo "TF790_FIND_HOST=0"
                    if [ -n "${card_wifi:-}" ]; then echo "TF790_WIFI_HOST=$card_wifi"; fi
                } >> "$WORK/unit/mnt/extsd/client.env" ;;
            *) echo "TF790_TOKEN=${token@Q}" > "$WORK/unit/etc/tf790.env" ;;
        esac
    fi
    if [ -n "${old_wifi:-}" ]; then
        mkdir -p "${saved%/*}"
        printf '%s\n' "TF790_WIFI_HOST=$old_wifi" 'psk=not-a-password' "touch $WORK/sourced" > "$saved"
        cp "$saved" "$WORK/unit/etc/tf790.env"
    fi
    case "$launcher" in card) launcher=mnt/extsd/sdvcam ;; *) launcher=usr/bin/sdvcam ;; esac
    # Every absolute path of the unit moves into its directory.
    sed -E "s#(^|[ =\"(<>])/(mnt|usr|overlay|etc|sys|data|tmp)/#\1$WORK/unit/\2/#g; s#/proc/uptime#$WORK/uptime#g" \
        "$WORK/unit/$launcher" > "$WORK/unit/launcher"
    mkdir -p "$WORK/unit/tmp" "$WORK/unit/overlay"
    # The unit's directories come first, so that nothing of this PC is run by an absolute path.
    PATH="$WORK/bin:$PATH" sh "$WORK/unit/launcher" 2>/dev/null || true
    actual=$(wc -l < "$WORK/starts")
    if [ "$starts" = many ]; then
        [ "$actual" -gt 10 ] || problem+="gave up after $actual starts; "
    else
        [ "$actual" = "$starts" ] || problem+="$actual starts instead of $starts; "
    fi
    actual=no
    [ ! -s "$WORK/vendor" ] || actual=yes
    [ "$actual" = "$vendor" ] || problem+="vendor UI: $actual instead of $vendor; "
    actual=$(sort -u "$WORK/starts")
    [ "$actual" = "$token" ] || problem+="the client was given '$actual' as its token; "
    [ "$(<"$WORK/ota")" = "${expected_ota:-unset}" ] || problem+="wrong OTA mode; "
    [ "$(<"$WORK/clock-file")" = "$WORK/unit/overlay/tf790/clock-minutes" ] || problem+="wrong clock file; "
    if [ "$launcher" = mnt/extsd/sdvcam ]; then
        [ ! -e "$WORK/sourced" ] || problem+="ran old settings; "
        [ "$(<"$WORK/wifi-host")" = "${expected_wifi:-}" ] || problem+="wrong session Wi-Fi endpoint; "
        if [ -z "$token" ] || [ "$token" = unpaired ] || [ "${card_pin-$pin}" != "$pin" ]; then
            if [ -n "${old_wifi:-}" ]; then
                cmp -s "$WORK/unit/etc/tf790.env" "$saved" || problem+="changed existing settings; "
            else
                [ ! -e "$saved" ] || problem+="saved incomplete settings; "
            fi
        else
            {
                cat "$WORK/unit/mnt/extsd/client.env"
                if [ -n "${expected_wifi:-}" ] && [ -z "${card_wifi:-}" ]; then
                    echo "TF790_WIFI_HOST=$expected_wifi"
                fi
            } | sort | cmp -s - <(sort "$saved") || problem+="wrong saved settings; "
            [ "$(stat -c %a "$saved" 2>/dev/null)" = 600 ] || problem+="others can read the settings; "
        fi
    fi
    if [ -n "$problem" ]; then
        echo "FAILED  $name: ${problem%; }"
        cat "$WORK"/unit/mnt/extsd/client.log "$WORK"/unit/tmp/client.log 2>/dev/null \
            | sed 's/^/        /' || true
        FAILED=1
    else
        echo "ok      $name"
    fi
}

token="it's \$HOME; a \"token\""
for launcher in card kept; do
    check "$launcher: the client is stopped" $launcher 1 yes unpaired "500 0"
    check "$launcher: the client never starts" $launcher 5 yes unpaired "0 127"
    check "$launcher: it works at the third attempt" $launcher 3 yes unpaired "0 1" "1 1" "900 0"
    check "$launcher: crashes far apart are not counted" $launcher 9 yes unpaired \
        "0 1" "0 1" "0 1" "300 139" "0 1"
    check "$launcher: settings" $launcher 1 yes "$token" "500 0"
done
(
    old_wifi=quic://saved.local:8765
    expected_wifi=$old_wifi
    check 'card: keep saved endpoint' card 1 yes "$token" '1 0'
    card_wifi=quic://new.local:8765 expected_wifi=quic://new.local:8765 check 'card: override endpoint' card 1 yes "$token" '1 0'
    check 'card: unpaired leaves settings alone' card 1 yes unpaired '1 0'
    card_pin=bad check 'card: invalid pin leaves settings alone' card 1 yes "$token" '1 0'
    check 'card: empty token leaves settings alone' card 1 yes '' '1 0'
    old_wifi='quic://bad:8765; false' expected_wifi='' check 'card: ignore unsafe endpoint' card 1 yes "$token" '1 0'
    exit "$FAILED"
)
# An explicit OTA build opts in only on the installed launcher. Even a configuration
# that was made for that image must not enable the feature in a card session.
TF790_OTA=1 check "card: never advertises OTA" card 1 yes "$token" '1 0'
TF790_OTA=1 check "normal firmware: no OTA" kept 1 yes "$token" '1 0'
echo base > "$WORK/images/kept/usr/lib/tf790/stock.sha256"
expected_ota=1 check "OTA firmware: installed launcher" kept 1 yes "$token" '1 0'
TF790_OTA=0 expected_ota=0 check "OTA firmware: local opt-out" kept 1 yes "$token" '1 0'
for launcher in dropped again-dropped; do
    check "$launcher: there is nothing to hand over to" $launcher many no unpaired "0 1"
done
check "again: the vendor UI survived the second image" again 5 yes unpaired "0 1"

# Both bring up the USB link with the same commands.
usb_link() { sed -n '/^echo usb_device >/,/^done$/p' "$1" | grep -v '^ *#\|^ *$'; }
if [ -n "$(usb_link "$WORK/card/debug1")" ] \
    && [ "$(usb_link "$WORK/card/debug1")" = "$(usb_link "$WORK/images/kept/usr/bin/sdvcam")" ]; then
    echo "ok      the USB link is the same in both"
else
    echo "FAILED  the USB link of the card and of the image are not the same"
    FAILED=1
fi

exit "$FAILED"
