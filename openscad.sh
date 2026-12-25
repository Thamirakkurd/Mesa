I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I openscad
echo 'difference(){cube([40,30,10]);translate([20,15,-1])cylinder(h=12,r=6,$fn=60);}' > a.scad; T stl openscad -o out.stl a.scad
