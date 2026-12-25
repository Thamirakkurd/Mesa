#!/bin/bash
# The quick way: guest/build.sh as the engine starts it, twice.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/root LANG=C.UTF-8 DEBIAN_FRONTEND=noninteractive
T=/opt/mesa-android; mkdir -p $T/own && cp /workspace/mesa/crates/mesa-runtime/src/build/guest/* $T/own/
export PROJECT=/workspace/plain OUT=$T/work/plain GRADLE=8.9 JAVA=17 MODULE=:app NAME="Star Map Test" RUST=core MIN_SDK=24 HEAP_MB=2048
for round in first second; do
  echo "@@@ ===== $round"; s=$SECONDS; bash $T/own/build.sh 2>&1 | tee /tmp/log | grep -E "^@@|rror|FAIL|wrong|BUILD"; echo "@@@ took $((SECONDS - s)) s"
  apk=$(sed -n 's/^@@ apk //p' /tmp/log); [ -n "$apk" ] || { tail -40 /tmp/log; exit 1; }
  $T/aapt2/aapt2 dump badging "$apk" | grep -E "^package|label:|native"; unzip -l "$apk" | grep "\.so"
done
exit 0
