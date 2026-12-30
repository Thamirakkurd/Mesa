# Installs, updates and removes programs, in Ubuntu and in Debian.
#
# Lines that begin with "@@" are for Mesa, and so are those of apt that say how far it is. An
# install that was stopped on its way goes on the next time.
. /usr/local/share/mesa/tools.sh
HOME_OF_TOOLS=/var/lib/mesa
export DEBIAN_FRONTEND=noninteractive LC_ALL=C
# In an Android app new files belong to that app alone, and dpkg refuses to pack such folders.
umask 022

work() { apt "$1" -y --no-install-recommends -o Dpkg::Use-Pty=0 -o APT::Status-Fd=3 "${@:2}" 3>&1; }

# One program that dpkg could not finish keeps all others away.
insist() {
    local round
    work "$@" && return
    apt clean
    for round in 1 2 3 4; do
        mend || [ $round = 1 ] || break
        work install -f
        work "$@" && return
    done
    return 1
}

mkdir -p "$HOME_OF_TOOLS"
dpkg --configure -a
what=$1
shift
case "$what" in
install | update)
    # Keep the version offered on the phone, even if a mirror still has the old one.
    target=
    if [ "$what" = update ]; then
        target=$1
        shift
    fi
    apt update -qq || fail "The list of programs could not be downloaded. Is the phone online?"
    parts=("$@")
    if [ "$1" = mesa-godot ]; then
        . /usr/local/share/mesa/godot.sh
        godot_package "$target"
        parts[0]=$PACKAGE
    elif [ "$1" = mesa-bob ]; then
        . /usr/local/share/mesa/bob.sh
        bob_package "$target"
        parts[0]=$PACKAGE
    elif [ "$1" = mesa-turnip ]; then
        . /usr/local/share/mesa/turnip.sh
        turnip_package "$target"
        parts[0]=$PACKAGE
    fi
    install_status=0
    insist install "${parts[@]}" || install_status=$?
    rm -f /var/cache/mesa-godot* /var/cache/mesa-bob* /var/cache/mesa-turnip*
    [ "$install_status" = 0 ] || fail "Debian could not $what $1. Try again."
    [ -z "$(missing "$@")" ] || fail "Debian could not install $(missing "$@" | tr '\n' ' ')"
    if [ -n "$target" ]; then
        installed=$(dpkg-query -W -f='${Version}' "$1")
        dpkg --compare-versions "$installed" ge "$target" ||
            fail "$1 is still at $installed. Version $target may not have reached the download server yet. Try again later."
    fi
    # Tried now, the first picture does not have to wait for it.
    case "$1" in
    mesa-turnip) mesa-chip again > /dev/null ;;
    blender | mesa-godot) [ ! -s /usr/lib/mesa-turnip/libturnip.so ] || mesa-chip > /dev/null ;;
    esac
    ;;
remove)
    insist purge "$@" || fail "It could not be removed"
    case "$1" in mesa-turnip) rm -f /usr/local/share/mesa/chip ;; esac
    insist autoremove --purge
    ;;
upgrade)
    apt update -qq || fail "The list of programs could not be downloaded. Is the phone online?"
    insist upgrade --with-new-pkgs || fail "Not everything could be updated"
    insist autoremove
    ;;
find)
    # Without what only other programs need.
    [ -n "$(ls /var/lib/apt/lists/*_Packages* 2> /dev/null)" ] || apt update -qq
    apt-cache search --names-only -- "$1" > /tmp/found
    apt-cache search -- "$1" >> /tmp/found
    grep -vE '^(lib|gir1|golang-|ruby-|node-|r-cran|python3?-|fonts-|haskell|ghc-|elpa-|php-)|^[^ ]*-(dev|doc|dbg|data|common|l10n|dbgsym|examples|tests?|locales?|i18n) ' /tmp/found |
        awk '!seen[$1]++' | head -n 40 | sed 's/^/@@ found /'
    ;;
esac
apt clean
say "done"
