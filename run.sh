mkdir -p out; exec > out/log.txt 2>&1
git clone -q --depth 1 --filter=blob:none --no-checkout -b dist-arm64v8 https://github.com/debuerreotype/docker-debian-artifacts d; git -C d log -1 --format='%cd %s'; git -C d ls-tree -r -l HEAD | grep -E "(sid|unstable)" | head -40
R=https://raw.githubusercontent.com/debuerreotype/docker-debian-artifacts/dist-arm64v8
for p in sid/slim/oci/index.json sid/slim/oci/blobs/image-manifest.json sid/slim/oci/blobs/rootfs.tar.gz sid/slim/rootfs.tar.xz; do echo "$p $(curl -sIL -o /dev/null -w '%{http_code} %header{content-length}' $R/$p)"; done
echo "== manifest"; curl -sL $R/sid/slim/oci/blobs/image-manifest.json | head -40
echo "== sizes of single programs, from an empty Debian"
docker pull -q debian:sid-slim
cat > s.sh <<'X'
apt-get update -qq
one() { local n=$1; shift; printf '%s\n' "$n: $(apt-get install -y --no-install-recommends --print-uris "$@" 2>&1 | grep -E '^Need to get|^After this|^E:' | sed 's/ of archives.*//; s/After this operation, //; s/ of additional.*//' | tr '\n' ' ')"; }
one blender blender python3-numpy; one gimp gimp librsvg2-common; one inkscape inkscape; one krita krita; one imagemagick imagemagick; one kdenlive kdenlive; one audacity audacity; one ffmpeg ffmpeg; one fluidsynth fluidsynth fluid-soundfont-gm; one sox sox libsox-fmt-mp3; one libreoffice libreoffice-calc libreoffice-writer libreoffice-impress libreoffice-draw fonts-noto-core; one tesseract tesseract-ocr tesseract-ocr-eng tesseract-ocr-ara tesseract-ocr-kmr; one godot godot; one qgis qgis qgis-providers python3-qgis gdal-bin; one kicad kicad; one freecad freecad; one openscad openscad; one pandoc pandoc; one darktable darktable; one lmms lmms; one musescore musescore4; one scribus scribus; one obs obs-studio; one stellarium stellarium; one octave octave; one gdal gdal-bin; one meshlab meshlab; one handbrake handbrake-cli; one ardour ardour; one shotcut shotcut; one git git python3 nodejs npm
apt-cache policy godot krita darktable lmms musescore4 openscad pandoc scribus shotcut handbrake-cli | grep -E '^[a-z]|Candidate'
X
docker run --rm -v $PWD/s.sh:/s.sh debian:sid-slim bash /s.sh
