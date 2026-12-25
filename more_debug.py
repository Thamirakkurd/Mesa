FT = F + "/ubuntu/tmp"
own = sh(f"stat -c %u:%g {F}/ubuntu/tmp").strip()
def put(name, text): open("f", "w").write(text); adb("push", "f", "/data/local/tmp/f"); sh(f"cp /data/local/tmp/f {FT}/{name}; chown {own} {FT}/{name}")
def tree(): return sh("ps -A -o PID,PPID,STAT,WCHAN:24,ARGS | grep -vE 'kworker|\\[k' | grep -E 'proot|apt|dpkg|perl|bash|sh ' | grep -v 'ps -A' | cut -c1-230")
def variant(name, script, limit=170):
    put("t.sh", "export DEBIAN_FRONTEND=noninteractive\n" + script + "\necho ENDED $?\n"); typed(f"bash /tmp/t.sh > /tmp/{name}.log 2>&1 < /dev/null; echo done", 3); t0 = time.time(); last = ""
    while time.time() - t0 < limit:
        time.sleep(6); t = sh(f"tail -c 600 {FT}/{name}.log")
        if "ENDED" in t: break
        last = t
    say("====", name, int(time.time() - t0), "s", "ENDED" in t); print(sh(f"tail -n 12 {FT}/{name}.log")[-1500:])
    if "ENDED" not in t:
        print(tree()); pids = re.findall(r"^\s*(\d+)\s+\d+\s+\S+\s+\S+\s+.*libproot", tree(), re.M)
        for p in pids[-2:]: print("proot", p, sh(f"cat /proc/{p}/status | grep -E 'State|Threads|SigPnd|ShdPnd|SigBlk|SigIgn'; cat /proc/{p}/syscall /proc/{p}/stack; ls -la /proc/{p}/fd | tail -12"))
        keep("hang_" + name); press(326, 58, 3); sh("for p in $(ps -A -o PID,ARGS | grep -E 'apt-get|dpkg' | grep -v grep | awk '{print $1}'); do kill -9 $p; done"); time.sleep(3)
press(273, 822, 8); press(206, 400, 2)
A = "apt-get -o DPkg::Lock::Timeout=60"
variant("a_update", f"{A} update")
variant("b_core", f"{A} install -y --no-install-recommends --allow-remove-essential coreutils-from-gnu coreutils-from-uutils-")
variant("c_git", f"{A} install -y --no-install-recommends git ca-certificates")
print("L2S", sh(f"ls -la {F}/ubuntu/.l2s | head; ls -la {F}/ubuntu/usr/bin/perl*"))
variant("d_fix", "dpkg --configure -a; apt-get -o Dpkg::Use-Pty=0 -f install -y; " + f"{A} -o Dpkg::Use-Pty=0 install -y --no-install-recommends git ca-certificates")
variant("e_node", f"{A} -o Dpkg::Use-Pty=0 install -y --no-install-recommends curl ripgrep nodejs npm", 260)
variant("f_perl", "dpkg-preconfigure --help | head -3; perl -e 'print 5+5, qq(\\n)'; for i in 1 2 3 4 5; do perl -MIPC::Open3 -e 'my $p = open3(my $a, my $b, undef, q(echo hi)); waitpid $p, 0; print $?' ; done")
