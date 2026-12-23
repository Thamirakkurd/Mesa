#!/usr/bin/env bash
# Android 16 mandate: every arm64-v8a LOAD segment must be >= 16 KB aligned
# and the APK itself must be zipaligned with a 16 KB page size.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APK="${1:?usage: check-16kb.sh APK}"
ZIPALIGN="${ZIPALIGN:-${ANDROID_HOME:-}/build-tools/36.0.0/zipalign}"

[[ -f "$APK" ]] || { echo "ERROR: missing APK: $APK" >&2; exit 1; }
[[ -x "$ZIPALIGN" ]] || { echo "ERROR: zipalign not found: $ZIPALIGN" >&2; exit 1; }
command -v unzip >/dev/null || { echo "ERROR: unzip is required" >&2; exit 1; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
if ! unzip -q "$APK" 'lib/arm64-v8a/*.so' -d "$TMP"; then
    echo "ERROR: cannot extract lib/arm64-v8a/*.so from $APK" >&2
    exit 1
fi

shopt -s nullglob
# These run on the NPU, which has its own page size. Android never maps them.
rm -f "$TMP"/lib/arm64-v8a/libggml-htp-*.so
libs=("$TMP"/lib/arm64-v8a/*.so)
shopt -u nullglob
if (( ${#libs[@]} == 0 )); then
    echo "ERROR: APK has no lib/arm64-v8a/*.so files" >&2
    exit 1
fi

for required in libmesa_daemon.so libproot.so libproot_loader.so; do
    if [[ ! -f "$TMP/lib/arm64-v8a/$required" ]]; then
        echo "ERROR: APK is missing lib/arm64-v8a/$required" >&2
        exit 1
    fi
done

# Single source of truth for the ELF gate (also used by build-proot.sh / CI).
bash "$ROOT/check-elf-align.sh" "${libs[@]}"

if ! "$ZIPALIGN" -c -P 16 -v 4 "$APK"; then
    echo "ERROR: zipalign -P 16 verification failed for $APK" >&2
    exit 1
fi
echo "16 KB ELF and zipalign checks passed for $APK"
