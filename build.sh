# Turnip from Mesa's official source, for Ubuntu 24.04 and everything newer.
mkdir -p out; exec > >(tee out/log.txt) 2>&1; set -x; H=$PWD; V=26.3.3 S=36d5dd6f96244ceb3ab27e93cd20da63c8c57800151d032955d4d7adc81df025
curl -fsSL --retry 4 -o m.tar.xz https://archive.mesa3d.org/mesa-$V.tar.xz && echo "$S  m.tar.xz" | sha256sum -c || exit 1
tar xf m.tar.xz; sudo apt-get update -qq
sudo apt-get install -y -qq ninja-build pkg-config bison flex glslang-tools python3-mako python3-yaml python3-packaging libdrm-dev libexpat1-dev libzstd-dev zlib1g-dev libx11-xcb-dev libxcb-dri3-dev libxcb-present-dev libxcb-sync-dev libxcb-randr0-dev libxcb-shm0-dev libxcb-xfixes0-dev libxcb-keysyms1-dev libxshmfence-dev libxrandr-dev libudev-dev vulkan-tools libvulkan1 libvulkan-dev mesa-vulkan-drivers > /dev/null
pip install -q "meson>=1.8" --break-system-packages; meson --version
C="-Dbuildtype=release -Db_ndebug=true -Dstrip=true -Dplatforms=x11 -Dvulkan-drivers=freedreno -Dgallium-drivers= -Dopengl=false -Dgles1=disabled -Dgles2=disabled -Degl=disabled -Dgbm=disabled -Dglx=disabled -Dllvm=disabled -Dvalgrind=disabled -Dlibunwind=disabled -Dbuild-tests=false -Dvulkan-layers="
cd mesa-$V
grep -n "BINDLESS_INVALIDATE" -r src/freedreno/vulkan | head; grep -n "vpc_pos_buf_size\|supports_double_threadsize" src/freedreno/common/freedreno_devices.py; grep -n "timeout" src/freedreno/vulkan/tu_knl_kgsl.cc | head -40
for p in $H/t/patches/*.patch; do patch -p1 --dry-run < $p && patch -p1 < $p || echo "DOES NOT FIT $p"; done; find . -name "*.rej" -o -name "*.orig" | head
meson setup b1 --prefix=/opt/turnip $C -Dfreedreno-kmds=kgsl 2>&1 | tail -5 && time ninja -C b1 2>&1 | tail -5; DESTDIR=$H/i ninja -C b1 install | tail -4
L=$(find $H/i -name "libvulkan_freedreno.so"); ls -la $L; ldd $L; objdump -T $L | grep -o "GLIBC_[0-9.]*" | sort -uV | tail -2
cd $H/t; for s in corners.vert red.frag squares.comp; do glslangValidator -V --vn ${s%.*} -o ${s%.*}.h $s; done; cat corners.h red.h squares.h > shaders.h
gcc -O2 -Wall -Wextra -I. check.c -o check -ldl && file check && objdump -T check | grep -o "GLIBC_[0-9.]*" | sort -uV | tail -1
LVP=$(ls /usr/lib/*/libvulkan_lvp.so); ./check $LVP; echo "lavapipe $?"; ./check $L; echo "no chip here $?"; ./check /nothing.so; ./check
cd $H; cp t/check i/opt/turnip/; tar -C i/opt -cJf out/turnip-$V-arm64.tar.xz turnip; ls -la out; sha256sum out/*
