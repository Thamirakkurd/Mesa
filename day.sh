# A working day inside of Mesa's Ubuntu. $1: name of the layer
export DEBIAN_FRONTEND=noninteractive HOME=/root PATH=/root/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LANG=C.UTF-8 TMPDIR=/tmp GIT_PAGER=cat
export GIT_AUTHOR_NAME=a GIT_AUTHOR_EMAIL=a@a GIT_COMMITTER_NAME=a GIT_COMMITTER_EMAIL=a@a
cd /root
step() { # name, script
    local t0=$(date +%s%N) out; out=$(timeout -k 5 ${LIMIT:-240} bash -c "set -eo pipefail; $2" 2>&1); local rc=$?
    printf '%-9s %-34s %6d ms  %s\n' "$([ $rc = 0 ] && echo ok || echo "FAIL $rc")" "$1" $((($(date +%s%N)-t0)/1000000)) "$(echo "$out" | tail -1 | cut -c1-60)"
    [ $rc = 0 ] || echo "$out" | tail -${TAIL:-12} | sed 's/^/        | /'
}
A="apt-get -o DPkg::Lock::Timeout=60"
step "apt update" "$A update"
step "apt install small things" "$A install -y --no-install-recommends hello sqlite3 rsync tmux procps file less"
step "apt install compiler, python" "$A install -y --no-install-recommends build-essential python3-venv python3-pip cmake"
step "dpkg is content" "dpkg --audit; ! dpkg -l | tail -n +6 | grep -vE '^ii'"
step "apt remove" "$A remove -y hello && ! command -v hello"
step "git clone" "rm -rf /work/c && git clone -q https://github.com/termux/proot /work/c && cd /work/c && git log --oneline | wc -l"
step "git day" "cd /work/c && git checkout -qb b && echo x >> README.md && git commit -qam x && git stash list && git worktree add -q ../c2 HEAD~3 && git gc -q && git fsync 2>/dev/null || git -C ../c2 status --short && git worktree remove ../c2 && git rebase -q HEAD~1 && git fsck --no-progress && git log -1 --format=%s"
step "git local clone (hard links)" "rm -rf /work/d && git clone -q /work/c /work/d && git -C /work/d fsck --no-progress && rm -rf /work/c && git -C /work/d status --short && rm -rf /work/d"
step "npm install" "rm -rf /work/n && mkdir -p /work/n && cd /work/n && npm init -y >/dev/null && npm install --no-audit --no-fund typescript express esbuild vite@5 && ls node_modules | wc -l"
step "typescript and esbuild" "cd /work/n && echo 'const a: number = 1; console.log(a)' > a.ts && npx tsc a.ts && node a.js && npx esbuild a.ts --minify"
step "vite build" "cd /work/n && echo '<script type=module src=/a.ts></script>' > index.html && npx vite build 2>&1 | tail -1"
step "web server" "cd /work/n && echo 'require(\"express\")().get(\"/\",(q,s)=>s.send(\"hi\")).listen(18080)' > s.js && (node s.js & p=\$!; sleep 1; curl -s localhost:18080; kill \$p)"
step "python venv and pip" "rm -rf /work/v && python3 -m venv /work/v && /work/v/bin/pip -q install requests numpy 2>&1 | tail -1; /work/v/bin/python -c 'import numpy, requests; print(numpy.arange(5).sum(), requests.__version__)'"
step "python processes" "python3 -c \"
import multiprocessing as m
def f(x): return x*x
if __name__=='__main__':
    with m.Pool(4) as p: print(sum(p.map(f, range(2000))))
\""
step "make -j4" "rm -rf /work/m && mkdir -p /work/m && cd /work/m && for i in \$(seq 30); do echo \"int f\$i(int x){return x+\$i;}\" > f\$i.c; done; printf 'int f1(int);int main(){return f1(-1);}' > main.c; printf 'O=\$(patsubst %%.c,%%.o,\$(wildcard *.c))\nall: \$(O)\n\tcc -o a \$(O)\n' > Makefile; make -s -j4 && ./a && echo built"
step "sqlite, several writers" "cd /work/m && rm -f t.db && sqlite3 t.db 'create table t(x)' && for i in 1 2 3 4; do (for n in \$(seq 20); do sqlite3 -cmd '.timeout 9000' t.db \"insert into t values(\$n)\"; done) & done; wait; [ \$(sqlite3 t.db 'select count(*) from t') = 80 ] && echo 80 rows"
step "tar, rsync, cp -al" "cd /work/m && rm -rf /work/m2 /work/m3 x g1.c g2.c && ln f1.c g1.c && ln f1.c g2.c && tar cf t.tar *.c && mkdir -p x && tar xf t.tar -C x && [ \$(stat -c %h x/g1.c) = 3 ] && rsync -aH ./ /work/m2/ && [ \$(stat -c %h /work/m2/g1.c) = 3 ] && cp -al /work/m2 /work/m3 && [ \$(stat -c %h /work/m3/g1.c) = 6 ] && rm -rf /work/m2 && cat /work/m3/g1.c >/dev/null && rm -rf /work/m3 x && echo fine"
step "tmux" "tmux -f /dev/null new -d -s a 'echo in tmux; sleep 5' && sleep 0.5 && tmux capture-pane -pt a | head -1 && tmux kill-server"
step "ps, pgrep, kill" "sleep 6161 & sleep 0.2; pgrep -f '[s]leep 6161' >/dev/null && ps aux | grep -c sleep && pkill -f '[s]leep 6161'; sleep 0.2; ! pgrep -f '[s]leep 6161'"
step "names and places" "cd /tmp && [ \$(pwd -P) = /tmp ] && [ \$(id -un) = root ] && [ \$(readlink -f /proc/self/cwd) = /tmp ] && touch a.\$\$ && chown 1000:1000 a.\$\$ && chmod 600 a.\$\$ && rm a.\$\$ && df -h / | tail -1 && mkfifo ff.\$\$ && (echo q > ff.\$\$ & cat ff.\$\$) && rm ff.\$\$"
step "claude itself" "command -v claude >/dev/null || npm install -g --no-audit --no-fund @anthropic-ai/claude-code 2>&1 | tail -1; claude --version"
step "claude answers" "rm -rf /work/k && mkdir -p /work/k && cd /work/k && git init -q && ANTHROPIC_BASE_URL=http://127.0.0.1:8199 ANTHROPIC_API_KEY=x DISABLE_TELEMETRY=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 IS_SANDBOX=1 timeout 40 claude -p 'say hi' --dangerously-skip-permissions 2>&1 | tail -1"
step "rust compiles" "command -v rustc >/dev/null || $A install -y --no-install-recommends rustc cargo >/dev/null 2>&1; rm -rf /work/r && cargo new -q --vcs none /work/r && cd /work/r && cargo run -q"
echo "$(find / -xdev -name '.l2s.*' 2>/dev/null | wc -l) link files are seen from the inside"
