exec 2>&1
H=$PWD; mkdir -p r tmp; sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang > /dev/null
git clone -q https://github.com/termux/proot p; git -C p checkout -q $1; sed -i '1i #include <string.h>' p/src/extension/ashmem_memfd/ashmem_memfd.c; CFLAGS="-O2 -DARG_MAX=131072" make -C p/src -j4 HAS_LOADER_32BIT= > make.log 2>&1 || tail make.log
N=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -oE "ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz" | sort -uV | tail -1); curl -fsSL "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$N" | tar -xz -C r; mkdir -p r/.l2s
rm -f r/etc/resolv.conf; echo nameserver 8.8.8.8 > r/etc/resolv.conf
R="/usr/bin/env -i HOME=/root DEBIAN_FRONTEND=noninteractive PATH=/root/.local/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin PROOT_TMP_DIR=$H/tmp PROOT_L2S_DIR=$H/r/.l2s PROOT_LOADER=$H/p/src/loader/loader $H/p/src/proot --kill-on-exit --link2symlink -0 -r $H/r -b /dev -b /proc -b /sys -w /root"
$R /bin/bash -c 'apt-get update -qq; apt-get install -y -qq --no-install-recommends git ca-certificates curl nodejs npm' > a.log 2>&1; tail -2 a.log
[ $2 = after ] && { $R /bin/bash -c 'curl -fsSL https://claude.ai/install.sh | bash' > b.log 2>&1; tail -3 b.log; }
echo "@@@ npm"; $R /bin/bash -c 'ls -lan /root | head -20; id; npm --version; npm i -g prettier; echo "exit $?"; prettier --version; ls -lan /root/.npm; mkdir -p /root/n && cd /root/n && npm init -y > /dev/null && npm install --no-audit --no-fund express typescript; echo "exit $?"; ls node_modules | wc -l'
