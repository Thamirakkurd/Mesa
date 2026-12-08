#!/usr/bin/env bash
# Fetch the pinned arm64 Alpine minirootfs into the Android app assets.
# RootfsInstaller.ASSET is "rootfs/alpine-minirootfs.tar.gz".
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=proot-pins.env
source "$SCRIPT_DIR/proot-pins.env"

ASSETS_DIR="${1:?usage: fetch-rootfs.sh ASSETS_DIR}"
BASE="https://dl-cdn.alpinelinux.org/alpine/${ALPINE_BRANCH}/releases/aarch64"
URL="${BASE}/alpine-minirootfs-${ALPINE_VERSION}-aarch64.tar.gz"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
archive="$TMP/alpine-minirootfs.tar.gz"
curl -fL --retry 3 -o "$archive" "$URL"
echo "$ALPINE_SHA256  $archive" | sha256sum -c -

dest="$ASSETS_DIR/rootfs/alpine-minirootfs.tar.gz"
mkdir -p "$(dirname "$dest")"
cp "$archive" "$dest"
echo "staged Alpine ${ALPINE_VERSION} minirootfs at $dest"
