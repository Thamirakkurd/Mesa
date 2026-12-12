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
  TMP="$(mktemp)"
  trap 'rm -f "$INJECT" "$TMP"' EXIT
  cat > "$INJECT" <<'EOF'
    <meta name="color-scheme" content="dark light">
    <meta name="theme-color" content="#000000">
    <script>try{var m=localStorage.getItem('mesa.appearance');if(m==='light'||(m==='system'&&matchMedia('(prefers-color-scheme: light)').matches)){document.documentElement.dataset.theme='light'}}catch(e){}</script>
    <style>html,body{background:#000000;margin:0}html[data-theme=light],html[data-theme=light] body{background:#FAF9F6}</style>
    <link rel="stylesheet" href="/assets/static/xterm.css">
    <link rel="stylesheet" href="/assets/static/mesa.css">
    <link rel="stylesheet" href="/assets/static/mesa-chrome.css">
    <link rel="stylesheet" href="/assets/static/mesa-composer.css">
    <link rel="stylesheet" href="/assets/static/mesa-chat.css">
    <link rel="stylesheet" href="/assets/static/mesa-tabs.css">
    <script src="/assets/static/xterm.js"></script>
    <script src="/assets/static/addon-fit.js"></script>
    <script src="/assets/static/addon-webgl.js"></script>
    <script src="/assets/static/mesa-bridge.js"></script>
EOF
  # Inject immediately after the <head> tag, even in a minified single-line
  # document; sed's `r` would append after the whole line instead.
  awk -v inject="$INJECT" '
    BEGIN {
      while ((getline line < inject) > 0) { ins = ins line "\n" }
      close(inject)
    }
    {
      i = index($0, "<head")
      if (!done && i > 0) {
        j = index(substr($0, i), ">")
        cut = i + j - 1
        print substr($0, 1, cut)
        printf "%s", ins
        print substr($0, cut + 1)
        done = 1
      } else {
        print
      }
    }
  ' "$INDEX" > "$TMP"
  mv "$TMP" "$INDEX"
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
