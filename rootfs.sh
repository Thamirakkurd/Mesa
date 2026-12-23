set -x; H=$PWD; R=$HOME/w/rootfs; mkdir -p $R
U=$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -o 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' | sort -V | tail -1)
curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$U | sudo tar xz -C $R
sudo rm -f $R/etc/resolv.conf; echo "nameserver 8.8.8.8" | sudo tee $R/etc/resolv.conf
for d in dev proc sys; do sudo mount --bind /$d $R/$d; done
sudo chroot $R /usr/bin/env -i HOME=/root PATH=/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive bash -c '
apt-get update -qq; apt-get install -y -qq git curl ca-certificates python3 gcc libc6-dev ripgrep nodejs npm file > /dev/null 2>&1
curl -fsSL https://claude.ai/install.sh | bash; curl -fsSL https://antigravity.google/cli/install.sh | bash
ls -la /root/.local/bin; file -L /root/.local/bin/*
mkdir -p /work/repo && cd /work/repo && git init -q && git config --global user.email a@b && git config --global user.name a && git config --global --add safe.directory "*" && python3 - <<P
import os
for i in range(3000):
    d=f"src/m{i%60}"; os.makedirs(d,exist_ok=True); open(f"{d}/f{i}.c","w").write(f"int f{i}(int x){{return x+{i};}}\n"*20)
P
git add -A && git commit -qm x; cd /work; tar czf repo.tgz repo
printf "#include <stdio.h>\nint main(){puts(\"ok\");}\n" > a.c'
for d in dev proc sys; do sudo umount $R/$d; done
sudo cp $H/guest.sh $R/work/; sudo chown -R $(id -u):$(id -g) $R; du -sh $R
