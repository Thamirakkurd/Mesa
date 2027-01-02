#!/usr/bin/env bash
# Try vroot on a real ARM64 Linux with hard-link emulation switched on.
#
#   check-vroot.sh OUT_DIR      the report goes to OUT_DIR/report.txt
#
# A phone forbids hard links, so link2symlink is forced here (VROOT_FORCE_L2S).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p "${1:?usage: check-vroot.sh OUT_DIR}"
out="$(cd "$1" && pwd)"
work="$(mktemp -d)"
trap 'chmod -R u+rwX "$work" 2>/dev/null || true; rm -rf "$work"' EXIT

sudo apt-get update -qq
sudo apt-get install -y -qq clang lld llvm >/dev/null
bash "$root/scripts/build-vroot.sh" "$work/bin"

# The programs come from this computer, everything else is the guest's own.
guest="$work/rootfs"
# The runner hands down open files that are none of the guest's business.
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
    for step in make go_on back; do
        part "vroot across restarts: $step" "${with_vroot[@]}" /usr/bin/python3 /root/guest.py "$step"
    done
    # Use a real character device as a stand-in for a phone's GPU.
    part "individual device bind" "${with_vroot[@]}" -b /dev/zero:/dev/kgsl-3d0 \
        /bin/sh -c 'test -c /dev/kgsl-3d0 && head -c 1 /dev/kgsl-3d0 >/dev/null'
    part "vroot" "${with_vroot[@]}" /usr/bin/python3 /root/guest.py world archives links args race
    # A chat with a project: the folder of the project stands at a place that Mesa made.
    mkdir -p "$guest/workspace/shop" "$work/shop"
    echo sold >"$work/shop/list"
    part "a project" "${with_vroot[@]}" -b "$work/shop:/workspace/shop" -w /workspace/shop \
        /bin/sh -c '[ "$(pwd)" = /workspace/shop ] && [ "$(cat list)" = sold ] &&
            [ "$(ls /workspace)" = shop ] && echo new >made || echo "  FAILED"'
    [ "$(cat "$work/shop/made")" = new ] || echo "  FAILED"
    # General CLI output binds precede -r, just as in ExecPlan::bind.
    # The same guest paths in another chat must not see the first files.
    mkdir -p "$guest/mnt/data"
    for chat in first second; do
        mkdir -p "$work/$chat/workspace/.mesa/attachments/$chat" "$work/$chat/mnt/data"
        echo "att-$chat" >"$work/$chat/workspace/.mesa/attachments/$chat/clip.mp4"
        part "General chat $chat" env -i "${home[@]}" VROOT_FORCE_L2S=1 \
            "$work/bin/libvroot.so" --kill-on-exit --link2symlink --strict-id0 -w / \
            -b "$work/$chat/mnt/data:/mnt/data" -b "$work/$chat/workspace:/workspace" \
            -r "$guest" -b /usr -b /sys /bin/sh -c '
                [ "$(pwd)" = / ] &&
                [ "$(cat "/workspace/.mesa/attachments/$1/clip.mp4")" = "att-$1" ] &&
                ( [ "$1" = first ] || [ ! -e /workspace/.mesa/attachments/first/clip.mp4 ] ) &&
                test ! -e /workspace/shop && test ! -e /workspace/MESA.mp3 &&
                test ! -e /mnt/data/voice.wav &&
                echo "$1" >/workspace/MESA.mp3 && echo "$1" >/mnt/data/voice.wav' mesa "$chat"
        [ "$(cat "$work/$chat/workspace/MESA.mp3")" = "$chat" ] || echo "  FAILED"
        [ "$(cat "$work/$chat/mnt/data/voice.wav")" = "$chat" ] || echo "  FAILED"
    done
    echo "== nothing is left of the links"
    find "$guest/.l2s" "$guest/work" -mindepth 1 | tee "$work/left"
    [ ! -s "$work/left" ] || echo "  FAILED"
    part "stopping, with vroot" python3 "$root/native/vroot/host.py" "${with_vroot[@]}"

    # Use Mesa's strict mode here too. The upstream -0 fast mode bypasses
    # fstat(fd), so it cannot report the emulated link count on open files.
    echo '#!/bin/sh
exit 42' >"$guest/test/shebang_test.sh"
    chmod 755 "$guest/test/shebang_test.sh"
    termux=/data/data/com.termux/files/usr/var/lib/proot-distro/containers/debian/rootfs/.l2s
    echo PROOT_L2S_OK >"$guest/.l2s/.l2s.reloc0001.0003"
    ln -s "$termux/.l2s.reloc0001.0003" "$guest/.l2s/.l2s.reloc0001"
    ln -s "$termux/.l2s.reloc0001" "$guest/test/relocated_proot_hl"
    gcc -O2 -pthread "$work/bin/guest_torture.c" -o "$guest/test/guest_torture"
    part "vroot's own test" env -i "${home[@]}" VROOT_FORCE_L2S=1 "$work/bin/libvroot.so" \
        -r "$guest" --strict-id0 -l -b /usr:/usr:ro -w / /test/guest_torture
} | tee "$out/report.txt"
grep -q FAILED "$out/report.txt" && exit 1
echo "all of it works"
