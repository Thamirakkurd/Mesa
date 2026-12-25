I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I qgis-providers qgis python3-qgis gdal-bin
export QT_QPA_PLATFORM=offscreen
T version qgis_process --version; T list qgis_process list | tail -3
printf 'x,y\n44.0,36.2\n44.1,36.3\n' > p.csv; T kml ogr2ogr -f KML out.kml p.csv -oo X_POSSIBLE_NAMES=x -oo Y_POSSIBLE_NAMES=y; ls -la out.kml && echo "@@ kml made"
