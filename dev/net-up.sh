#!/usr/bin/env bash
# Move the TF790 USB CDC-NCM link into an isolated network namespace.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
. "$SCRIPT_DIR/lib.sh"

require_root
if namespace_exists; then
    die "$NETNS already exists; run ./dev/net-down.sh before retrying"
fi

iface=$(find_usb_ncm_interface) || die "no unique CDC-NCM interface found; connect and boot the TF790 first"
ip netns add "$NETNS"

rollback_on_failure() {
    local status=$?
    trap - EXIT
    if [ "$status" -ne 0 ]; then
        ip netns del "$NETNS" 2>/dev/null || true
    fi
    exit "$status"
}
trap rollback_on_failure EXIT

ip link set "$iface" netns "$NETNS"
ip -n "$NETNS" link set lo up
ip -n "$NETNS" address add "$HOST_CIDR" dev "$iface"
ip -n "$NETNS" link set "$iface" up

trap - EXIT
printf 'USB interface %s is up in namespace %s (%s; device %s)\n' \
    "$iface" "$NETNS" "$HOST_CIDR" "$DEVICE_IP"
printf 'Use ./dev/net-exec.sh to run host-side commands there; ./dev/net-down.sh tears it down.\n'
