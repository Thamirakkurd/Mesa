from phone import *
import json, os, subprocess, sys
FILES = f"/data/data/{P}/files"; MODELS = f"{FILES}/rootfs/root/.mesa/models"; MODEL = open("model_url").read().strip().split("/")[-1]
ENGINE = subprocess.Popen([sys.executable, "engine.py", "model.gguf"], stdout=subprocess.DEVNULL, stderr=open("engine.err", "w"), stdin=subprocess.DEVNULL, start_new_session=True)
adb("root"); time.sleep(3); adb("wait-for-device"); sh("settings put global hide_error_dialogs 1"); time.sleep(75)
print(adb("install", "-g", *__import__("glob").glob("apk/*.apk"), t=180)); adb("logcat", "-G", "16M"); adb("logcat", "-c")
sh(f"am start -W -n {P}/.MainActivity")
for _ in range(40):
    time.sleep(3)
    if "ls" in sh(f"ls {FILES}/ubuntu/usr/bin/ls 2>/dev/null"): break
time.sleep(6); print("ubuntu", sh(f"ls -d {FILES}/ubuntu {FILES}/rootfs").split())
sh(f"am force-stop {P}"); time.sleep(1)
sh(f"appops set {P} SYSTEM_ALERT_WINDOW allow")
own = sh(f"stat -c %u:%g {FILES}/mesa.db").strip()
settings = dict(mode="Act", backend="Planner", live_model="", capture_source="Shizuku", spoken_replies=False, confirmations=True, disclosure_accepted=True,
                disclosed_providers=["local", "mesa", "local-gguf"], provider_id="local-gguf", model_id=MODEL)
local = {"model": MODEL}
open("set.sql", "w").write(f"INSERT OR REPLACE INTO app_meta(key,value) VALUES('assistant_settings','{json.dumps(settings)}');\nINSERT OR REPLACE INTO app_meta(key,value) VALUES('local_llm_settings','{json.dumps(local)}');\nSELECT key,substr(value,1,80) FROM app_meta;\n")
adb("push", "set.sql", "/data/local/tmp/set.sql"); print(sh(f"sqlite3 {FILES}/mesa.db < /data/local/tmp/set.sql; chown {own} {FILES}/mesa.db*; ls -laZ {FILES}/mesa.db"))
open("stub.gguf", "wb").write(b"GGUF" + b"\0" * 4096); adb("push", "stub.gguf", "/data/local/tmp/stub.gguf")
for tree in ("ubuntu", "rootfs"):
    d = f"{FILES}/{tree}/root/.mesa"
    print(sh(f"mkdir -p {d}/models; cp /data/local/tmp/stub.gguf {d}/models/{MODEL}; chown -R {own} {d}; restorecon -R {d} {FILES}/mesa.db; ls -la {d}/models"))
lib = sh(f"ls -d /data/app/*/{P}*/lib/arm64").strip()
open("bridge", "w").write("#!/system/bin/sh\n/system/bin/toybox nc -z 127.0.0.1 9000 2>/dev/null && exec /system/bin/toybox nc 127.0.0.1 9000\nexec /system/bin/toybox nc 10.0.2.2 9000\n"); adb("push", "bridge", "/data/local/tmp/bridge")
print("reverse", adb("reverse", "tcp:9000", "tcp:9000"))
print(sh(f"cat /data/local/tmp/bridge > {lib}/libmesa_compute.so; ls -laZ {lib}/libmesa_compute.so"))
sh(f"settings put secure enabled_accessibility_services {P}/{P}.MesaAccessibilityService; settings put secure accessibility_enabled 1"); time.sleep(3)
sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(12); shot("sheet"); show()
print("EVENTS", adb("logcat", "-d", "-b", "events", "-v", "brief")[-0:] and "\n".join(l[:200] for l in adb("logcat", "-d", "-b", "events").splitlines() if "mesa" in l and re.search("am_|wm_", l))[-3500:])
def sheet():
    for _ in range(4):
        if any("responding" in n["t"] for n in ui()): tap("Wait", exact=True, wait=3)
        if any(n["t"] in ("Start", "Stop") for n in ui()): return True
        sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(3)
    print("!! the sheet does not open"); show(); shot("nosheet"); return False
if sheet():
    tap("Start", exact=True, wait=70); shot("started"); show()
def finished(): return adb("logcat", "-d", "-s", "mesa").count("assistant: task took")
TASKS = ["open the clock app", "open clock and go to the timer", "turn on airplane mode", "open settings and turn on dark theme", "open settings and show me the android version",
         "open contacts and create a contact named Omar", "how many contacts do i have", "open example.com", "/key home"]
for i, task in enumerate(TASKS):
    if not sheet(): break
    box = [n for n in nodes() if n["c"] == "EditText"]
    if not box: show(); shot(f"nobox{i}"); continue
    b = box[-1]; sh(f"input tap {b['x']} {b['y']}"); time.sleep(1.5); sh("input keyevent 123"); sh("input keyevent " + " ".join(["67"] * 60)); sh("input text '" + task.replace(" ", "%s") + "'"); time.sleep(1); shot(f"typed{i}")
    before = finished(); began = time.time(); last = ''
    sh("input keyevent 66")
    mid = False
    while time.time() - began < 110 and finished() == before:
        if time.time() - began > 40 and not mid: mid = True; shot(f"mid{i}")
        time.sleep(1.5); top = sh("dumpsys activity activities | grep -m1 topResumedActivity").strip(); print(f"  {time.time()-began:.0f}s {top[-60:]}") if top != last else None; last = top
    print("AFTER", repr(task), f"{time.time()-began:.0f}s", "ended" if finished() > before else "STILL RUNNING", "| airplane", sh("settings get global airplane_mode_on").strip(), "| night", sh("cmd uimode night").strip())
    time.sleep(1); shot(f"after{i}"); show(26)
print("STACKS", sh("am stack list")[:1200])
sh(f"am start -W -n {P}/.MainActivity --ez mesa.openAssistant true"); time.sleep(3); shot("end"); show()
print("=== app log"); log(r"[IWE]/mesa    \(|MesaA11y|AndroidRuntime: |FATAL EXC", 160, 330)
print("=== engine"); print(open("engine.log").read()[-40000:]); print(open("worker.err").read()[-1500:] if os.path.exists("worker.err") else "no worker")
print(open("engine.err").read()[-800:]); import signal; os.killpg(ENGINE.pid, signal.SIGKILL)
