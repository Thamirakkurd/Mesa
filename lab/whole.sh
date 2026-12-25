#!/bin/bash
# Inside of the bare Ubuntu: Mesa's own runner on Mesa's own recipe, twice.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/root LANG=C.UTF-8 DEBIAN_FRONTEND=noninteractive
[ -e /workspace/mesa/lab/once ] && ROUNDS=first
T=/opt/mesa-android; mkdir -p $T/own && cp /workspace/mesa/crates/mesa-runtime/src/build/guest/* $T/own/
for round in ${ROUNDS:-first second}; do
  echo "@@@ ===== $round build of $1"
  /workspace/mesa/lab/rx/target/release/rx /workspace/$1 $1 2>&1 | tee /tmp/$round.log; s=${PIPESTATUS[0]}
  du -sm $T /root 2>/dev/null; [ $s = 0 ] || exit 1
  apk=$(sed -n 's/^@@ apk //p' /tmp/$round.log | tail -1); [ -n "$apk" ] || exit 1
  ls -l "$apk"; $T/aapt2/aapt2 dump badging "$apk" | grep -E "^package|launchable|application-label:|native-code"; unzip -l "$apk" | awk '{print $1, $4}' | grep -E '\.so$|\.wasm|\.tgz|index.html' | head -30
done
du -sm /usr; dpkg-query -W -f='${Installed-Size} ${Package}\n' | sort -rn | head -5; du -sm $T/* $T/work/$1/src/target 2>/dev/null | sort -rn | head -14
$(ls -d /opt/mesa-android/sdk/build-tools/* | tail -1)/apksigner verify --print-certs "$apk" | head -3
exit 0
