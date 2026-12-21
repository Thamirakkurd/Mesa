#!/usr/bin/env bash
# Runs inside the toolchain image, called by scripts/build-compute.sh.
set -euo pipefail
ndk="${ANDROID_NDK_ROOT:?}"
echo "NDK $(sed -n 's/^Pkg.Revision *= *//p' "$ndk/source.properties"), Hexagon SDK ${HEXAGON_SDK_ROOT:?}"
cmake -G Ninja -S worker -B build \
    -DCMAKE_TOOLCHAIN_FILE="$ndk/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-29 -DANDROID_STL=c++_static \
    -DCMAKE_BUILD_TYPE=Release -DLLAMA_SOURCE=/work/llama -DCL_HEADERS=/work/headers \
    -DMESA_NPU=ON -DHEXAGON_SDK_ROOT="$HEXAGON_SDK_ROOT" \
    -DHEXAGON_TOOLS_ROOT="${HEXAGON_TOOLS_ROOT:-}" -DPREBUILT_LIB_DIR=android_aarch64
# The NPU programs: Snapdragon 8 Gen 2, 8 Gen 3, 8 Elite and 8 Elite Gen 5.
cmake --build build --parallel 4 --target mesa-compute htp-v73 htp-v75 htp-v79 htp-v81
"$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-strip" \
    -o build/libmesa_compute.so build/mesa-compute
mkdir -p build/npu
for arch in v73 v75 v79 v81; do
    find build -name "libggml-htp-$arch.so" -not -path 'build/npu/*' -exec cp {} build/npu/ \; -quit
done
test "$(ls build/npu | wc -l)" -eq 4
