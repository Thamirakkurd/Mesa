#!/usr/bin/env bash
# CI only. Exercise the CLI shipped by the speech vendor under ARM64
# emulation, and the same chat worker source on the runner's CPU. No test
# model, voice, or host binary is ever copied into the Android payload.
set -euo pipefail
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fetch() {
    curl --fail --show-error --silent --location --retry 3 --max-time 180 "$1" -o "$work/$2"
    echo "$3  $work/$2" | sha256sum --check -
}

test_speech() {
    local spec=crates/mesa-runtime/src/tts/mod.rs
    local url digest voice voice_hash
    url="https://github.com/k2-fsa/sherpa-onnx/releases/download/$(sed -n 's|^ *"\(v.*linux-aarch64-shared-cpu.tar.bz2\)"$|\1|p' "$spec")"
    digest=$(awk -F'"' '/^const SPEECH_SHA256/ {print $2}' "$spec")
    voice=$(awk -F'"' '/url: .*ar_JO-kareem/ {print $2}' "$spec")
    voice_hash=$(awk -F'"' '/url: .*ar_JO-kareem/ {getline;print $2}' "$spec")
    fetch "$url" core.tar.bz2 "$digest"
    fetch "$voice" kareem.tar.bz2 "$voice_hash"
    mkdir "$work/core" "$work/voice"
    tar -xjf "$work/core.tar.bz2" --strip-components=1 -C "$work/core"
    tar -xjf "$work/kareem.tar.bz2" --strip-components=1 -C "$work/voice"
    sudo apt-get update -qq
    sudo apt-get install -qq -y --no-install-recommends qemu-user libc6-arm64-cross \
        libstdc++6-arm64-cross libgomp1-arm64-cross libatomic1-arm64-cross
    local cli="$work/core/bin/sherpa-onnx-offline-tts"
    local emu=(qemu-aarch64 -L /usr/aarch64-linux-gnu -E "LD_LIBRARY_PATH=$work/core/lib")
    test -x "$cli"
    "${emu[@]}" "$cli" --help > "$work/options" 2>&1 || true
    grep -q 'vits-model' "$work/options" || { head -c 800 "$work/options"; exit 1; }
    local onnx=("$work"/voice/*.onnx)
    timeout 120 "${emu[@]}" "$cli" --vits-model="${onnx[0]}" \
        --vits-tokens="$work/voice/tokens.txt" --vits-data-dir="$work/voice/espeak-ng-data" \
        --output-filename="$work/kareem.wav" "مرحبا"
    test "$(head -c 4 "$work/kareem.wav")" = RIFF
    test "$(stat -c%s "$work/kareem.wav")" -gt 1024
    echo "ARM64 speech produced a WAV with Kareem"
}

test_worker() {
    local revision
    revision=$(awk '/^fetch_source ggml-org/ {print $3}' scripts/build-compute.sh)
    [[ "$revision" =~ ^[0-9a-f]{40}$ ]]
    mkdir "$work/llama"
    curl -fsSL --retry 3 "https://codeload.github.com/ggml-org/llama.cpp/tar.gz/$revision" |
        tar -xz --strip-components=1 -C "$work/llama"
    bash scripts/patch-engine.sh "$work/llama"
    # A tiny model from the upstream inference test suite.
    fetch https://huggingface.co/ggml-org/models-moved/resolve/main/tinyllamas/stories260K.gguf \
        fixture.gguf 270cba1bd5109f42d03350f60406024560464db173c0e387d91f0426d3bd256d
    cp native/compute/main.cpp "$work/llama/tools/server/mesa-smoke.cpp"
    cat >> "$work/llama/tools/server/CMakeLists.txt" <<'CMAKE'

add_executable(mesa-smoke mesa-smoke.cpp)
target_link_libraries(mesa-smoke PRIVATE server-context)
target_include_directories(mesa-smoke PRIVATE ../mtmd)
CMAKE
    cmake -G Ninja -S "$work/llama" -B "$work/build" \
        -DCMAKE_BUILD_TYPE=Debug -DCMAKE_C_FLAGS_DEBUG=-O0 -DCMAKE_CXX_FLAGS_DEBUG=-O0 \
        -DCMAKE_CXX_STANDARD=17 -DBUILD_SHARED_LIBS=OFF -DGGML_OPENMP=OFF \
        -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF -DLLAMA_BUILD_UI=OFF \
        -DLLAMA_OPENSSL=OFF -DLLAMA_BUILD_TOOLS=ON -DLLAMA_BUILD_SERVER=ON
    cmake --build "$work/build" --target mesa-smoke --parallel 3
    timeout 90 python3 scripts/check-worker.py "$work/build/bin/mesa-smoke" "$work/fixture.gguf"
}

case "$1" in
    speech) test_speech ;;
    model) test_worker ;;
    *) exit 2 ;;
esac
