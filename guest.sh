export HOME=/root PATH=/root/.local/bin:/usr/sbin:/usr/bin:/sbin:/bin TMPDIR=/tmp LANG=C.UTF-8
cd /work
t() { local n=$1 s e rc; shift; s=$EPOCHREALTIME; timeout 120 "$@" >/tmp/o 2>&1; rc=$?; e=$EPOCHREALTIME; printf '%-26s %8d ms  rc=%d %s\n' "$n" $(( (${e/./}-${s/./})/1000 )) $rc "$([ $rc = 0 ] || tail -c 160 /tmp/o | tr '\n' ' ')"; }
# A made-up AI server on this machine answers. No account is used.
export ANTHROPIC_BASE_URL=http://127.0.0.1:8199 ANTHROPIC_API_KEY=sk-ant-mock DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
ask() { cd /work/repo && claude -p "$1" --output-format stream-json --verbose --allowedTools Bash > /tmp/a 2>&1; grep -q "$2" /tmp/a || { tail -c 300 /tmp/a; false; }; }; export -f ask
echo "id: $(id -u) $(uname -m)"
t "warm-up claude" claude --version
t "20 x bash" bash -c 'for i in $(seq 20); do bash -c true; done'
t "claude --version" claude --version
t "claude: one answer" bash -c 'ask hi Hello'
t "claude: 3 commands" bash -c 'ask FAST "All three"'
t "agy --version" agy --version
t "git status x5" bash -c 'cd repo; for i in 1 2 3 4 5; do git status --porcelain; done'
t "git clone" bash -c 'rm -rf c2; git clone -q repo c2'
t "ripgrep" rg -c 'f2999' repo
t "find + stat" bash -c 'find /usr/lib /usr/share -type f -printf "%s\n" | wc -l'
t "python walk" python3 -c 'import os,json,urllib.request;print(sum(os.stat(os.path.join(d,f)).st_size for d,_,fs in os.walk("/usr/share") for f in fs if os.path.exists(os.path.join(d,f))))'
t "node start" node -e 0
t "npm --version" npm --version
t "gcc x5" bash -c 'for i in 1 2 3 4 5; do gcc -O2 a.c -o a.out && ./a.out; done'
t "tar unpack" bash -c 'rm -rf x; mkdir x; tar xzf repo.tgz -C x'
t "rm -r" rm -rf x c2
t "apt install" bash -c 'apt-get install -y --reinstall hello && hello'
t "hard links" bash -c 'cd /tmp; rm -f l1 l2; echo a > l1; ln l1 l2; [ "$(stat -c %h l1)" = 2 ] && cat l2'
t "npm install" bash -c 'rm -rf n; mkdir n; cd n; npm init -y; npm install express --no-audit --no-fund --unsafe-perm && node -e "require(\"express\")"'
t "threads+signals" python3 - <<P
import threading,subprocess,signal,os,time
n=[0]
signal.signal(signal.SIGALRM,lambda *a:n.__setitem__(0,n[0]+1)); signal.setitimer(signal.ITIMER_REAL,.001,.001)
def w():
    for i in range(300): os.stat("/etc/passwd"); subprocess.run(["true"]) if i%60==0 else None
ts=[threading.Thread(target=w) for _ in range(8)]; [t.start() for t in ts]; [t.join() for t in ts]
print(n)
P
t "claude 5 x in a row" bash -c 'for i in 1 2 3 4 5; do ask FAST "All three" || exit 1; done'
