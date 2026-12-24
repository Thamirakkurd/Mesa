#!/bin/bash
# What the phone may have: adduser is there, but its script fails, each time.
apt-get update -qq; apt-get install -y -qq adduser > /dev/null 2>&1
printf '#!/bin/sh\necho "the disk is odd" >&2\nexit 1\n' > /var/lib/dpkg/info/adduser.postinst; chmod 755 /var/lib/dpkg/info/adduser.postinst
awk '/^Package: adduser$/{p=1} p&&/^Status:/{print "Status: install ok half-configured"; p=0; next} {print}' /var/lib/dpkg/status > /tmp/st && cat /tmp/st > /var/lib/dpkg/status
dpkg -l adduser | tail -1
echo "######## as in v8.6"; bash /lab/tools.sh 2>&1 | cat > /tmp/old.log; grep -c . /tmp/old.log; grep -v "^###\|^$" /tmp/old.log | tail -8
echo "######## as now"; JAVA=17 GRADLE= PROJECT=/tmp OUT=/tmp/out bash -c 'source /lab/new/tools.sh; mkdir -p /opt/mesa-android; packages "ca-certificates git curl tar unzip rsync gcc openjdk-17-jdk-headless qemu-user-static" openssl bzip2 g++ make jq wget autoconf automake libtool libssl-dev libsqlite3-dev libyaml-dev pkg-config python-is-python3 python3-pip python3-venv tree xz-utils bison flex m4 brotli lz4 zstd zip file patchelf pigz shellcheck sqlite3 time gawk gettext perl cmake ninja-build openssh-client' 2>&1 | cat > /tmp/new.log; s=$?; grep -a "^@@\|^ERROR" /tmp/new.log; echo "### ended with ${PIPESTATUS[0]}"
dpkg -l | grep -c "^ii"; dpkg-query -W -f='${Status} ${Package}\n' gcc g++ make python3-pip openssh-client adduser 2>&1
