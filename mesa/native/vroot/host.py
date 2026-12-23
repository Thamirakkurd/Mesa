"""Runs on the host: Mesa stops guests the way it stops them on the phone."""
import os, pty, select, signal, subprocess, sys, time

BASE = sys.argv[1:]
RUN = str(os.getpid() % 900 + 100)
failed = 0


def alive(mark):
    found = []
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            words = open(f"/proc/{pid}/cmdline").read().split("\0")
            if open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[0] != "Z":
                if words[:1] == ["sleep"] and words[1].startswith(mark):
                    found.append(pid)
        except (OSError, IndexError):
            pass
    return found


def gone(mark, within=3.0):
    until = time.time() + within
    while alive(mark):
        if time.time() > until:
            return False
        time.sleep(0.02)
    return True


def check(what, fine, more=""):
    global failed
    failed += not fine
    print(f"  {'ok' if fine else 'FAILED'} {what} {more if not fine else ''}", flush=True)


def start(script, **options):
    return subprocess.Popen(BASE + ["/bin/bash", "-c", script], process_group=0, **options)


FAMILY = ('(setsid sleep {0}1 &); setsid bash -c "sleep {0}2 & sleep {0}3" & '
          'python3 -c "import os,time; os.setsid(); os.execvp(\'sleep\',[\'sleep\',\'{0}4\'])" & sleep {0}5')
kills = {
    "its process alone is killed": lambda p: os.kill(p.pid, signal.SIGKILL),
    "its group is killed": lambda p: os.killpg(p.pid, signal.SIGKILL),
}
for number, (what, kill) in enumerate(kills.items()):
    mark = f"{RUN}{number}"
    guest = start(FAMILY.format(mark))
    for _ in range(200):
        if len(alive(mark)) == 5:
            break
        time.sleep(0.02)
    before = len(alive(mark))
    kill(guest)
    guest.wait()
    began = time.time()
    fine = before == 5 and gone(mark)
    check(f"nothing is left when {what} ({(time.time() - began) * 1000:.0f} ms)", fine,
          f"{before} before, {alive(mark)} after")

guest = start(f"(setsid sleep {RUN}91 &); sleep {RUN}92 & sleep 0.3; exit 7")
check("exit code 7 comes back", guest.wait(10) == 7, str(guest.returncode))
check("nothing is left when the guest ends by itself", gone(f"{RUN}9"))
guest = start("kill -9 $$")
check("a killed guest is no success", guest.wait(10) != 0)
guest = start('trap "echo bye; exit 3" TERM; while :; do sleep 0.05; done', stdout=subprocess.PIPE, text=True)
time.sleep(0.6)
os.killpg(guest.pid, signal.SIGTERM)
said = guest.communicate(timeout=10)[0]
check("a guest can end in its own way", (said, guest.returncode) == ("bye\n", 3), repr((said, guest.returncode)))
guest = start("cat", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
check("a closed input ends cat", guest.communicate("hi", timeout=10)[0] == "hi" and guest.returncode == 0)


def terminal():
    pid, fd = pty.fork()
    if pid == 0:
        os.environ["PS1"] = "$ "
        os.execvp(BASE[0], BASE + ["/bin/bash", "--norc", "-i"])
    seen = ""

    def until(text, within=8):
        nonlocal seen
        end = time.time() + within
        while text not in seen and time.time() < end:
            if select.select([fd], [], [], 0.1)[0]:
                try:
                    seen += os.read(fd, 4096).decode(errors="replace")
                except OSError:
                    break
        ok, seen = text in seen, "" if text in seen else seen
        return ok

    def write(text):
        os.write(fd, text.encode())

    check("terminal: a prompt", until("$ "), repr(seen))
    write("tty; echo size $(stty size)\n")
    check("terminal: knows its terminal", until("/dev/pts/"), repr(seen))
    write(f"sleep {RUN}81\n")
    time.sleep(0.5)
    write("\x03")
    time.sleep(0.2)
    write("echo code=$?\n")
    check("terminal: Ctrl+C stops a program", until("code=130"), repr(seen))
    write(f"sleep {RUN}82\n")
    time.sleep(0.5)
    write("\x1a")
    check("terminal: Ctrl+Z pauses it", until("Stopped"), repr(seen))
    write(f"(setsid sleep {RUN}83 &)\n")
    time.sleep(0.3)
    # As Mesa does it: hang up, terminate, kill.
    for sig in (signal.SIGHUP, signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(pid, sig)
        except ProcessLookupError:
            break
        time.sleep(0.25)
    os.waitpid(pid, 0)
    os.close(fd)
    check("terminal: nothing is left when it closes", gone(f"{RUN}8"), str(alive(f"{RUN}8")))


terminal()
sys.exit(failed != 0)
