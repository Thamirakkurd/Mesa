#!/usr/bin/env bash
# Verify every Kotlin `external fun` in MesaNative.kt is exported by the
# built libmesa_daemon.so with the expected JNI short name.
set -euo pipefail

SO="${1:?usage: check-jni-symbols.sh SO}"
LLVM_NM="${LLVM_NM:-${ANDROID_NDK_HOME:-}/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-nm}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
KT="$ROOT/android/app/src/main/java/com/thamir/mesa/MesaNative.kt"

[[ -f "$SO" ]] || { echo "ERROR: missing shared object: $SO" >&2; exit 1; }
[[ -f "$KT" ]] || { echo "ERROR: missing Kotlin facade: $KT" >&2; exit 1; }
[[ -x "$LLVM_NM" ]] || { echo "ERROR: llvm-nm not found: $LLVM_NM" >&2; exit 1; }

if ! symbols="$("$LLVM_NM" -D --defined-only "$SO")"; then
    echo "ERROR: llvm-nm failed on $SO" >&2
    exit 1
fi
# Every `external fun` is checked, including `nativePilotAction` (pilot
# notification/pill actions) added with the Live Update shims,
# `nativePreviewConsole` (preview WebView console lines, Section 8),
# `nativeSpeechEvent` (voice-to-prompt callbacks, Section 9) and
# `nativeDeviceSelfTestResult` (Full Device Self-Test host-probe verdicts,
# Checkpoint 5).
names="$(grep -oE 'external fun [a-zA-Z]+' "$KT" | awk '{ print $3 }')"
if [[ -z "$names" ]]; then
    echo "ERROR: no external fun declarations found in $KT" >&2
    exit 1
fi
status=0
while read -r name; do
    [[ -n "$name" ]] || continue
    expected="Java_com_thamir_mesa_MesaNative_${name}"
    if ! grep -Eq "(^|[[:space:]])${expected}([[:space:]]|$)" <<<"$symbols"; then
        echo "ERROR: $SO does not export $expected (from $KT)" >&2
        status=1
    fi
done <<<"$names"

if (( status != 0 )); then
    exit 1
fi

echo "JNI symbol check passed for $SO"
