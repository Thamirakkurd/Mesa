#!/bin/bash
# Looks for the app that a recipe has made. Mesa sets OUT, the folder of the project's copy.
set -uo pipefail
JAVA=17
source "$(dirname "$(readlink -f "$0")")/tools.sh"
apps() { find "$1" \( -name node_modules -o -name .git \) -prune -o -name '*.apk' -print 2> /dev/null; }
all=$(apps "$OUT/src")
# Some recipes build outside of the project, and only hand over what they made.
[ -n "$all" ] || all=$(apps "$OUT/artifacts")
hand_over <<< "$all"
say "done"
