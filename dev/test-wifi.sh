#!/usr/bin/env bash
# Run the unit's Wi-Fi script with the files people write, and check what it hands to wpa_supplicant.
#
# Nothing on the panel shows a mistake in here: it just never connects. Runs without root and starts
# no network. The expected configurations were read back correctly by the unit's own wpa_supplicant.
set -euo pipefail

DEV_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/tf790-wifi-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
FAILED=0
NUMBER=0

mkdir "$WORK/bin"
for tool in insmod ifconfig udhcpc sync; do printf '#!/bin/sh\n' > "$WORK/bin/$tool"; done
printf '#!/bin/sh\necho "$@" > @UNIT@/started\n' > "$WORK/supplicant"
chmod +x "$WORK"/bin/*

HEX=$(printf 'aB%.0s' {1..32})
LONG=$(printf 'x%.0s' {1..63})

# NAME WIFI.TXT EXPECTED-NETWORK-LINES [REMEMBERED]: the lines inside network={}, or "kept" when what
# the unit remembers must stay, or "none" when nothing must be started.
check() {
    local name=$1 file=$2 expected=$3 remembered=${4:-} unit actual problem=""
    NUMBER=$((NUMBER + 1))
    unit="$WORK/unit$NUMBER"
    mkdir -p "$unit/card" "$unit/overlay/tf790" "$unit/usr/sbin" "$unit/sys/class/net/wlan0" "$unit/var/run"
    [ "$file" = "-" ] || printf '%b' "$file" > "$unit/card/wifi.txt"
    [ -z "$remembered" ] || printf '%s\n' "$remembered" > "$unit/overlay/tf790/wifi.conf"
    sed "s#@UNIT@#$unit#" "$WORK/supplicant" > "$unit/usr/sbin/wpa_supplicant"
    chmod +x "$unit/usr/sbin/wpa_supplicant"
    sed -E "s#(^|[ =\"(])/(overlay|usr|sys|var|tmp|lib)/#\1$unit/\2/#g" "$DEV_DIR/tf790-wifi.sh" > "$unit/wifi.sh"
    PATH="$WORK/bin:$PATH" sh "$unit/wifi.sh" "$unit/card" > "$unit/log" 2>&1 || true
    actual=$(cat "$unit/overlay/tf790/wifi.conf" 2>/dev/null) || actual=""
    case "$expected" in
        none)
            [ -z "$actual" ] || problem="wrote a configuration"
            [ ! -e "$unit/started" ] || problem="started wpa_supplicant"
            ;;
        *)
            [ -e "$unit/started" ] || problem="wpa_supplicant was not started"
            if [ "$expected" = kept ]; then
                [ "$actual" = "$remembered" ] || problem="lost the network it knew"
            else
                actual=$(sed -n '/^network={$/,/^}$/{s/^    //p}' <<<"$actual")
                [ "$actual" = "$expected" ] || problem="expected '$expected', got '$actual'"
                [ "$(stat -c %a "$unit/overlay/tf790/wifi.conf")" = 600 ] || problem="others can read it"
            fi
            ;;
    esac
    if [ -n "$problem" ]; then
        echo "FAILED  $name: $problem"
        sed 's/^/        /' "$unit/log"
        FAILED=1
    else
        echo "ok      $name"
    fi
}
wpa() { printf 'ssid="%s"\nkey_mgmt=WPA-PSK\npsk=%s' "$1" "$2"; }

old='network={ an earlier one }'
check "ordinary" 'ssid=Home\npsk=password1\n' "$(wpa Home '"password1"')"
check "Windows line ends" 'ssid=Home\r\npsk=password1\r\n' "$(wpa Home '"password1"')"
check "Windows byte order mark" '\0357\0273\0277ssid=Home\r\npsk=password1' "$(wpa Home '"password1"')"
check "special characters" 'ssid=My "best" # net\npsk=pa"ss\\wo#rd=1' \
    "$(wpa 'My "best" # net' '"pa"ss\wo#rd=1"')"
check "other alphabets" 'ssid=Café 東京\npsk=password1' "$(wpa 'Café 東京' '"password1"')"
check "digits only" 'ssid=Home\npsk=12345678' "$(wpa Home '"12345678"')"
check "longest password" "ssid=Home\npsk=$LONG" "$(wpa Home "\"$LONG\"")"
check "raw key" "ssid=Home\npsk=$HEX" "$(wpa Home "$HEX")"
check "open network" 'ssid=Free\npsk=\n' "$(printf 'ssid="Free"\nkey_mgmt=NONE')"
check "hidden network" 'ssid=Home\npsk=password1\nhidden=yes' \
    "$(printf 'ssid="Home"\nscan_ssid=1\nkey_mgmt=WPA-PSK\npsk="password1"')"
check "a new network replaces the old" 'ssid=Home\npsk=password1' "$(wpa Home '"password1"')" "$old"
check "no file on the card" - kept "$old"
check "password too short" 'ssid=Home\npsk=short' kept "$old"
check "password too long" "ssid=Home\npsk=${LONG}yz" kept "$old"
check "64 characters that are no raw key" "ssid=Home\npsk=${LONG}y" kept "$old"
check "no name" 'psk=password1' kept "$old"
check "nothing known" - none
check "nothing usable" 'ssid=Home\npsk=short' none

exit "$FAILED"
