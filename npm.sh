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
for i in 1 2 3; do vroot n.sh; done
echo "## as it comes"; cp $W/p/build/vroot $W/bin/libvroot.so.o; mv $MINE $W/bin/mine; cp $W/p/build/vroot $MINE
for i in 1 2 3; do vroot n.sh; done
cp $W/bin/mine $MINE
echo "## traced"; E=(strace -f -o /tmp/st -e trace=renameat,renameat2,mkdirat,linkat,unlinkat,openat,readlinkat,symlinkat,newfstatat "${E[@]}"); vroot n.sh | tee /tmp/said
T=$(grep "npm ERR! path" /tmp/said | head -1 | sed 's|.*/||'); D=$(grep "npm ERR! dest" /tmp/said | head -1 | sed 's|.*/||')
echo "name [$T] [$D]"; [ -n "$T" ] && grep -nE "$T" /tmp/st | cut -c1-420 | head -40; [ -n "$D" ] && grep -nE "$D" /tmp/st | cut -c1-420 | head -20
cat $R/usr/share/nodejs/npm/node_modules/cacache/lib/content/write.js 2>/dev/null | sed -n 60,200p; cat $R/usr/share/nodejs/npm/node_modules/@npmcli/fs/lib/move-file.js | head -60; ls $R/usr/share/nodejs/npm/node_modules/ | head -400 | tr '\n' ' '
