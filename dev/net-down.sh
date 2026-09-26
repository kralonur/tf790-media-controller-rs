#!/usr/bin/env bash
# Delete the namespace; the kernel returns its USB interface to the host namespace.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
. "$SCRIPT_DIR/lib.sh"

require_root
if ! namespace_exists; then
    printf 'Namespace %s is not present; host unchanged.\n' "$NETNS"
    exit 0
fi

pids=$(ip netns pids "$NETNS")
if [ -n "$pids" ]; then
    die "namespace has active processes; stop them before teardown (PIDs: $pids)"
fi
iface=$(ip -n "$NETNS" -brief link | awk '$1 != "lo" {print $1; exit}')
ip netns del "$NETNS"
printf 'Removed namespace %s; returned %s to the host.\n' "$NETNS" "${iface:-its interfaces}"
