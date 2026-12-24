#!/bin/bash
# Inside of the bare Ubuntu: Mesa's own runner on Mesa's own recipe, twice.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/root LANG=C.UTF-8 DEBIAN_FRONTEND=noninteractive
T=/opt/mesa-android; mkdir -p $T/own && cp /workspace/$1/lab-own/* $T/own/ 2>/dev/null || cp /workspace/mesa/crates/mesa-runtime/src/build/guest/* $T/own/
for round in first second; do
  echo "@@@ ===== $round build of $1"
  /workspace/mesa/lab/rx/target/release/rx /workspace/$1 $1 2>&1 | tee /tmp/$round.log; s=${PIPESTATUS[0]}
  du -sm $T /root 2>/dev/null; [ $s = 0 ] || exit 1
  apk=$(sed -n 's/^@@ apk //p' /tmp/$round.log | tail -1); [ -n "$apk" ] || exit 1
  ls -l "$apk"; $T/aapt2/aapt2 dump badging "$apk" | grep -E "^package|launchable|application-label:|native-code"; unzip -l "$apk" | awk '{print $1, $4}' | grep -E '\.so$|\.wasm|\.tgz|index.html' | head -30
done
du -sm $T/* $T/work/$1/src/target 2>/dev/null | sort -rn | head -14
