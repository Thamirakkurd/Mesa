#!/usr/bin/env bash
# Hard gate: the final APK must carry vroot and the gzip-compressed
# Alpine minirootfs under the exact asset path RootfsInstaller reads at runtime,
# and nothing but arm64-v8a native code.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APK="${1:?usage: check-apk-contents.sh APK}"
KT="$SCRIPT_DIR/../android/app/src/main/java/com/thamir/mesa/RootfsInstaller.kt"
ASSET="$(sed -n 's/^[[:space:]]*const val ASSET = "\(.*\)"$/\1/p' "$KT")"

if [[ -z "$ASSET" ]]; then
    echo "ERROR: could not read ASSET from $KT" >&2
    exit 1
fi

[[ -f "$APK" ]] || { echo "ERROR: missing APK: $APK" >&2; exit 1; }
command -v unzip >/dev/null || { echo "ERROR: unzip is required" >&2; exit 1; }

if ! listing="$(unzip -l "$APK")"; then
    echo "ERROR: cannot list APK contents: $APK" >&2
    exit 1
fi

required=(
    "lib/arm64-v8a/libmesa_speech.so"
    "lib/arm64-v8a/libsherpa-onnx-c-api.so"
    "lib/arm64-v8a/libonnxruntime.so"
    "lib/arm64-v8a/libvroot.so"
    "lib/arm64-v8a/libmesa_daemon.so"
    "lib/arm64-v8a/libmesa_compute.so"
    "lib/arm64-v8a/libmesa_shape.so"
    "lib/arm64-v8a/libggml-htp-v79.so"
    "assets/$ASSET"
    "assets/index.html"
    "assets/static/mesa.css"
    "assets/static/mesa-bridge.js"
    "assets/static/mesa-scene.js"
    "assets/static/mesa-motion.js"
    "assets/static/mesa-live.js"
    "assets/static/mesa-draft.js"
    "assets/static/mesa-stage.js"
    "assets/static/mesa-made.js"
    "assets/static/mesa-model.js"
    "assets/static/mesa-sound.js"
    "assets/static/three.js"
    "assets/static/xterm.js"
)

# Extract entry names once so `grep -q` never closes a pipe on `awk` under
# `set -o pipefail` (SIGPIPE 141).
entries="$(awk '{print $NF}' <<<"$listing")"

missing=0
for entry in "${required[@]}"; do
    if ! grep -Fxq "$entry" <<<"$entries"; then
        echo "ERROR: APK is missing required entry: $entry" >&2
        missing=1
    fi
done

# PRoot has been removed; fail if any legacy libproot*.so slips back into the APK.
if grep -Eq '^lib/arm64-v8a/libproot.*\.so$' <<<"$entries"; then
    echo "ERROR: APK carries removed PRoot native library:" >&2
    grep -E '^lib/arm64-v8a/libproot.*\.so$' <<<"$entries" >&2
    missing=1
fi

# One production ARM64 APK: native code may only live under lib/arm64-v8a/.
other_abi="$(grep -E '^lib/.' <<<"$entries" | grep -Ev '^lib/arm64-v8a/' || true)"
if [[ -n "$other_abi" ]]; then
    echo "ERROR: APK carries native code outside lib/arm64-v8a/:" >&2
    printf '%s\n' "$other_abi" >&2
    missing=1
fi

# The freshly built Dioxus/WASM bundle must be packaged, not just the static
# bridge/xterm assets. dx emits at least one .wasm under assets/.
if ! grep -Eq '^assets/.*\.wasm$' <<<"$entries"; then
    echo "ERROR: APK contains no assets/*.wasm (Dioxus UI bundle missing)" >&2
    missing=1
fi

# AGP used to gunzip *.gz assets during merge and drop the suffix, leaving a
# .tar the installer could not open. Fail if that rename ever comes back.
gunzipped="assets/${ASSET%.tgz}.tar"
if grep -Fxq "$gunzipped" <<<"$entries"; then
    echo "ERROR: APK contains gunzipped asset (AGP renamed *.gz): $gunzipped" >&2
    missing=1
fi
if grep -Eq '^assets/rootfs/[^/]*\.tar$' <<<"$entries"; then
    echo "ERROR: APK contains gunzipped rootfs asset(s):" >&2
    grep -E '^assets/rootfs/[^/]*\.tar$' <<<"$entries" >&2
    missing=1
fi

if (( missing != 0 )); then
    echo "Actual APK listing ($APK):" >&2
    printf '%s\n' "$listing" >&2
    echo "Staged assets/jniLibs:" >&2
    ls -laR "$SCRIPT_DIR/../android/app/src/main/assets" "$SCRIPT_DIR/../android/app/src/main/jniLibs" >&2 || true
    echo "ERROR: APK contents check failed for $APK" >&2
    exit 1
fi

echo "APK contents check passed ($ASSET)"
