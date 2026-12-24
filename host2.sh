# host2.sh APP: runs Mesa's own build scripts inside of Mesa's Ubuntu, under Android's rules for calls
APP=$1; LAYER=${2:-vroot}; W=$HOME/w; R=$W/rootfs; mkdir -p $W/tmp $R/work
U=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -o 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' | sort -V | tail -1)
curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$U | tar xz -C $R --no-same-owner --exclude='dev/*'
chmod -R u+rwX $R; mkdir -p $R/work $R/dev $R/proc $R/sys $R/opt/mesa-android/own $R/workspace; rm -f $R/etc/resolv.conf; printf "nameserver 8.8.8.8\nnameserver 1.1.1.1\n" > $R/etc/resolv.conf
printf "127.0.0.1 localhost\n" > $R/etc/hosts; printf 'APT::Sandbox::User "root";\nAcquire::Retries "3";\n' > $R/etc/apt/apt.conf.d/99mesa
cp real/* $R/opt/mesa-android/own/; cp guest2.sh $R/work/
if [ $APP = like ]; then cp -r sample $R/workspace/app; else git clone -q --depth 1 https://github.com/Thamirakkurd/TerraSync-Rust $R/workspace/app; fi
(cd $R/workspace/app; [ -d .git ] || { git init -q; git add -A; git -c user.name=m -c user.email=m@m commit -qm x; }; git rev-parse --short HEAD)
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang lld llvm >/dev/null
bash mesa/scripts/build-vroot.sh $W/bin >/dev/null || exit 1; P=c0b2d098469a64a88c0a7e240b1a1dc252988cdb; curl -fsSL https://github.com/termux/proot/archive/$P.tar.gz | tar xz -C $W; grep -q '<string.h>' $W/proot-$P/src/extension/ashmem_memfd/ashmem_memfd.c || sed -i '1i #include <string.h>' $W/proot-$P/src/extension/ashmem_memfd/ashmem_memfd.c; CPPFLAGS=-DARG_MAX=131072 CFLAGS="-O2 -Wno-error" make -C $W/proot-$P/src HAS_LOADER_32BIT= > /tmp/proot.log 2>&1 || tail -20 /tmp/proot.log
python3 allowed.py || exit 1
if [ $LAYER = vroot ]; then L=(python3 likephone.py /tmp/allowed.txt $W/bin/libvroot.so --kill-on-exit --link2symlink --strict-id0 -r $R -w / -b /sys -k 6.6.30-android15)
else L=($W/proot-$P/src/proot --kill-on-exit --link2symlink -0 -w / -b /dev -b /proc -b /sys -r $R); fi
inside() { env -i PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/root TERM=dumb LANG=C.UTF-8 TMPDIR=/tmp APP=$APP VROOT_FORCE_L2S=1 "${L[@]}" /bin/bash /work/guest2.sh "$@" 2>&1; }
sudo python3 watch.py $R $R/work/now > /tmp/watch.out 2>&1 &
inside probe
echo "RESULT stopped tools:"; echo early > $R/work/now
for sec in 9 14 26 40; do ( set -m; inside early > /tmp/early.log & P=$!; sleep $sec; kill -INT -- -$P; sleep 2; kill -KILL -- -$P 2>/dev/null; echo "RESULT after $sec s: $(grep '^@@' /tmp/early.log | tail -1), left $(pgrep -fc 'java|qemu|apt|dpkg')" ); done
for step in first again line; do
  T=$(date +%s); echo $step > $R/work/now
  if [ $step = line ]; then
    F=$(cd $R/workspace/app; ls app/src/main/java/com/example/like/MainActivity.kt 2>/dev/null || grep -rl "Settings" app/src/main/java --include=*.kt | head -1)
    sed -i '$a private const val MESA_LINE = "x"' $R/workspace/app/$F
  fi
  inside $step | tee /tmp/$step.log | grep -v "^> Task\|^$" | tail -n 60
  echo "RESULT $APP $step: $(( $(date +%s) - T )) s, $(grep -c '^> Task' /tmp/$step.log) task lines"; grep "^@@" /tmp/$step.log | sed 's/^/RESULT /'
  sleep 2; echo "RESULT left running: $(pgrep -fc 'java|qemu' || true)"
done
echo "RESULT stop in the middle:"; echo stop > $R/work/now; F=$R/workspace/app/$F; cp $F /tmp/keep.kt; sed -i '$a private const val MESA_LINE_2 = "x"' $F
( set -m; inside stop > /tmp/stop.log & P=$!; sleep 9; ps -o pid=,comm= --ppid $P | head -3; echo "RESULT running: $(pgrep -fc 'java|qemu')"; kill -INT -- -$P; sleep 1; echo "RESULT 1 s after INT: $(pgrep -fc 'java|qemu')"; sleep 2; kill -TERM -- -$P 2>/dev/null; sleep 2; echo "RESULT after TERM: $(pgrep -fc 'java|qemu')"; tail -2 /tmp/stop.log )
echo mistake > $R/work/now; cp /tmp/keep.kt $F; echo 'val wrong: Int = nothing(3)' >> $F; inside mistake > /tmp/mistake.log; grep -n "^e:\|What went wrong\|^@@" -A3 /tmp/mistake.log | sed 's/^/RESULT /'; cp /tmp/keep.kt $F
sudo touch /tmp/watch.stop; sleep 3; cat /tmp/watch.out
echo "RESULT the project's own folder:"; (cd $R/workspace/app; git status --short --ignored | sed 's/^/RESULT   /')
inside look | sed 's/^/RESULT /'
