#!/usr/bin/env bash
# Build bob-linux-arm64 (static musl ARM64 binary) + SHA256SUMS.txt from pinned
# upstream bndrwe/bob sources for the optional `mesa-bob` program installed on
# demand from Menu -> Programs.
#
#   build-bob.sh OUT_DIR
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
_bob_version_override="${BOB_VERSION:-}"
_bob_commit_override="${BOB_COMMIT:-}"
# shellcheck source=bob-pins.env
source "$root/scripts/bob-pins.env"
BOB_VERSION="${_bob_version_override:-$BOB_VERSION}"
BOB_COMMIT="${_bob_commit_override:-$BOB_COMMIT}"
mkdir -p "${1:?usage: build-bob.sh OUT_DIR}"
out="$(cd "$1" && pwd)"

export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v rustup >/dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs |
        sh -s -- -y --default-toolchain none --profile minimal
fi

target="aarch64-unknown-linux-musl"
rustup toolchain install "$BOB_RUST" --profile minimal \
    --component rust-src --no-self-update --target "$target"

rustc="$(rustup which --toolchain "$BOB_RUST" rustc)"
cargo="$(rustup which --toolchain "$BOB_RUST" cargo)"
sysroot="$("$rustc" --print sysroot)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

git init -q "$work/bob"
cd "$work/bob"
# The commit id is the checksum of all of it.
git fetch -q --depth 1 "$BOB_REPO" "$BOB_COMMIT"
git checkout -q FETCH_HEAD
[[ "$(git rev-parse HEAD)" == "$BOB_COMMIT" ]]

BOB_ROOT="$work/bob" \
BOB_OUT="$out/bob-linux-arm64" \
BOB_TARGET="$target" \
BOB_RUSTC="$rustc" \
BOB_CARGO="$cargo" \
BOB_SYSROOT="$sysroot" \
python3 - <<'PY'
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

root = Path(os.environ["BOB_ROOT"])
out = Path(os.environ["BOB_OUT"])
target = os.environ["BOB_TARGET"]
rustc = os.environ["BOB_RUSTC"]
cargo = os.environ["BOB_CARGO"]
sysroot = os.environ["BOB_SYSROOT"]

sys.path.insert(0, str(root / "tools" / "metal"))
sys.path.insert(0, str(root / "tools" / "native"))
from compat import translate  # noqa: E402
import build as native_build  # noqa: E402

with tempfile.TemporaryDirectory(prefix="bob-arm64-") as tmp:
    work = Path(tmp)
    translate(work)
    (work / "render").mkdir()
    shutil.copy(root / "tools" / "metal" / "lanes.rs", work / "render")
    native_build.host(work)
    (work / "Cargo.toml").write_text(native_build.CARGO, encoding="utf-8")

    flags = [
        f"--sysroot={sysroot}",
        "-Awarnings",
        "-Clinker=rust-lld",
        "-Clink-self-contained=yes",
        "-Ctarget-feature=+crt-static",
        "-Clink-arg=--gc-sections",
    ]
    env = dict(os.environ)
    env.update(
        RUSTC=rustc,
        RUSTC_BOOTSTRAP="1",
        CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags),
        CARGO_TARGET_DIR=str(work / "made"),
    )
    subprocess.run(
        [
            cargo,
            "rustc",
            "--quiet",
            "--release",
            f"--target={target}",
            "-Zbuild-std=std,panic_abort",
            "-Zbuild-std-features=",
        ],
        cwd=work,
        check=True,
        env=env,
    )
    made = work / "made" / target / "release" / "bob"
    out.parent.mkdir(parents=True, exist_ok=True)
    shutil.move(made, out)
    out.chmod(0o755)
    print(f"built {out} ({out.stat().st_size} bytes)")
PY

cp "$work/bob/LICENSE" "$out/bob-LICENSE.txt"

# Must be completely static (no DT_NEEDED shared libraries).
readelf_bin="${LLVM_READELF:-$(command -v readelf || true)}"
if [[ -n "$readelf_bin" ]]; then
    needed="$("$readelf_bin" -d "$out/bob-linux-arm64" 2>/dev/null | grep '(NEEDED)' || true)"
    if [[ -n "$needed" ]]; then
        echo "ERROR: bob-linux-arm64 must not have dynamic NEEDED dependencies:" >&2
        printf '%s\n' "$needed" >&2
        exit 1
    fi
fi

# On an ARM64 Linux host, smoke-test modeling, GLB export and PNG rendering for real.
if [[ "$(uname -m)" == "aarch64" ]]; then
    ver="$("$out/bob-linux-arm64" version | awk 'NR == 1 {print $2}')"
    echo "bob version: $ver"
    [[ "$ver" == "$BOB_VERSION" ]] || { echo "ERROR: expected $BOB_VERSION, got $ver" >&2; exit 1; }
    echo 'b = box(1, 1, 1)' | "$out/bob-linux-arm64" eval --json - | grep -q '"watertight":true'
    printf 'b = box(1, 1, 1) | mat(color="#4a7c59")\n' > "$work/box.pipe"
    "$out/bob-linux-arm64" eval "$work/box.pipe" --out "$work/box.glb" --render "$work/box.png" --preview
    [[ "$(head -c 4 "$work/box.glb")" == "glTF" ]]
    [[ -s "$work/box.png" ]]
    echo "ARM64 smoke test passed (version, eval, GLB, preview PNG)"
fi

(cd "$out" && sha256sum bob-linux-arm64 > SHA256SUMS.txt)
ls -l "$out"
