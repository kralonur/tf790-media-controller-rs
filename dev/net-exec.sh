#!/usr/bin/env bash
# Run a command inside the namespace as the invoking (non-root) user.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
. "$SCRIPT_DIR/lib.sh"

require_root
[ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != root ] \
    || die "invoke via sudo from a non-root account so the command can drop privileges"
namespace_exists || die "namespace $NETNS is down; run ./dev/net-up.sh first"
[ "$#" -gt 0 ] || die "usage: ./dev/net-exec.sh COMMAND [ARGS...]"
user_home=$(getent passwd "$SUDO_USER" | awk -F: '{print $6}')
[ -n "$user_home" ] || die "could not find the home directory for $SUDO_USER"

exec ip netns exec "$NETNS" runuser --preserve-environment --user "$SUDO_USER" -- \
    env HOME="$user_home" USER="$SUDO_USER" LOGNAME="$SUDO_USER" "$@"
