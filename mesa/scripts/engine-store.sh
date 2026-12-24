#!/usr/bin/env bash
# Reuse a compiled engine from any earlier run of this repository.
#
#   engine-store.sh fetch <artifact name> <directory>
#
# GitHub's own cache is private to one branch, so every new branch and every
# version tag used to compile the same engines again. Artifacts can be looked up
# by name from any run. The name carries a hash of everything that goes into the
# engine, so a match is the same build.
#
# Writes `found=true|false` to $GITHUB_OUTPUT and never fails the job: a miss
# only means the engine is compiled here.
set -uo pipefail

[[ "${1:-}" == fetch ]] || { echo "usage: engine-store.sh fetch NAME DIR" >&2; exit 2; }
name="${2:?artifact name}"
dir="${3:?directory}"
repo="${GITHUB_REPOSITORY:?}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fetch() {
    # Runs of forks also list their artifacts here. Only trust our own.
    id="$(gh api "repos/$repo/actions/artifacts?name=$name&per_page=30" --jq '
        [.artifacts[] | select(.expired | not)
          | select(.workflow_run.head_repository_id == .workflow_run.repository_id)]
        | sort_by(.created_at) | last | .id // empty')" || return 1
    [[ -n "$id" ]] || return 1
    gh api "repos/$repo/actions/artifacts/$id/zip" > "$work/engine.zip" || return 1
    unzip -q "$work/engine.zip" -d "$work/out" || return 1
    (cd "$work/out" && sha256sum --check --strict --quiet SHA256SUMS) || return 1
    rm "$work/out/SHA256SUMS"
    mkdir -p "$dir"
    cp -R "$work/out/." "$dir/"
}

if fetch; then
    echo "reusing $name"
    echo "found=true" >> "$GITHUB_OUTPUT"
else
    echo "no stored copy of $name; building it"
    echo "found=false" >> "$GITHUB_OUTPUT"
fi
