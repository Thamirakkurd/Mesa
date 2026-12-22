#!/usr/bin/env bash
# Verify every Kotlin `external fun` in MesaNative.kt (or a given facade file
# such as SpeechNative.kt) is exported by SO with the expected JNI short name.
set -euo pipefail

SO="${1:?usage: check-jni-symbols.sh SO [KT]}"
READELF="${READELF:-readelf}" # any readelf reads ARM64 symbols, no NDK needed

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
KT="${2:-$ROOT/android/app/src/main/java/com/thamir/mesa/MesaNative.kt}"
CLASS="$(basename "$KT" .kt)"

[[ -f "$SO" ]] || { echo "ERROR: missing shared object: $SO" >&2; exit 1; }
[[ -f "$KT" ]] || { echo "ERROR: missing Kotlin facade: $KT" >&2; exit 1; }
command -v "$READELF" >/dev/null || { echo "ERROR: readelf not found: $READELF" >&2; exit 1; }

if ! symbols="$("$READELF" --dyn-syms -W "$SO" | awk '$7 != "UND" { print $8 }')"; then
    echo "ERROR: readelf failed on $SO" >&2
    exit 1
fi
# Every `external fun` is checked, including `nativePilotAction` (pilot
# notification/pill actions) added with the Live Update shims,
# `nativePreviewConsole` (preview WebView console lines, Section 8),
# `nativeSpeechEvent` (voice-to-prompt callbacks, Section 9),
# `nativeDeviceSelfTestResult` (Full Device Self-Test host-probe verdicts,
# Checkpoint 5) and `SpeechNative.nativeServe` (isolated `:speech` worker).
names="$(grep -oE 'external fun [a-zA-Z]+' "$KT" | awk '{ print $3 }')"
if [[ -z "$names" ]]; then
    echo "ERROR: no external fun declarations found in $KT" >&2
    exit 1
fi
status=0
while read -r name; do
    [[ -n "$name" ]] || continue
    expected="Java_com_thamir_mesa_${CLASS}_${name}"
    if ! grep -Eq "(^|[[:space:]])${expected}([[:space:]]|$)" <<<"$symbols"; then
        echo "ERROR: $SO does not export $expected (from $KT)" >&2
        status=1
    fi
done <<<"$names"

if (( status != 0 )); then
    exit 1
fi

echo "JNI symbol check passed for $SO ($CLASS)"
