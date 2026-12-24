#!/bin/bash
# Proving ground: builds a whole project by its own GitHub recipe, inside a bare ARM Ubuntu.
set -uo pipefail
HERE=$(dirname "$(readlink -f "$0")")
T=/opt/mesa-android
SDK=/usr/local/lib/android/sdk
export DEBIAN_FRONTEND=noninteractive HOME=/root LANG=C.UTF-8
export PATH=/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
began=$SECONDS
mark() { echo "@@@ $((SECONDS - began)) s  $*  (disk $(du -sm "$T" "$SDK" /root 2>/dev/null | awk '{s+=$1} END {print s}') MB)"; }
fail() { echo "@@@ FAILED: $*"; exit 1; }
fetch() { curl -fL --retry 4 --retry-delay 2 -sS -o "$2.part" "$1" && mv "$2.part" "$2"; }
mkdir -p "$T" "$SDK"

apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates openssl git \
    bzip2 curl g++ gcc make jq tar unzip wget autoconf automake libtool libssl-dev libsqlite3-dev libyaml-dev pkg-config \
    python-is-python3 python3-pip python3-venv tree xz-utils bison flex m4 brotli lz4 zstd zip file patchelf pigz rsync \
    shellcheck sqlite3 time gawk gettext perl cmake ninja-build openssh-client \
    openjdk-17-jdk-headless qemu-user-static sudo > /tmp/apt.log 2>&1 || { tail -20 /tmp/apt.log; fail "apt"; }
fetch https://github.com/cli/cli/releases/download/v2.106.0/gh_2.106.0_linux_arm64.tar.gz /tmp/gh.tgz &&
    tar -xzf /tmp/gh.tgz -C /usr/local --strip-components=1 --wildcards '*/bin/gh' || fail gh
gh --version | head -1; sha256sum /tmp/gh.tgz; du -sh /usr
mark "programs of Ubuntu"

# Intel programs: the translator, their libraries, and the piece that puts the two together.
w=$(mktemp -d); mkdir -p $w/state/lists/partial $w/cache/archives/partial $T/x86
echo "deb [arch=amd64 signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg] http://archive.ubuntu.com/ubuntu noble main" > $w/list
: > $w/status
o=(-o APT::Architecture=amd64 -o APT::Architectures::=amd64 -o Dir::State=$w/state -o Dir::State::status=$w/status
   -o Dir::Cache=$w/cache -o Dir::Etc::sourcelist=$w/list -o Dir::Etc::sourceparts=/dev/null -o APT::Sandbox::User=root)
apt-get "${o[@]}" update -qq && (cd $w && apt-get "${o[@]}" download -qq libc6:amd64 libgcc-s1:amd64 libstdc++6:amd64 zlib1g:amd64) || fail "x86 libraries"
for one in $w/*.deb; do dpkg-deb -x $one $T/x86; done
[ -e $T/x86/lib64 ] || ln -s usr/lib64 $T/x86/lib64; [ -e $T/x86/lib ] || ln -s usr/lib $T/x86/lib
gcc -O2 -Wall -U_FORTIFY_SOURCE -fno-stack-protector -shared -fPIC -nostdlib -o $T/intel.so $HERE/intel.c || fail "intel.c"
export LD_PRELOAD=$T/intel.so
mark "Intel programs"

# Node, for the steps that are written in JavaScript.
v=$(curl -fsSL https://nodejs.org/dist/index.json | jq -r '[.[]|select(.version|startswith("v24."))][0].version')
fetch https://nodejs.org/dist/$v/node-$v-linux-arm64.tar.xz /tmp/node.tar.xz && tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 --exclude='*.md' --exclude=LICENSE || fail node
fetch https://github.com/nektos/act/releases/download/v0.2.99/act_Linux_arm64.tar.gz /tmp/act.tgz && tar -xzf /tmp/act.tgz -C $T act || fail act
echo "node $(node --version), $($T/act --version)"
mark "node and act"

# Android's SDK, where GitHub's computers have it.
export ANDROID_HOME=$SDK ANDROID_SDK_ROOT=$SDK JAVA_HOME=/usr/lib/jvm/java-17-openjdk-arm64
fetch https://dl.google.com/android/repository/commandlinetools-linux-13114758_latest.zip /tmp/clt.zip && sha256sum /tmp/clt.zip && unzip -q /tmp/clt.zip -d /tmp/clt &&
    mkdir -p $SDK/cmdline-tools && mv /tmp/clt/cmdline-tools $SDK/cmdline-tools/latest || fail "command line tools"
yes | $SDK/cmdline-tools/latest/bin/sdkmanager --licenses > /dev/null 2>&1
$SDK/cmdline-tools/latest/bin/sdkmanager "platforms;android-36" "build-tools;36.0.0" "platform-tools" 2>&1 | grep -v "^\[" | tail -5
$SDK/build-tools/36.0.0/aapt2 version || echo "aapt2 does not run"
mark "Android SDK"

# The first NDK for ARM computers. It stands in for the version that the project asks for.
fetch https://dl.google.com/android/repository/android-ndk-r31-beta1-linux-arm64.zip /tmp/ndk.zip && unzip -q /tmp/ndk.zip -d $T && sha1sum /tmp/ndk.zip && rm /tmp/ndk.zip || fail ndk
N=$(ls -d $T/android-ndk-r31*); cat $N/source.properties; ls $N $N/toolchains/llvm/prebuilt $N/prebuilt
for at in $N/toolchains/llvm/prebuilt $N/prebuilt; do [ -e $at/linux-x86_64 ] || ln -s linux-arm64 $at/linux-x86_64; done
want=$(sed -n 's/^  NDK_VERSION: *//p' /workspace/mesa/lab/recipe.yml | tr -d '"' | tr -d "'")
mkdir -p $SDK/ndk/$want && ln -s $N/* $SDK/ndk/$want/ && rm $SDK/ndk/$want/source.properties
sed "s/^Pkg.Revision.*/Pkg.Revision = $want/" $N/source.properties > $SDK/ndk/$want/source.properties
$SDK/ndk/$want/toolchains/llvm/prebuilt/linux-x86_64/bin/clang --version | head -2
mark "NDK"

S=$T/work/mesa/src; mkdir -p $S
rsync -a --delete --exclude=/target /workspace/mesa/ $S/ || fail rsync
cd $S && git config --global --add safe.directory '*' && git status --short | head -5
mkdir -p $T/cache /root/.config/act; printf -- '--container-daemon-socket=-\n' > /root/.config/act/actrc
ACT_DISABLE_VERSION_CHECK=1 timeout 9000 $T/act push -W lab/recipe.yml -j package -P ubuntu-24.04=-self-hosted \
    --artifact-server-path $T/work/mesa/artifacts --artifact-server-addr 127.0.0.1 \
    --concurrent-jobs 1 --cache-server-path $T/cache --cache-server-addr 127.0.0.1 --action-cache-path $T/actions \
    --env ANDROID_HOME=$SDK --env ANDROID_SDK_ROOT=$SDK --env LD_PRELOAD=$T/intel.so --env CI=true \
    ${GH_TOKEN:+-s GITHUB_TOKEN="$GH_TOKEN"} 2>&1 | while IFS= read -r line; do echo "$((SECONDS - began)) $line"; done
echo "act ended with ${PIPESTATUS[0]}"
mark "the recipe"
find $T/actions /tmp -path '*outputs*' -name '*.apk' -printf '%s %p\n'
apk=$(find $T/actions /tmp $T/kept -name '*.apk' 2>/dev/null | head -1)
[ -n "$apk" ] || fail "no app"
$SDK/build-tools/36.0.0/aapt2 dump badging "$apk" | head -3
unzip -l "$apk" | grep -E '\.so$|\.wasm|rootfs|alpine|index.html' | head -30
du -sm $T/* $SDK/* /root/.cargo /root/.rustup $S/target 2>/dev/null | sort -rn | head -20
mark "done"
