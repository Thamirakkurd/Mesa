I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I gimp imagemagick
convert -size 800x600 plasma:fractal in.png
T blur gimp -i -d -f -b '(let* ((i (car (gimp-file-load RUN-NONINTERACTIVE "/root/in.png" "in.png"))) (d (car (gimp-image-get-active-layer i)))) (plug-in-gauss RUN-NONINTERACTIVE i d 20 20 0) (gimp-file-save RUN-NONINTERACTIVE i d "/root/out.png" "out.png"))' -b '(gimp-quit 0)'
ls -la out.png && echo "@@ picture made"
