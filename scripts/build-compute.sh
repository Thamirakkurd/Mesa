#!/usr/bin/env bash
# Runs only in the native payload job. The APK contains a stripped ARM64
# inference worker. GGUF weights are still imported/downloaded on demand.
set -euo pipefail
out="${1:?output directory}"
ndk="${ANDROID_NDK_HOME:?Android NDK path}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/llama" "$work/headers"
# llama.cpp b10000 and OpenCL-Headers v2024.10.24.
fetch_source() {
    curl -fsSL --retry 3 "https://codeload.github.com/$1/tar.gz/$2" |
        tar -xz --strip-components=1 -C "$3"
}
fetch_source ggml-org/llama.cpp 47a39665e7081dc482feec169961acc09750a5c4 "$work/llama"
fetch_source KhronosGroup/OpenCL-Headers 4ea6df132107e3b4b9407f903204b5522fdffcd6 "$work/headers"

dir="$work/llama/ggml/src/ggml-opencl"
cp native/compute/opencl.h "$dir/mesa-opencl.h"
cp native/compute/opencl_cache.h "$dir/mesa-opencl-cache.h"
# An unavailable or incomplete OpenCL implementation reports no platforms.
mapfile -t calls < <(grep -oP '\bcl[A-Z][a-zA-Z0-9_]*(?=\s*\()' "$dir/ggml-opencl.cpp" | sort -u)
(( ${#calls[@]} >= 20 ))
{
    for name in "${calls[@]}"; do
        echo "static const auto fn_$name = lookup<decltype(&::$name)>(\"$name\");"
    done
    echo "static const bool available = driver"
    for name in "${calls[@]}"; do echo "    && fn_$name"; done
    echo ";"
    for name in "${calls[@]}"; do
        if [[ "$name" != clGetPlatformIDs ]]; then echo "#define $name mesa_opencl::fn_$name"; fi
    done
} > "$dir/mesa-cl-symbols.inc"
sed -i '/^#include <CL\/cl.h>/a #include "mesa-opencl.h"' "$dir/ggml-opencl.cpp"
sed -i 's/^static cl_program build_program_from_source_ex(/static cl_program mesa_build_program_from_source_raw(/' "$dir/ggml-opencl.cpp"
sed -i '/^static cl_program build_program_from_source(/i #include "mesa-opencl-cache.h"' "$dir/ggml-opencl.cpp"
grep -q '^static cl_program mesa_build_program_from_source_raw(' "$dir/ggml-opencl.cpp"
grep -q '^#include "mesa-opencl-cache.h"$' "$dir/ggml-opencl.cpp"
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
