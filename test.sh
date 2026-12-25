exec 2>&1
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang curl > /dev/null
C=c0b2d098469a64a88c0a7e240b1a1dc252988cdb; curl -fsSL "https://github.com/termux/proot/archive/$C.tar.gz" | tar -xz
S=$PWD/proot-$C/src; sed -i '1i #include <string.h>' $S/extension/ashmem_memfd/ashmem_memfd.c
CFLAGS="-O2 -DARG_MAX=131072" make -C $S -j4 HAS_LOADER_32BIT= > make.log 2>&1
mkdir -p r tmp; docker pull -q debian:sid-slim; I=$(docker create debian:sid-slim); docker export $I | tar -x -C r --exclude='dev/*'
rm -f r/etc/resolv.conf; echo nameserver 8.8.8.8 > r/etc/resolv.conf; mkdir -p r/usr/local/share/mesa r/usr/local/bin
cp mesa3d.py r/usr/local/share/mesa/; cp out/people.tar.xz r/root/; H=$(sha256sum out/people.tar.xz | cut -d' ' -f1)
sed "s#@PEOPLE@#file:///root/people.tar.xz#; s#@SUM@#$H#; s#@SIZE@#13 MB#g" mesa-3d > r/usr/local/bin/mesa-3d; chmod 755 r/usr/local/bin/*
cp hammer.py smith.py wrong*.py r/root/; echo 'bpy.ops.mesh.primitive_uv_sphere_add(radius=.5, segments=128, ring_count=64); b = bpy.context.object; print("lighter:", lighter(b, 800)); unwrap(b); smooth(b); paint(b, "#c9a227", metal=1, glow=0.3)' > r/root/ball.py
export PROOT_LOADER=$S/loader/loader PROOT_TMP_DIR=$PWD/tmp
P="$S/proot --kill-on-exit --link2symlink -0 -r r -b /dev -b /proc -b /sys -w /root /usr/bin/env -i HOME=/root DEBIAN_FRONTEND=noninteractive PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
$P bash -c 'apt-get update -qq; apt-get install -y -qq --no-install-recommends curl ca-certificates python3 python3-numpy blender; blender --version | head -1' 2>&1 | tail -1
t() { echo; echo "\$ $*"; local a=$(date +%s); timeout 900 $P "$@"; echo "[exit $?, $(( $(date +%s) - a )) s]"; }
{ t mesa-3d make hammer.py; t mesa-3d make smith.py out/smith; t mesa-3d look out/smith.glb look; t mesa-3d make ball.py; t mesa-3d make wrong.py; t mesa-3d make wrong2.py; t mesa-3d moves | tail -4; } > out/log.txt 2>&1
cp r/root/*.png r/root/out/* out/; rm out/people.tar.xz; du -sm r >> out/log.txt; cat out/log.txt
