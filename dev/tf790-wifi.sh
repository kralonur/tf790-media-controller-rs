#!/bin/sh
# Device-side Wi-Fi setup, run as root from the boot launcher of both install paths
# (dev/sd-card.sh ships it on the card, dev/mkrootfs-image.sh installs it in the image).
#
# Wi-Fi is optional and must never hold up the panel, so every failure here is logged and the
# boot continues. The credentials live on the unit, in /overlay — the writable JFFS2 partition
# that both install paths already have — so a network is configured once and then works without
# the card.
#
#   /mnt/extsd/wifi.txt        on the card:   ssid=NAME and psk=PASSWORD, one per line
#   /overlay/tf790/wifi.conf   on the unit:   wpa_supplicant format, mode 600
#
# A wifi.txt on the card wins and is installed on the unit, so the simple file is all a user
# needs; the wpa_supplicant file is what actually gets used.
CONF=/overlay/tf790/wifi.conf
CARD_DIR=${1:-/mnt/extsd}

say() { echo "wifi: $*"; }

if [ -f "$CARD_DIR/wifi.txt" ]; then
    # tr drops a CR from a file edited on Windows; sed takes the first matching line.
    ssid=$(tr -d '\r' < "$CARD_DIR/wifi.txt" | sed -n '/^ssid=/{s/^ssid=//p;q;}')
    psk=$(tr -d '\r' < "$CARD_DIR/wifi.txt" | sed -n '/^psk=/{s/^psk=//p;q;}')
    if [ -n "$ssid" ] && mkdir -p /overlay/tf790 2>/dev/null; then
        {
            echo 'ctrl_interface=/var/run/wpa_supplicant'
            echo 'update_config=0'
            echo
            echo 'network={'
            echo "    ssid=\"$ssid\""
            if [ -z "$psk" ]; then
                echo '    key_mgmt=NONE'
            else
                echo '    key_mgmt=WPA-PSK'
                # A 64-character hex string is a raw PSK and must stay unquoted; anything else
                # is a passphrase and must be quoted.
                case "$psk" in
                    *[!0-9a-fA-F]*) echo "    psk=\"$psk\"" ;;
                    *) if [ "${#psk}" -eq 64 ]; then echo "    psk=$psk"; else echo "    psk=\"$psk\""; fi ;;
                esac
            fi
            echo '}'
        } > "$CONF" && chmod 600 "$CONF" && say "installed $CARD_DIR/wifi.txt"
    else
        say "could not write $CONF"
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
