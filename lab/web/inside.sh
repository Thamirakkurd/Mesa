#!/bin/bash
# Inside of the bare Ubuntu: Mesa's own script starts the site.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/root LANG=C.UTF-8 DEBIAN_FRONTEND=noninteractive
T=/opt/mesa-android; mkdir -p $T/own; cp /lab/crates/mesa-runtime/src/build/guest/* /lab/crates/mesa-runtime/src/site/guest/* $T/own/
. /workspace/site.env; export PROJECT=/workspace/site OUT=$T/sites/site PORT=4870
exec bash $T/own/site.sh
