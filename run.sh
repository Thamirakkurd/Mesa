exec 2>&1
W=$1; mkdir -p r out tmp; L=$PWD/out/log.txt
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang curl > /dev/null
C=c0b2d098469a64a88c0a7e240b1a1dc252988cdb; curl -fsSL "https://github.com/termux/proot/archive/$C.tar.gz" | tar -xz
S=$PWD/proot-$C/src; sed -i '1i #include <string.h>' $S/extension/ashmem_memfd/ashmem_memfd.c
CFLAGS="-O2 -DARG_MAX=131072" make -C $S -j4 HAS_LOADER_32BIT= > make.log 2>&1
base() { N=$(curl -fsSL $1 | grep -oE "$2" | sort -uV | tail -1); echo "$N"; curl -fsSL "$1$N" | tar -xz -C r; }
case $W in
nix) base https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' ;;
ubuntu26) base https://cdimage.ubuntu.com/ubuntu-base/releases/26.04/release/ 'ubuntu-base-26.04[.0-9]*-base-arm64.tar.gz' ;;
debian) I=$(docker create --platform linux/arm64 debian:sid-slim) || { docker pull -q debian:sid-slim; I=$(docker create debian:sid-slim); }; docker export $I | tar -x -C r --exclude='dev/*' ;;
arch) curl -fsSL http://os.archlinuxarm.org/os/ArchLinuxARM-aarch64-latest.tar.gz | sudo tar -xz -C r --exclude='dev/*'; sudo chown -R $(id -u):$(id -g) r ;;
esac
rm -f r/etc/resolv.conf; echo nameserver 8.8.8.8 > r/etc/resolv.conf; cp $W.sh scene.py r/root/
export PROOT_LOADER=$S/loader/loader PROOT_TMP_DIR=$PWD/tmp
P="$S/proot --kill-on-exit --link2symlink -0 -r r -b /dev -b /proc -b /sys -w /root /usr/bin/env -i HOME=/root USER=root PATH=/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive"
( time timeout 2300 $P bash -x /root/$W.sh ) > full.log 2>&1
{ grep -aE "^@@|^real" full.log; du -sm r; } > $L; tail -c 9000 full.log > out/tail.txt; cp r/root/out* out/ 2>/dev/null; cat $L
