#!/bin/bash
# The same as `packages` in Mesa's build/guest/tools.sh.
apt() { apt-get -o DPkg::Lock::Timeout=300 -o Acquire::Retries=3 "$@"; }
all=(ca-certificates openssl git bzip2 curl g++ gcc make jq tar unzip wget autoconf automake libtool
    libssl-dev libsqlite3-dev libyaml-dev pkg-config python-is-python3 python3-pip python3-venv tree xz-utils
    bison flex m4 brotli lz4 zstd zip file patchelf pigz rsync shellcheck sqlite3 time gawk gettext perl
    cmake ninja-build openssh-client openjdk-17-jdk-headless qemu-user-static)
missing=()
for one in "${all[@]}"; do
    [ "$(dpkg-query -W -f='${Status}' "$one" 2>/dev/null)" = "install ok installed" ] || missing+=("$one")
done
[ "$1" = get ] && { apt update -qq; apt install -y -qq --no-install-recommends --download-only "${missing[@]}" > /dev/null; echo "### downloaded $?"; exit; }
echo "### missing ${#missing[@]}: ${missing[*]}"
[ ${#missing[@]} = 0 ] && exit 0
dpkg --configure -a > /tmp/conf.log 2>&1; echo "### configure -a: $?"; grep -n "rror" /tmp/conf.log | head -5
apt update -qq; apt install -y -qq --no-install-recommends -o Debug::pkgDPkgPM=1 "${missing[@]}" > /tmp/dbg.log 2>&1; echo "### dpkg calls: $(grep -ac "^\(/\|.\)*dpkg.*--" /tmp/dbg.log)"; grep -aE "dpkg.*(--unpack|--configure|--remove|--triggers)" /tmp/dbg.log | cut -c1-600 | head -40; apt install -y -qq --no-install-recommends "${missing[@]}"
