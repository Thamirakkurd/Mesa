#!/bin/bash
# Why does linking fail under React Native?
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/root LANG=C.UTF-8 DEBIAN_FRONTEND=noninteractive
T=/opt/mesa-android; mkdir -p $T/own /workspace/n && cp /workspace/mesa/crates/mesa-runtime/src/build/guest/* $T/own/; echo x > /workspace/n/a
PROJECT=/workspace/n OUT=$T/work/n HEAP_MB=2048 HANDS=4 JAVA=17 WANTS=ndk GRADLE=8.13 bash $T/own/computer.sh > /tmp/c.log 2>&1; tail -3 /tmp/c.log
export HOME=$T/home PATH=$T/bin:$PATH
sdkmanager 'ndk;27.1.12297006' 'cmake;3.22.1'; N=$T/sdk/ndk/27.1.12297006/toolchains/llvm/prebuilt/linux-x86_64
ls -la $T/sdk/ndk/27.1.12297006 | head; ls -la $N/bin | grep -E " (ld|lld|clang|ld.lld|clang-[0-9]+)( |$)"; file -L $N/bin/clang $N/bin/lld
echo 'int main(){return 0;}' > /tmp/a.c
try() { echo "--- $*"; "$@" 2>&1 | grep -vE "^ \"" | tail -5; echo "exit ${PIPESTATUS[0]}"; }
F="--target=aarch64-none-linux-android24 --sysroot=$N/sysroot"
try $N/bin/clang $F /tmp/a.c -o /tmp/a1
try env LD_PRELOAD=$T/x86/start.so $N/bin/clang $F /tmp/a.c -o /tmp/a2
try env LD_PRELOAD=$T/x86/start.so $N/bin/clang $F -no-canonical-prefixes /tmp/a.c -o /tmp/a3
try $N/bin/clang $F -no-canonical-prefixes /tmp/a.c -o /tmp/a4
$N/bin/clang $F -no-canonical-prefixes -### /tmp/a.c -o /tmp/a5 2>&1 | tail -1 | cut -c1-300
cd /tmp && try env LD_PRELOAD=$T/x86/start.so $N/bin/clang $F -no-canonical-prefixes -Wl,-z,max-page-size=16384 -Wl,--build-id=sha1 -Wl,--no-rosegment -Wl,--no-undefined-version -Wl,--fatal-warnings -Wl,--no-undefined -Qunused-arguments a.c -o a6 -latomic -lm
exit 0
