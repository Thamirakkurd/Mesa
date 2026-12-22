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
print("start", sh(f"ls {base}/lib/*; su 2000 {base}/lib/x86_64/libshizuku.so")[-900:])
time.sleep(6); print("server", sh("ps -A | grep -i shizuku"))
sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(15)
for _ in range(5):
    t = [n["t"] for n in ui()]
    print("DIALOG?", t[:12])
    if any("Allow" in x for x in t): tap("Allow all the time", wait=4)
    else: break
shot("sheet"); show()
def finished(): return adb("logcat", "-d", "-s", "mesa").count("assistant: task took")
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
if any(n["t"] == "Start" for n in ui()): tap("Start", exact=True, wait=40)
shot("sz_started")
run(["open the clock app", "turn on airplane mode", "turn off airplane mode", "open settings and turn on dark theme", "open clock and go to the timer", "turn off location", "go to the home screen"], "sz")
print("DRIVER", sh("ps -A -o USER,PID,ARGS | grep -i 'driver.Main' | grep -v grep"))
# Phase 2: work on a display of its own
sh(f"am force-stop {P}"); time.sleep(2)
settings["background_display"] = True
open("set.sql", "w").write(f"INSERT OR REPLACE INTO app_meta(key,value) VALUES('assistant_settings','{json.dumps(settings)}');\n")
adb("push", "set.sql", "/data/local/tmp/set.sql"); sh(f"sqlite3 {FILES}/mesa.db < /data/local/tmp/set.sql; chown {own} {FILES}/mesa.db*")
sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(15)
if any(n["t"] == "Start" for n in ui()): tap("Start", exact=True, wait=40)
shot("bg_started")
run(["open the clock app"], "bg")
print("DISPLAYS", sh("dumpsys display | grep -E 'mDisplayId|uniqueId' | head -12")); print("STACKS", sh("am stack list")[:1500])
sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(3); shot("bg_sheet"); sh("pkill -f driver.Main"); show(); tap("Take over", wait=6); shot("bg_taken"); show(); print("STACKS", sh("am stack list")[:900])
print("=== app log"); log(r"[IWE]/mesa    \(|AndroidRuntime: |FATAL EXC|MesaDriver", 200, 330)
print("=== engine"); print(open("engine.log").read()[-40000:]); print(open("worker.err").read()[-800:] if os.path.exists("worker.err") else "no worker")
import signal; os.killpg(ENGINE.pid, signal.SIGKILL)
