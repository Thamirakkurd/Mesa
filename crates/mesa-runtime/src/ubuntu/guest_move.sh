# Moves from one Ubuntu to the next. The new one stands beside the old one, and the old one stays
# as it was. Lines that begin with "@@" are for Mesa.
. /usr/local/share/mesa/tools.sh
HOME_OF_TOOLS=/var/lib/mesa
export DEBIAN_FRONTEND=noninteractive LC_ALL=C
NEXT=/mnt/next
CLIS="claude codex agy gemini dsh"
OTHERS="git node npm python3 gh cargo rustc java ffmpeg rg uv go php ruby"

starts() { timeout 60 "$1" --version < /dev/null > /dev/null 2>&1; }

# $1: what to leave out of it, seen from there.
copy() {
    local from=$1 out=()
    shift
    [ -d "$from" ] || return 0
    for one in "$@"; do out+=("--exclude=./$one"); done
    mkdir -p "$NEXT$from"
    # A file with two names becomes two files: each Ubuntu keeps such files in a place of its own.
    tar -C "$from" --hard-dereference "${out[@]}" -cf - . | tar -C "$NEXT$from" -xpf - ||
        fail "$from could not be copied"
}

case "$1" in
pack)
    # In the old one.
    mkdir -p "$NEXT/var/lib/mesa"
    apt-mark showmanual > "$NEXT/var/lib/mesa/wanted"
    for one in $CLIS $OTHERS; do starts "$one" && echo "$one"; done > "$NEXT/var/lib/mesa/started"
    copy /root .cache .npm/_cacache .mesa/models .local/share/Trash
    say "part 1"
    copy /usr/local share/mesa lib/python3* bin/mesa-*
    [ "$2" = tools ] && copy /opt || copy /opt mesa-android
    copy /home
    copy /srv
    for one in /etc/gitconfig /etc/environment; do [ -f "$one" ] && cp "$one" "$NEXT$one"; done
    ;;
settle)
    # In the new one. Ubuntu's new basic commands are one program with many names, which the
    # layers below Ubuntu do not all understand. Ubuntu has the classic ones as well.
    apt update -qq || fail "Ubuntu's list of programs could not be downloaded"
    if [ -n "$(apt-cache search --names-only '^coreutils-from-gnu$')" ]; then
        apt install -y -qq --no-install-recommends --allow-remove-essential \
            coreutils-from-gnu coreutils-from-uutils- || fail "Ubuntu's basic commands could not be set up"
    fi
    say "part 1"
    install git ca-certificates curl ripgrep nodejs npm ffmpeg python3 || fail "Ubuntu could not be set up"
    say "part 2"
    # What the user or an AI had installed. Some names are gone in the new one.
    list=()
    for one in $(missing $(cat /var/lib/mesa/wanted 2> /dev/null)); do
        [ -n "$(apt-cache policy "$one" | sed -n 's/.*Candidate: //p' | grep -v none)" ] && list+=("$one")
    done
    if [ ${#list[@]} -gt 0 ]; then
        install "${list[@]}" || { mend; for one in $(missing "${list[@]}"); do install "$one"; done; }
    fi
    apt clean
    say "part 3"
    # What worked before has to work here.
    for one in $(cat /var/lib/mesa/started 2> /dev/null); do
        starts "$one" && continue
        case " $CLIS " in *" $one "*) say "fail $one does not start in the new Ubuntu. You stay with the old one, and nothing was lost."; exit ;; esac
        say "say $one"
    done
    ;;
esac
say "done"
