# Godot looks for cameras in /dev, also when it only packs a game. Android lets no app list that
# folder, and then Godot frees a list that was never made, and crashes. An empty folder has no
# cameras either, and does no harm. The new word is as long as the old one, so all else in the
# program stays where it is.
FIXED=/var/lib/mesa/godot-fixed

godot_fix() {
    mkdir -p /mnt
    perl -pi -e 's|(?<=\0)/dev(?=\0)|/mnt|g' "$1"
}

# One that is installed already. It is changed once, and again after each update.
godot_fix_installed() {
    local at=/usr/bin/godot
    [ -f "$at" ] || return
    [ "$(cat "$FIXED" 2> /dev/null)" != "$(stat -c '%s %Y' "$at")" ] || return
    mkdir -p "${FIXED%/*}"
    godot_fix "$at" && stat -c '%s %Y' "$at" > "$FIXED"
}
