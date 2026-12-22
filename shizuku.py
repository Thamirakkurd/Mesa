"""The route with Shizuku: Mesa's own driver, protected switches, and work on a background display."""
from phone import *
import glob, json, os, zipfile
src = open("drive.py").read()
exec(src.split('sh(f"settings put secure enabled_accessibility_services')[0])
SZ = "moe.shizuku.privileged.api"; apk = glob.glob("sz/*.apk")[0]
print("shizuku", apk, adb("install", "-g", apk, t=180))
open("rish.dex", "wb").write(zipfile.ZipFile(apk).read("assets/rish_shizuku.dex")); adb("push", "rish.dex", "/data/local/tmp/rish.dex")
sh(f"mkdir -p {FILES}/shizuku; cp /data/local/tmp/rish.dex {FILES}/shizuku/rish_shizuku.dex; chmod 400 {FILES}/shizuku/rish_shizuku.dex; chown -R {own} {FILES}/shizuku; restorecon -R {FILES}/shizuku")
uid = own.split(":")[0]
sh("mkdir -p /data/user_de/0/com.android.shell; echo '" + json.dumps(dict(version=2, packages=[dict(uid=int(uid), flags=2, packages=[P])])) + "' > /data/user_de/0/com.android.shell/shizuku.json; chown 2000:2000 /data/user_de/0/com.android.shell/shizuku.json; chmod 600 /data/user_de/0/com.android.shell/shizuku.json; restorecon /data/user_de/0/com.android.shell/shizuku.json")
base = sh(f"pm path {SZ}").strip().replace("package:", "").rsplit("/", 1)[0]
adb("unroot"); time.sleep(4); adb("wait-for-device"); time.sleep(2); print("id", sh("id"))
print("start", sh(f"{base}/lib/x86_64/libshizuku.so")[-600:])
time.sleep(5); print("server", sh("ps -A | grep -i shizuku"))
adb("root"); time.sleep(3); adb("wait-for-device"); time.sleep(1)
R = f"{FILES}/shizuku/rish"; sh(f"am start -W -n {P}/.MainActivity"); time.sleep(8)
print("RISH", sh(f"ls -laZ {FILES}/shizuku; cat {R}"))
def rish(label, script):
    open("t.sh", "w").write(script.replace("$R", "sh " + R)); adb("push", "t.sh", "/data/local/tmp/t.sh"); a = time.time()
    out = sh(f"su {uid} sh /data/local/tmp/t.sh 2>&1", t=40); print(f"RISH {label} {time.time()-a:.1f}s", repr(out[-600:]))
rish("plain", "$R -c id < /dev/null")
rish("stdin", "(echo id; sleep 5) | $R")
rish("stdin split", "(echo id; sleep 5) | $R 2>/dev/null | cat")
rish("dash", "(echo id; sleep 5) | $R -")
rish("-s", "(echo id; sleep 5) | $R -s")
rish("loop", """(sleep 1; echo id; sleep 5) | $R -c 'while IFS= read -r l; do eval "$l"; done'""")
rish("two", "(echo id; sleep 2; echo date; sleep 3) | $R -c sh")
print("RISHLOG"); log(r"Rish|RISH", 60, 200)
sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(15)
for _ in range(5):
    t = [n["t"] for n in ui()]
    print("DIALOG?", t[:12])
    if any("Allow" in x for x in t): tap("Allow all the time", wait=4)
    else: break
shot("sheet"); show()
def finished(): return adb("logcat", "-d", "-s", "mesa").count("assistant: task took")
def why():
    adb("root"); time.sleep(3); adb("wait-for-device"); time.sleep(1); pid = sh(f"pidof {P}").split()[0]
    print("=== threads"); print(sh(f"cd /proc/{pid}/task; for t in *; do echo $t $(cat $t/comm) $(cat $t/wchan) $(cut -d' ' -f3 $t/stat); done"))
    sh(f"rm -f /data/anr/*; kill -3 {pid}"); time.sleep(6); dump = sh("cat /data/anr/*")
    keep = [b for b in dump.split("\n\n") if re.search(r"tokio|\"main\"|mesa|Binder|WebView|daemon|JavaBridge", b.split("\n")[0]) and "at " in b]
    print("=== java stacks"); print("\n\n".join(b[:1500] for b in keep)[:30000])
    for c in sh(f"ps -A -o PID,PPID,ARGS | grep ' {pid} com.thamir.mesa'").split("\n"):
        if c.strip(): c = c.split()[0]; print("STUCK", c, sh(f"cat /proc/{c}/wchan; echo; cat /proc/{c}/syscall; ls /proc/{c}/task; cat /proc/{c}/stack; debuggerd -b {c}")[:5000])
    print("=== children"); print(sh("ps -A -o USER,PID,PPID,ETIME,ARGS | grep -E 'rish|app_process|mesa|uiautomator' | grep -v grep"))
def front(): sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(3)
def run(tasks, tag, where=(400, 1020)):
    """Types tasks without reading the screen: only one program may do that, and it is Mesa now."""
    for i, task in enumerate(tasks):
        front()
        if i == 0: sh(f"input tap {where[0]} {where[1]}"); time.sleep(2)
        sh("input keyevent 123"); sh("input keyevent " + " ".join(["67"] * 60)); sh("input text '" + task.replace(" ", "%s") + "'"); time.sleep(1); shot(f"{tag}_typed{i}")
        before = finished(); began = time.time(); sh("input keyevent 66"); mid = False
        while time.time() - began < 110 and finished() == before:
            if time.time() - began > 40 and not mid: mid = True; shot(f"{tag}_mid{i}")
            time.sleep(1)
        top = sh("dumpsys activity activities | grep -m1 topResumedActivity").strip()[-60:]
        print("AFTER", repr(task), f"{time.time()-began:.0f}s", "ended" if finished() > before else "STILL RUNNING", "| airplane", sh("settings get global airplane_mode_on").strip(), "| location", sh("settings get secure location_mode").strip(), "|", sh("cmd uimode night").strip(), "|", top)
        time.sleep(1); shot(f"{tag}_after{i}")
        if finished() == before: why(); return
if any(n["t"] == "Start" for n in ui()): tap("Start", exact=True, wait=40)
shot("sz_started")
run(["open the clock app", "turn on airplane mode", "turn off airplane mode", "open settings and turn on dark theme", "open clock and go to the timer", "turn off location", "go to the home screen"], "sz")
print("DRIVER", sh("ps -A -o USER,PID,ARGS | grep -i 'driver.Main' | grep -v grep"), sh("cat /data/local/tmp/mesa-driver.log"))
print("=== app log"); log(r"[DIWE]/mesa    \(|AndroidRuntime|MesaDriver|UiAutomation|rish", 420, 420)
print("=== engine"); print(open("engine.log").read()[-40000:]); print(open("worker.err").read()[-800:] if os.path.exists("worker.err") else "no worker")
import signal; os.killpg(ENGINE.pid, signal.SIGKILL)
