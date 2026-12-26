# shellcheck shell=bash
# Sourced by sd-card.sh and mkrootfs-image.sh, which define die().

# The stock musl loader is too old for a binary built today (`getrandom`), so the client is
# executed through a loader shipped beside it. Alpine's is MIT-licensed.
ALPINE_VERSION=3.25.1
# From the .sha256 published beside the tarball. The device runs this loader as root, so a changed
# or truncated download must not reach a unit. Update it together with ALPINE_VERSION.
ALPINE_SHA256=8613f913a130001b88e2477f6c032da5c170eb7854aff9a5f3e25c6225235469
LOADER_URL="https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/armv7/alpine-minirootfs-${ALPINE_VERSION}-armv7.tar.gz"
LOADER_PATH_IN_TARBALL=./lib/ld-musl-armhf.so.1
CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/tf790"
LOADER_CACHE="$CACHE_DIR/ld-musl-armhf.so.1"

# Make sure that $LOADER_CACHE is the loader of this version.
fetch_loader() {
    # The version is recorded beside the loader so that raising ALPINE_VERSION replaces a cached one.
    if [ -f "$LOADER_CACHE" ] && [ "$(cat "$LOADER_CACHE.version" 2>/dev/null)" = "$ALPINE_VERSION" ]; then
        return 0
    fi
    echo "== fetching the Alpine musl loader ($ALPINE_VERSION)"
    command -v curl >/dev/null || die "missing tool: curl"
    mkdir -p "$CACHE_DIR"
    curl -fsSL -o "$LOADER_CACHE.tar.gz" "$LOADER_URL" || die "cannot download $LOADER_URL"
    echo "$ALPINE_SHA256  $LOADER_CACHE.tar.gz" | sha256sum --check --quiet \
        || die "$LOADER_URL does not match its pinned checksum"
    tar -xzOf "$LOADER_CACHE.tar.gz" "$LOADER_PATH_IN_TARBALL" > "$LOADER_CACHE.part" \
        || die "the loader was not found in $LOADER_URL"
    rm -f "$LOADER_CACHE.tar.gz"
    # The client is *executed* through this loader, so it needs the executable bit: on a card
    # the FAT mount supplies it, but an image keeps whatever mode the file has here.
    chmod 755 "$LOADER_CACHE.part"
    mv "$LOADER_CACHE.part" "$LOADER_CACHE"
    echo "$ALPINE_VERSION" > "$LOADER_CACHE.version"
}
