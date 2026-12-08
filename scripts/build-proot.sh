#!/usr/bin/env bash
# Cross-compile the pinned termux/proot with a static talloc for aarch64
# Android, forcing 16 KB PT_LOAD alignment on both the tracer and the loader.
# All downloads are verified against scripts/proot-pins.env; no local builds.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=proot-pins.env
source "$SCRIPT_DIR/proot-pins.env"

DEST="${1:?usage: build-proot.sh OUT_DIR}"
mkdir -p "$DEST"
OUT_DIR="$(cd "$DEST" && pwd)"
NDK="${ANDROID_NDK_HOME:?ANDROID_NDK_HOME must be set}"

TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
CC="$TC/aarch64-linux-android${ANDROID_API}-clang"
AR="$TC/llvm-ar"
STRIP="$TC/llvm-strip"
OBJCOPY="$TC/llvm-objcopy"
OBJDUMP="$TC/llvm-objdump"
LLVM_READELF="$TC/llvm-readelf"
PAGE_LD="-Wl,-z,max-page-size=16384 -Wl,-z,common-page-size=16384"

for tool in "$CC" "$AR" "$STRIP" "$OBJCOPY" "$OBJDUMP" "$LLVM_READELF"; do
    [[ -x "$tool" ]] || { echo "ERROR: missing NDK tool: $tool" >&2; exit 1; }
done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# --- static talloc ---------------------------------------------------------
TALLOC_ARCHIVE="$WORK/talloc-${TALLOC_VERSION}.tar.gz"
curl -fL --retry 3 -o "$TALLOC_ARCHIVE" \
    "https://www.samba.org/ftp/talloc/talloc-${TALLOC_VERSION}.tar.gz"
echo "$TALLOC_SHA256  $TALLOC_ARCHIVE" | sha256sum -c -
tar -xzf "$TALLOC_ARCHIVE" -C "$WORK"

cd "$WORK/talloc-${TALLOC_VERSION}"
cat > cross-answers.txt <<'EOF'
Checking uname sysname type: "Linux"
Checking uname machine type: "dontcare"
Checking uname release type: "dontcare"
Checking uname version type: "dontcare"
Checking simple C program: OK
building library support: OK
Checking for large file support: OK
Checking for -D_FILE_OFFSET_BITS=64: OK
Checking for WORDS_BIGENDIAN: OK
Checking for C99 vsnprintf: OK
Checking for HAVE_SECURE_MKSTEMP: OK
rpath library support: OK
-Wl,--version-script support: FAIL
Checking correct behavior of strtoll: OK
Checking correct behavior of strptime: OK
Checking for HAVE_IFACE_GETIFADDRS: OK
Checking for HAVE_IFACE_IFCONF: OK
Checking for HAVE_IFACE_IFREQ: OK
Checking getconf LFS_CFLAGS: OK
Checking for large file support without additional flags: OK
Checking for working strptime: OK
Checking for HAVE_SHARED_MMAP: OK
Checking for HAVE_MREMAP: OK
Checking for HAVE_INCOHERENT_MMAP: OK
Checking getconf large file support flags work: OK
EOF

if ! CC="$CC" AR="$AR" CFLAGS="-O2 -fPIC" ./configure \
        --prefix="$WORK/talloc-prefix" \
        --disable-rpath --disable-python \
        --cross-compile --cross-answers=cross-answers.txt; then
    echo "ERROR: talloc configure failed; bin/config.log follows" >&2
    cat bin/config.log >&2 || true
    exit 1
fi
make -j"$(nproc)"

# Install only the static archive + header so -ltalloc cannot resolve to a
# shared object at PRoot link time. Include lib/replace for rep_memset_explicit.
mkdir -p "$WORK/talloc-prefix/lib" "$WORK/talloc-prefix/include"
TALLOC_OBJS=()
for pattern in 'bin/default/talloc.c.*.o' 'bin/default/lib/replace/replace.c.*.o' 'bin/default/lib/replace/closefrom.c.*.o'; do
    match="$(compgen -G "$pattern" | head -n1 || true)"
    if [[ -n "$match" ]]; then
        TALLOC_OBJS+=("$match")
    fi
done
"$AR" rcs "$WORK/talloc-prefix/lib/libtalloc.a" "${TALLOC_OBJS[@]}"
cp talloc.h "$WORK/talloc-prefix/include/talloc.h"

# --- pinned PRoot ----------------------------------------------------------
cd "$WORK"
PROOT_ARCHIVE="$WORK/proot-${PROOT_COMMIT}.tar.gz"
curl -fL --retry 3 -o "$PROOT_ARCHIVE" \
    "https://github.com/termux/proot/archive/${PROOT_COMMIT}.tar.gz"
tar -xzf "$PROOT_ARCHIVE" -C "$WORK"
PROOT_SRC="$WORK/proot-${PROOT_COMMIT}"
bash "$SCRIPT_DIR/audit-proot-pagesize.sh" "$PROOT_SRC"

cd "$PROOT_SRC"
# Scope the edit to the single loader LDFLAGS define; the trailing comma must
# be the current end of that line for this pin.
PAGE_FLAGS='-z,max-page-size=16384,-z,common-page-size=16384'
sed -i "/^LOADER_LDFLAGS\\\$1 *+=/ s/,-z,noexecstack\$/,-z,noexecstack,$PAGE_FLAGS/" \
    src/GNUmakefile
if ! grep -q 'max-page-size=16384' src/GNUmakefile; then
    echo "ERROR: failed to patch loader 16 KB link flags" >&2
    exit 1
fi

# NDK r28 (Clang 19) rejects implicit strcmp/memset in ashmem_memfd.c.
if ! grep -q '<string.h>' src/extension/ashmem_memfd/ashmem_memfd.c; then
    sed -i '1i #include <string.h>' src/extension/ashmem_memfd/ashmem_memfd.c
fi

# Pass these through the environment, not the make command line: the makefile
# owns += defines (e.g. LDFLAGS += -ltalloc) that a command-line value would
# otherwise override. HAS_LOADER_32BIT= is the sole command-line override and
# disables the unused 32-bit loader for this arm64-only app.
env \
    CC="$CC" \
    STRIP="$STRIP" \
    OBJCOPY="$OBJCOPY" \
    OBJDUMP="$OBJDUMP" \
    CPPFLAGS="-I$WORK/talloc-prefix/include -DARG_MAX=131072" \
    CFLAGS="-O2" \
    LDFLAGS="-L$WORK/talloc-prefix/lib $PAGE_LD" \
    PROOT_UNBUNDLE_LOADER=/mesa-unused \
    make -C src -j"$(nproc)" HAS_LOADER_32BIT=

cp src/proot "$OUT_DIR/libproot.so"
cp src/loader/loader "$OUT_DIR/libproot_loader.so"
"$STRIP" "$OUT_DIR/libproot.so" "$OUT_DIR/libproot_loader.so"

bash "$SCRIPT_DIR/check-elf-align.sh" "$OUT_DIR/libproot.so" "$OUT_DIR/libproot_loader.so"

"$LLVM_READELF" -d "$OUT_DIR/libproot.so" > "$WORK/proot-dynamic.txt"
if grep -q talloc "$WORK/proot-dynamic.txt"; then
    echo "ERROR: libproot.so links talloc dynamically" >&2
    exit 1
fi
echo "built 16 KB-aligned PRoot + freestanding loader in $OUT_DIR"
