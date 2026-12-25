I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I inkscape
echo '<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><rect width="400" height="200" fill="#264"/><circle cx="200" cy="100" r="70" fill="#fc6"/></svg>' > a.svg
T svg inkscape a.svg --export-type=png --export-filename=out.png; T trace inkscape a.svg --export-plain-svg --export-filename=out.svg --actions="select-all;object-to-path"; ls -la out.png && echo "@@ picture made"
