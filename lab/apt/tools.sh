#!/bin/bash
# The same as `packages` in Mesa's build/guest/tools.sh, but nothing of it is hidden.
apt() { apt-get -o DPkg::Lock::Timeout=300 -o Acquire::Retries=3 "$@"; }
missing=()
for one in ca-certificates openssl git bzip2 curl g++ gcc make jq tar unzip wget autoconf automake libtool \
    libssl-dev libsqlite3-dev libyaml-dev pkg-config python-is-python3 python3-pip python3-venv tree xz-utils \
    bison flex m4 brotli lz4 zstd zip file patchelf pigz rsync shellcheck sqlite3 time gawk gettext perl \
    cmake ninja-build openssh-client openjdk-17-jdk-headless qemu-user-static; do
    [ "$(dpkg-query -W -f='${Status}' "$one" 2>/dev/null)" = "install ok installed" ] || missing+=("$one")
done
echo "### missing: ${missing[*]}"
[ ${#missing[@]} = 0 ] && exit 0
dpkg --configure -a 2>&1 | tail -15
apt update -qq; apt install -y -qq --no-install-recommends "${missing[@]}" > /tmp/t.log 2>&1; s=$?
grep -n -B3 -A4 "dpkg: \|^E:\|rror" /tmp/t.log | head -80; echo "### lines $(wc -l < /tmp/t.log)"; exit $s
