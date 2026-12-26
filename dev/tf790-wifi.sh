#!/bin/sh
# Device-side Wi-Fi setup, run as root from the boot launcher of both install paths
# (dev/sd-card.sh ships it on the card, dev/mkrootfs-image.sh installs it in the image).
#
# Wi-Fi is optional and must never hold up the panel, so the launchers run this in the background
# and every failure here is only logged. Both install paths store credentials in /overlay,
# the unit's writable JFFS2 partition. Once configured, the network works without the card.
#
#   /mnt/extsd/wifi.txt        on the card:   ssid=NAME and psk=PASSWORD, one per line, and
#                                             hidden=yes for a network that does not show its name
#   /overlay/tf790/wifi.conf   on the unit:   wpa_supplicant format, mode 600
#
# A wifi.txt on the card wins and is installed on the unit, so the simple file is all a user
# needs; the wpa_supplicant file is what actually gets used.
CONF=/overlay/tf790/wifi.conf
CARD_DIR=${1:-/mnt/extsd}

say() { echo "wifi: $*"; }

if [ -f "$CARD_DIR/wifi.txt" ]; then
    # Windows may have left a byte order mark at the start and a CR on each line. The first line that
    # matches counts.
    mark=$(printf '\357\273\277')
    setting() { sed "1s/^$mark//" "$CARD_DIR/wifi.txt" | tr -d '\r' | sed -n "/^$1=/{s/^$1=//p;q;}"; }
    ssid=$(setting ssid)
    psk=$(setting psk)
    new=$(
        echo 'ctrl_interface=/var/run/wpa_supplicant'
        echo 'update_config=0'
        echo
        echo 'network={'
        printf '    ssid="%s"\n' "$ssid"
        [ "$(setting hidden)" != yes ] || echo '    scan_ssid=1'
        if [ -z "$psk" ]; then
            echo '    key_mgmt=NONE'
        else
            echo '    key_mgmt=WPA-PSK'
            # A 64-character hex string is a raw PSK and must stay unquoted; anything else
            # is a passphrase and must be quoted.
            case "$psk" in
                *[!0-9a-fA-F]*) printf '    psk="%s"\n' "$psk" ;;
                *) if [ "${#psk}" -eq 64 ]; then echo "    psk=$psk"; else echo "    psk=\"$psk\""; fi ;;
            esac
        fi
        echo '}'
    )
    # Only a change is written, because this runs on every boot and the partition is flash; and it
    # is renamed into place, because the unit can lose power at any moment.
    if [ -z "$ssid" ]; then
        say "$CARD_DIR/wifi.txt has no ssid= line"
    elif case "${#psk}:$psk" in
        0:|64:*) case "$psk" in *[!0-9a-fA-F]*) true ;; *) false ;; esac ;;
        *) [ "${#psk}" -lt 8 ] || [ "${#psk}" -gt 63 ] ;;
    esac; then
        # wpa_supplicant would refuse the whole file, so stay with the network that worked.
        say "the psk in $CARD_DIR/wifi.txt must be 8 to 63 characters, or 64 hex digits; the file is not used"
    elif [ "$new" != "$(cat "$CONF" 2>/dev/null)" ]; then
        if mkdir -p /overlay/tf790 2>/dev/null \
            && (umask 077 && printf '%s\n' "$new" > "$CONF.new") && sync && mv "$CONF.new" "$CONF"; then
            sync
            say "installed $CARD_DIR/wifi.txt"
        else
            rm -f "$CONF.new"
            say "could not write $CONF"
        fi
    fi
fi

[ -f "$CONF" ] || exit 0

# The driver is not loaded unless something loads it, and the vendor UI is not running here.
MOD="/lib/modules/$(uname -r)/8733bs.ko"
if [ ! -d /sys/class/net/wlan0 ] && [ -f "$MOD" ]; then
    insmod "$MOD" || say "insmod $MOD failed"
    i=0
    while [ ! -d /sys/class/net/wlan0 ] && [ "$i" -lt 15 ]; do sleep 1; i=$((i + 1)); done
fi
[ -d /sys/class/net/wlan0 ] || { say "wlan0 did not appear"; exit 0; }

# The vendor's own wpa_supplicant, kept in the firmware for both install paths.
if [ ! -x /usr/sbin/wpa_supplicant ]; then
    say "no /usr/sbin/wpa_supplicant in this firmware"
    exit 0
fi
mkdir -p /var/run/wpa_supplicant
/usr/sbin/wpa_supplicant -B -Dnl80211 -iwlan0 -c "$CONF" -P /tmp/wpa_supplicant.pid \
    || say "wpa_supplicant failed to start"
udhcpc -b -i wlan0 -s /usr/share/udhcpc/default.script -p /tmp/udhcpc-wlan0.pid \
    || say "udhcpc failed"
say "wlan0: $(ifconfig wlan0 2>/dev/null | grep 'inet addr')"
