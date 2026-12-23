#!/usr/bin/env bash
# Build libvroot.so for ARM64: a static program without any library, so the same file runs
# on Android and on a computer. Packaged as a library, because Android only starts programs
# from the app's own library folder.
#
#   build-vroot.sh OUT_DIR      with the NDK's clang, or else with the one of this computer
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=vroot-pins.env
source "$root/scripts/vroot-pins.env"
mkdir -p "${1:?usage: build-vroot.sh OUT_DIR}"
out="$(cd "$1" && pwd)"

if [[ -n "${ANDROID_NDK_HOME:-}" ]]; then
    tools="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/"
else
    tools=""
fi
tool() { command -v "${tools}$1" || ls /usr/lib/llvm-*/bin/"$1" 2>/dev/null | tail -n1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git init -q "$work/vroot"
cd "$work/vroot"
# The commit id is the checksum of all of it.
git fetch -q --depth 1 "$VROOT_REPO" "$VROOT_COMMIT"
git checkout -q FETCH_HEAD
[[ "$(git rev-parse HEAD)" == "$VROOT_COMMIT" ]]
git apply --whitespace=nowarn "$root/native/vroot/mesa.patch"

# Its Makefile would take these from the environment.
unset BUILD DIR
make -j"$(nproc)" CC="$(tool clang) --target=aarch64-linux-gnu" CFLAGS="-O2"
make check-static CC="$(tool clang) --target=aarch64-linux-gnu" \
    OBJDUMP="$(tool llvm-objdump)" READELF="$(tool llvm-readelf)"
"$(tool llvm-strip)" -o "$out/libvroot.so" build/vroot
chmod 755 "$out/libvroot.so"
cp LICENSE "$out/vroot-LICENSE.txt"
cp tests/guest_torture.c "$out/"
bash "$root/scripts/check-elf-align.sh" "$out/libvroot.so"
echo "built vroot ${VROOT_COMMIT:0:7} with Mesa's changes in $out"
