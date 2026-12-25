#!/bin/bash
# Godot's editor without a window: godot_editor.sh PROJECT --import
#
# On some phones it crashes before it has done anything, with an empty project as well. So it is
# tried in other ways then, and the way that works is the first one the next time.
folder=$1
shift
WAY=/var/lib/mesa/godot-way
mkdir -p "${WAY%/*}"
said=$(mktemp)
trap 'rm -f "$said"' EXIT

run() {
    local way=$1 core
    shift
    case "$way" in
    fresh)
        # What it saved earlier can be damaged. It makes all of it again.
        rm -rf "${XDG_CACHE_HOME:-$HOME/.cache}/godot" "$folder/.godot"
        godot --headless --path "$folder" "$@"
        ;;
    alone)
        # With one core, no thread can come before another one.
        core=$(sed -n 's/^Cpus_allowed_list:[[:space:]]*\([0-9]*\).*/\1/p' /proc/self/status)
        taskset -c "${core:-0}" godot --headless --path "$folder" "$@"
        ;;
    screen)
        xvfb-run -a -s "-screen 0 1280x720x24" \
            godot --rendering-method gl_compatibility --audio-driver Dummy --path "$folder" "$@"
        ;;
    *) godot --headless --path "$folder" "$@" ;;
    esac
}

# A crash while it closes does no harm when the app is there already.
crashed() {
    [[ " $* " != *" --export-release "* || ! -s "${!#}" ]] || return 1
    [ "$code" -ge 128 ] || grep -qE 'FATAL: |handle_crash: ' "$said"
}

first=$(cat "$WAY" 2> /dev/null)
tried=
for way in ${first:-plain} plain fresh alone screen; do
    [[ " $tried " != *" $way "* ]] || continue
    tried+=" $way"
    run "$way" "$@" > "$said" 2>&1 < /dev/null
    code=$?
    if ! crashed "$@"; then
        echo "$way" > "$WAY"
        cat "$said"
        exit "$code"
    fi
done
rm -f "$WAY"
# The place in Godot, and what it did last, are all that can be known from outside.
sed 's/\x1b\[[0-9;]*m//g' "$said" | grep -vE '^ *$' | grep -E 'ERROR: |^ +at: |^\[ *[0-9]+%' | tail -n 8 |
    sed -E 's/^ +at: /ERROR: at /; s/^\[ *([0-9]+)% *\]/ERROR: last, at \1%:/'
echo "Godot crashed in each way ($tried )"
exit 134
