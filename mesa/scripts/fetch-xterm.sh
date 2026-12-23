#!/usr/bin/env bash
# Copy locally bundled xterm.js files into DEST; the WebView never hits a CDN.
set -euo pipefail

DEST="${1:?usage: fetch-xterm.sh DEST}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

npm pack --silent --pack-destination "$TMP" \
  '@xterm/xterm@5.5.0' \
  '@xterm/addon-fit@0.10.0' \
  '@xterm/addon-webgl@0.18.0' >/dev/null

stage() {
  local pattern="$1" source="$2" name="$3"
  local tarball dir file
  tarball="$(find "$TMP" -maxdepth 1 -type f -name "$pattern" -print -quit)"
  if [[ -z "$tarball" ]]; then
    echo "missing npm tarball matching $pattern" >&2
    exit 1
  fi
  dir="${tarball%.tgz}.d"
  mkdir -p "$dir"
  tar -xzf "$tarball" -C "$dir"
  file="$dir/package/$source"
  if [[ ! -s "$file" ]]; then
    echo "missing or empty asset: $file" >&2
    exit 1
  fi
  mkdir -p "$DEST"
  cp "$file" "$DEST/$name"
}

stage '*xterm-5.5.0.tgz' 'lib/xterm.js' 'xterm.js'
stage '*xterm-5.5.0.tgz' 'css/xterm.css' 'xterm.css'
stage '*addon-fit-0.10.0.tgz' 'lib/addon-fit.js' 'addon-fit.js'
stage '*addon-webgl-0.18.0.tgz' 'lib/addon-webgl.js' 'addon-webgl.js'

echo "staged xterm.js assets into $DEST"
