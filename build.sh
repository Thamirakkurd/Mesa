set -x; source proot-pins.env; W=$HOME/w; mkdir -p $W/bin; cd $W
sudo apt-get update -qq; sudo apt-get install -y -qq libtalloc-dev clang lld libarchive-dev > /dev/null 2>&1
curl -fsSL https://github.com/termux/proot/archive/$PROOT_COMMIT.tar.gz | tar xz
( cd proot-$PROOT_COMMIT; grep -q '<string.h>' src/extension/ashmem_memfd/ashmem_memfd.c || sed -i '1i #include <string.h>' src/extension/ashmem_memfd/ashmem_memfd.c
  CFLAGS="-O2 -DARG_MAX=131072" make -C src -j4 HAS_LOADER_32BIT= > make.log 2>&1; tail -5 make.log; cp src/proot $W/bin/proot; cp src/loader/loader $W/bin/loader 2>/dev/null )
[ -x bin/proot ] || { sudo apt-get install -y -qq proot; cp $(which proot) bin/proot; echo "PROOT FROM APT"; }
g() { git clone -q https://github.com/$1 $2 && git -C $2 checkout -q $3; }
g qwerty123yucy/vroot vroot ee1194a4364f4d646933c420b725f921c3329c04; (cd vroot; make 2>&1 | tail -5; cp build/vroot $W/bin/)
g RickyTr99/burrow burrow a41d53cb6e45ae5050e0a3b3e2753b5a413a5cce; (cd burrow; make 2>&1 | tail -5; find . -name 'burrow' -type f -perm -1 | head -1 | xargs -I{} cp {} $W/bin/)
g Crest-Editor-Dev/Crest-Chroot crest fb725e5a1d2884f3aab7608a6de1f1b6036941c7; (cd crest; make 2>&1 | tail -5; cp build/xt_loader $W/bin/)
ls -la bin; uname -a; nproc
