exec 2>&1
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang curl > /dev/null
C=c0b2d098469a64a88c0a7e240b1a1dc252988cdb; curl -fsSL "https://github.com/termux/proot/archive/$C.tar.gz" | tar -xz
S=$PWD/proot-$C/src; sed -i '1i #include <string.h>' $S/extension/ashmem_memfd/ashmem_memfd.c
CFLAGS="-O2 -DARG_MAX=131072" make -C $S -j4 HAS_LOADER_32BIT= > make.log 2>&1
mkdir -p r tmp; N=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -o 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' | sort -uV | tail -1)
curl -fsSL "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$N" | tar -xz -C r
rm -f r/etc/resolv.conf; echo nameserver 8.8.8.8 > r/etc/resolv.conf; mkdir -p r/usr/local/share/mesa r/usr/local/bin
cp tools.sh mesa3d.py programs.md r/usr/local/share/mesa/; cp out/people.tar.xz r/root/; H=$(sha256sum out/people.tar.xz | cut -d' ' -f1)
sed "s#@PEOPLE@#file:///root/people.tar.xz#; s#@SUM@#$H#; s#@SIZE@#$(( $(stat -c %s out/people.tar.xz) / 1000000 )) MB#g" mesa-3d > r/usr/local/bin/mesa-3d; cp mesa-get r/usr/local/bin/; chmod 755 r/usr/local/bin/*
cp hammer.py smith.py wrong*.py r/root/
export PROOT_LOADER=$S/loader/loader PROOT_TMP_DIR=$PWD/tmp
P="$S/proot --kill-on-exit --link2symlink -0 -r r -b /dev -b /proc -b /sys -w /root /usr/bin/env -i HOME=/root PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
$P bash -c 'apt-get update -qq; apt-get install -y -qq --no-install-recommends curl ca-certificates python3' > base.log 2>&1
t() { echo; echo "\$ $*"; local a=$(date +%s); timeout 900 $P "$@"; echo "[exit $?, $(( $(date +%s) - a )) s]"; }
{ t mesa-get | head -5; t mesa-3d make hammer.py; t mesa-3d make smith.py out/smith; t mesa-3d look out/smith.glb look; t mesa-3d make wrong.py; t mesa-3d make wrong2.py; t mesa-3d moves | tail -4
  t mesa-get no-such-thing; t mesa-get sound; t python3 -c 'import midiutil; print("midiutil works")'; t mesa-get godot; t godot --headless --version; t mesa-get photos read; t mesa-get photos; } > out/log.txt
cp r/root/*.png r/root/out/* out/; cp r/var/lib/mesa-programs/log out/install.txt; tail -c 3000 out/install.txt > x; mv x out/install.txt; cat out/log.txt
