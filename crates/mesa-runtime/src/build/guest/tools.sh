# What both ways of building need: words for Mesa, and tools that stay in Ubuntu.
#
# Lines that begin with "@@" are for Mesa, all others are the log. The script that reads this
# file has set JAVA, the version of Java, and GRADLE, the version of Gradle, if it needs one.

HOME_OF_TOOLS=/opt/mesa-android
SDK=$HOME_OF_TOOLS/sdk
HERE=$HOME_OF_TOOLS/own
export ANDROID_HOME=$SDK GRADLE_USER_HOME=$HOME_OF_TOOLS/gradle-home
export JAVA_HOME=/usr/lib/jvm/java-$JAVA-openjdk-arm64
export PATH=$HOME/.cargo/bin:$PATH
# The project's files belong to Mesa, and git asks whether that is all right. Many builds ask git
# for a version.
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0='*'

# Google's programs for Intel computers run through QEMU. Newer releases of Ubuntu have it under
# another name.
RELEASE=$(. /etc/os-release && echo "$VERSION_ID $VERSION_CODENAME")
case "$RELEASE" in
"24.04 "*) QEMU=qemu-x86_64-static QEMU_PACKAGE=qemu-user-static ;;
*) QEMU=qemu-x86_64 QEMU_PACKAGE=qemu-user ;;
esac

say() { echo "@@ $*"; }
# Something of Mesa or of Ubuntu does not work, or a mistake in the project.
fail() { say "fail $*"; exit 1; }
mistake() { say "mistake $*"; exit 1; }
apt() { apt-get -o DPkg::Lock::Timeout=300 -o Acquire::Retries=3 "$@"; }

# A download that broke off never looks like a finished one.
fetch() {
    curl -fL --retry 4 --retry-delay 2 -sS -o "$2.part" "$1" && mv "$2.part" "$2"
}

# ---- tools: they stay, and are looked for each time ----

missing() {
    local one
    for one in "$@"; do
        [ "$(dpkg-query -W -f='${Status}' "$one" 2>/dev/null)" = "install ok installed" ] || echo "$one"
    done
}

# By default apt gives dpkg a terminal of its own, and dpkg's messages got lost in it on a phone.
install() { apt install -y -qq --no-install-recommends -o Dpkg::Use-Pty=0 "$@"; }

# One program that dpkg could not finish keeps all others away, for good. False: there is none.
mend() {
    local one script broken
    dpkg --configure -a
    broken=($(dpkg-query -W -f='${db:Status-Abbrev} ${binary:Package}\n' | awk '$1 ~ /^i[FH]/ {print $2}'))
    [ ${#broken[@]} = 0 ] && return 1
    for one in "${broken[@]}"; do
        # Its files are there, which is all that a build needs. Only its own script cannot do its
        # work inside of an Android app, so it is left out this time.
        script=$(ls "/var/lib/dpkg/info/$one.postinst" "/var/lib/dpkg/info/${one%%:*}.postinst" 2> /dev/null | head -n 1)
        [ -z "$script" ] || mv "$script" "$script.mesa"
        dpkg --configure "$one" || install --reinstall "$one"
        [ -z "$script" ] || [ -e "$script" ] || mv "$script.mesa" "$script"
        rm -f "$script.mesa"
    done
}

# $1: what no build can do without. The others are good to have: many projects need none of them.
packages() {
    local needed=$1 log=$HOME_OF_TOOLS/packages.log one round
    shift
    local list=($(missing $needed "$@"))
    [ ${#list[@]} = 0 ] && return
    say "tool Programs of Ubuntu"
    # An install that was stopped on its way is finished first.
    dpkg --configure -a > /dev/null 2>&1
    apt update -qq || fail "Ubuntu's list of programs could not be downloaded"
    install "${list[@]}" && return
    say "tool Repairing Ubuntu"
    mkdir -p "$HOME_OF_TOOLS"
    {
        # A file that was damaged while it was saved would be taken again and again.
        apt clean
        for round in 1 2 3 4 5 6 7 8; do
            mend || [ $round = 1 ] || break
            install -f
            install "${list[@]}" && break
        done
        for one in $(missing "${list[@]}"); do
            say "tool $one" >&3
            install -o Dpkg::Install::Recursive=false "$one"
        done
    } 3>&1 > "$log" 2>&1
    list=($(missing $needed "$@"))
    [ ${#list[@]} = 0 ] && return
    # Why: what dpkg says, with the last words of the program's own script before it.
    grep -a -B2 -A1 "^dpkg: error" "$log" | grep -av "^--$" | awk '!seen[$0]++' | head -n 12 | sed 's/^/ERROR: /'
    list=($(missing $needed))
    [ ${#list[@]} = 0 ] || fail "Ubuntu could not install ${list[*]}"
    say "tool Going on without $(missing "$@" | tr '\n' ' ')"
}

# Some of Google's programs exist only for Intel computers. They run through a translator (QEMU),
# with Ubuntu's own libraries for Intel beside it.
INTEL=$HOME_OF_TOOLS/x86
intel() {
    [ -e "$INTEL/ready" ] && [ -e "$INTEL/usr/lib/x86_64-linux-gnu/libz.so.1" ] && return
    say "tool A translator for Intel programs"
    local work one
    work=$(mktemp -d) && mkdir -p "$work/state/lists/partial" "$work/cache/archives/partial" "$INTEL"
    echo "deb [arch=amd64 signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg]" \
        "http://archive.ubuntu.com/ubuntu ${RELEASE#* } main" > "$work/list"
    : > "$work/status"
    local other=(-o APT::Architecture=amd64 -o APT::Architectures::=amd64
        -o "Dir::State=$work/state" -o "Dir::State::status=$work/status"
        -o "Dir::Cache=$work/cache" -o "Dir::Etc::sourcelist=$work/list"
        -o Dir::Etc::sourceparts=/dev/null)
    apt "${other[@]}" update -qq &&
        (cd "$work" && apt "${other[@]}" download -qq libc6:amd64 libgcc-s1:amd64 libstdc++6:amd64 zlib1g:amd64) ||
        fail "The libraries for Intel programs could not be downloaded"
    for one in "$work"/*.deb; do
        dpkg-deb -x "$one" "$INTEL" || fail "The libraries for Intel programs are broken"
    done
    [ -e "$INTEL/lib64" ] || ln -s usr/lib64 "$INTEL/lib64"
    [ -e "$INTEL/lib" ] || ln -s usr/lib "$INTEL/lib"
    rm -rf "$work"
    touch "$INTEL/ready"
}

# Google's aapt2, which packs an app's pictures and texts, is one of them.
AAPT2=$HOME_OF_TOOLS/aapt2/aapt2
aapt2() {
    mkdir -p "${AAPT2%/*}"
    cat > "$AAPT2" <<X
#!/bin/sh
exec $QEMU -L $INTEL "\$(ls -d $SDK/build-tools/*/aapt2 | sort -V | tail -n 1)" "\$@"
X
    chmod +x "$AAPT2"
}

gradle_tool() {
    local at=$HOME_OF_TOOLS/gradle-$GRADLE from=https://services.gradle.org/distributions/gradle-$GRADLE-bin.zip
    [ -x "$at/bin/gradle" ] && return
    say "tool Gradle $GRADLE"
    local zip=$HOME_OF_TOOLS/gradle.zip
    fetch "$from" "$zip" && fetch "$from.sha256" "$zip.sha256" || fail "Gradle could not be downloaded"
    echo "$(cat "$zip.sha256")  $zip" | sha256sum -c --quiet || fail "Gradle's file is broken"
    local new=$HOME_OF_TOOLS/new
    rm -rf "$new" "$at"
    unzip -q "$zip" -d "$new" && mv "$new/gradle-$GRADLE" "$at" || fail "Gradle could not be unpacked"
    rm -rf "$new" "$zip" "$zip.sha256"
}

# Gradle downloads the parts of the Android SDK by itself. It asks for this first: the user
# has agreed to Google's terms on Mesa's page.
licences() {
    mkdir -p "$SDK/licenses"
    printf '\n8933bad161af4178b1185d1a37fbf41ea5269c55\nd56f5187479451eabf01fb78af6dfcb131a6481e\n24333f8a63b6825ea9c5514f83c2829b004d1fee\n' \
        > "$SDK/licenses/android-sdk-license"
}

# Google's program that installs parts of the SDK. Mesa's own stands before it.
android_sdk() {
    local at=$SDK/cmdline-tools/latest zip=/tmp/android-tools.zip
    if [ ! -e "$at/bin/sdkmanager-google" ]; then
        say "tool Android SDK"
        fetch https://dl.google.com/android/repository/commandlinetools-linux-13114758_latest.zip "$zip" &&
            echo "7ec965280a073311c339e571cd5de778b9975026cfcbe79f2b1cdcb1e15317ee  $zip" | sha256sum -c --quiet ||
            fail "The Android SDK could not be downloaded"
        rm -rf "$SDK/cmdline-tools" && mkdir -p "$SDK/cmdline-tools" &&
            unzip -q "$zip" -d "$SDK/cmdline-tools" && mv "$SDK/cmdline-tools/cmdline-tools" "$at" &&
            mv "$at/bin/sdkmanager" "$at/bin/sdkmanager-google" || fail "The Android SDK could not be unpacked"
        rm "$zip"
    fi
    printf '#!/bin/bash\nexec bash %s/sdkmanager.sh "$@"\n' "$HERE" > "$at/bin/sdkmanager"
    chmod +x "$at/bin/sdkmanager"
}

# The first NDK that Google made for ARM computers. It stands in for the versions that projects
# ask for, which exist only for Intel.
USUAL_NDK=27.3.13750724
ndk_tool() {
    local own=$HOME_OF_TOOLS/ndk-r31 zip=$HOME_OF_TOOLS/ndk.zip version at one
    if [ ! -e "$own/ready" ]; then
        say "tool Google's C++ tools (NDK)"
        fetch https://dl.google.com/android/repository/android-ndk-r31-beta1-linux-arm64.zip "$zip" &&
            echo "be1d2d5505fcee614bb81e43b77abf06b8751be3  $zip" | sha1sum -c --quiet ||
            fail "Google's C++ tools could not be downloaded"
        rm -rf "$own" "$own.new" && unzip -q "$zip" -d "$own.new" && mv "$own.new"/* "$own" ||
            fail "Google's C++ tools could not be unpacked"
        rm -rf "$zip" "$own.new"
        # Builds look for them where the Intel ones would be.
        for one in "$own/toolchains/llvm/prebuilt" "$own/prebuilt"; do
            [ -d "$one/linux-arm64" ] && ln -sfn linux-arm64 "$one/linux-x86_64"
        done
        old_androids "$own/toolchains/llvm/prebuilt/linux-arm64"
        touch "$own/ready"
    fi
    for version in "$@"; do
        at=$SDK/ndk/$version
        [ -e "$at/source.properties" ] && continue
        mkdir -p "$at" && ln -sfn "$own"/* "$at/" && rm "$at/source.properties" &&
            sed "s/^Pkg.Revision.*/Pkg.Revision = $version/" "$own/source.properties" > "$at/source.properties" ||
            fail "Google's C++ tools could not be put in their place"
    done
}

# The new tools begin with Android 6 (23). Whoever asks for an older one gets that: the test app
# only has to run on this phone.
old_androids() {
    local old tool
    for old in 19 21 22; do
        for tool in "$1"/bin/*-linux-android*23-clang{,++}; do
            ln -sfn "${tool##*/}" "${tool/23-clang/$old-clang}"
        done
        for tool in "$1"/sysroot/usr/lib/*/23; do
            ln -sfn 23 "${tool%/23}/$old"
        done
    done
}

# Ubuntu's own CMake and Ninja, where the Android SDK would have Google's.
cmake_tool() {
    local at=$SDK/cmake/$1 one
    mkdir -p "$at/bin"
    for one in cmake ctest cpack; do
        ln -sfn "/usr/bin/$one" "$at/bin/$one"
    done
    ln -sfn "$HOME_OF_TOOLS/bin/ninja" "$at/bin/ninja"
    printf 'Pkg.Desc = CMake %s\nPkg.Revision = %s\nPkg.Path = cmake;%s\n' "$1" "$1" "$1" > "$at/source.properties"
}

# Flutter as its makers keep it, because they pack it for Intel computers only. $1 is a version
# such as 3.41.9 or 3.41.x, or the name of a branch.
flutter_tool() {
    local version=$1
    case $version in
        *.x) version=$(git ls-remote --tags https://github.com/flutter/flutter "${version%x}*" |
            sed 's#.*refs/tags/##' | grep -E '^[0-9.]+$' | sort -V | tail -n 1) ;;
    esac
    [ -n "$version" ] || mistake "There is no Flutter $1"
    FLUTTER=$HOME_OF_TOOLS/flutter/$version
    [ -e "$FLUTTER/.ready" ] && return
    say "tool Flutter $version"
    rm -rf "$FLUTTER" && git clone -q --depth 1 -b "$version" https://github.com/flutter/flutter "$FLUTTER" &&
        "$FLUTTER/bin/flutter" --disable-analytics > /dev/null || fail "Flutter could not be installed"
    # Stands before the real one.
    mkdir -p "$FLUTTER/mesa" && printf '#!/bin/bash\nexec bash %s/flutter.sh %s "$@"\n' "$HERE" "$FLUTTER" > "$FLUTTER/mesa/flutter" &&
        chmod +x "$FLUTTER/mesa/flutter"
    touch "$FLUTTER/.ready"
}

# JavaScript outside of a browser. $1 is the first number of its version. A version stays as it is
# for a month.
node_tool() {
    local list=/tmp/node.sums file from=https://nodejs.org/dist/latest-v$1.x
    NODE=$HOME_OF_TOOLS/node-$1
    [ -n "$(find "$NODE/.ready" -mtime -30 2> /dev/null)" ] && return
    say "tool Node $1"
    if fetch "$from/SHASUMS256.txt" "$list" && file=$(grep -o "node-v$1[.0-9]*-linux-arm64.tar.xz" "$list"); then
        fetch "$from/$file" "/tmp/$file" && (cd /tmp && grep " $file\$" "$list" | sha256sum -c --quiet) &&
            rm -rf "$NODE.new" && mkdir -p "$NODE.new" && tar -xJf "/tmp/$file" -C "$NODE.new" --strip-components=1 &&
            rm -rf "$NODE" "/tmp/$file" && mv "$NODE.new" "$NODE" && touch "$NODE/.ready" && return
    fi
    # Without a network the one from last month does.
    [ -e "$NODE/.ready" ] || fail "Node $1 could not be downloaded"
}

# Of all files that a build made, the ones of the newest app count, and of those the one for
# this phone.
hand_over() {
    local all one id at
    all=$(xargs -d '\n' -r ls -t 2> /dev/null | grep -v androidTest)
    one=$(head -n 1 <<< "$all")
    [ -n "$one" ] || mistake "There is no app after building"
    at=${one%/outputs/*}
    [ "$at" != "$one" ] || at=${one%/*}
    all=$(grep -F "$at/" <<< "$all")
    one=$(grep -m1 arm64 <<< "$all" || grep -m1 universal <<< "$all" || echo "$one")
    # Gradle writes the id down beside the app.
    id=$(sed -n 's/.*"applicationId": "\(.*\)".*/\1/p' "${one%/*}/output-metadata.json" 2> /dev/null | head -n 1)
    say "id ${id:-$("$AAPT2" dump packagename "$one")}"
    say "apk $one"
}
