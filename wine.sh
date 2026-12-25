I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
curl -fsSL https://api.github.com/repos/ptitSeb/box64/releases/latest | grep -o '"tag_name": *"[^"]*' | sed 's/^/@@ box64 /'
apt-cache policy wine box64 | sed 's/^/@@ /' | head -8
