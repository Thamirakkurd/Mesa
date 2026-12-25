# The same work for each layer, inside of the system.
T() { local n=$1 a b; shift; a=$(date +%s%N); "$@" > /tmp/o 2>&1; local c=$?; b=$(date +%s%N); printf '@@ %-22s %7s ms  exit %s\n' "$n" $(( (b - a) / 1000000 )) $c; [ $c = 0 ] || tail -n 2 /tmp/o | cut -c1-200; }
cd /root
T "start bash" bash -c true
T "find /usr" bash -c 'find /usr | wc -l'
T "du /usr" du -s /usr
T "git clone" git clone -q --depth 1 file:///root/src.git repo
T "git status" git -C repo status --short
T "python" python3 -c 'import json, os; [os.stat("/etc/passwd") for _ in range(20000)]'
echo hi > l1; ln l1 l2; cp l1 l3; cp l2 l4; mv l2 l5; rm l1
T "second names" bash -c '[ "$(cat l5 l3 l4 | sort -u)" = hi ] && rm l5 l3 l4 && ! ls l5 2>/dev/null'
T "folders" bash -c 'mkdir -p d/e/f && touch d/e/f/g && cp -r d d2 && mv d2 d3 && rm -r d d3 && ! ls d 2>/dev/null'
T "node" node -e 'console.log(1)'
T "npm install" npm i --silent --prefix /root/n express
T "claude --version" claude --version; head -1 /tmp/o
T "codex --version" codex --version; head -1 /tmp/o
T "apt install" apt-get install -y -qq jq
rm -rf repo n
