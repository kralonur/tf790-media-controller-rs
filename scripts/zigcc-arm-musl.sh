#!/usr/bin/env bash
args=()
for arg in "$@"; do
    [[ "$arg" == "--target=arm-unknown-linux-musleabihf" ]] || args+=("$arg")
done
exec zig cc -target arm-linux-musleabihf "${args[@]}"
