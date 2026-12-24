#!/bin/bash
bash /workspace/mesa/lab/whole.sh lnreader | tail -400 | cut -c1-300 | grep -vE "^(C/C|> Task)" | tail -60
export PATH=/opt/mesa-android/bin:/usr/bin:/bin HOME=/root; T=/opt/mesa-android; N=$T/sdk/ndk/27.1.12297006/toolchains/llvm/prebuilt/linux-x86_64
D=$(find $T/work/lnreader/src/node_modules/.pnpm -maxdepth 9 -type d -path "*worklets*/.cxx/*/arm64-v8a" 2>/dev/null | head -1); [ -n "$D" ] || D=$(find $T/work/lnreader/src/node_modules/.pnpm -type d -name arm64-v8a -path "*.cxx*" | head -1); echo "DIR $D"
echo 'int main(){return 0;}' > /tmp/a.c; F="--target=aarch64-none-linux-android24 --sysroot=$N/sysroot"
try() { echo "--- $1"; shift; "$@" 2>&1 | tail -3; echo "exit ${PIPESTATUS[0]}"; }
ls -la $N/ $N/bin | grep -E "lld|bin|clang( |$)"
cd /tmp; try "in /tmp" $N/bin/clang $F a.c -o a1
cd "$D"; try "in the folder" $N/bin/clang $F /tmp/a.c -o /tmp/a2
try "in the folder, preload" env LD_PRELOAD=$T/x86/start.so $N/bin/clang $F /tmp/a.c -o /tmp/a3
try "ld.lld itself" $N/bin/ld.lld --version
try "ld.lld with preload" env LD_PRELOAD=$T/x86/start.so $N/bin/ld.lld --version
E=$(grep -rl "COMMAND" $D/CMakeFiles/CMakeError.log $D/CMakeFiles/CMakeOutput.log 2>/dev/null | head -2); tail -30 $E | cut -c1-300
grep -hE "CMAKE_(LINKER|C_COMPILER|MAKE_PROGRAM|C_FLAGS|AR):" $D/CMakeCache.txt
P=$(pgrep -f GradleDaemon | head -1); echo "gradle $P"; [ -n "$P" ] && tr '\0' '\n' < /proc/$P/environ | cut -c1-200
[ -n "$P" ] && { mapfile -d '' -t V < /proc/$P/environ; try "with Gradle's surroundings" env -i "${V[@]}" $N/bin/clang $F /tmp/a.c -o /tmp/a4; for v in "${V[@]}"; do env -i "$v" PATH=/usr/bin:/bin $N/bin/clang $F /tmp/a.c -o /tmp/a5 > /dev/null 2>&1 || echo "GUILTY ${v:0:200}"; done; }
exit 0
