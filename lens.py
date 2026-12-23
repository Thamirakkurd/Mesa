"""Mesa as the phone's assistant: power button, translation on the page, marking words, questions."""
from phone import *
import glob, json, os, re, sys, zipfile
V = os.environ["V"]; FILES = f"/data/data/{P}/files"
def keep(name):
    raw = adb("exec-out", "screencap", "-p", raw=True)
    try: im = Image.open(io.BytesIO(raw)).convert("RGB")
    except Exception: print("!! no picture", name); return
    im.resize((600, int(im.height * 600 / im.width))).save(f"out/{name}.jpg", quality=84); print("KEPT", name, flush=True)
def film(name, s): return subprocess.Popen(["adb", "shell", f"screenrecord --size 540x1200 --bit-rate 5000000 --time-limit {s} /sdcard/{name}.mp4"])
def look_where():
    """Every button of Mesa's own windows, as the app itself knows them."""
    adb("logcat", "-c"); sh(f"su 0 am startservice -n {P}/.MesaService --es lab_where 1"); time.sleep(0.5)
    out = []
    for l in adb("logcat", "-d", "-s", "LAB", "-v", "raw").splitlines():
        f = l.split("\t")
        if len(f) == 4 and f[0] == "AT": out.append((f[1], int(f[2]), int(f[3])))
    return out
def where():
    """The same, once nothing moves any more. This emulator draws slowly."""
    a = look_where()
    for _ in range(5):
        b = look_where()
        if a == b and a: return a
        a = b
    return a
def press(label, wait=1.2):
    at = where()
    if label in ("Translate", "Select", "Summarise") and not any(x[0] == label for x in at): sh("input keyevent 219"); time.sleep(2.5); at = look_where()
    f = [x for x in at if label.lower() == x[0].lower()] or [x for x in at if label.lower() in x[0].lower()]
    if not f: print("!! no button", label, [x[0] for x in at][:30], flush=True); keep("missing_" + re.sub(r"\W", "", label)); return False
    sh(f"input tap {f[0][1]} {f[0][2]}"); print("PRESSED", f[0], flush=True); time.sleep(wait); return True
def say(text): sh(f"su 0 am startservice -n {P}/.MesaService --es lab_task '{text}'")
adb("root"); time.sleep(3); adb("wait-for-device"); sh("settings put global hide_error_dialogs 1"); time.sleep(60)
print(adb("install", "-g", *glob.glob("apk/*.apk"), t=240)); adb("logcat", "-G", "16M")
print("role before", sh("cmd role get-role-holders android.app.role.ASSISTANT"))
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(20); keep("00_app")
sh(f"am force-stop {P}"); time.sleep(1); sh(f"appops set {P} SYSTEM_ALERT_WINDOW allow")
own = sh(f"stat -c %u:%g {FILES}/mesa.db").strip()
settings = dict(mode="Act", backend="Planner", live_model="", capture_source="Shizuku", spoken_replies=False, confirmations=True, disclosure_accepted=True,
    disclosed_providers=["local"] if V == "role" else ["local", "custom"], provider_id="custom", model_id="fake-1", words_provider="custom" if V == "role" else "", words_model="fake-1")
if V == "role": settings["disclosed_providers"] = ["local", "mesa"]; settings.update(provider_id="local-gguf", model_id="x.gguf")
open("set.sql", "w").write(f"INSERT OR REPLACE INTO app_meta(key,value) VALUES('assistant_settings','{json.dumps(settings)}');\n.schema provider_configs\nSELECT name FROM sqlite_master WHERE type='table';\n")
adb("push", "set.sql", "/data/local/tmp/set.sql"); print(sh(f"sqlite3 {FILES}/mesa.db < /data/local/tmp/set.sql"))
exec(open("provider.py").read())
sh(f"chown {own} {FILES}/mesa.db*; restorecon {FILES}/mesa.db*")
if V == "a11y": sh(f"settings put secure enabled_accessibility_services {P}/{P}.MesaAccessibilityService; settings put secure accessibility_enabled 1")
else: exec(open("shizuku.py").read())
print("make assistant", sh(f"cmd role add-role-holder --user 0 android.app.role.ASSISTANT {P}"), sh("cmd role get-role-holders android.app.role.ASSISTANT"), sh("settings get secure voice_interaction_service; settings get secure assistant; settings get secure voice_recognition_service"))
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(8); 
if tap("Menu", wait=2, last=True) and tap("Mesa Assistant", wait=3): keep("01_sheet"); sh("input swipe 540 1900 540 700 300"); time.sleep(1.5); keep("01b_sheet"); show()
sh('echo "chrome --disable-fre --no-first-run --no-default-browser-check" > /data/local/tmp/chrome-command-line'); sh("am set-debug-app --persistent com.android.chrome"); sh("pm grant com.android.chrome android.permission.POST_NOTIFICATIONS")
sh("am start -W -a android.intent.action.VIEW -d http://10.0.2.2:9100/news com.android.chrome"); time.sleep(12); keep("02_page")
print("mesa", sh(f"pidof {P}"), "service", sh("dumpsys voiceinteraction | head -40"))
exec(open("tour.py").read())
print("=== app"); log(r"[WE]/(mesa|Mesa|Lens|Clear|Dock|Assistant)|AndroidRuntime|FATAL|untrusted|obscur|VoiceInteraction.*(E|W)/|LAB", 200, 300)
for f in glob.glob("*.mp4"): os.rename(f, "out/" + f)
