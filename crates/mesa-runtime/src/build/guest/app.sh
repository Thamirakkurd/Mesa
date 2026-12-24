#!/bin/bash
# Looks for the app that a recipe has made. Mesa sets OUT, the folder of the project's copy.
set -uo pipefail
JAVA=17
source "$(dirname "$(readlink -f "$0")")/tools.sh"
find "$OUT/src" \( -name node_modules -o -name .git \) -prune -o -name '*.apk' -print | hand_over
say "done"
