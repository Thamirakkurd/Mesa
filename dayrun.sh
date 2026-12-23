# $1: "same" (PRoot, then vroot on its files, then PRoot again) or "fresh" (vroot alone)
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang lld llvm >/dev/null
W=$HOME/w; R=$W/rootfs; mkdir -p $W/tmp $R/work
bash mesa/scripts/build-vroot.sh $W/bin >/dev/null || exit 1
. mesa/scripts/proot-pins.env
curl -fsSL "https://github.com/termux/proot/archive/$PROOT_COMMIT.tar.gz" | tar -xz -C $W; P=$W/proot-$PROOT_COMMIT/src
sed -i '1i #include <string.h>' $P/extension/ashmem_memfd/ashmem_memfd.c
CFLAGS="-O2 -DARG_MAX=131072" make -C $P -j4 HAS_LOADER_32BIT= >/dev/null 2>&1
U=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -o 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' | sort -V | tail -1)
# Unpacked by an ordinary user, as on the phone.
curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$U | tar xz -C $R --no-same-owner --exclude='dev/*'
chmod -R u+rwX $R; mkdir -p $R/work; rm -f $R/etc/resolv.conf; printf "nameserver 8.8.8.8\nnameserver 1.1.1.1\n" > $R/etc/resolv.conf
printf "127.0.0.1 localhost\n" > $R/etc/hosts
printf 'APT::Sandbox::User "root";\nAcquire::Retries "3";\n' > $R/etc/apt/apt.conf.d/99mesa
cp day.sh $R/work/
python3 mock.py > /tmp/mock.out 2>&1 &
E=(env -i PATH=/usr/bin:/bin HOME=/root TERM=xterm-256color LANG=C.UTF-8 TMPDIR=/tmp)
proot() { echo "#### PRoot: $1"; "${E[@]}" PROOT_LOADER=$P/loader/loader PROOT_TMP_DIR=$W/tmp $P/proot --kill-on-exit --link2symlink -0 -r $R -w / -b /dev -b /proc -b /sys /bin/bash /work/$1 2>&1; }
vroot() { echo "#### vroot: $1"; "${E[@]}" VROOT_FORCE_L2S=1 $W/bin/libvroot.so --kill-on-exit --link2symlink --strict-id0 -r $R -w / -b /sys -k $(uname -r) /bin/bash /work/$1 2>&1; }
cat > $R/work/tools.sh <<'T'
export DEBIAN_FRONTEND=noninteractive HOME=/root
set -e
apt-get -o DPkg::Lock::Timeout=60 update -qq
apt-get -o DPkg::Lock::Timeout=60 install -y -qq --no-install-recommends git ca-certificates curl ripgrep nodejs npm > /tmp/o 2>&1 || { tail -30 /tmp/o; exit 1; }
echo MESA_TOOLCHAIN_OK
T
if [ "$1" = same ]; then
    time proot tools.sh; proot day.sh; vroot day.sh; proot day.sh
else
    time vroot tools.sh; vroot day.sh
fi
echo "#### link files on the outside"; find $R -name '.l2s*' -not -type d | sed 's|/[^/]*$||' | sort | uniq -c | sort -rn | head -5
