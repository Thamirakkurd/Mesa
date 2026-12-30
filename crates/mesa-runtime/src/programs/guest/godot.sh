# The newest Godot, as its makers publish it. Debian has it only some months later.
#
# It becomes a package of Debian, so that installing, updating and removing it works as for all
# others. `apt.sh` reads this file.
. /usr/local/share/mesa/godot_fix.sh

godot_package() {
    local from=https://github.com/godotengine/godot-builds/releases tag version name at=/var/cache/mesa-godot
    install curl ca-certificates unzip > /dev/null 2>&1
    # The address of the newest release leads to one that ends with "4.8-stable".
    if [ -n "${1:-}" ]; then
        tag=$1-stable
    else
        tag=$(curl -fsSLI --retry 3 -o /dev/null -w '%{url_effective}' "$from/latest")
        tag=${tag##*/}
    fi
    version=${tag%-stable}
    [[ $version =~ ^[0-9]+(\.[0-9]+)*$ ]] || fail "Godot could not be downloaded. Is the phone online?"
    PACKAGE=$at.deb
    [ "$(dpkg-query -W -f='${Status} ${Version}' mesa-godot 2> /dev/null)" != "install ok installed $version" ] || { PACKAGE=mesa-godot; return; }
    name=Godot_v${tag}_linux.arm64
    rm -rf "$at" && mkdir -p "$at/DEBIAN" "$at/usr/bin"
    # apt says how far a download is in these words, and Mesa knows them.
    curl -fL --retry 3 -# -o "$at.zip" "$from/download/$tag/$name.zip" 2>&1 | tr '\r' '\n' |
        sed -un 's/.* \([0-9.]*\)%$/dlstatus:1:\1:Godot/p'
    curl -fsSL --retry 3 "$from/download/$tag/SHA512-SUMS.txt" | grep " $name.zip$" | sed "s# .*# $at.zip#" |
        sha512sum -c --status || fail "Godot could not be downloaded. Is the phone online?"
    # unzip also ends with an error when it only warns, so the file itself decides.
    unzip -q "$at.zip" -d "$at/usr/bin"
    mv "$at/usr/bin/$name" "$at/usr/bin/godot" || fail "Godot could not be unpacked"
    godot_fix "$at/usr/bin/godot"
    # A screen that nobody sees is for pictures of the game, the last two are for Android apps.
    cat > "$at/DEBIAN/control" << X
Package: mesa-godot
Version: $version
Architecture: arm64
Maintainer: Mesa
Installed-Size: $(du -sk "$at/usr" | cut -f1)
Provides: godot
Conflicts: godot, godot3
Replaces: godot, godot3
Depends: libfontconfig1, libx11-6, libxcursor1, libxext6, libxi6, libxinerama1, libxkbcommon0, libxrandr2, libxrender1,
 libgl1, libgl1-mesa-dri, libvulkan1, fonts-noto-core, xvfb, xauth, python3, default-jre-headless, apksigner
Description: Godot, as its makers publish it
X
    dpkg-deb --root-owner-group -Znone -b "$at" "$PACKAGE" > /dev/null || fail "Godot could not be made ready for Debian"
    rm -rf "$at" "$at.zip"
}
