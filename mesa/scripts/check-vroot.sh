#!/usr/bin/env bash
# Try vroot on a real ARM64 Linux, beside the PRoot that Mesa ships, with the same files.
#
#   check-vroot.sh OUT_DIR      the report goes to OUT_DIR/report.txt
#
# A phone also forbids hard links and some system calls. The first is switched on here
# (VROOT_FORCE_L2S). The second is not tested here: Mesa tries itself on the phone before
# it uses vroot.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
source "$root/scripts/proot-pins.env"
mkdir -p "${1:?usage: check-vroot.sh OUT_DIR}"
out="$(cd "$1" && pwd)"
work="$(mktemp -d)"
trap 'chmod -R u+rwX "$work" 2>/dev/null || true; rm -rf "$work"' EXIT

sudo apt-get update -qq
sudo apt-get install -y -qq libtalloc-dev clang lld llvm >/dev/null
bash "$root/scripts/build-vroot.sh" "$work/bin"
mkdir -p "$work/plain" && git clone -q https://github.com/qwerty123yucy/vroot "$work/p" && make -s -C "$work/p" CC=clang && cp "$work/p/build/vroot" "$work/plain/"

curl -fsSL --retry 3 "https://github.com/termux/proot/archive/$PROOT_COMMIT.tar.gz" | tar -xz -C "$work"
proot="$work/proot-$PROOT_COMMIT/src"
sed -i '1i #include <string.h>' "$proot/extension/ashmem_memfd/ashmem_memfd.c"
CFLAGS="-O2 -DARG_MAX=131072" make -C "$proot" -j"$(nproc)" HAS_LOADER_32BIT= >"$work/proot.log" 2>&1 ||
    { tail -30 "$work/proot.log"; exit 1; }

# The programs come from this computer, everything else is the guest's own.
guest="$work/rootfs"
for fd in /proc/$$/fd/*; do
    fd="${fd##*/}"
    [ "$fd" -lt 3 ] || [ "$fd" = 255 ] || eval "exec $fd>&-"
done
mkdir -p "$guest"/{etc,tmp,var,root,dev,proc,sys,usr,work,test}
for dir in bin sbin lib; do ln -s "usr/$dir" "$guest/$dir"; done
cp -a /etc/alternatives /etc/ld.so.cache /etc/passwd /etc/group "$guest/etc/"
echo mesa >"$guest/etc/hostname"
echo GUEST_ROOT_OK >"$guest/etc/vroot_marker"
echo "nameserver 127.0.0.1" >"$guest/etc/resolv.conf"
cp "$root/native/vroot/guest.py" "$guest/root/"

home=(PATH=/usr/bin:/bin HOME=/root LANG=C.UTF-8 TERM=xterm)
with_proot=(env -i "${home[@]}" "PROOT_LOADER=$proot/loader/loader" "PROOT_TMP_DIR=$work"
    "$proot/proot" --kill-on-exit --link2symlink -0 -r "$guest" -w /work
    -b /usr -b /dev -b /proc -b /sys)
with_vroot=(env -i "${home[@]}" VROOT_FORCE_L2S=1
    "$work/bin/libvroot.so" --kill-on-exit --link2symlink --strict-id0 -r "$guest" -w /work
    -b /usr -b /sys -k "$(uname -r)")

part() {
    echo "== $1"
    shift
    # Into a file: a program that stays behind would keep a pipe open.
    timeout -k 5 120 "$@" >"$work/said" 2>&1 </dev/null || echo "  FAILED" >>"$work/said"
    cat "$work/said"
}
{
    uname -srm
    part "PRoot makes files" "${with_proot[@]}" /usr/bin/python3 /root/guest.py make
    part "vroot goes on with them" "${with_vroot[@]}" /usr/bin/python3 /root/guest.py go_on
    part "PRoot goes on again" "${with_proot[@]}" /usr/bin/python3 /root/guest.py back
    part "vroot" "${with_vroot[@]}" /usr/bin/python3 /root/guest.py world links args race
    echo "== nothing is left of the links"
    find "$guest/.l2s" "$guest/work" -mindepth 1 | tee "$work/left"
    [ ! -s "$work/left" ] || echo "  FAILED"
    part "stopping, with PRoot as Mesa does it today" python3 "$root/native/vroot/host.py" "${with_proot[@]}"
    part "stopping, with vroot" python3 "$root/native/vroot/host.py" "${with_vroot[@]}"

    # vroot's own test, as an ordinary user and with links switched on.
    echo '#!/bin/sh
exit 42' >"$guest/test/shebang_test.sh"
    chmod 755 "$guest/test/shebang_test.sh"
    termux=/data/data/com.termux/files/usr/var/lib/proot-distro/containers/debian/rootfs/.l2s
    echo PROOT_L2S_OK >"$guest/.l2s/.l2s.reloc0001.0003"
    ln -s "$termux/.l2s.reloc0001.0003" "$guest/.l2s/.l2s.reloc0001"
    ln -s "$termux/.l2s.reloc0001" "$guest/test/relocated_proot_hl"
    gcc -O2 -pthread "$work/bin/guest_torture.c" -o "$guest/test/guest_torture"
    # The runner hands down files that are none of the guest's business.
    part "open files" "${with_vroot[@]}" /bin/bash -c 'ls -l /proc/self/fd'
    if [ -x "$work/plain/vroot" ]; then
        part "vroot's own test, vroot as it comes" env -i "${home[@]}" VROOT_FORCE_L2S=1 "$work/plain/vroot" \
            -r "$guest" -0 -l -b /usr:/usr:ro -w / /test/guest_torture
    fi
    part "vroot's own test" env -i "${home[@]}" VROOT_FORCE_L2S=1 "$work/bin/libvroot.so" \
        -r "$guest" -0 -l -b /usr:/usr:ro -w / /test/guest_torture
} | tee "$out/report.txt"
grep -q FAILED "$out/report.txt" && exit 1
echo "all of it works"
