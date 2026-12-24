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

source "$(dirname "$(readlink -f "$0")")/tools.sh"
NDK=$HOME_OF_TOOLS/ndk

# ---- Rust parts, as `cargo ndk` builds them ----

rust_tools() {
    packages "clang-18 lld-18 libc6-dev"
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
        cd "$PROJECT/$dir" || mistake "$dir is not there"
        rustup target add aarch64-linux-android > /dev/null 2>&1 ||
            fail "Rust's part for Android could not be downloaded"
        at=$OUT/rust/${dir//\//-}
        CARGO_TARGET_DIR=$at CARGO_TERM_COLOR=never HOST_CC=clang-18 \
            CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=clang-18 \
            CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$tool/clang \
            CC_aarch64_linux_android=$tool/clang CXX_aarch64_linux_android=$tool/clang++ AR_aarch64_linux_android=ar \
            cargo build --release --target aarch64-linux-android 2>&1 < /dev/null || mistake "The Rust part has a mistake"
        cp "$at"/aarch64-linux-android/release/*.so "$OUT/jniLibs/arm64-v8a/" || mistake "The Rust part made no library"
    done <<< "$RUST"
}

# ---- the app ----

app() {
    cd "$PROJECT" || fail "The project is not there"
    "$HOME_OF_TOOLS/gradle-$GRADLE/bin/gradle" --console=plain -p "$PROJECT" -I "$HERE/mesa.gradle" \
        --no-configuration-cache --project-cache-dir "$OUT/gradle" -Pkotlin.project.persistent.dir="$OUT/kotlin" -Dmesa.out="$OUT" -Dmesa.name="$NAME" \
        -Dorg.gradle.jvmargs="-Xmx${HEAP_MB}m -Dfile.encoding=UTF-8" \
        -Pkotlin.daemon.jvmargs="-Xmx${HEAP_MB}m" \
        -Pandroid.aapt2FromMavenOverride=$AAPT2 "$MODULE:mesaApp" 2>&1 || mistake "The app has a mistake"
    find "$OUT/build" -path '*/outputs/apk/*' -name '*.apk' | hand_over
}

mkdir -p "$HOME_OF_TOOLS" "$OUT"
rm -rf "$OUT/jniLibs"
say "step Tools"
packages "ca-certificates curl git unzip openjdk-$JAVA-jdk-headless qemu-user-static"
gradle_tool
licences
intel
aapt2
if [ -n "$RUST" ]; then
    rust_tools
    say "step Rust part"
    rust_parts
fi
say "step App"
app
say "done"
