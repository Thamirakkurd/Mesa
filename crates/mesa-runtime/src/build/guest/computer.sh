#!/bin/bash
# Makes Ubuntu a computer like the ones that GitHub runs recipes on, but for ARM, and puts a copy
# of the project there. All that a recipe does happens to the copy.
#
# Mesa sets:
#   PROJECT  the folder of the project           OUT       where the copy goes, and what is made
#   HEAP_MB  how much memory each Java may use   JAVA      the version of Java
#   HANDS    how many programs may work at once
#   WANTS    what the recipe speaks of: rust, ndk, gradle
#   GRADLE   the version of Gradle, if the recipe wants one
set -uo pipefail
# Recipes change settings and versions as if nobody else used the computer. This home is only theirs.
export HOME=/opt/mesa-android/home
source "$(dirname "$(readlink -f "$0")")/tools.sh"
BIN=$HOME_OF_TOOLS/bin

# Programs that start under this name for a recipe. They win over those of Ubuntu.
stand_ins() {
    mkdir -p "$BIN"
    # All programs in Ubuntu are root already.
    cat > "$BIN/sudo" <<'X'
#!/bin/bash
while [[ "${1:-}" == -* ]]; do
    case $1 in -u | -g | -h | -p) shift 2 ;; *) shift ;; esac
done
[ $# = 0 ] || exec env "$@"
X
    cat > "$BIN/docker" <<'X'
#!/bin/sh
echo "ERROR: this step needs Docker, which does not run on a phone" >&2
exit 1
X
    cat > "$BIN/sdkmanager" <<X
#!/bin/bash
exec bash $HERE/sdkmanager.sh "\$@"
X
    # Android ends an app that has more than 32 programs at work, whatever the processor can do.
    printf '#!/bin/sh\necho %s\n' "$HANDS" > "$BIN/nproc"
    printf '#!/bin/sh\nexec /usr/bin/ninja -j%s "$@"\n' "$HANDS" > "$BIN/ninja"
    chmod +x "$BIN"/*
}

# The same version as on GitHub's computers. Ubuntu's own is years older.
github_tool() {
    local version=2.106.0 file
    [ -e "$HOME_OF_TOOLS/gh-$version" ] && return
    say "tool GitHub's own program (gh)"
    file=gh_${version}_linux_arm64.tar.gz
    fetch "https://github.com/cli/cli/releases/download/v$version/$file" "/tmp/$file" &&
        tar -xzf "/tmp/$file" -C "$BIN" --strip-components=2 --wildcards '*/bin/gh' ||
        fail "GitHub's program could not be downloaded"
    rm "/tmp/$file"
    touch "$HOME_OF_TOOLS/gh-$version"
}

# Many steps of recipes are written in JavaScript.
node_tool() {
    local version=v24.24.0 file at=$HOME_OF_TOOLS/node
    [ -e "$at/$version" ] && return
    say "tool Node"
    file=node-$version-linux-arm64.tar.xz
    fetch "https://nodejs.org/dist/$version/$file" "/tmp/$file" &&
        fetch "https://nodejs.org/dist/$version/SHASUMS256.txt" /tmp/node.sums &&
        (cd /tmp && grep " $file\$" node.sums | sha256sum -c --quiet) || fail "Node could not be downloaded"
    rm -rf "$at" && mkdir -p "$at" && tar -xJf "/tmp/$file" -C "$at" --strip-components=1 ||
        fail "Node could not be unpacked"
    rm "/tmp/$file"
    touch "$at/$version"
}

rust_tool() {
    if [ ! -x "$HOME/.cargo/bin/rustup" ]; then
        say "tool Rust"
        fetch https://sh.rustup.rs /tmp/rustup.sh &&
            sh /tmp/rustup.sh -y -q --profile minimal --default-toolchain none --no-modify-path ||
            fail "Rust could not be installed"
    fi
    # A project that names its version gets that one, and no other.
    [ -e "$PROJECT/rust-toolchain.toml" ] || [ -e "$PROJECT/rust-toolchain" ] && return
    rustup default 2> /dev/null | grep -q '(default)' && return
    say "tool Rust"
    rustup default stable || fail "Rust could not be installed"
}

# Every program of a build looks through this before it starts another one.
translator() {
    intel
    [ "$HERE/intel.c" -ot "$INTEL/start.so" ] && return
    # Without any library of its own, so that it fits into programs of every kind.
    gcc -O2 -U_FORTIFY_SOURCE -fno-stack-protector -shared -fPIC -nostdlib -o "$INTEL/start.so" "$HERE/intel.c" ||
        fail "The translator could not be made"
}

gradle_settings() {
    mkdir -p "$GRADLE_USER_HOME/init.d"
    cat > "$GRADLE_USER_HOME/init.d/mesa.gradle" <<X
// Only while Mesa follows a recipe.
if (System.getenv("MESA_NAME")) apply from: "$HERE/mesa.gradle"
X
    # These win over the project's own, which are made for a larger computer. Flutter's parts for
    # development are too large for the step that looks for very old code.
    cat > "$GRADLE_USER_HOME/gradle.properties" <<X
org.gradle.jvmargs=-Xmx${HEAP_MB}m -Dfile.encoding=UTF-8
kotlin.daemon.jvmargs=-Xmx${HEAP_MB}m
org.gradle.console=plain
org.gradle.configuration-cache=false
org.gradle.isolated-projects=false
org.gradle.unsafe.isolated-projects=false
android.jetifier.ignorelist=arm64_v8a_debug,armeabi_v7a_debug,x86_debug,x86_64_debug,flutter_embedding_debug
X
}

# What git knows of, and new files that it does not ignore. What a build made stays in the copy,
# so that the next one has less to do.
copy() {
    local to=$OUT/src list=$OUT/files
    mkdir -p "$to"
    if [ -e "$PROJECT/.git" ]; then
        rsync -a --delete "$PROJECT/.git/" "$to/.git/" || return
        git -C "$PROJECT" ls-files -z --cached --recurse-submodules > "$list.new" &&
            git -C "$PROJECT" ls-files -z --others --exclude-standard >> "$list.new" || return
    else
        (cd "$PROJECT" && find . -name node_modules -prune -o -name build -prune -o -type f -printf '%P\0') > "$list.new"
    fi
    sort -zu -o "$list.new" "$list.new"
    if [ -e "$list" ]; then
        comm -z -23 "$list" "$list.new" | (cd "$to" && xargs -0 -r rm -f --)
    fi
    rsync -a --from0 --files-from="$list.new" --ignore-missing-args "$PROJECT/" "$to/" && mv "$list.new" "$list"
}

# What a recipe may ask about the project.
facts() {
    cd "$OUT/src" || return
    echo "branch=$(git symbolic-ref --short -q HEAD)"
    echo "commit=$(git rev-parse -q --verify HEAD)"
    echo "origin=$(git config --get remote.origin.url | sed 's#//[^/@]*@#//#')"
    echo "tag=$(git describe --tags --abbrev=0 2> /dev/null)"
    echo "runs=$(($(sed -n 's/^runs=//p' "$OUT/facts" 2> /dev/null) + 1))"
}

mkdir -p "$HOME" "$OUT" "$HOME_OF_TOOLS/actions"
say "step Tools"
packages ca-certificates openssl git bzip2 curl g++ gcc make jq tar unzip wget autoconf automake libtool \
    libssl-dev libsqlite3-dev libyaml-dev pkg-config python-is-python3 python3-pip python3-venv tree xz-utils \
    bison flex m4 brotli lz4 zstd zip file patchelf pigz rsync shellcheck sqlite3 time gawk gettext perl \
    cmake ninja-build openssh-client "openjdk-$JAVA-jdk-headless" qemu-user-static
stand_ins
github_tool
node_tool
translator
aapt2
licences
android_sdk
case " $WANTS " in *" ndk "*) ndk_tool "$USUAL_NDK" ;; esac
case " $WANTS " in *" rust "*) rust_tool ;; esac
case " $WANTS " in *" gradle "*)
    gradle_tool
    ln -sfn "$HOME_OF_TOOLS/gradle-$GRADLE/bin/gradle" "$BIN/gradle"
    ;;
esac
gradle_settings
say "tool A copy of the project"
copy || fail "The project could not be copied"
facts > "$OUT/facts.new" && mv "$OUT/facts.new" "$OUT/facts"
say "done"
