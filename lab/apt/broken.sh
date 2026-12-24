#!/bin/bash
# What the phone may have. $1: a program whose own script fails each time, a damaged download, or half of a program.
apt-get update -qq
case $1 in
script)
    apt-get install -y -qq adduser > /dev/null 2>&1
    printf '#!/bin/sh\necho "the disk is odd" >&2\nexit 1\n' > /var/lib/dpkg/info/adduser.postinst; chmod 755 /var/lib/dpkg/info/adduser.postinst
    awk '/^Package: adduser$/{p=1} p&&/^Status:/{print "Status: install ok half-configured"; p=0; next} {print}' /var/lib/dpkg/status > /tmp/st && cat /tmp/st > /var/lib/dpkg/status ;;
damaged)
    apt-get install -y -qq --download-only pigz gcc > /dev/null 2>&1
    for f in /var/cache/apt/archives/pigz_*.deb /var/cache/apt/archives/gcc-13_*.deb /var/cache/apt/archives/libmpc3*.deb; do n=$(stat -c %s "$f"); head -c $((n/2)) "$f" > /tmp/x; head -c $((n-n/2)) /dev/zero >> /tmp/x; cat /tmp/x > "$f"; done ;;
half)
    apt-get install -y -qq adduser > /dev/null 2>&1
    awk '/^Package: adduser$/{p=1} p&&/^Status:/{print "Status: install reinstreq half-installed"; p=0; next} {print}' /var/lib/dpkg/status > /tmp/st && cat /tmp/st > /var/lib/dpkg/status ;;
esac
echo "######## $1, as in v8.6"; bash /lab/tools.sh 2>&1 | cat > /tmp/old.log; grep -c . /tmp/old.log; grep -v "^###\|^$" /tmp/old.log | tail -7 | cut -c1-200
bash /lab/tools.sh 2>&1 | cat > /tmp/old.log; echo "again: $(grep -c . /tmp/old.log) lines, $(tail -1 /tmp/old.log | cut -c1-200)"
echo "######## $1, as now"; t=$SECONDS; JAVA=17 GRADLE= PROJECT=/tmp OUT=/tmp/out bash -c 'source /lab/new/tools.sh; packages "ca-certificates git curl tar unzip rsync gcc openjdk-17-jdk-headless qemu-user-static" openssl bzip2 g++ make jq wget autoconf automake libtool libssl-dev libsqlite3-dev libyaml-dev pkg-config python-is-python3 python3-pip python3-venv tree xz-utils bison flex m4 brotli lz4 zstd zip file patchelf pigz shellcheck sqlite3 time gawk gettext perl cmake ninja-build openssh-client; echo "### packages: $?"' 2>&1 | cat > /tmp/new.log; grep -a "^@@\|^ERROR\|^###" /tmp/new.log; echo "$((SECONDS-t)) s, $(dpkg -l | grep -c '^ii') installed, not well: $(dpkg -l | grep '^i[^i]' | tr '\n' ' ')"
gcc --version | head -1; ls /var/lib/dpkg/info/*.mesa 2>/dev/null; grep -a "dpkg: error" /opt/mesa-android/packages.log | sort | uniq -c | head
