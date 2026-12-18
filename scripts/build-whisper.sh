#!/usr/bin/env bash
# Cross-compile the pinned whisper.cpp `whisper-cli` for Android arm64 as
# libwhisper-cli.so, with 16 KB PT_LOAD alignment. Like libproot.so it is an
# executable shipped in jniLibs: Android extracts it into nativeLibraryDir and
# Rust runs it directly, so no Ubuntu guest is needed for speech. The model is
# not built in; the app downloads and verifies it on demand.
# Only the pinned source commit is fetched, and it is verified before building.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=whisper-pins.env
source "$SCRIPT_DIR/whisper-pins.env"

DEST="${1:?usage: build-whisper.sh OUT_DIR}"
mkdir -p "$DEST"
OUT_DIR="$(cd "$DEST" && pwd)"
NDK="${ANDROID_NDK_HOME:?ANDROID_NDK_HOME must be set}"

TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
STRIP="$TC/llvm-strip"
LLVM_READELF="$TC/llvm-readelf"
TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake"
PAGE_LD="-Wl,-z,max-page-size=16384 -Wl,-z,common-page-size=16384"

for tool in "$STRIP" "$LLVM_READELF" "$TOOLCHAIN_FILE"; do
    [[ -e "$tool" ]] || { echo "ERROR: missing NDK file: $tool" >&2; exit 1; }
done
command -v cmake >/dev/null || { echo "ERROR: cmake is required" >&2; exit 1; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# --- pinned source ---------------------------------------------------------
SRC="$WORK/whisper.cpp"
mkdir "$SRC"
cd "$SRC"
git init -q
git -c protocol.version=2 fetch --depth 1 -q "$WHISPER_REPO" "$WHISPER_COMMIT"
git -c advice.detachedHead=false checkout -q FETCH_HEAD
if [[ "$(git rev-parse HEAD)" != "$WHISPER_COMMIT" ]]; then
    echo "ERROR: fetched whisper.cpp is not the pinned commit $WHISPER_COMMIT" >&2
    exit 1
fi

# --- cross build (CLI only; no tests, server, OpenMP or host-native flags) --
cmake -S "$SRC" -B "$WORK/build" \
    -DCMAKE_TOOLCHAIN_FILE="$TOOLCHAIN_FILE" \
    -DANDROID_ABI=arm64-v8a \
    -DANDROID_PLATFORM="android-${ANDROID_API}" \
    -DANDROID_STL=c++_static \
    -DCMAKE_BUILD_TYPE=Release \
    -DBUILD_SHARED_LIBS=OFF \
    -DWHISPER_BUILD_EXAMPLES=ON \
    -DWHISPER_BUILD_TESTS=OFF \
    -DWHISPER_BUILD_SERVER=OFF \
    -DGGML_NATIVE=OFF \
    -DGGML_OPENMP=OFF \
    -DCMAKE_C_FLAGS="-O2" \
    -DCMAKE_CXX_FLAGS="-O2" \
    "-DCMAKE_EXE_LINKER_FLAGS=$PAGE_LD" \
    "-DCMAKE_SHARED_LINKER_FLAGS=$PAGE_LD"
cmake --build "$WORK/build" --target whisper-cli --config Release -j "$(nproc)"

BIN="$(find "$WORK/build" -type f -name whisper-cli | head -n 1)"
if [[ -z "$BIN" ]]; then
    echo "ERROR: whisper-cli was not built" >&2
    exit 1
fi
cp "$BIN" "$OUT_DIR/libwhisper-cli.so"
"$STRIP" "$OUT_DIR/libwhisper-cli.so"

bash "$SCRIPT_DIR/check-elf-align.sh" "$OUT_DIR/libwhisper-cli.so"

# Only the Android system libraries may be needed at run time: no shared C++
# runtime and no OpenMP, which would be missing from the app's native directory.
"$LLVM_READELF" -d "$OUT_DIR/libwhisper-cli.so" > "$WORK/whisper-dynamic.txt"
if grep -Eq 'libc\+\+_shared|libomp' "$WORK/whisper-dynamic.txt"; then
    echo "ERROR: libwhisper-cli.so needs a shared C++ or OpenMP runtime" >&2
    grep NEEDED "$WORK/whisper-dynamic.txt" >&2 || true
    exit 1
fi
echo "built 16 KB-aligned whisper-cli ($WHISPER_TAG) in $OUT_DIR"
