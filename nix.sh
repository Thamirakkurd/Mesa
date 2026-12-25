apt-get update -qq; apt-get install -y -qq --no-install-recommends curl ca-certificates xz-utils > /dev/null 2>&1
mkdir -p /nix /etc/nix; printf 'build-users-group =\nsandbox = false\nfilter-syscalls = false\nexperimental-features = nix-command flakes\nmax-jobs = 1\n' > /etc/nix/nix.conf
curl -fsSL https://nixos.org/nix/install -o i.sh; sh i.sh --no-daemon --no-channel-add --yes > nix.log 2>&1; tail -3 nix.log | sed 's/^/@@ /'
export PATH=/root/.nix-profile/bin:/nix/var/nix/profiles/default/bin:$PATH; echo "@@ $(nix --version)"; echo "@@ nix itself $(du -sm /nix | cut -f1) MB"
F=github:NixOS/nixpkgs/nixpkgs-unstable
for p in blender gimp inkscape libreoffice krita kdePackages.kdenlive freecad kicad qgis godot ffmpeg tesseract openscad fluidsynth audacity; do v=$(nix eval --raw "$F#$p.version" 2>/dev/null); echo "@@ version $p $v"; done
t=$(date +%s); nix profile install "$F#blender" > b.log 2>&1; echo "@@ blender exit $? in $(( $(date +%s) - t )) s, /nix $(du -sm /nix | cut -f1) MB; built here: $(grep -c '^building' b.log)"; tail -3 b.log | sed 's/^/@@ /'
blender -b -P scene.py 2>&1 | grep -E "^@@|rror" 
t=$(date +%s); nix profile install "$F#gimp" > g.log 2>&1; echo "@@ gimp exit $? in $(( $(date +%s) - t )) s, /nix $(du -sm /nix | cut -f1) MB"; gimp --version | sed 's/^/@@ /'
t=$(date +%s); nix profile remove blender > /dev/null 2>&1; nix store gc > /dev/null 2>&1; echo "@@ removed blender in $(( $(date +%s) - t )) s, /nix $(du -sm /nix | cut -f1) MB"
