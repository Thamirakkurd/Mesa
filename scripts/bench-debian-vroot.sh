#!/usr/bin/env bash
# Benchmark PRoot vs vroot for:
#   1) Ubuntu 26.04 with Rust coreutils (commit 68793952 check)
#   2) Debian sid with Godot and Blender (mesa-game new/check/look/app, mesa-3d make)
#
# Never stores APKs or keys in OUT_DIR.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
source "$root/scripts/proot-pins.env"
out="${1:?usage: bench-debian-vroot.sh OUT_DIR}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
work="$(mktemp -d)"
cleanup() {
    chmod -R u+rwX "$work" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

# Runner hands down open FDs that guests should not see.
for fd in /proc/$$/fd/*; do
    fd="${fd##*/}"
    [ "$fd" -lt 3 ] || [ "$fd" = 255 ] || eval "exec $fd>&-"
done

echo "=== Host info ==="
uname -srm
nproc
free -h

# Choose a real upstream nameserver (systemd-resolved stub 127.0.0.53 might not work if unshared).
write_resolv() {
    local target="$1/etc/resolv.conf"
    rm -f "$target"
    if [ -r /run/systemd/resolve/resolv.conf ]; then
        cp /run/systemd/resolve/resolv.conf "$target"
    elif [ -r /etc/resolv.conf ]; then
        cp /etc/resolv.conf "$target"
    fi
    if ! grep -q '^nameserver ' "$target" 2>/dev/null || grep -q '127\.0\.0\.53' "$target" 2>/dev/null; then
        printf 'nameserver 8.8.8.8\nnameserver 1.1.1.1\n' > "$target"
    fi
}

echo "=== Installing build deps and building vroot + PRoot ==="
sudo apt-get update -qq
sudo apt-get install -y -qq libtalloc-dev clang lld llvm python3-pil apksigner unzip curl ca-certificates >/dev/null

bash "$root/scripts/build-vroot.sh" "$work/bin"

curl -fsSL --retry 3 "https://github.com/termux/proot/archive/$PROOT_COMMIT.tar.gz" | tar -xz -C "$work"
proot="$work/proot-$PROOT_COMMIT/src"
sed -i '1i #include <string.h>' "$proot/extension/ashmem_memfd/ashmem_memfd.c"
CFLAGS="-O2 -DARG_MAX=131072" make -C "$proot" -j"$(nproc)" HAS_LOADER_32BIT= >"$work/proot.log" 2>&1 || {
    tail -40 "$work/proot.log"
    exit 1
}

KREL="$(uname -r)"
COMMON_ENV=(
    "PATH=/root/.local/bin:/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
    "HOME=/root"
    "XDG_CONFIG_HOME=/root/.config"
    "XDG_DATA_HOME=/root/.local/share"
    "XDG_CACHE_HOME=/root/.cache"
    "TERM=xterm-256color"
    "COLORTERM=truecolor"
    "LANG=C.UTF-8"
    "TMPDIR=/tmp"
    "DEBIAN_FRONTEND=noninteractive"
    "QT_QPA_PLATFORM=offscreen"
)

run_proot() {
    local rootfs="$1"; shift
    local cwd="$1"; shift
    local extra_binds=()
    while [ "$1" != "--" ]; do
        extra_binds+=("$1")
        shift
    done
    shift
    local chains="$rootfs/.l2s"
    mkdir -p "$chains" "$work/proot-tmp"
    env -i "${COMMON_ENV[@]}" \
        "PROOT_LOADER=$proot/loader/loader" \
        "PROOT_TMP_DIR=$work/proot-tmp" \
        "PROOT_L2S_DIR=$chains" \
        "$proot/proot" --kill-on-exit --link2symlink -0 -w "$cwd" \
        -b /dev -b /proc -b /sys "${extra_binds[@]}" \
        -r "$rootfs" "$@"
}

run_vroot() {
    local rootfs="$1"; shift
    local cwd="$1"; shift
    local extra_binds=()
    while [ "$1" != "--" ]; do
        extra_binds+=("$1")
        shift
    done
    shift
    env -i "${COMMON_ENV[@]}" \
        VROOT_FORCE_L2S=1 \
        "$work/bin/libvroot.so" --kill-on-exit --link2symlink --strict-id0 -w "$cwd" \
        -k "$KREL" -b /sys "${extra_binds[@]}" \
        -r "$rootfs" "$@"
}

###############################################################################
# STEP 2: Ubuntu 26.04 with Rust coreutils (commit 68793952)
###############################################################################
echo "=== STEP 2: Ubuntu 26.04 with Rust coreutils ==="
ubuntu="$work/ubuntu2604"
mkdir -p "$ubuntu"
u_sums="$(curl -fsSL https://cdimage.ubuntu.com/ubuntu-base/releases/26.04/release/SHA256SUMS)"
u_line="$(echo "$u_sums" | grep 'ubuntu-base-26\.04.*-base-arm64\.tar\.gz$' | sort -V | tail -n1)"
u_sum="$(echo "$u_line" | awk '{print $1}')"
u_file="$(echo "$u_line" | awk '{print $2}' | sed 's/^\*//')"
echo "Downloading $u_file..."
curl -fsSL --retry 3 -o "$work/$u_file" "https://cdimage.ubuntu.com/ubuntu-base/releases/26.04/release/$u_file"
echo "$u_sum  $work/$u_file" | sha256sum -c --status
sudo tar -xzf "$work/$u_file" -C "$ubuntu" --numeric-owner
sudo chown -R "$(id -u):$(id -g)" "$ubuntu" 2>/dev/null || true
chmod -R u+rwX "$ubuntu" 2>/dev/null || true
rm -f "$work/$u_file"
write_resolv "$ubuntu"
mkdir -p "$ubuntu"/{dev,proc,sys,tmp,root,workspace}

u_test_script='
set -u
fail=0
check() {
    local name="$1"; shift
    echo "--- $name ---"
    if "$@"; then
        echo "OK: $name"
    else
        echo "FAIL: $name (rc=$?)"
        fail=1
    fi
}
echo "OS:"
cat /etc/os-release | grep -E "^(NAME|VERSION|VERSION_ID)=" || true
echo "ls symlink target: $(readlink -f /usr/bin/ls)"
echo "ls --version:"
/usr/bin/ls --version 2>&1 || fail=1
echo "coreutils check:"
ls -l /usr/bin/ls /usr/bin/cat /usr/bin/stat /usr/bin/id /usr/bin/env 2>&1 || fail=1

check "ls" ls -la /etc/os-release
check "cat" cat /etc/hostname
check "stat" stat /etc/os-release
check "stat_fmt" stat -c "%h %F %a" /etc/os-release
check "id" id
check "id_u" sh -c "[ \"$(id -u)\" = 0 ]"
check "env" sh -c "env | grep -q ^HOME=/root$"
check "env_exec" /usr/bin/env id -u

cat > /tmp/t_env_sh <<EOF
#!/usr/bin/env sh
echo ENV_SH_OK
id -u
EOF
chmod 755 /tmp/t_env_sh
check "shebang_env_sh" /tmp/t_env_sh

cat > /tmp/t_env_bash <<EOF
#!/usr/bin/env bash
echo ENV_BASH_OK
ls /etc/os-release
EOF
chmod 755 /tmp/t_env_bash
check "shebang_env_bash" /tmp/t_env_bash

cat > /tmp/t_env_dash_s <<EOF
#!/usr/bin/env -S sh -c "echo ENV_DASH_S_OK"
EOF
chmod 755 /tmp/t_env_dash_s
check "shebang_env_S" /tmp/t_env_dash_s

echo "--- Mesa TRY script ---"
(
set -e
d=$(mktemp -d /tmp/mesa-try.XXXXXX); trap "rm -rf \"$d\"" EXIT; cd "$d"
tfail() { echo "$1" >&2; exit 1; }
echo one > a; ln a b; ln b c; [ "$(stat -c %h c)" = 3 ] || tfail "Hard links do not work"
rm a; [ "$(cat b)" = one ] || tfail "Hard links lose their content"
[ "$(cat <(echo two))" = two ] || tfail "Pipes with a name do not work"
[ "$(id -u)" = 0 ] || tfail "Ubuntu has no root user"
[ "$(readlink -f /proc/self/cwd)" = "$d" ] || tfail "Folders have wrong names"
[ "$(seq 500 | xargs -P 4 -n 5 echo | wc -w)" = 500 ] || tfail "Many programs at once do not work"
(setsid sleep 60 &)
echo MESA_TRY_OK
) || fail=1

echo "STEP2_FAIL=$fail"
exit $fail
'

echo "=== Ubuntu 26.04 under vroot (VROOT_FORCE_L2S=1) ===" > "$out/ubuntu2604.txt"
set +e
cat > "$work/u26_test.sh" <<< "$u_test_script"
chmod 755 "$work/u26_test.sh"
cp "$work/u26_test.sh" "$ubuntu/tmp/u26_test.sh"
timeout -k 5 60 env -i "${COMMON_ENV[@]}" VROOT_FORCE_L2S=1 \
    "$work/bin/libvroot.so" --kill-on-exit --link2symlink --strict-id0 -w / \
    -k "$KREL" -b /sys -r "$ubuntu" /bin/bash /tmp/u26_test.sh >> "$out/ubuntu2604.txt" 2>&1
u_vroot_rc=$?
echo "UBUNTU2604_VROOT_RC=$u_vroot_rc" >> "$out/ubuntu2604.txt"

echo "=== Ubuntu 26.04 under PRoot (reference) ===" >> "$out/ubuntu2604.txt"
mkdir -p "$ubuntu/.l2s" "$work/proot-tmp"
timeout -k 5 60 env -i "${COMMON_ENV[@]}" \
    "PROOT_LOADER=$proot/loader/loader" \
    "PROOT_TMP_DIR=$work/proot-tmp" \
    "PROOT_L2S_DIR=$ubuntu/.l2s" \
    "$proot/proot" --kill-on-exit --link2symlink -0 -w / \
    -b /dev -b /proc -b /sys -r "$ubuntu" /bin/bash /tmp/u26_test.sh >> "$out/ubuntu2604.txt" 2>&1
u_proot_rc=$?
echo "UBUNTU2604_PROOT_RC=$u_proot_rc" >> "$out/ubuntu2604.txt"
set -e
cat "$out/ubuntu2604.txt"
rm -rf "$ubuntu"

###############################################################################
# STEP 3: Set up Debian sid with Godot and Blender the way Mesa does
###############################################################################
echo "=== STEP 3: Setting up Debian sid with Godot and Blender ==="
debian="$work/debian"
shared_root="$work/shared-root"
shared_tmp="$work/shared-tmp"
workspace="$work/workspace"
mkdir -p "$debian" "$shared_root" "$shared_tmp" "$workspace"

d_base="https://raw.githubusercontent.com/debuerreotype/docker-debian-artifacts/dist-arm64v8/sid/slim/oci/blobs"
curl -fsSL --retry 3 -o "$work/debian-base-arm64.tar.gz" "$d_base/rootfs.tar.gz"
sudo tar -xzf "$work/debian-base-arm64.tar.gz" -C "$debian" --numeric-owner
sudo chown -R "$(id -u):$(id -g)" "$debian" 2>/dev/null || true
chmod -R u+rwX "$debian" 2>/dev/null || true
rm -f "$work/debian-base-arm64.tar.gz"
rm -rf "$debian/var/lib/apt/lists"
mkdir -p "$debian/var/lib/apt/lists" "$debian"/{dev,proc,sys,tmp,root,workspace}
write_resolv "$debian"

# Furnish Mesa guest scripts exactly as crates/mesa-runtime/src/programs/doors.rs::furnish does
guest_src="$root/crates/mesa-runtime/src/programs/guest"
share="$debian/usr/local/share/mesa"
bin="$debian/usr/local/bin"
mkdir -p "$share/start" "$bin"
cp "$root/crates/mesa-runtime/src/build/guest/tools.sh" "$share/tools.sh"
cp "$guest_src/apt.sh" "$share/apt.sh"
cp "$guest_src/mesa3d.py" "$share/mesa3d.py"
for f in godot.sh game_app.py game_new.py game.md game_check.gd game_play.gd game_sheet.gd game_tune.gd; do
    cp "$guest_src/$f" "$share/$f"
done
cp "$guest_src"/start/* "$share/start/"
cp "$guest_src/mesa-3d" "$bin/mesa-3d"
cp "$guest_src/mesa-game" "$bin/mesa-game"
cp "$guest_src/mesa-chip" "$bin/mesa-chip"
cat > "$share/turnip.json" <<'JSON'
{"file_format_version": "1.0.1", "ICD": {"api_version": "1.4.0",
"library_path": "/usr/local/share/mesa/libturnip.so"}}
JSON
chmod 755 "$bin/mesa-3d" "$bin/mesa-game" "$bin/mesa-chip"

# Install Godot & Blender using PRoot and Mesa's apt.sh
BINDS=(-b "$shared_root:/root" -b "$shared_tmp:/tmp" -b "$workspace:/workspace")

echo "--- Installing mesa-godot via apt.sh (PRoot) ---"
run_proot "$debian" /root "${BINDS[@]}" -- /bin/bash -c 'exec bash /usr/local/share/mesa/apt.sh install mesa-godot' 2>&1 | tail -n 30

echo "--- Installing blender python3-numpy ca-certificates via apt.sh (PRoot) ---"
run_proot "$debian" /root "${BINDS[@]}" -- /bin/bash -c 'exec bash /usr/local/share/mesa/apt.sh install blender python3-numpy ca-certificates' 2>&1 | tail -n 30

# Record installed versions
{
    echo "=== Versions ==="
    run_proot "$debian" /root "${BINDS[@]}" -- /bin/bash -c '
        echo "Debian: $(cat /etc/debian_version)"
        echo "Godot: $(godot --version)"
        echo "Blender: $(blender --version | head -n 1)"
        echo "Python: $(python3 --version)"
        echo "mesa-chip: $(mesa-chip)"
    '
} 2>&1 | tee "$out/versions.txt"

# Create template game project and small hammer.py (from mesa-3d help)
run_proot "$debian" /workspace "${BINDS[@]}" -- /bin/bash -c 'mesa-game new /workspace/template "Bench Game"'
cat > "$workspace/hammer.py" <<'PY'
bpy.ops.mesh.primitive_cylinder_add(radius=0.02, depth=0.8, vertices=12)
stick = bpy.context.object
paint(stick, "#5a3a1c")
bpy.ops.mesh.primitive_cube_add(size=1, location=(0, 0, 0.38))
head = bpy.context.object
head.scale = (0.3, 0.14, 0.14)
head.modifiers.new("edges", "BEVEL").width = 0.01
paint(head, "#6d7278", metal=1, rough=0.35)
join(stick, head, name="hammer")
PY

# Warmup mesa-game app once so Godot export template (102 MB) and debug.keystore are cached.
echo "--- Warmup mesa-game app (caches template & keystore) ---"
rm -rf "$workspace/warmup"
cp -a "$workspace/template" "$workspace/warmup"
run_proot "$debian" /workspace/warmup "${BINDS[@]}" -- /bin/bash -c 'mesa-game app /tmp/warmup.apk' 2>&1 | tee "$out/warmup_app.log"
apksigner verify --verbose --print-certs "$shared_tmp/warmup.apk" > "$out/warmup_apksigner.txt" 2>&1
echo "Warmup APK size: $(stat -c %s "$shared_tmp/warmup.apk") bytes" >> "$out/warmup_apksigner.txt"
rm -f "$shared_tmp/warmup.apk"
rm -rf "$workspace/warmup" "$shared_root/.cache/mesa-game/game/copy"

# Warmup one blender run so file cache is warm.
mkdir -p "$workspace/warm3d"
run_proot "$debian" /workspace/warm3d "${BINDS[@]}" -- /bin/bash -c 'mesa-3d make /workspace/hammer.py /workspace/warm3d/hammer' > /dev/null 2>&1
rm -rf "$workspace/warm3d"

###############################################################################
# STEP 4: Run each command 3x PRoot and 3x vroot
###############################################################################
echo "=== STEP 4: Benchmarking (3 runs each) ==="
mkdir -p "$out/logs" "$out/images"
results_jsonl="$out/results.jsonl"
: > "$results_jsonl"

run_bench() {
    local layer="$1"
    local step="$2"
    local run="$3"
    local cwd="$4"
    local cmd="$5"
    local logfile="$out/logs/${step}_${layer}_${run}.log"
    local start_ns end_ns elapsed rc

    start_ns="$(python3 -c 'import time; print(time.monotonic_ns())')"
    set +e
    if [ "$layer" = "proot" ]; then
        mkdir -p "$debian/.l2s" "$work/proot-tmp"
        timeout -k 10 360 env -i "${COMMON_ENV[@]}" \
            "PROOT_LOADER=$proot/loader/loader" \
            "PROOT_TMP_DIR=$work/proot-tmp" \
            "PROOT_L2S_DIR=$debian/.l2s" \
            "$proot/proot" --kill-on-exit --link2symlink -0 -w "$cwd" \
            -b /dev -b /proc -b /sys "${BINDS[@]}" \
            -r "$debian" /bin/bash -c "$cmd" > "$logfile" 2>&1
        rc=$?
    else
        timeout -k 10 360 env -i "${COMMON_ENV[@]}" \
            VROOT_FORCE_L2S=1 \
            "$work/bin/libvroot.so" --kill-on-exit --link2symlink --strict-id0 -w "$cwd" \
            -k "$KREL" -b /sys "${BINDS[@]}" \
            -r "$debian" /bin/bash -c "$cmd" > "$logfile" 2>&1
        rc=$?
    fi
    set -e
    end_ns="$(python3 -c 'import time; print(time.monotonic_ns())')"
    elapsed="$(python3 -c "print(f'{($end_ns - $start_ns) / 1e9:.3f}')")"
    echo "[$layer] $step run $run: ${elapsed}s (rc=$rc)"

    # Extra verification per step
    local note=""
    if [ "$step" = "game_app" ] && [ "$rc" -eq 0 ]; then
        local apk="$shared_tmp/bench_${layer}_${run}.apk"
        if [ -f "$apk" ]; then
            if apksigner verify --verbose "$apk" > "$out/logs/apksigner_${layer}_${run}.txt" 2>&1; then
                local sz
                sz="$(stat -c %s "$apk")"
                local entries
                entries="$(unzip -l "$apk" | tail -n 1 | awk '{print $2}')"
                note="signed=ok size=$sz entries=$entries"
            else
                note="signed=FAIL"
                rc=99
            fi
            rm -f "$apk"
        else
            note="apk=MISSING"
            rc=98
        fi
    fi

    python3 -c '
import json, sys
rec = {
    "layer": sys.argv[1],
    "step": sys.argv[2],
    "run": int(sys.argv[3]),
    "seconds": float(sys.argv[4]),
    "rc": int(sys.argv[5]),
    "note": sys.argv[6],
}
print(json.dumps(rec))
' "$layer" "$step" "$run" "$elapsed" "$rc" "$note" >> "$results_jsonl"
}

for run in 1 2 3; do
    for layer in proot vroot; do
        # 1. mesa-game new
        rm -rf "$workspace/new_${layer}_${run}"
        run_bench "$layer" "game_new" "$run" "/workspace" "mesa-game new /workspace/new_${layer}_${run} 'Bench'"
        if [ -f "$workspace/new_${layer}_${run}/project.godot" ]; then
            echo "  project.godot ok"
        else
            echo "  project.godot MISSING!"
        fi
        rm -rf "$workspace/new_${layer}_${run}"

        # 2. mesa-game check
        rm -rf "$workspace/chk_${layer}_${run}"
        cp -a "$workspace/template" "$workspace/chk_${layer}_${run}"
        run_bench "$layer" "game_check" "$run" "/workspace/chk_${layer}_${run}" "mesa-game check"
        rm -rf "$workspace/chk_${layer}_${run}"

        # 3. mesa-game look
        rm -rf "$workspace/look_${layer}_${run}"
        cp -a "$workspace/template" "$workspace/look_${layer}_${run}"
        run_bench "$layer" "game_look" "$run" "/workspace/look_${layer}_${run}" "mesa-game look"
        if [ -f "$workspace/look_${layer}_${run}/look.png" ]; then
            cp "$workspace/look_${layer}_${run}/look.png" "$out/images/look_${layer}_${run}.png"
        fi
        rm -rf "$workspace/look_${layer}_${run}"

        # 4. mesa-game app (clear cached project copy so every run does copy+import+export+sign)
        rm -rf "$workspace/app_${layer}_${run}" "$shared_root/.cache/mesa-game" "$shared_tmp/bench_${layer}_${run}.apk"
        cp -a "$workspace/template" "$workspace/app_${layer}_${run}"
        run_bench "$layer" "game_app" "$run" "/workspace/app_${layer}_${run}" "mesa-game app /tmp/bench_${layer}_${run}.apk"
        rm -rf "$workspace/app_${layer}_${run}" "$shared_root/.cache/mesa-game"

        # 5. mesa-3d make
        rm -rf "$workspace/m3d_${layer}_${run}"
        mkdir -p "$workspace/m3d_${layer}_${run}"
        run_bench "$layer" "3d_make" "$run" "/workspace/m3d_${layer}_${run}" "mesa-3d make /workspace/hammer.py /workspace/m3d_${layer}_${run}/hammer"
        if [ -f "$workspace/m3d_${layer}_${run}/hammer.png" ]; then
            cp "$workspace/m3d_${layer}_${run}/hammer.png" "$out/images/hammer_${layer}_${run}.png"
        fi
        if [ -f "$workspace/m3d_${layer}_${run}/hammer.glb" ]; then
            echo "  hammer.glb size=$(stat -c %s "$workspace/m3d_${layer}_${run}/hammer.glb")" >> "$out/logs/3d_make_${layer}_${run}.log"
        fi
        rm -rf "$workspace/m3d_${layer}_${run}"
    done
done

# Compare PNG images & summarize results
python3 - "$out" <<'PY' | tee "$out/summary.txt"
import json, os, statistics, sys
from pathlib import Path
from PIL import Image, ImageChops
import math

out = Path(sys.argv[1])
rows = [json.loads(line) for line in (out / "results.jsonl").read_text().splitlines() if line.strip()]

steps = ["game_new", "game_check", "game_look", "game_app", "3d_make"]
print("=== TIMING SUMMARY ===")
print(f"{'step':<12} {'proot_med':>10} {'proot_runs':>22} {'vroot_med':>10} {'vroot_runs':>22} {'saved':>10} {'ok':>6}")
for s in steps:
    p = [r for r in rows if r["step"] == s and r["layer"] == "proot"]
    v = [r for r in rows if r["step"] == s and r["layer"] == "vroot"]
    pm = statistics.median([r["seconds"] for r in p]) if p else 0
    vm = statistics.median([r["seconds"] for r in v]) if v else 0
    pr = ",".join(f"{r['seconds']:.2f}" for r in p)
    vr = ",".join(f"{r['seconds']:.2f}" for r in v)
    saved = f"{(pm - vm):.2f}s ({(1 - vm/pm)*100:.1f}%)" if pm > 0 else "n/a"
    ok = all(r["rc"] == 0 for r in p + v)
    print(f"{s:<12} {pm:>9.2f}s {pr:>22} {vm:>9.2f}s {vr:>22} {saved:>10} {'YES' if ok else 'NO':>6}")
    for r in p + v:
        if r["rc"] != 0 or r["note"]:
            print(f"  {r['layer']}#{r['run']}: rc={r['rc']} {r['note']}")

print("\n=== IMAGE COMPARISON ===")
for name in ["look", "hammer"]:
    p_path = out / "images" / f"{name}_proot_1.png"
    v_path = out / "images" / f"{name}_vroot_1.png"
    if not p_path.exists() or not v_path.exists():
        print(f"{name}: MISSING ({p_path.exists()}, {v_path.exists()})")
        continue
    ip = Image.open(p_path).convert("RGBA")
    iv = Image.open(v_path).convert("RGBA")
    if ip.size != iv.size:
        print(f"{name}: SIZE MISMATCH {ip.size} vs {iv.size}")
        continue
    diff = ImageChops.difference(ip, iv)
    hist = diff.histogram()
    # RMS across all RGBA channels
    sq = 0
    total = ip.size[0] * ip.size[1] * 4
    for ch in range(4):
        for val in range(256):
            sq += hist[ch * 256 + val] * (val * val)
    rms = math.sqrt(sq / total)
    # Non-zero pixel diff %
    changed = sum(1 for px in diff.getdata() if px != (0, 0, 0, 0))
    pct = 100.0 * changed / (ip.size[0] * ip.size[1])
    print(f"{name}: size={ip.size} proot_bytes={p_path.stat().st_size} vroot_bytes={v_path.stat().st_size} rms={rms:.3f} diff_pixels={pct:.2f}%")
PY

# Keep only one sample pair of PNGs to keep artifact small and clean
for name in look hammer; do
    rm -f "$out/images/${name}_proot_2.png" "$out/images/${name}_proot_3.png" \
          "$out/images/${name}_vroot_2.png" "$out/images/${name}_vroot_3.png"
done

# Double check no APK or keystore files leaked into $out
find "$out" -type f \( -name '*.apk' -o -name '*.keystore' -o -name '*.jks' \) -delete
echo "=== DONE ==="
