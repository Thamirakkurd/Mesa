sed -i 's/^CheckSpace/#CheckSpace/; s/^#DisableSandbox/DisableSandbox/' /etc/pacman.conf; grep -q '^DisableSandbox' /etc/pacman.conf || sed -i '/^\[options\]/a DisableSandbox' /etc/pacman.conf
pacman-key --init > k.log 2>&1; pacman-key --populate archlinuxarm >> k.log 2>&1; pacman -Sy --noconfirm 2>&1 | tail -2 | sed 's/^/@@ /'
for p in blender gimp inkscape libreoffice-fresh krita kdenlive freecad kicad qgis godot ffmpeg tesseract openscad fluidsynth audacity; do echo "@@ version $p $(pacman -Si $p 2>/dev/null | sed -n 's/^Version *: //p')"; done
t=$(date +%s); pacman -Su --noconfirm --needed blender python-numpy > b.log 2>&1; echo "@@ blender exit $? in $(( $(date +%s) - t )) s"; tail -3 b.log | sed 's/^/@@ /'; blender -b -P scene.py 2>&1 | grep -E "^@@|rror"
