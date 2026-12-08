#!/usr/bin/env bash
# Android 16 mandate: every arm64-v8a LOAD segment must be >= 16 KB aligned
# and the APK itself must be zipaligned with a 16 KB page size.
set -euo pipefail

APK="${1:?usage: check-16kb.sh APK}"
NDK="${ANDROID_NDK_HOME:?ANDROID_NDK_HOME must be set}"
LLVM_READELF="${LLVM_READELF:-$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-readelf}"
ZIPALIGN="${ZIPALIGN:-${ANDROID_HOME:-}/build-tools/36.0.0/zipalign}"

[[ -f "$APK" ]] || { echo "ERROR: missing APK: $APK" >&2; exit 1; }
[[ -x "$LLVM_READELF" ]] || { echo "ERROR: llvm-readelf not found: $LLVM_READELF" >&2; exit 1; }
[[ -x "$ZIPALIGN" ]] || { echo "ERROR: zipalign not found: $ZIPALIGN" >&2; exit 1; }
command -v unzip >/dev/null || { echo "ERROR: unzip is required" >&2; exit 1; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
if ! unzip -q "$APK" 'lib/arm64-v8a/*.so' -d "$TMP"; then
    echo "ERROR: cannot extract lib/arm64-v8a/*.so from $APK" >&2
    exit 1
fi

shopt -s nullglob
libs=("$TMP"/lib/arm64-v8a/*.so)
shopt -u nullglob
if (( ${#libs[@]} == 0 )); then
    echo "ERROR: APK has no lib/arm64-v8a/*.so files" >&2
    exit 1
fi

status=0
for so in "${libs[@]}"; do
    if ! segments="$("$LLVM_READELF" -lW "$so")"; then
        echo "ERROR: llvm-readelf failed on $(basename "$so")" >&2
        status=1
        continue
    fi
    aligns="$(awk '$1=="LOAD"{print $NF}' <<<"$segments")"
    if [[ -z "$aligns" ]]; then
        echo "ERROR: $(basename "$so") has no LOAD segments" >&2
        status=1
        continue
    fi
    while read -r align; do
        [[ -n "$align" ]] || continue
        value=$((16#${align#0x}))
        if (( value < 16384 )); then
            echo "ERROR: $(basename "$so") has a LOAD segment aligned to $align (< 0x4000)" >&2
            status=1
        fi
    done <<<"$aligns"
done

if (( status != 0 )); then
    exit 1
fi

if ! "$ZIPALIGN" -c -P 16 -v 4 "$APK"; then
    echo "ERROR: zipalign -P 16 verification failed for $APK" >&2
    exit 1
fi
echo "16 KB ELF and zipalign checks passed for $APK"
