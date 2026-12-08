#!/usr/bin/env bash
# Stage the dx WASM bundle plus the local bridge/xterm assets for the APK.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUT="android/app/src/main/assets"
rm -rf "$OUT"
mkdir -p "$OUT/static"

PUB="$(find target/dx -type d -path '*release/web/public' -print -quit 2>/dev/null || true)"
if [[ -z "$PUB" || ! -d "$PUB" ]]; then
  echo "no dx release/web/public directory found under target/dx" >&2
  exit 1
fi
cp -R "$PUB"/. "$OUT"/

cp crates/mesa-ui/static/* "$OUT/static/"
"$ROOT/scripts/fetch-xterm.sh" "$OUT/static"

INDEX="$OUT/index.html"
if [[ ! -f "$INDEX" ]]; then
  echo "missing $INDEX" >&2
  exit 1
fi

if ! grep -q 'mesa-bridge.js' "$INDEX"; then
  grep -q '<head' "$INDEX" || {
    echo "index.html has no <head> element" >&2
    exit 1
  }
  INJECT="$(mktemp)"
  trap 'rm -f "$INJECT"' EXIT
  cat > "$INJECT" <<'EOF'
    <link rel="stylesheet" href="/assets/static/xterm.css">
    <link rel="stylesheet" href="/assets/static/mesa.css">
    <script src="/assets/static/xterm.js"></script>
    <script src="/assets/static/addon-fit.js"></script>
    <script src="/assets/static/addon-webgl.js"></script>
    <script src="/assets/static/mesa-bridge.js"></script>
EOF
  sed -i "/<head/r $INJECT" "$INDEX"
fi

PATHS="$(grep -o '"/assets/[^"]*"' "$INDEX" | tr -d '"' | sort -u || true)"
if [[ -z "$PATHS" ]]; then
  echo "index.html has no /assets/ references" >&2
  exit 1
fi
while IFS= read -r asset; do
  [[ -n "$asset" ]] || continue
  rel="${asset#/assets/}"
  if [[ ! -f "$OUT/$rel" ]]; then
    echo "referenced asset is missing: $asset" >&2
    exit 1
  fi
done <<< "$PATHS"

if [[ -z "$(find "$OUT" -type f -name '*.wasm' -print -quit)" ]]; then
  echo "no .wasm bundle found in $OUT" >&2
  exit 1
fi

echo "staged Mesa web assets into $OUT"
