#!/bin/bash
# Builds the Android app of a project as a test app, inside of Ubuntu.
#
# Lines that begin with "@@" are for Mesa, all others are the log. Mesa sets:
#   PROJECT  the folder of the project           OUT      where everything goes that is made
#   GRADLE   the version of Gradle               JAVA     the version of Java
#   MODULE   such as :app                        NAME     what the test app is called
#   RUST     folders of its Rust parts, or none  MIN_SDK  the oldest Android that it runs on
#   HEAP_MB  how much memory each Java may use
set -uo pipefail

HOME_OF_TOOLS=/opt/mesa-android
SDK=$HOME_OF_TOOLS/sdk
NDK=$HOME_OF_TOOLS/ndk
HERE=$(dirname "$(readlink -f "$0")")
export ANDROID_HOME=$SDK GRADLE_USER_HOME=$HOME_OF_TOOLS/gradle-home
export JAVA_HOME=/usr/lib/jvm/java-$JAVA-openjdk-arm64
export PATH=/root/.cargo/bin:$PATH

say() { echo "@@ $*"; }
fail() { say "fail $*"; exit 1; }
apt() { apt-get -o DPkg::Lock::Timeout=300 -o Acquire::Retries=3 "$@"; }

# A download that broke off never looks like a finished one.
fetch() {
    curl -fL --retry 4 --retry-delay 2 -sS -o "$2.part" "$1" && mv "$2.part" "$2"
}

# ---- tools: they stay, and are looked for each time ----

packages() {
    local missing=() one
    for one in "$@"; do
        [ "$(dpkg-query -W -f='${Status}' "$one" 2>/dev/null)" = "install ok installed" ] || missing+=("$one")
    done
    [ ${#missing[@]} = 0 ] && return
    say "tool Programs of Ubuntu"
    # An install that was stopped on its way is finished first.
    dpkg --configure -a > /dev/null 2>&1
    apt update -qq && apt install -y -qq --no-install-recommends "${missing[@]}" ||
        fail "Ubuntu could not install ${missing[*]}"
}

# Google makes aapt2, which packs an app's pictures and texts, only for Intel computers. So it
# runs through a translator (QEMU), with Ubuntu's own libraries for Intel beside it.
aapt2() {
    local at=$HOME_OF_TOOLS/aapt2 x86=$HOME_OF_TOOLS/x86 work
    if [ ! -e "$x86/ready" ]; then
        say "tool The packer of apps"
        work=$(mktemp -d) && mkdir -p "$work/state/lists/partial" "$work/cache/archives/partial" "$x86"
        echo "deb [arch=amd64 signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg]" \
            "http://archive.ubuntu.com/ubuntu noble main" > "$work/list"
        : > "$work/status"
        local other=(-o APT::Architecture=amd64 -o APT::Architectures::=amd64
            -o "Dir::State=$work/state" -o "Dir::State::status=$work/status"
            -o "Dir::Cache=$work/cache" -o "Dir::Etc::sourcelist=$work/list"
            -o Dir::Etc::sourceparts=/dev/null)
        apt "${other[@]}" update -qq &&
            (cd "$work" && apt "${other[@]}" download -qq libc6:amd64 libgcc-s1:amd64 libstdc++6:amd64) ||
            fail "The libraries for aapt2 could not be downloaded"
        for one in "$work"/*.deb; do
            dpkg-deb -x "$one" "$x86" || fail "The libraries for aapt2 are broken"
        done
        [ -e "$x86/lib64" ] || ln -s usr/lib64 "$x86/lib64"
        [ -e "$x86/lib" ] || ln -s usr/lib "$x86/lib"
        rm -rf "$work"
        touch "$x86/ready"
    fi
    mkdir -p "$at"
    cat > "$at/aapt2" <<X
#!/bin/sh
exec qemu-x86_64-static -L $x86 "\$(ls -d $SDK/build-tools/*/aapt2 | sort -V | tail -n 1)" "\$@"
X
    chmod +x "$at/aapt2"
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

# ---- Rust parts, as `cargo ndk` builds them ----

rust_tools() {
    packages clang-18 lld-18 libc6-dev
    if ! [ -x /root/.cargo/bin/rustup ]; then
        say "tool Rust"
        fetch https://sh.rustup.rs /tmp/rustup.sh && sh /tmp/rustup.sh -y -q --profile minimal --no-modify-path ||
            fail "Rust could not be installed"
    fi
    if ! rustup toolchain list 2> /dev/null | grep -q aarch64; then
        rustup -q toolchain install stable --profile minimal || fail "Rust could not be installed"
    fi
    if [ ! -e "$NDK/ready" ]; then
        say "tool Android's libraries"
        rm -rf "$NDK"
        "$JAVA_HOME/bin/java" "$HERE/Sysroot.java" "$NDK" && touch "$NDK/ready" ||
            fail "Android's libraries could not be downloaded"
    fi
    local own=/usr/lib/llvm-18/lib/clang/18
    ln -sfn $own/include "$NDK/clang/include"
    mkdir -p "$NDK/bin"
    cat > "$NDK/bin/clang" <<X
#!/bin/sh
exec clang-18 --target=aarch64-linux-android$MIN_SDK --sysroot=$NDK/sysroot -resource-dir=$NDK/clang -fuse-ld=lld -L$NDK/clang/lib/linux/aarch64 -Wl,-z,max-page-size=16384 -Wno-unused-command-line-argument "\$@"
X
    sed 's/clang-18/clang++-18/' "$NDK/bin/clang" > "$NDK/bin/clang++"
    chmod +x "$NDK/bin/clang" "$NDK/bin/clang++"
}

rust_parts() {
    local dir at tool=$NDK/bin
    mkdir -p "$OUT/jniLibs/arm64-v8a"
    while read -r dir; do
        cd "$PROJECT/$dir" || fail "$dir is not there"
        rustup target add aarch64-linux-android > /dev/null 2>&1 ||
            fail "Rust's part for Android could not be downloaded"
        at=$OUT/rust/${dir//\//-}
        CARGO_TARGET_DIR=$at CARGO_TERM_COLOR=never HOST_CC=clang-18 \
            CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=clang-18 \
            CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$tool/clang \
            CC_aarch64_linux_android=$tool/clang CXX_aarch64_linux_android=$tool/clang++ AR_aarch64_linux_android=ar \
            cargo build --release --target aarch64-linux-android 2>&1 < /dev/null || fail "The Rust part has a mistake"
        cp "$at"/aarch64-linux-android/release/*.so "$OUT/jniLibs/arm64-v8a/" || fail "The Rust part made no library"
    done <<< "$RUST"
}

# ---- the app ----

app() {
    cd "$PROJECT" || fail "The project is not there"
    "$HOME_OF_TOOLS/gradle-$GRADLE/bin/gradle" --console=plain -p "$PROJECT" -I "$HERE/mesa.gradle" \
        --no-configuration-cache --project-cache-dir "$OUT/gradle" -Pkotlin.project.persistent.dir="$OUT/kotlin" -Dmesa.out="$OUT" -Dmesa.name="$NAME" \
        -Dorg.gradle.jvmargs="-Xmx${HEAP_MB}m -Dfile.encoding=UTF-8" \
        -Pkotlin.daemon.jvmargs="-Xmx${HEAP_MB}m" \
        -Pandroid.aapt2FromMavenOverride=$HOME_OF_TOOLS/aapt2/aapt2 "$MODULE:mesaApp" 2>&1 || fail "The app has a mistake"
    local all one
    all=$(find "$OUT/build" -path '*/outputs/apk/*' -name '*.apk' -printf '%T@ %p\n' | grep -v androidTest | sort -rn | cut -d' ' -f2-)
    one=$(grep -m1 arm64 <<< "$all" || grep -m1 universal <<< "$all" || head -n 1 <<< "$all")
    [ -n "$one" ] || fail "There is no app after building"
    say "apk $one"
}

mkdir -p "$HOME_OF_TOOLS" "$OUT"
rm -rf "$OUT/jniLibs"
say "step tools"
packages ca-certificates curl unzip "openjdk-$JAVA-jdk-headless" qemu-user-static
gradle_tool
licences
aapt2
if [ -n "$RUST" ]; then
    rust_tools
    say "step rust"
    rust_parts
fi
say "step app"
app
say "done"
