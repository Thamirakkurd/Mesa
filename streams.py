"""Does Shizuku's shell keep output and errors apart? Counted, and traced to the system calls."""
from phone import *
import collections, subprocess
def test(uid, R):
    print("STRACE", sh("which strace; ls /system/xbin /system/bin/strace 2>&1")[-300:])
    srv = sh("pidof shizuku_server").split()[0]
    tr = subprocess.Popen(["adb", "shell", f"su 0 strace -f -tt -s 40 -p {srv} -e trace=close,pipe2,dup,dup2,dup3,fcntl,read,write,execve,clone,fork,vfork -o /data/local/tmp/tr.txt"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    time.sleep(2)
    for name, extra, stdin in (("one-shot, no input", " -c 'echo OUT; echo ERR >&2'", subprocess.DEVNULL), ("one-shot, piped input", " -c 'echo OUT; echo ERR >&2'", subprocess.PIPE), ("long-lived", "", subprocess.PIPE)):
        seen = collections.Counter(); bad = None
        for i in range(12):
            p = subprocess.Popen(["adb", "shell", "-T", f"su {uid} sh {R}{extra}"], stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            if extra: 
                try: o, e = p.communicate(timeout=15)
                except subprocess.TimeoutExpired: p.kill(); o, e = p.communicate(); o += b" (hung)"
            else:
                p.stdin.write(b"echo OUT; echo ERR >&2\n"); p.stdin.flush(); time.sleep(1.2); p.stdin.close()
                p.stdin = None
                try: o, e = p.communicate(timeout=6)
                except subprocess.TimeoutExpired: p.kill(); o, e = p.communicate(); o += b" (hung)"
            seen[(o.decode().strip(), e.decode().strip()[-40:])] += 1
        print("STREAMS", name, dict(seen))
    tr.terminate(); sh("su 0 pkill strace"); t = sh("cat /data/local/tmp/tr.txt || su 0 cat /data/local/tmp/tr.txt")
    print("=== trace", len(t)); keep = [l for l in t.splitlines() if not re.search(r"SIG|futex", l)]
    print("\n".join(l[:170] for l in keep[:260])); print("=== end of trace")
