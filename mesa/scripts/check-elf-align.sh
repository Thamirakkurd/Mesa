#!/usr/bin/env bash
# Fail if any FILE has a PT_LOAD segment aligned below Android 16's 16 KB pages.
# Uses the NDK's llvm-readelf when there is one, else the system readelf.
set -euo pipefail

if (( $# == 0 )); then
    echo "usage: check-elf-align.sh FILE..." >&2
    exit 1
fi

NDK="${ANDROID_NDK_HOME:-}"
LLVM_READELF="${LLVM_READELF:-$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-readelf}"
[[ -x "$LLVM_READELF" ]] || LLVM_READELF="$(command -v readelf || true)"
[[ -x "$LLVM_READELF" ]] || { echo "ERROR: llvm-readelf not found: $LLVM_READELF" >&2; exit 1; }

status=0
for file in "$@"; do
    if [[ ! -f "$file" ]]; then
        echo "ERROR: missing ELF file: $file" >&2
        status=1
        continue
    fi

    if ! segments="$("$LLVM_READELF" -lW "$file")"; then
        echo "ERROR: llvm-readelf failed on $file" >&2
        status=1
        continue
    fi

    aligns="$(awk '$1=="LOAD"{print $NF}' <<<"$segments")"
    if [[ -z "$aligns" ]]; then
        echo "ERROR: $file has no LOAD segments" >&2
        status=1
        continue
    fi

    while read -r align; do
        [[ -n "$align" ]] || continue
        value=$((16#${align#0[xX]}))
        if (( value < 0x4000 )); then
            echo "ERROR: $file has a LOAD segment aligned to $align (< 0x4000)" >&2
            status=1
        fi
    done <<<"$aligns"
done

if (( status != 0 )); then
    exit 1
fi

echo "16 KB LOAD alignment verified for: $*"
