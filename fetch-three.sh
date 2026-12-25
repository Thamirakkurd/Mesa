#!/usr/bin/env bash
# Put three.js into DEST as one file with only what the 3D viewer needs. The page never loads
# anything from the network.
set -euo pipefail

mkdir -p "${1:?usage: fetch-three.sh DEST}"
DEST="$(cd "$1" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

cat > "$TMP/entry.js" <<'EOF'
export {
  AnimationMixer, Box3, CanvasTexture, CircleGeometry, DirectionalLight, LoopRepeat, Mesh,
  MeshBasicMaterial, NeutralToneMapping, PCFShadowMap, PerspectiveCamera, PlaneGeometry,
  PMREMGenerator, Scene, ShadowMaterial, SRGBColorSpace, Vector3, WebGLRenderer,
} from 'three';
export { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
export { RoomEnvironment } from 'three/addons/environments/RoomEnvironment.js';
EOF

cd "$TMP"
npm install --silent --no-audit --no-fund --no-save 'three@0.188.0' "esbuild@$ESBUILD" >/dev/null
npx --no-install esbuild entry.js --bundle --minify --format=esm --target=chrome120 \
  --legal-comments=eof --outfile=three.js --log-level=warning
cp three.js "$DEST/three.js"
