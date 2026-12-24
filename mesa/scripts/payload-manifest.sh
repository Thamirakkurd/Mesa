#!/usr/bin/env bash
# Provenance for the payloads CI lanes hand to the package job.
#
#   payload-manifest.sh write  <dir> <kind>   # stamp <dir>/PAYLOAD.manifest
#   payload-manifest.sh verify <dir> <kind>   # fail unless it matches this run
#
# The manifest pins the commit SHA, the run id/attempt and a sha256 of every
# file, so the package job can only assemble payloads that were built from the
# same commit in the same run and arrived intact.
set -euo pipefail

mode="${1:?usage: payload-manifest.sh write|verify DIR KIND}"
dir="${2:?directory required}"
kind="${3:?kind required}"
sha="${GITHUB_SHA:?GITHUB_SHA is required}"
run="${GITHUB_RUN_ID:?GITHUB_RUN_ID is required}"
manifest="$dir/PAYLOAD.manifest"

case "$mode" in
    write)
        [[ -d "$dir" ]] || { echo "ERROR: missing payload dir: $dir" >&2; exit 1; }
        {
            echo "kind=$kind"
            echo "sha=$sha"
            echo "run=$run"
        } > "$manifest"
        (cd "$dir" && find . -type f ! -name PAYLOAD.manifest -print0 | sort -z \
            | xargs -0 sha256sum) >> "$manifest"
        count="$(grep -c '^[0-9a-f]\{64\}  ' "$manifest" || true)"
        if (( count == 0 )); then
            echo "ERROR: payload '$kind' is empty" >&2
            exit 1
        fi
        echo "payload '$kind': $count file(s) stamped for $sha"
        ;;
    verify)
        [[ -f "$manifest" ]] || { echo "ERROR: $kind payload has no manifest" >&2; exit 1; }
        want_kind="$(sed -n 's/^kind=//p' "$manifest")"
        want_sha="$(sed -n 's/^sha=//p' "$manifest")"
        want_run="$(sed -n 's/^run=//p' "$manifest")"
        [[ "$want_kind" == "$kind" ]] \
            || { echo "ERROR: expected '$kind' payload, got '$want_kind'" >&2; exit 1; }
        [[ "$want_sha" == "$sha" ]] \
            || { echo "ERROR: $kind payload is from $want_sha, not $sha" >&2; exit 1; }
        [[ "$want_run" == "$run" ]] \
            || { echo "ERROR: $kind payload is from run $want_run, not $run" >&2; exit 1; }
        # Hash lines only: `sha256sum -c` must not see the header lines.
        listed="$(grep '^[0-9a-f]\{64\}  ' "$manifest")"
        [[ -n "$listed" ]] || { echo "ERROR: $kind manifest lists no files" >&2; exit 1; }
        (cd "$dir" && sha256sum --check --strict --quiet <<<"$listed")
        # Nothing may be present that the manifest does not list.
        paths="$(sed 's/^[0-9a-f]\{64\}  //' <<<"$listed")"
        extra="$(cd "$dir" && find . -type f ! -name PAYLOAD.manifest | sort \
            | while read -r f; do
                grep -Fxq -- "$f" <<<"$paths" || echo "$f"
            done)"
        if [[ -n "$extra" ]]; then
            echo "ERROR: $kind payload has unlisted files:" >&2
            printf '%s\n' "$extra" >&2
            exit 1
        fi
        echo "payload '$kind' verified for $sha (run $run)"
        ;;
    *)
        echo "unknown mode: $mode" >&2
        exit 2
        ;;
esac
