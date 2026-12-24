#!/bin/bash
# What Mesa installs when it sets Ubuntu up. "old": that was done months ago, with the packages of then.
L=/etc/apt/sources.list.d/ubuntu.sources
[ "$1" = old ] && { cp $L /root/full.sources; sed -i '/^Suites:/s/ noble-[a-z]*//g; /noble-security/d' $L; cat $L; }
apt-get -qq update; apt-get install -y -qq --no-install-recommends git ca-certificates curl ripgrep nodejs npm ffmpeg > /tmp/first.log 2>&1; s=$?
[ $s = 0 ] || grep -n "dpkg\|^E:" /tmp/first.log | head -20
[ "$1" = old ] && cp /root/full.sources $L
dpkg -l | grep -c ^ii; exit $s
