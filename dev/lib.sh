#!/usr/bin/env bash
# shellcheck disable=SC2034  # These values are used by scripts that source this file.
# Shared constants and helpers for the optional TF790 USB network namespace.

# Use a project-specific namespace name to avoid colliding with unrelated host namespaces.
NETNS=tf790-media-controller

# The documented TF790 USB debug link uses device .1 and host .2 on this /24.
DEVICE_IP=192.168.77.1
HOST_CIDR=192.168.77.2/24

die() { printf 'error: %s\n' "$*" >&2; exit 1; }

require_root() {
    [ "$(id -u)" -eq 0 ] || die "requires root (network namespace operations need CAP_SYS_ADMIN)"
}

namespace_exists() {
    ip netns list 2>/dev/null | awk '{print $1}' | grep -Fxq "$NETNS"
}

find_usb_ncm_interface() {
    local path driver iface=
    for path in /sys/class/net/*; do
        [ -e "$path" ] || continue
        driver=$(readlink -f "$path/device/driver" 2>/dev/null || true)
        [ "${driver##*/}" = cdc_ncm ] || continue
        [ -z "$iface" ] || die "multiple CDC-NCM interfaces found; disconnect other USB network devices"
        iface=${path##*/}
    done
    [ -n "$iface" ] || return 1
    printf '%s\n' "$iface"
}
