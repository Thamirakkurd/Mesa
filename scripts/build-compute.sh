#!/usr/bin/env bash
# Runs only in the native payload job. The APK contains a stripped ARM64
# inference worker. GGUF weights are still imported/downloaded on demand.
set -euo pipefail
out="${1:?output directory}"
ndk="${ANDROID_NDK_HOME:?Android NDK path}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/llama" "$work/headers"
# llama.cpp v1.2.0 and OpenCL-Headers v2024.10.24.
fetch_source() {
    curl -fsSL --retry 3 "https://codeload.github.com/$1/tar.gz/$2" |
        tar -xz --strip-components=1 -C "$3"
}
fetch_source ggml-org/llama.cpp 7b923e60af99239b876f33c192b736623ab573cf "$work/llama"
fetch_source KhronosGroup/OpenCL-Headers 4ea6df132107e3b4b9407f903204b5522fdffcd6 "$work/headers"

bash scripts/patch-engine.sh "$work/llama"
cmake -G Ninja -S native/compute -B "$work/build" \
    -DCMAKE_TOOLCHAIN_FILE="$ndk/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-29 -DANDROID_STL=c++_static \
    -DCMAKE_BUILD_TYPE=Release -DLLAMA_SOURCE="$work/llama" -DCL_HEADERS="$work/headers" \
    -DGGML_NATIVE=OFF -DGGML_CPU_KLEIDIAI=ON -DGGML_OPENCL=ON -DGGML_OPENMP=OFF -DLLAMA_OPENSSL=OFF \
    -DLLAMA_BUILD_COMMON=ON -DLLAMA_BUILD_TOOLS=ON -DLLAMA_BUILD_SERVER=ON
cmake --build "$work/build" --target mesa-compute --parallel 3
"$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-strip" \
    -o "$out/libmesa_compute.so" "$work/build/mesa-compute"
