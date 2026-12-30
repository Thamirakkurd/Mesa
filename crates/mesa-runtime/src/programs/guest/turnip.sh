# Turnip (MIT), the open Snapdragon Vulkan driver (Mesa3D), built for ARM64.
#
# It becomes a package of Debian, so that installing, updating and removing it works as for all
# others. `apt.sh` reads this file.

turnip_package() {
    local repo="https://github.com/Thamirakkurd/Mesa"
    local version=${1:-} from name=turnip-linux-arm64.tar.gz at=/var/cache/mesa-turnip
    install curl ca-certificates > /dev/null 2>&1
    [ -n "$version" ] || version=$(curl -fsSL --retry 3 "$repo.git/info/refs?service=git-upload-pack" |
        tr '\0\r' '\n\n' |
        sed -n 's#.* refs/tags/turnip-v\([0-9][0-9]*\(\.[0-9][0-9]*\)*\)$#\1#p' |
        sort -V | tail -n 1)
    [[ $version =~ ^[0-9]+(\.[0-9]+)*$ ]] || fail "Turnip could not be downloaded. Is the phone online?"
    from="$repo/releases/download/turnip-v${version}"
    PACKAGE=$at.deb
    [ "$(dpkg-query -W -f='${Status} ${Version}' mesa-turnip 2> /dev/null)" != "install ok installed $version" ] || { PACKAGE=mesa-turnip; return; }
    rm -rf "$at" "$at.tar.gz" && mkdir -p "$at/DEBIAN" "$at/usr/lib/mesa-turnip" "$at/usr/bin"
    # apt says how far a download is in these words, and Mesa knows them.
    curl -fL --retry 3 -# -o "$at.tar.gz" "$from/$name" 2>&1 | tr '\r' '\n' |
        sed -un 's/.* \([0-9.]*\)%$/dlstatus:1:\1:Turnip/p'
    curl -fsSL --retry 3 "$from/SHA256SUMS.txt" | grep " $name\$" |
        sed "s# .*# $at.tar.gz#" | sha256sum -c --status ||
        fail "Turnip could not be downloaded. Is the phone online?"
    tar -xzf "$at.tar.gz" -C "$at/usr/lib/mesa-turnip" ||
        fail "Turnip could not be unpacked"
    chmod 755 "$at/usr/lib/mesa-turnip/libturnip.so" "$at/usr/lib/mesa-turnip/libturnip_check.so"
    cat > "$at/usr/lib/mesa-turnip/turnip.json" << 'J'
{"file_format_version": "1.0.1", "ICD": {"api_version": "1.4.0",
"library_path": "/usr/lib/mesa-turnip/libturnip.so"}}
J
    cat > "$at/usr/bin/mesa-turnip" << 'B'
#!/bin/bash
exec /usr/local/bin/mesa-chip "$@"
B
    chmod 755 "$at/usr/bin/mesa-turnip"
    cat > "$at/DEBIAN/control" << X
Package: mesa-turnip
Version: $version
Architecture: arm64
Maintainer: Mesa
Installed-Size: $(du -sk "$at/usr" | cut -f1)
Depends: libvulkan1, libx11-xcb1, libxcb-keysyms1, libxcb-randr0, libxcb-shm0, libxcb-xfixes0, libexpat1, libzstd1
Description: Turnip Snapdragon Vulkan driver, packaged by Mesa
X
    dpkg-deb --root-owner-group -Znone -b "$at" "$PACKAGE" > /dev/null ||
        fail "Turnip could not be made ready for Debian"
    rm -rf "$at" "$at.tar.gz"
}
