"""Goes through the real app and keeps a picture of every page."""
from phone import *
import glob, os
def keep(name):
    for i in range(6):
        raw = adb("exec-out", "screencap", "-p", raw=True)
        try: im = Image.open(io.BytesIO(raw)).convert("RGB"); break
        except Exception:
            print("!! no picture", name, raw[:120], adb("devices").strip().replace("\n", " "), sh("uptime; pidof system_server com.thamir.mesa surfaceflinger").strip(), flush=True); time.sleep(6)
    else: return
    im.resize((540, int(im.height * 540 / im.width))).save(f"out/{name}.jpg", quality=80); print("KEPT", name, flush=True)
apk = glob.glob("apk/*.apk")[0]; print(adb("install", "-r", "-g", apk, t=300))
sh(f"appops set {P} SYSTEM_ALERT_WINDOW allow"); sh("settings put global hide_error_dialogs 1"); adb("root"); time.sleep(3); adb("wait-for-device"); time.sleep(40)
keep("00_home"); print("wallpaper", sh("dumpsys wallpaper | grep -i color | head"))
def film(name, s): return subprocess.Popen(["adb", "shell", f"screenrecord --size 540x1200 --bit-rate 6000000 --time-limit {s} /sdcard/{name}.mp4"])
f = film("start", 25)
sh(f"am start -W -n {P}/.MainActivity"); 
for i in range(5): time.sleep(2.2); keep(f"01_start{i}")
for _ in range(4):
    t = [n["t"] for n in ui()]
    if any(x in ("Allow", "While using the app") for x in t): tap("Allow", wait=2)
    else: break
f.wait(); adb("pull", "/sdcard/start.mp4", "out/")
show(); keep("02_first")
def trouble(): log(r"FATAL|Fatal signal|AndroidRuntime|lowmemorykiller|SurfaceFlinger.*(abort|F )|am_crash|has died|Zygote", 40, 260)
def go(label, name, wait=2.5, **k):
    ok = tap(label, wait=wait, **k); keep(name); return ok
f = film("tabs", 40)
go("Files", "03_files"); go("Terminal", "04_terminal", wait=9); keep("04b_terminal"); trouble(); go("Menu", "05_menu"); go("Mesa Assistant", "06_assistant", wait=4); show()
sh("input keyevent 4"); time.sleep(2); keep("07_back")
go("Settings", "08_settings"); go("Appearance", "09_appearance"); show()
go("Light", "10_light", exact=True); go("River", "11_river"); sh("input keyevent 4"); time.sleep(1.5); sh("input keyevent 4"); time.sleep(1.5); keep("12_menu_light")
f.wait(); adb("pull", "/sdcard/tabs.mp4", "out/")
go("Chat", "13_chat_light", last=True)
n = [x for x in nodes() if x["c"] == "EditText"]; print("EDIT", n[:2])
if n: sh(f"input tap {n[-1]['x']} {n[-1]['y']}"); time.sleep(3); keep("14_keyboard"); sh("input text 'Hello'"); time.sleep(1.5); keep("15_typed"); sh("input keyevent 4"); time.sleep(2); keep("16_down")
trouble()
go("Menu", "17_menu", last=True); go("Settings", "18_s"); go("Appearance", "19_a"); go("System", "20_system", exact=True); go("Phone", "21_phone", exact=True)
sh("cmd uimode night yes"); time.sleep(4); keep("22_system_night"); sh("cmd uimode night no"); time.sleep(4); keep("23_system_day")
print(sh(f"dumpsys gfxinfo {P} | head -30"))
log(r"MesaLook|AndroidRuntime|FATAL|chromium.*(ERROR|Uncaught)|AssistantDock", 60, 300)
