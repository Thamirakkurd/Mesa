#!/usr/bin/env bash
# Fetch the pinned arm64 Alpine minirootfs into the Android app assets.
# The destination asset name is read from RootfsInstaller.ASSET so Kotlin and CI
# agree on one path; the archive stays gzip-compressed under a .tgz name because
# the Android Gradle Plugin unzips *.gz assets during merge (and drops the .gz).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=rootfs-pins.env
source "$SCRIPT_DIR/rootfs-pins.env"

ASSETS_DIR="${1:?usage: fetch-rootfs.sh ASSETS_DIR}"
KT="$SCRIPT_DIR/../android/app/src/main/java/com/thamir/mesa/RootfsInstaller.kt"
ASSET="$(sed -n 's/^[[:space:]]*const val ASSET = "\(.*\)"$/\1/p' "$KT")"

# AGP gunzips assets ending in *.gz when it merges them, renaming the bundled
# file by dropping the .gz suffix. Keeping a .tgz name preserves the gzip bytes.
if [[ -z "$ASSET" ]]; then
    echo "ERROR: could not read ASSET from $KT" >&2
    exit 1
fi
if [[ "$ASSET" == *.gz ]]; then
    echo "ERROR: ASSET must not end in .gz (AGP unzips it): $ASSET" >&2
    exit 1
fi

BASE="https://dl-cdn.alpinelinux.org/alpine/${ALPINE_BRANCH}/releases/aarch64"
URL="${BASE}/alpine-minirootfs-${ALPINE_VERSION}-aarch64.tar.gz"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
archive="$TMP/alpine-minirootfs.tgz"
curl -fL --retry 3 -o "$archive" "$URL"
echo "$ALPINE_SHA256  $archive" | sha256sum -c -

# Copy byte for byte; the .tgz extension keeps the gzip-compressed archive intact.
dest="$ASSETS_DIR/$ASSET"
mkdir -p "$(dirname "$dest")"
cp "$archive" "$dest"
echo "staged Alpine ${ALPINE_VERSION} minirootfs at $dest"
