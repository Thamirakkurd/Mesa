# host.sh LAYER APP: builds an app inside of Mesa's Ubuntu, and measures time, memory and room
LAYER=$1; APP=$2; W=$HOME/w; R=$W/rootfs; mkdir -p $W/tmp $R/work
echo "RESULT computer: $(nproc) cores, $(free -g | awk '/Mem/{print $2}') GB, $(lscpu | awk -F: '/Model name/{print $2}' | xargs)"
U=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -o 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' | sort -V | tail -1)
curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$U | tar xz -C $R --no-same-owner --exclude='dev/*'
chmod -R u+rwX $R; mkdir -p $R/work $R/dev $R/proc $R/sys; rm -f $R/etc/resolv.conf; printf "nameserver 8.8.8.8\nnameserver 1.1.1.1\n" > $R/etc/resolv.conf
printf "127.0.0.1 localhost\n" > $R/etc/hosts; printf 'APT::Sandbox::User "root";\nAcquire::Retries "3";\n' > $R/etc/apt/apt.conf.d/99mesa
cp guest/* $R/work/
E=(env -i PATH=/usr/bin:/bin HOME=/root TERM=dumb LANG=C.UTF-8 TMPDIR=/tmp APP=$APP)
if [ $LAYER = vroot ]; then
  sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang lld llvm >/dev/null
  bash mesa/scripts/build-vroot.sh $W/bin >/dev/null || exit 1
  inside() { "${E[@]}" VROOT_FORCE_L2S=1 $W/bin/libvroot.so --kill-on-exit --link2symlink --strict-id0 -r $R -w / -b /sys -k $(uname -r) /bin/bash /work/$1 2>&1; }
else
  sudo chown -R root:root $R; for d in dev proc sys; do sudo mount --bind /$d $R/$d; done
  inside() { sudo "${E[@]}" /usr/sbin/chroot $R /bin/bash /work/$1 2>&1; }
fi
# The most memory that all programs of the build took together, by the steps of the build.
sudo python3 watch.py $R $R/work/now > /tmp/watch.out 2>&1 &
inside setup.sh; inside build.sh
sudo touch /tmp/watch.stop; sleep 3; cat /tmp/watch.out
