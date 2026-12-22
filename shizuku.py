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
adb("unroot"); time.sleep(4); adb("wait-for-device"); time.sleep(2); print("id", sh("id"), sh("su 0 id"))
print("start", sh(f"{base}/lib/x86_64/libshizuku.so")[-600:])
time.sleep(5); print("server", sh("ps -A | grep -i shizuku"))
R = f"{FILES}/shizuku/rish"; sh(f"am start -W -n {P}/.MainActivity"); time.sleep(8)
print("RISH", sh(f"su 0 ls -laZ {FILES}/shizuku"))
def rish(label, script):
    open("t.sh", "w").write(script.replace("$R", "sh " + R)); adb("push", "t.sh", "/data/local/tmp/t.sh"); a = time.time()
    out = sh(f"su {uid} sh /data/local/tmp/t.sh 2>&1", t=40); print(f"RISH {label} {time.time()-a:.1f}s", repr(out[-600:]))
print("RISHLOG"); log(r"Rish|RISH", 60, 200)
sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(15)
for _ in range(5):
    t = [n["t"] for n in ui()]
    print("DIALOG?", t[:12])
    if any("Allow" in x for x in t): tap("Allow all the time", wait=4)
    else: break
shot("sheet"); show()
def driver(tag): print("DRIVER", tag, sh("ps -A -o USER,PID,ETIME,ARGS | grep -i 'driver.Main' | grep -v grep").strip(), "|", sh("cat /data/local/tmp/mesa-driver.log")[-600:])
def finished(): return adb("logcat", "-d", "-s", "mesa").count("assistant: task took")
def why():
    pid = min(sh(f"pidof {P}").split() or [""], key=lambda p: int(p or 0))
    if not pid: print("!! Mesa is gone"); return
    print("=== threads"); print(sh(f"su 0 sh -c 'for t in /proc/{pid}/task/*; do echo $t $(cat $t/comm) $(cat $t/wchan); done'"))
    sh(f"su 0 sh -c 'rm -f /data/anr/*; kill -3 {pid}'"); time.sleep(6); dump = sh("su 0 sh -c 'cat /data/anr/*'")
    keep = [b for b in dump.split("\n\n") if re.search(r"tokio|\"main\"|mesa|Binder|WebView|daemon|JavaBridge", b.split("\n")[0]) and "at " in b]
    print("=== java stacks"); print("\n\n".join(b[:1500] for b in keep)[:30000])
    for c in sh(f"ps -A -o PID,PPID,ARGS | grep ' {pid} com.thamir.mesa'").split("\n"):
        if c.strip(): c = c.split()[0]; print("STUCK", c, sh(f"su 0 sh -c 'cat /proc/{c}/wchan; echo; cat /proc/{c}/syscall; ls /proc/{c}/task; cat /proc/{c}/stack; debuggerd -b {c}'")[:5000])
    print("=== children"); print(sh("ps -A -o USER,PID,PPID,ETIME,ARGS | grep -E 'rish|app_process|mesa|uiautomator' | grep -v grep"))
def front(): sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(3)
def run(tasks, tag, where=(400, 1020)):
    """Types tasks without reading the screen: only one program may do that, and it is Mesa now."""
    for i, task in enumerate(tasks):
        front()
        if i == 0: sh(f"input tap {where[0]} {where[1]}"); time.sleep(2)
        sh("input keyevent 123"); sh("input keyevent " + " ".join(["67"] * 60)); sh("input text '" + task.replace(" ", "%s") + "'"); time.sleep(1); shot(f"{tag}_typed{i}")
        before = finished(); began = time.time(); sh("input keyevent 66"); mid = False
        while time.time() - began < 440 and finished() == before:
            if time.time() - began > 40 and not mid: mid = True; shot(f"{tag}_mid{i}")
            time.sleep(1)
        top = sh("dumpsys activity activities | grep -m1 topResumedActivity").strip()[-60:]
        print("AFTER", repr(task), f"{time.time()-began:.0f}s", "ended" if finished() > before else "STILL RUNNING", "| airplane", sh("settings get global airplane_mode_on").strip(), "| location", sh("settings get secure location_mode").strip(), "|", sh("cmd uimode night").strip(), "|", top)
        driver(tag + str(i)); time.sleep(1); shot(f"{tag}_after{i}")
        if finished() == before: why(); return
def fds(tag):
    open("f.sh", "w").write('''M=$(pidof com.thamir.mesa | tr " " "\\n" | sort -n | head -n1); echo "mesa $M"; ls -l /proc/$M/fd/0 /proc/$M/fd/1 /proc/$M/fd/2
for p in $(ps -A -o PID,PPID | grep " $M$" | while read a b; do echo $a; done); do echo "child $p $(cat /proc/$p/comm) | $(tr '\\0' ' ' < /proc/$p/cmdline | cut -c1-90)"; ls -l /proc/$p/fd/0 /proc/$p/fd/1 /proc/$p/fd/2 | sed 's/.*:..//'
if tr '\\0' ' ' < /proc/$p/cmdline | grep -q '^com.thamir.mesa *$'; then cat /proc/$p/wchan; echo; cat /proc/$p/syscall; debuggerd -b $p | grep -E '#|sysTid' | cut -c1-170 | head -14; fi; done
'''); adb("push", "f.sh", "/data/local/tmp/f.sh"); print("=== fds", tag); print(sh("su 0 sh /data/local/tmp/f.sh 2>&1", t=60)[:9000])
fds("before")
try:
    adb("shell", "sleep 1"); import threading; threading.Timer(9, lambda: fds("while it starts")).start()
    sh("input tap 890 820"); time.sleep(40)
    shot("sz_started"); driver("start")
    print("PACKAGES", sh("pm list packages | grep -iE 'youtube|music|chrome|maps'"))
    run(["open youtube and search for the latest song by michael jackson", "play the latest song by michael jackson", "scroll down", "play smooth criminal", "search for thriller"], "yt")
    for d in range(1):
        sh("su 0 pkill -f driver.Main"); time.sleep(2)
        sh("am start -W -a android.intent.action.VIEW -d 'https://www.youtube.com/results?search_query=latest+song+michael+jackson' com.google.android.youtube"); time.sleep(12); shot("yt_results")
        sh("uiautomator dump /sdcard/u.xml", t=60); x = sh("cat /sdcard/u.xml")
        import re as _r
        for m in _r.findall(r"<node [^>]*>", x):
            g = lambda k: (_r.search(k + r'="([^"]*)"', m) or [0, ""])[1]
            print("NODE", g("class").split(".")[-1], "| t=", g("text")[:90], "| d=", g("content-desc")[:170], "| id=", g("resource-id").split("/")[-1], "| c", g("clickable")[:1], "f", g("focused")[:1], "s", g("scrollable")[:1], g("bounds"))
except Exception as e: print("!! stopped:", repr(e))
print("DRIVER", sh("ps -A -o USER,PID,ARGS | grep -i 'driver.Main' | grep -v grep"), sh("cat /data/local/tmp/mesa-driver.log"))
print("=== anr"); print("\n\n".join(b[:2500] for b in sh("su 0 sh -c 'cat /data/anr/*'").split("\n\n") if b.startswith('"main"'))[:6000])
print("=== deaths"); print("\n".join(l[:300] for l in adb("logcat", "-d", "-b", "events,crash", "-v", "time").splitlines() if re.search(r"am_(kill|proc_died|crash|anr|low)|DEBUG|backtrace|signal|#0|AndroidRuntime", l) and ("mesa" in l or "DEBUG" in l or "AndroidRuntime" in l))[-9000:])
print("=== app log"); log(r"[DIWE]/mesa    \((?!.*(mcp_ops|skill_ops|shell setup|guest|replaying))|E/AndroidRuntime|FATAL|MesaDriver|UiAutomationM|RISH .*arg|ActivityManager.*(ANR|mesa)", 1500, 360)
print("=== engine"); print(open("engine.log").read()[-40000:]); print(open("worker.err").read()[-800:] if os.path.exists("worker.err") else "no worker")
import signal; os.killpg(ENGINE.pid, signal.SIGKILL)
