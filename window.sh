I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I xvfb x11vnc xdotool gimp openbox imagemagick mesa-utils libgl1-mesa-dri x11-apps
Xvfb :1 -screen 0 1280x800x24 & sleep 3; export DISPLAY=:1; openbox & sleep 1; glxinfo -B 2>/dev/null | grep -E "OpenGL (renderer|version)" | sed 's/^/@@ /'
t=$(date +%s); gimp & for n in $(seq 1 60); do xdotool search --name "GNU Image" && break; sleep 1; done; echo "@@ window after $(( $(date +%s) - t )) s"; sleep 6; import -window root out.png; ls -la out.png && echo "@@ window seen"
