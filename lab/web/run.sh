#!/bin/bash
# On the ARM computer: start the site like on the phone, twice, take pictures, change a file and see how long it takes.
N=$1; W=/tmp/w; mkdir -p out
inside() { env -i TERM=xterm PROOT_LOADER=/tmp/p/src/loader/loader PROOT_TMP_DIR=/tmp PROOT_L2S_DIR=/mnt/u/.l2s \
  /tmp/p/src/proot --kill-on-exit --link2symlink -0 -r /mnt/u -w / -b /dev -b /proc -b /sys -b $W:/workspace -b $PWD:/lab /bin/bash /lab/lab/web/inside.sh; }
lab/web/finder/target/release/finder $W/site > $W/site.env || exit 1; cat $W/site.env
for round in first again; do
  s=$(date +%s.%N); inside > /tmp/$round.log 2>&1 & P=$!
  ready=""; for i in $(seq 1 400); do
    kill -0 $P 2>/dev/null || break
    for port in $(sort -u /mnt/u/opt/mesa-android/sites/site/ports 2>/dev/null) 4870; do
      curl -sL -m 45 -o /tmp/page.html -w '%{http_code} %{content_type}' -H 'Accept: text/html' http://127.0.0.1:$port/ > /tmp/head 2>/dev/null
      grep -qE '^[2345][0-9]* text/html' /tmp/head && { ready=$port; break; }
    done; [ -n "$ready" ] && break; [ $(( $(date +%s) - ${s%.*} )) -gt 300 ] && break; sleep .3
  done
  echo "@@@ $N $round: ready at '$ready' after $(echo "$(date +%s.%N) - $s" | bc | cut -c1-6) s, $(cat /tmp/head)"
  grep -E "^@@" /tmp/$round.log; [ -n "$ready" ] || { echo 'PORTS:'; cat /mnt/u/opt/mesa-android/sites/site/ports; ss -ltnp | tail -8; tail -60 /tmp/$round.log | cut -c1-300; ps aux --sort=-%cpu | head -8 | cut -c1-200; exit 1; }
  echo "listens:"; ss -ltnp | grep -vE "127.0.0.5|systemd|sshd" | awk '{print $4, $6}' | tail -n +2
  if [ $round = again ]; then node lab/web/shoot.js http://127.0.0.1:$ready/ $N $W/site; fi
  du -sm /mnt/u/opt/mesa-android/sites/site $W/site | cat
  pkill -9 -f /tmp/p/src/proot; sleep 1; for p in $(ls -d /proc/[0-9]*); do [ "$(readlink $p/root 2>/dev/null)" = / ] && grep -qa MESA_PORTS $p/environ 2>/dev/null && kill -9 ${p#/proc/}; done; wait $P 2>/dev/null; sleep 2; : > /mnt/u/opt/mesa-android/sites/site/ports; ss -ltn | grep -c 4870
done
exit 0
