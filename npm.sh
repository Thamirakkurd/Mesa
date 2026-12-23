sudo apt-get install -y -qq strace >/dev/null 2>&1
sed '/^if \[ "\$1" = same/,$d' dayrun.sh > pre.sh; set -- npm; . ./pre.sh
git clone -q https://github.com/qwerty123yucy/vroot $W/p && make -s -C $W/p CC=clang
time vroot tools.sh
cat > $R/work/n.sh <<'T'
export HOME=/root PATH=/usr/local/bin:/usr/bin:/bin LANG=C.UTF-8 TMPDIR=/tmp
rm -rf /work/n /root/.npm; mkdir -p /work/n; cd /work/n; npm init -y >/dev/null
timeout 100 npm install --no-audit --no-fund typescript express esbuild vite@5 > /tmp/o 2>&1; echo "rc $?"; grep -E "code|syscall|path|dest" /tmp/o | cut -c1-200; tail -1 /tmp/o
T
MINE=$W/bin/libvroot.so
for i in 1 2 3 4; do vroot n.sh; done
