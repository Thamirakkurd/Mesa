# Bob (MIT), built for ARM64 from upstream sources (bndrwe/bob).
#
# It becomes a package of Debian, so that installing, updating and removing it works as for all
# others. `apt.sh` reads this file.

bob_package() {
    local version=1.3.1
    local from="https://github.com/Thamirakkurd/Mesa/releases/download/bob-v${version}"
    local name=bob-linux-arm64 at=/var/cache/mesa-bob
    install curl ca-certificates > /dev/null 2>&1
    PACKAGE=$at.deb
    [ "$(dpkg-query -W -f='${Version}' mesa-bob 2> /dev/null)" != "$version" ] || { PACKAGE=mesa-bob; return; }
    rm -rf "$at" && mkdir -p "$at/DEBIAN" "$at/usr/bin"
    # apt says how far a download is in these words, and Mesa knows them.
    curl -fL --retry 3 -# -o "$at/usr/bin/bob" "$from/$name" 2>&1 | tr '\r' '\n' |
        sed -un 's/.* \([0-9.]*\)%$/dlstatus:1:\1:Bob/p'
    curl -fsSL --retry 3 "$from/SHA256SUMS.txt" | grep " $name\$" |
        sed "s# .*# $at/usr/bin/bob#" | sha256sum -c --status ||
        fail "Bob could not be downloaded. Is the phone online?"
    chmod 755 "$at/usr/bin/bob"
    cat > "$at/DEBIAN/control" << X
Package: mesa-bob
Version: $version
Architecture: arm64
Maintainer: Mesa
Installed-Size: $(du -sk "$at/usr" | cut -f1)
Provides: bob
Conflicts: bob
Replaces: bob
Description: Bob, a headless 3D modeler and CPU path tracer
X
    dpkg-deb --root-owner-group -Znone -b "$at" "$PACKAGE" > /dev/null ||
        fail "Bob could not be made ready for Debian"
    rm -rf "$at"
}
