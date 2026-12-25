exec 2>&1
W=$1; mkdir -p out tmp r; H=$PWD
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang lld llvm curl git > /dev/null
px() { git clone -q https://github.com/termux/proot p-$1 && git -C p-$1 checkout -q $2; sed -i '1i #include <string.h>' p-$1/src/extension/ashmem_memfd/ashmem_memfd.c 2>/dev/null; CFLAGS="-O2 -DARG_MAX=131072" make -C p-$1/src -j4 HAS_LOADER_32BIT= > $1.log 2>&1 || tail -5 $1.log; echo "$1 $(git -C p-$1 log -1 --format='%cd %h %s' --date=short)"; }
{ px mesa c0b2d098469a64a88c0a7e240b1a1dc252988cdb; px newest master; git -C p-newest tag --sort=-creatordate | head -3; } > out/log.txt 2>&1
mkdir -p s/scripts s/native/vroot; cp vr/build-vroot.sh vr/vroot-pins.env s/scripts/; cp vr/mesa.patch s/native/vroot/; bash s/scripts/build-vroot.sh $H/vb > vroot.log 2>&1 || tail -5 vroot.log >> out/log.txt; ls vb >> out/log.txt
git clone -q https://github.com/spizganed/fastroot && { git -C fastroot log -1 --format='fastroot %cd %h %s' --date=short; git -C fastroot log --reverse --format='first %cd' --date=short | head -1; ls fastroot; } >> out/log.txt 2>&1; cat fastroot/README.md fastroot/docs/GAPS.md fastroot/bench/README.md > out/fastroot.md 2>/dev/null; cp fastroot/Makefile out/ 2>/dev/null
(cd fastroot && make) > fr.log 2>&1; tail -5 fr.log >> out/log.txt; find fastroot -name "*.so" -o -name "fastroot-launch*" -type f | head >> out/log.txt
u() { N=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/$1/release/ | grep -oE "ubuntu-base-$1[.0-9]*-base-arm64.tar.gz" | sort -uV | tail -1); curl -fsSL "https://cdimage.ubuntu.com/ubuntu-base/releases/$1/release/$N" | tar -xz -C r; }
case $W in ubuntu24) u 24.04 ;; ubuntu26) u 26.04 ;; debian) docker pull -q debian:sid-slim; docker export $(docker create debian:sid-slim) | tar -x -C r --exclude='dev/*' ;; esac
rm -f r/etc/resolv.conf; echo nameserver 8.8.8.8 > r/etc/resolv.conf; cp t.sh r/root/; mkdir -p r/.l2s
git clone -q --bare --depth 1 https://github.com/Thamirakkurd/Mesa r/root/src.git
E="/usr/bin/env -i HOME=/root DEBIAN_FRONTEND=noninteractive PATH=/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin PROOT_TMP_DIR=$H/tmp PROOT_L2S_DIR=$H/r/.l2s"
A="--kill-on-exit --link2symlink -0 -r $H/r -b /dev -b /proc -b /sys -w /root"
M="$E PROOT_LOADER=$H/p-mesa/src/loader/loader $H/p-mesa/src/proot $A"; X="$E PROOT_LOADER=$H/p-newest/src/loader/loader $H/p-newest/src/proot $A"
V="$E VROOT_FORCE_L2S=1 $H/vb/libvroot.so --kill-on-exit --link2symlink --strict-id0 -r $H/r -b /sys -w /root"
$X /bin/bash -c 'apt-get update -qq; apt-get install -y -qq --no-install-recommends git python3 nodejs npm ca-certificates curl; npm i -g --silent @anthropic-ai/claude-code @openai/codex; ls /usr | wc -l; ldd --version | head -1; ls --version | head -1; node --version' > base.log 2>&1; tail -4 base.log >> out/log.txt
for l in mesa newest vroot; do case $l in mesa) C=$M ;; newest) C=$X ;; vroot) C=$V ;; esac; echo "== $l" >> out/log.txt; timeout 420 $C /bin/bash /root/t.sh >> out/log.txt 2>&1 </dev/null || echo "ended $?" >> out/log.txt; $X /bin/bash -c 'apt-get purge -y -qq jq; rm -rf /root/repo /root/n /root/l? /root/d /root/d2 /root/d3' > /dev/null 2>&1; done
cat out/log.txt
