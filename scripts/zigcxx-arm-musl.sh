#!/usr/bin/env bash
args=()
# Rust emits this deprecated no-op linker flag; Zig's lld otherwise warns.
for arg in "$@"; do
    [[ "$arg" == "--target=arm-unknown-linux-musleabihf" || "$arg" == "-Wl,-O1" ]] || args+=("$arg")
done
exec zig c++ -target arm-linux-musleabihf "${args[@]}"
