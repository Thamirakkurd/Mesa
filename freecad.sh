I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I freecad freecad-python3
T step freecadcmd -c 'import Part; b=Part.makeBox(40,30,10).cut(Part.makeCylinder(6,12)); b.exportStep("/root/out.step"); print("@@ step made")'
