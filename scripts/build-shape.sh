#!/usr/bin/env bash
# The helper of the 3D maker (native/shape). ONNX Runtime and Qualcomm's libraries are only looked
# at here: the phone gets the same two packages when the user installs the 3D maker.
set -euo pipefail
mkdir -p "$1"
out=$(realpath "$1")
root="$PWD"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
maven=https://repo1.maven.org/maven2
pack="$root/crates/mesa-runtime/src/shape/pack.rs"
fetch() {
    grep -qF "$1" "$pack" && grep -qF "$2" "$pack" || { echo "pack.rs has another version of $3"; exit 1; }
    curl -fLsS --retry 4 --retry-all-errors "$maven/$1" -o "$3"
    echo "$2  $3" | sha1sum -c -
    unzip -l "$3"
}
fetch com/microsoft/onnxruntime/onnxruntime-android-qnn/1.29.0/onnxruntime-android-qnn-1.29.0.aar \
    1a09d294a9df7603aa01a54fb381aaa409323d24 ort.aar
fetch com/qualcomm/qti/qnn-runtime/2.50.0/qnn-runtime-2.50.0.aar \
    d97fcc57fcdaee76dd2ddec4de2ab2b1d83667cb qnn.aar
for file in libQnnHtp.so libQnnSystem.so libQnnHtpV79Stub.so libQnnHtpV79Skel.so; do
    unzip -l qnn.aar "jni/arm64-v8a/$file" > /dev/null || { echo "$file is missing"; exit 1; }
done
unzip -q ort.aar 'headers/*' 'jni/arm64-v8a/*'
# The way to the NPU is built into it.
grep -qa QNNExecutionProvider jni/arm64-v8a/libonnxruntime.so

ndk="${ANDROID_NDK_HOME:?}/toolchains/llvm/prebuilt/linux-x86_64/bin"
"$ndk/aarch64-linux-android29-clang++" -std=c++20 -O2 -Wall -Wextra -shared -fPIC -static-libstdc++ \
    -isystem headers "$root/native/shape/main.cpp" -ldl \
    -Wl,-soname,libmesa_shape.so -Wl,-z,max-page-size=16384 -Wl,--no-undefined \
    -o "$out/libmesa_shape.so"
"$ndk/llvm-strip" "$out/libmesa_shape.so"
bash "$root/scripts/check-elf-align.sh" "$out/libmesa_shape.so"
bash "$root/scripts/check-jni-symbols.sh" "$out/libmesa_shape.so" \
    "$root/android/app/src/main/java/com/thamir/mesa/ShapeNative.kt"
