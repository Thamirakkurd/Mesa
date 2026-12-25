# The real engine with Mesa's own PRoot, a used Ubuntu 24.04, the real pages and a pretend AI.
exec 2>&1
H=$PWD; mkdir -p out data/tmp data/ubuntu tmp; L=$H/out/run.log; : > $L
sudo apt-get install -y -qq libtalloc-dev clang libvulkan-dev > /dev/null 2>&1
. scripts/proot-pins.env; git clone -q https://github.com/termux/proot p && git -C p checkout -q $PROOT_COMMIT; sed -i '1i #include <string.h>' p/src/extension/ashmem_memfd/ashmem_memfd.c
CFLAGS="-O2 -DARG_MAX=131072" make -C p/src -j4 HAS_LOADER_32BIT= > make.log 2>&1 || tail make.log
export LAB_PROOT=$H/p/src/proot LAB_LOADER=$H/p/src/loader/loader
N=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -oE "ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz" | sort -uV | tail -1)
curl -fsSL "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$N" | tar -xz -C data/ubuntu
V=${N#ubuntu-base-}; printf %s "${V%-base-arm64.tar.gz}" > data/ubuntu/.mesa-rootfs; mkdir -p data/ubuntu/.l2s
rm -f data/ubuntu/etc/resolv.conf; echo nameserver 8.8.8.8 > data/ubuntu/etc/resolv.conf
R="/usr/bin/env -i UV_USE_IO_URING=0 HOME=/root DEBIAN_FRONTEND=noninteractive PATH=/root/.local/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin PROOT_TMP_DIR=$H/tmp PROOT_L2S_DIR=$H/data/ubuntu/.l2s PROOT_LOADER=$LAB_LOADER $LAB_PROOT --kill-on-exit --link2symlink -0 -r $H/data/ubuntu -b /dev -b /proc -b /sys -w /root"
[ -e lab/quick ] || time $R /bin/bash -c '
apt-get update -qq; apt-get install -y -qq --no-install-recommends git ca-certificates curl ripgrep nodejs npm ffmpeg python3
apt-get install -y -qq --no-install-recommends jq cowsay openjdk-21-jdk-headless
curl -fsSL https://claude.ai/install.sh | bash; curl -fsSL https://chatgpt.com/codex/install.sh | CODEX_NON_INTERACTIVE=1 sh
npm i -g prettier 2>&1 | tail -5; npm prefix -g
echo "my notes" > /root/notes.txt; ln /root/notes.txt /root/notes2.txt; mkdir -p /root/.mesa/models /root/.config/x "/root/a folder"; echo weights > /root/.mesa/models/a.gguf; echo "Kurdî ێ" > "/root/a folder/ئەمە.txt"
git config --global user.name Lab; echo "alias k=ls" >> /root/.bashrc
claude --version; codex --version; prettier --version; ls -la /root/.local/bin' > used.log 2>&1
tail -25 used.log | tee -a $L
mkdir -p data/workspace/shop; echo "Dear reader, this is a letter." > data/workspace/shop/letter.txt; mkdir -p data/workspace/secret; echo "secret of another project" > data/workspace/secret/s.txt
mkdir web; tar -xf pay/*.tar* -C web 2>/dev/null || cp -R pay/. web/; W=$(dirname $(find web -name index.html | head -1)); cp lab/shim.js $W/static/; sed -i 's#<script src="/assets/static/mesa-bridge.js"></script>#<script src="/assets/static/mesa-bridge.js"></script><script src="/assets/static/shim.js"></script>#' $W/index.html; echo "web $W"
python3 lab/ai.py > out/ai.log 2>&1 &
# The chip: its place in Android, the real driver, and two stand-ins.
sudo touch /dev/kgsl-3d0; sudo chmod 666 /dev/kgsl-3d0; T=$(for pg in $(seq 1 15); do gh api "repos/$GITHUB_REPOSITORY/actions/artifacts?per_page=100&page=$pg" --jq '.artifacts[]|select(.name|startswith("engine-turnip"))|[.name,.workflow_run.id]|@tsv'; done | head -1); echo "driver: $T"; set -- $T
gh run download "$2" -R "$GITHUB_REPOSITORY" -n "$1" -D turnip; ls -la turnip; chmod +x turnip/*.so; cp turnip/*.so p/src/
gcc -shared -fPIC -o soft.so lab/shim.c -ldl; gcc -DBAD -shared -fPIC -o bad.so lab/shim.c -ldl
export RUST_LOG=info W
timeout 5400 python3 -u lab/drive.py 2>&1 | tee -a $L
tail -c 30000 server.log > out/server.log; true
