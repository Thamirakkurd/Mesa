#!/usr/bin/env bash
# Drift gate for the pinned termux/proot source tree.
#
# Upstream already derives the runtime page size from sysconf(_SC_PAGE_SIZE) in
# the execve tracer and reads AT_PAGESZ from the initial stack in the
# freestanding loader, so no page-size patch is applied here.  This gate exists
# only to catch drift if the pinned commit changes: it verifies those runtime
# lookups survived and that no hardcoded 4 KB constants or misaligned/far too
# high loader mapping crept back in.
set -euo pipefail

SRC="${1:?usage: audit-proot-pagesize.sh SRC}"
status=0

for rel in src/execve/enter.c src/execve/exit.c; do
    file="$SRC/$rel"
    if [[ ! -f "$file" ]]; then
        echo "ERROR: missing $rel in $SRC" >&2
        status=1
        continue
    fi
    count="$(grep -c 'sysconf(_SC_PAGE_SIZE)' "$file" || true)"
    if (( count < 1 )); then
        echo "ERROR: $rel no longer calls sysconf(_SC_PAGE_SIZE)" >&2
        status=1
    else
        echo "verified $rel: sysconf(_SC_PAGE_SIZE) present ($count)"
    fi
done

loader="$SRC/src/loader/loader.c"
if [[ ! -f "$loader" ]]; then
    echo "ERROR: missing src/loader/loader.c in $SRC" >&2
    status=1
else
    if hardcoded="$(grep -nE '0x1000|4096|PAGE_SIZE' "$loader")"; then
        echo "ERROR: src/loader/loader.c contains hardcoded page constants:" >&2
        printf '%s\n' "$hardcoded" >&2
        status=1
    else
        echo "verified src/loader/loader.c: no 4 KB / PAGE_SIZE constants"
    fi
fi

arch_h="$SRC/src/arch.h"
if [[ ! -f "$arch_h" ]]; then
    echo "ERROR: missing src/arch.h in $SRC" >&2
    status=1
else
    # The arm64 LOADER_ADDRESS define lives among the definitions that follow
    # the ARCH_ARM64 guard; awk walks forward from that guard to the define.
    loader_line="$(awk '
        /^[[:space:]]*#(elif|if) defined\(ARCH_ARM64\)/ {
            while ((getline line) > 0) {
                if (line ~ /^[[:space:]]*#elif/ || line ~ /^[[:space:]]*#else/) break
                if (line ~ /LOADER_ADDRESS/) { print line; exit }
            }
        }
    ' "$arch_h")"
    if [[ -z "$loader_line" ]]; then
        echo "ERROR: no arm64 LOADER_ADDRESS found in src/arch.h" >&2
        status=1
    else
        loader_addr="$(awk '{
            for (i = 1; i <= NF; i++)
                if ($i == "LOADER_ADDRESS") { print $(i + 1); exit }
        }' <<<"$loader_line")"
        if [[ ! "$loader_addr" =~ ^0x[0-9a-fA-F]+$ ]]; then
            echo "ERROR: cannot parse arm64 LOADER_ADDRESS: $loader_addr" >&2
            status=1
        else
            value=$((loader_addr))
            if (( value % 16384 != 0 || value >= 0x8000000000 )); then
                echo "ERROR: arm64 LOADER_ADDRESS $loader_addr is not 16 KB-aligned " \
                    "or exceeds 39-bit user VA" >&2
                status=1
            else
                echo "verified src/arch.h: arm64 LOADER_ADDRESS $loader_addr ($value)"
            fi
        fi
    fi
fi

if (( status != 0 )); then
    exit 1
fi
echo "PRoot page-size audit passed for $SRC"
