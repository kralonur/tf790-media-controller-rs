#!/usr/bin/env bash
# Show namespace addresses/routes and whether the TF790 USB link responds.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
. "$SCRIPT_DIR/lib.sh"

require_root
if ! namespace_exists; then
    printf 'Namespace %s is down.\n' "$NETNS"
    exit 0
fi

printf 'Namespace %s is up.\n' "$NETNS"
printf 'Addresses:\n'
ip -n "$NETNS" -brief address
printf 'Routes:\n'
ip -n "$NETNS" route
if ip netns exec "$NETNS" ping -c 1 -W 2 "$DEVICE_IP" >/dev/null 2>&1; then
    printf 'TF790 at %s is reachable.\n' "$DEVICE_IP"
else
    printf 'TF790 at %s is not reachable.\n' "$DEVICE_IP"
fi
