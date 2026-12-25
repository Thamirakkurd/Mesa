#!/usr/bin/env bash
# Build libturnip.so, the driver for the graphics chip, and libturnip_check.so, the program that
# tries it. Both run in Ubuntu and Debian, not in Android, so this needs an ARM64 Ubuntu, and not
# a newer one than the oldest that Mesa still uses (24.04). They are named like Android's
# libraries, because only those get into the app's own folder.
#
#   build-turnip.sh OUT_DIR
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=turnip-pins.env
source "$root/scripts/turnip-pins.env"
mkdir -p "${1:?usage: build-turnip.sh OUT_DIR}"
out="$(cd "$1" && pwd)"

sudo apt-get update -qq
sudo apt-get install -y -qq --no-install-recommends ninja-build pkg-config bison flex \
    glslang-tools python3-pip python3-mako python3-yaml python3-packaging libdrm-dev \
    libexpat1-dev libzstd-dev zlib1g-dev libx11-xcb-dev libxcb-dri3-dev libxcb-present-dev \
    libxcb-sync-dev libxcb-randr0-dev libxcb-shm0-dev libxcb-xfixes0-dev libxcb-keysyms1-dev \
    libxshmfence-dev libxrandr-dev libudev-dev libvulkan-dev mesa-vulkan-drivers > /dev/null
pip install -q --break-system-packages "meson==1.13.1"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
curl -fsSL --retry 4 -o source.tar.xz \
    "https://archive.mesa3d.org/mesa-$TURNIP_VERSION.tar.xz"
echo "$TURNIP_SHA256  source.tar.xz" | sha256sum -c -
tar xf source.tar.xz
cd "mesa-$TURNIP_VERSION"
patch -p1 --fuzz=0 < "$root/native/turnip/mesa.patch"

# Only the driver, and only for the way in which Android's Linux talks to the chip.
off() { printf -- '-D%s=disabled ' "$@"; }
# shellcheck disable=SC2046
python3 -m mesonbuild.mesonmain setup build -Dbuildtype=release -Db_ndebug=true -Dstrip=true \
    -Dplatforms=x11 -Dvulkan-drivers=freedreno -Dfreedreno-kmds=kgsl -Dgallium-drivers= \
    -Dvulkan-layers= -Dopengl=false -Dbuild-tests=false \
    $(off gles1 gles2 egl gbm glx llvm valgrind libunwind) > "$work/setup.log" ||
    { tail -n 40 "$work/setup.log"; exit 1; }
ninja -C build src/freedreno/vulkan/libvulkan_freedreno.so | tail -n 1
strip -o "$out/libturnip.so" build/src/freedreno/vulkan/libvulkan_freedreno.so
cp licenses/MIT "$out/turnip-LICENSE.txt"

cd "$root/native/turnip"
mkdir "$work/shaders"
for file in corners.vert red.frag squares.comp; do
    glslangValidator -V --vn "${file%.*}" -o "$work/shaders/${file%.*}.h" "$file"
done
cat "$work"/shaders/*.h > "$work/shaders.h"
cc -O2 -Wall -Wextra -Werror -I "$work" -s -o "$out/libturnip_check.so" check.c -ldl

# A driver that draws without a chip shows that the check itself is right.
soft="$(ls /usr/lib/*/libvulkan_lvp.so)"
said="$("$out/libturnip_check.so" "$soft")"
[[ "$said" == ready\ * ]] || { echo "the check is wrong: $said"; exit 1; }
# There is none here, and the driver must say so instead of crashing.
said="$("$out/libturnip_check.so" "$out/libturnip.so" || true)"
[[ "$said" == "no the driver does not know this chip" ]] ||
    { echo "the driver is wrong: $said"; exit 1; }
# Ubuntu 24.04 has version 2.39 of the C library.
needs="$(objdump -T "$out"/*.so | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -n 1)"
[[ "$(printf '%s\n' "$needs" GLIBC_2.39 | sort -V | tail -n 1)" == GLIBC_2.39 ]]
ls -l "$out"
