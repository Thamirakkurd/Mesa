set -x
sudo apt-get update -qq; sudo apt-get install -y -qq proot curl > /dev/null
mkdir -p r out; curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ | grep -o 'ubuntu-base-24.04[.0-9]*-base-arm64.tar.gz' | sort -uV | tail -1 > name
curl -fsSL "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/$(cat name)" | tar -xz -C r
echo nameserver 8.8.8.8 > r/etc/resolv.conf; cp scene.py r/root/
P="proot --kill-on-exit --link2symlink -0 -r r -b /dev -b /proc -b /sys -w /root /usr/bin/env -i HOME=/root PATH=/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive"
du -sm r | tee out/log.txt
$P apt-get update -qq
$P bash -c 'apt-get install -y --no-install-recommends blender 2>&1 | grep -E "Need to get|After this|newly installed|^E:|rror"' >> out/log.txt
du -sm r | tee -a out/log.txt
$P blender --version | head -1 >> out/log.txt 2>&1
( time $P blender -b -P /root/scene.py ) 2>&1 | grep -vE "^Fra:" | tail -40 >> out/log.txt
$P bash -c 'apt-get install -y python3-numpy 2>&1 | tail -1' >> out/log.txt
( time $P blender -b -P /root/scene.py ) 2>&1 | grep -vE "^Fra:" | tail -25 >> out/log.txt
ls -la r/root >> out/log.txt; cp r/root/out.* out/ 2>/dev/null; nproc >> out/log.txt; cat out/log.txt
