#!/usr/bin/env bash
# Hard purity gate: mesa-core must stay synchronous and JVM/native free.
# All checks are static; no local compilation is performed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# --target all also exposes target-specific (e.g. jni/nix) dependencies.
tree="$(cargo tree -p mesa-core -e normal --prefix none --target all)"
printf '%s\n' "$tree"

# cargo tree indents every node below the root with box-drawing characters.
# Strip that decoration so the forbidden-name regex applies to all nodes,
# not just the single root line.
normalized="$(sed -E 's/^[^[:alnum:]]+//' <<<"$tree")"

if grep -Eq '^(tokio|tokio-util|jni|nix|dioxus[a-z0-9_-]*|reqwest|hyper|mesa-runtime) v' <<<"$normalized"; then
    echo "ERROR: mesa-core pulls in a forbidden async/JNI/native/Network/UI crate" >&2
    exit 1
fi

echo "mesa-core purity check passed"
