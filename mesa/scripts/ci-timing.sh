#!/usr/bin/env bash
# Per-job wall-clock timings for the Actions job summary.
#
#   ci-timing.sh start
#   ci-timing.sh mark "<label>"      # seconds since the previous mark
#   ci-timing.sh summary "<job>"     # append a Markdown table to the summary
#
# State lives under $RUNNER_TEMP. The numbers are measured on the runner, so
# the summary is the honest record of what each job and phase cost.
set -euo pipefail

STATE_DIR="${RUNNER_TEMP:-/tmp}/ci-timing"
OUT="${GITHUB_STEP_SUMMARY:-/dev/stdout}"
cmd="${1:?usage: ci-timing.sh start|mark|summary [arg]}"

now() { date +%s; }

case "$cmd" in
    start)
        mkdir -p "$STATE_DIR"
        now > "$STATE_DIR/first"
        now > "$STATE_DIR/last"
        : > "$STATE_DIR/rows"
        ;;
    mark)
        label="${2:?label required}"
        [[ -f "$STATE_DIR/last" ]] || { echo "ci-timing: start was not called" >&2; exit 0; }
        t="$(now)"
        last="$(cat "$STATE_DIR/last")"
        printf '%s\t%s\n' "$label" "$((t - last))" >> "$STATE_DIR/rows"
        echo "$t" > "$STATE_DIR/last"
        ;;
    summary)
        job="${2:?job name required}"
        [[ -f "$STATE_DIR/first" ]] || { echo "ci-timing: start was not called" >&2; exit 0; }
        total=$(( $(now) - $(cat "$STATE_DIR/first") ))
        {
            echo "### Timings: ${job}"
            echo
            echo "| Phase | Seconds |"
            echo "| --- | ---: |"
            while IFS=$'\t' read -r label secs; do
                echo "| ${label} | ${secs} |"
            done < "$STATE_DIR/rows"
            echo "| **Total (this job, measured on the runner)** | **${total}** |"
            if [[ -n "${CI_TIMING_NOTE:-}" ]]; then
                echo
                echo "${CI_TIMING_NOTE}"
            fi
            echo
        } >> "$OUT"
        ;;
    *)
        echo "unknown command: $cmd" >&2
        exit 2
        ;;
esac
