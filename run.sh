exec 2>&1
A=$1; mkdir -p r out tmp; L=$PWD/out/log.txt
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang curl > /dev/null
C=c0b2d098469a64a88c0a7e240b1a1dc252988cdb
curl -fsSL "https://github.com/termux/proot/archive/$C.tar.gz" | tar -xz
S=$PWD/proot-$C/src; sed -i '1i #include <string.h>' $S/extension/ashmem_memfd/ashmem_memfd.c
CFLAGS="-O2 -DARG_MAX=131072" make -C $S -j4 HAS_LOADER_32BIT= > make.log 2>&1
N=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -o 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' | sort -uV | tail -1)
curl -fsSL "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$N" | tar -xz -C r
rm -f r/etc/resolv.conf; echo nameserver 8.8.8.8 > r/etc/resolv.conf; cp $A.sh r/root/t.sh
export PROOT_LOADER=$S/loader/loader PROOT_TMP_DIR=$PWD/tmp
P="$S/proot --kill-on-exit --link2symlink -0 -r r -b /dev -b /proc -b /sys -w /root /usr/bin/env -i HOME=/root PATH=/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive"
$P bash -c 'apt-get update -qq; apt-get install -y -qq --no-install-recommends curl ca-certificates unzip xz-utils python3' > base.log 2>&1
B=$(du -sm r | cut -f1)
( time timeout 1300 $P bash -x /root/t.sh ) > full.log 2>&1
echo "$A: $(( $(du -sm r | cut -f1) - B )) MB" > $L; grep -aE "^@@|Need to get|^real" full.log >> $L; tail -c 6000 full.log > out/tail.txt; cp r/root/out* out/ 2>/dev/null; cat $L
