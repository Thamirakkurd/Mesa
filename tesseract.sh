I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I tesseract-ocr imagemagick fonts-dejavu-core fonts-noto-core ghostscript ocrmypdf
apt-cache search tesseract-ocr- | grep -iE "kurd|kmr|ckb|arab" | sed 's/^/@@ /'
I tesseract-ocr-kmr tesseract-ocr-ara
convert -size 900x200 xc:white -font DejaVu-Sans -pointsize 42 -draw "text 20,90 'Zimanê kurdî şîrîn e'" in.png; T read tesseract in.png stdout -l kmr | sed 's/^/@@ /'
