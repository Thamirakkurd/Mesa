set -x
exec 2>&1
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang curl > /dev/null
C=c0b2d098469a64a88c0a7e240b1a1dc252988cdb
curl -fsSL "https://github.com/termux/proot/archive/$C.tar.gz" | tar -xz
S=$PWD/proot-$C/src; sed -i '1i #include <string.h>' $S/extension/ashmem_memfd/ashmem_memfd.c
CFLAGS="-O2 -DARG_MAX=131072" make -C $S -j4 HAS_LOADER_32BIT= > make.log 2>&1 || tail -20 make.log
mkdir -p r out tmp; N=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -o 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' | sort -uV | tail -1)
curl -fsSL "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$N" | tar -xz -C r
rm -f r/etc/resolv.conf; echo nameserver 8.8.8.8 > r/etc/resolv.conf; cp *.py r/root/
curl -fsSL -o r/root/person.glb https://github.com/WaviestSun/atelier-packs/releases/download/packs-1/UAL1_Standard.glb || curl -fsSL https://api.github.com/repos/WaviestSun/atelier-packs/releases | grep browser_download | head -30 | tee out/packs.txt
echo "69591853d817488edaa8fd9bf8fc1d821eaeaf789f8627b3cd23b41c4ed67997  r/root/person.glb" | sha256sum -c | tee out/log.txt
export PROOT_LOADER=$S/loader/loader PROOT_TMP_DIR=$PWD/tmp
P="$S/proot --kill-on-exit --link2symlink -0 -r r -b /dev -b /proc -b /sys -w /root /usr/bin/env -i HOME=/root PATH=/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive"
nproc >> out/log.txt; grep -m1 "CPU part" /proc/cpuinfo >> out/log.txt; du -sm r >> out/log.txt
$P apt-get update -qq 2>&1 | tail -3 >> out/log.txt
( time $P bash -c 'apt-get install -y --no-install-recommends blender python3-numpy 2>&1 | grep -E "Need to get|After this|newly installed|^E:|rror"' ) >> out/log.txt 2>&1
du -sm r >> out/log.txt
$P blender --version 2>&1 | head -2 >> out/log.txt
for f in scene person eevee; do echo "== $f" >> out/log.txt; ( time timeout 600 $P blender -b --python-exit-code 3 -P /root/$f.py ) 2>&1 | grep -vE "^Fra:|Saved:|^ Time" | tail -60 | cut -c1-1500 >> out/log.txt; done
ls -la r/root >> out/log.txt; cp r/root/*.png r/root/person-out.glb r/root/out.glb out/; cat out/log.txt
