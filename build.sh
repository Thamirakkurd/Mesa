mkdir -p out; exec > out/log.txt 2>&1; H=$PWD
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang strace > /dev/null 2>&1
git clone -q https://github.com/termux/proot p && git -C p checkout -q c0b2d098469a64a88c0a7e240b1a1dc252988cdb; sed -i '1i #include <string.h>' p/src/extension/ashmem_memfd/ashmem_memfd.c
CFLAGS="-O2 -DARG_MAX=131072" make -C p/src -j4 HAS_LOADER_32BIT= > make.log 2>&1 || tail make.log
N=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -oE "ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz" | sort -uV | tail -1)
mkdir -p u tmp; curl -fsSL "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$N" | tar -xz -C u; rm -f u/etc/resolv.conf; echo nameserver 8.8.8.8 > u/etc/resolv.conf
T=$(gh api "repos/$GITHUB_REPOSITORY/actions/artifacts?per_page=100" --jq '[.artifacts[]|select(.name|startswith("engine-turnip"))][0]|[.name,.workflow_run.id]|@tsv'); set -- $T; gh run download "$2" -R "$GITHUB_REPOSITORY" -n "$1" -D turnip; chmod +x turnip/*.so; ls -la turnip; file turnip/*.so
S=usr/local/share/mesa; mkdir -p u/$S; for f in libturnip.so libturnip_check.so; do : > u/$S/$f; done
R="/usr/bin/env -i HOME=/root PATH=/usr/bin:/bin:/usr/sbin:/sbin PROOT_TMP_DIR=$H/tmp PROOT_LOADER=$H/p/src/loader/loader $H/p/src/proot --kill-on-exit --link2symlink -0 -b /dev -b /proc -b /sys -b $H/turnip/libturnip.so:/$S/libturnip.so -b $H/turnip/libturnip_check.so:/$S/libturnip_check.so -r $H/u -w /root"
echo "== direct, no libs"; $R /bin/bash -c "/$S/libturnip_check.so /$S/libturnip.so; echo code \$?; ls -la /$S"
$R /bin/bash -c "apt-get update -qq; apt-get install -y -qq --no-install-recommends mesa-vulkan-drivers strace libvulkan1 libx11-xcb1 libxcb-keysyms1 libxcb-randr0 libxcb-shm0 libxcb-xfixes0 libexpat1 libzstd1" > /dev/null 2>&1
echo "== with libs"; $R /bin/bash -c "/$S/libturnip_check.so /$S/libturnip.so; echo code \$?; /$S/libturnip_check.so /usr/lib/aarch64-linux-gnu/libvulkan_lvp.so; echo code \$?"
echo "== with a file in place of the chip"; sudo touch /dev/kgsl-3d0; sudo chmod 666 /dev/kgsl-3d0; $R /bin/bash -c "/$S/libturnip_check.so /$S/libturnip.so; echo code \$?; /$S/libturnip_check.so /usr/lib/aarch64-linux-gnu/libvulkan_lvp.so; echo code \$?"
echo "== outside"; sudo apt-get install -y -qq mesa-vulkan-drivers > /dev/null 2>&1; turnip/libturnip_check.so turnip/libturnip.so; echo $?; strace -f turnip/libturnip_check.so $PWD/turnip/libturnip.so 2>&1 | tail -40
