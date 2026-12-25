# Turnip from Mesa's official source, for Ubuntu 24.04 and everything newer.
mkdir -p out; exec > >(tee out/log.txt) 2>&1; set -x; H=$PWD; V=26.3.1 S=4e4e438eac7b840a9383988cbb7c08dad8041da544b9319fc26d319fa7348961
curl -fsSL --retry 4 -o m.tar.xz https://archive.mesa3d.org/mesa-$V.tar.xz && echo "$S  m.tar.xz" | sha256sum -c || exit 1
tar xf m.tar.xz; sudo sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/ubuntu.sources; sudo apt-get update -qq
sudo apt-get install -y -qq ninja-build pkg-config bison flex glslang-tools python3-mako python3-yaml python3-packaging libdrm-dev libexpat1-dev libzstd-dev zlib1g-dev libx11-xcb-dev libxcb-dri3-dev libxcb-present-dev libxcb-sync-dev libxcb-randr0-dev libxcb-shm0-dev libxcb-xfixes0-dev libxcb-keysyms1-dev libxshmfence-dev libxrandr-dev libudev-dev libarchive-dev liblua5.4-dev libxml2-dev vulkan-tools libvulkan1 > /dev/null
pip install -q "meson>=1.8" --break-system-packages; meson --version
C="-Dbuildtype=release -Db_ndebug=true -Dstrip=true -Dplatforms=x11 -Dvulkan-drivers=freedreno -Dgallium-drivers= -Dopengl=false -Dgles1=disabled -Dgles2=disabled -Degl=disabled -Dgbm=disabled -Dglx=disabled -Dllvm=disabled -Dvalgrind=disabled -Dlibunwind=disabled -Dbuild-tests=false -Dvulkan-layers="
cd mesa-$V; grep -n "44050001\|Adreno (TM) 8" src/freedreno/common/freedreno_devices.py | head -20
meson setup b1 --prefix=/opt/turnip $C -Dfreedreno-kmds=kgsl 2>&1 | tail -30 && time ninja -C b1 2>&1 | tail -5; DESTDIR=$H/i ninja -C b1 install | tail -4
find $H/i -type f | xargs ls -la; L=$(find $H/i -name "libvulkan_freedreno.so"); ldd $L; objdump -T $L | grep -o "GLIBC_[0-9.]*" | sort -uV | tail -2
VK_DRIVER_FILES=$(find $H/i -name "*.json" | head -1); cat $VK_DRIVER_FILES; sed "s#/opt/turnip#$H/i/opt/turnip#" $VK_DRIVER_FILES > t.json; VK_DRIVER_FILES=t.json vulkaninfo --summary | tail -15
# The same driver, with a pretend Adreno 830 in place of the chip.
meson setup b2 $C -Dfreedreno-kmds=msm -Dtools=drm-shim 2>&1 | tail -5 && ninja -C b2 2>&1 | tail -3; N=$(find $PWD/b2 -name "*noop_drm_shim.so"); J=$(find $PWD/b2 -name "freedreno_devenv*.json"); echo "$N $J"
for id in 830 750; do LD_PRELOAD=$N FD_GPU_ID=$id VK_DRIVER_FILES=$J vulkaninfo --summary 2>&1 | grep -E "deviceName|driverName|driverInfo|apiVersion|rror" ; done
LD_PRELOAD=$N FD_CHIP_ID=0x44050001 VK_DRIVER_FILES=$J vulkaninfo --summary 2>&1 | grep -E "deviceName|driverName|driverInfo|apiVersion|rror"
cd $H; tar -C i/opt -cJf out/turnip-$V-arm64.tar.xz turnip; ls -la out; sha256sum out/*
