#!/usr/bin/env bash
# Build the on-phone AI engine for ARM64 Android into <output directory>:
# the stripped worker, and the programs that run on Snapdragon NPUs.
# Model weights are never part of it.
#
# Compiles inside the image that llama.cpp uses for its own Snapdragon builds. It
# holds the Android NDK and Qualcomm's Hexagon SDK, which the NPU programs need.
set -euo pipefail
out="${1:?output directory}"
image=ghcr.io/snapdragon-toolchain/arm64-android:v0.8
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/llama" "$work/headers" "$work/build"

fetch_source() {
    curl -fsSL --retry 3 "https://codeload.github.com/$1/tar.gz/$2" |
        tar -xz --strip-components=1 -C "$3"
}
# llama.cpp v1.2.0 and OpenCL-Headers v2024.10.24.
fetch_source ggml-org/llama.cpp 7b923e60af99239b876f33c192b736623ab573cf "$work/llama"
fetch_source KhronosGroup/OpenCL-Headers 4ea6df132107e3b4b9407f903204b5522fdffcd6 "$work/headers"
bash scripts/patch-engine.sh "$work/llama"
cp -R native/compute "$work/worker"

docker pull --quiet "$image"
docker image inspect --format 'Toolchain: {{index .RepoDigests 0}}' "$image"
docker run --rm --user "$(id -u):$(id -g)" --env HOME=/tmp \
    --volume "$work:/work" --workdir /work "$image" bash worker/build.sh

cp "$work/build/libmesa_compute.so" "$work"/build/npu/libggml-htp-*.so "$out/"
ls -l "$out"
