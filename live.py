"""Draft UI with live apps and a website, in the whole Mesa on Android 16."""
from phone import *
import glob, json, os, re, sqlite3, subprocess, sys, zipfile
T0 = time.time(); A = f"{P}/.MainActivity"; FILES = f"/data/data/{P}/files"
def keep(name):
    for i in range(4):
        raw = adb("exec-out", "screencap", "-p", raw=True)
        try: im = Image.open(io.BytesIO(raw)).convert("RGB"); break
        except Exception: time.sleep(3)
    else: print("!! no picture", name, flush=True); return
    im.resize((540, int(im.height * 540 / im.width))).save(f"out/{name}.jpg", quality=82); print("KEPT", name, flush=True)
def at(fx, fy): x, y = int(W * fx), int(H * fy); sh(f"input tap {x} {y}")
def button(title, wait=2):
    print(f"[{int(time.time() - T0)} s]", end=" ")
    f = [n for n in ui() if n["t"].lower() == title.lower()] or [n for n in ui() if title.lower() in n["t"].lower()]
    if not f: print("!! no button", title, [n["t"][:30] for n in ui()][:40], flush=True); return False
    n = f[-1]; print("BUTTON", title, n["b"], flush=True); sh(f"input tap {n['x']} {n['y']}"); time.sleep(wait); return True
def note(what, cmd): print(what, sh(cmd).strip()[:1500], flush=True)
adb("root"); time.sleep(3); adb("wait-for-device"); sh("settings put global hide_error_dialogs 1; settings put system screen_off_timeout 1800000; settings put secure show_ime_with_hard_keyboard 1"); time.sleep(40)
for apk in glob.glob("apps/*.apk"): print(os.path.basename(apk), adb("install", "-r", "-g", apk, t=300).strip()[-60:])
print(adb("install", "-r", "-g", glob.glob("apk/*.apk")[0], t=300).strip()[-80:]); adb("logcat", "-G", "16M"); adb("reverse", "tcp:5173", "tcp:5173"); adb("reverse", "tcp:9100", "tcp:5173")
W, H = map(int, re.findall(r"\d+", sh("wm size"))[:2]); print("screen", W, H)
sh(f"am start -W -n {A}"); time.sleep(40); keep("00_first"); sh(f"am force-stop {P}"); time.sleep(2)
own = sh(f"stat -c %u:%g {FILES}/mesa.db").strip(); print("own", own); db = f"{FILES}/mesa.db"
apps = {"star": ("LocalSend", "org.localsend.localsend_app"), "seal": ("Seal", "com.junkfood.seal")}
for folder, (name, id) in apps.items():
    r = f"{FILES}/workspace/{folder}"; w = f"{FILES}/ubuntu/opt/mesa-android/work/{folder}"
    sh(f"mkdir -p {r}/app/src/main {w}"); now = int(time.time() * 1000) + 86400000 * 30
    files = {"settings.gradle": f"rootProject.name = '{name}'\ninclude ':app'", "gradlew": "#!/bin/sh", "app/build.gradle": f"plugins {{ id 'com.android.application' }}\nandroid {{ namespace '{id}'\ncompileSdk 36\ndefaultConfig {{ applicationId '{id}'\nminSdk 24\ntargetSdk 36 }} }}", "app/src/main/AndroidManifest.xml": f'<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application android:label="{name}"><activity android:name=".Main" android:exported="true"><intent-filter><action android:name="android.intent.action.MAIN"/><category android:name="android.intent.category.LAUNCHER"/></intent-filter></activity></application></manifest>', "app/src/main/Page.kt": 'fun Page() {\n    Text("Receive")\n    Text("Settings")\n}'}
    for path, text in files.items():
        open("f", "w").write(text); adb("push", "f", "/data/local/tmp/f"); sh(f"cp /data/local/tmp/f {r}/{path}")
    open("f", "w").write(f"{id}\n{now}"); adb("push", "f", "/data/local/tmp/f"); sh(f"cp /data/local/tmp/f {w}/installed; echo 1 > {w}/minutes")
sh(f"chown -R {own} {FILES}/workspace {FILES}/ubuntu; restorecon -R {FILES}/workspace {FILES}/ubuntu", t=200)
for s in ("", "-wal", "-shm"): adb("pull", db + s, "db" + s)
c = sqlite3.connect("db"); now = int(time.time() * 1000)
def put(table, need):
    info = list(c.execute(f"pragma table_info({table})")); row = [(r[1], need.get(r[1], "" if "TEXT" in r[2].upper() else 0)) for r in info if r[1] in need or (r[3] and r[4] is None)]
    c.execute(f"insert or replace into {table}({','.join(n for n, _ in row)}) values({','.join('?' * len(row))})", [x for _, x in row])
for folder, (name, id) in apps.items():
    put("projects", dict(id="proj_" + folder, name=name, root_path=folder, default_branch="main", created_at=now, last_opened_at=now))
    put("sessions", dict(id="ses_" + folder, title="My " + name, provider_id="custom", model_id="m", thinking_level="off", created_at_ms=now, updated_at_ms=now, project_id="proj_" + folder))
    for i, (role, text) in enumerate((("user", "Start the server"), ("assistant", "It runs now: http://127.0.0.1:5173/ is ready."))): put("messages", dict(id=f"w_{folder}_{i}", session_id="ses_" + folder, role=role, content=text, status="complete", created_at_ms=now + i))
def choose(folder):
    global c
    c = sqlite3.connect("db")
    for k, v in (("active_session_id", "ses_" + folder), ("active_project_id", "proj_" + folder)): c.execute("insert or replace into app_meta(key,value) values(?,?)", (k, v))
    c.commit(); c.execute("pragma wal_checkpoint(truncate)"); c.close(); adb("push", "db", "/data/local/tmp/db"); sh(f"su 0 sh -c 'cp /data/local/tmp/db {db}; rm -f {db}-wal {db}-shm; chown {own} {db}; restorecon {db}'")
c.commit(); choose("star")
exec(open("shizuku.py").read())
sh("settings put global hide_error_dialogs 1"); adb("reverse", "tcp:5173", "tcp:5173"); adb("reverse", "tcp:9100", "tcp:5173")
sh(f"am force-stop {P}"); sh(f"am start -W -n {A}"); time.sleep(14); keep("01_chat"); print("UI", [n["t"][:40] for n in ui()][:30])
sh("logcat -c"); button("Draft UI", .6); keep("02_opening"); time.sleep(12); keep("03_live"); show()
note("displays", "dumpsys display | grep -E 'mesa-live' | head -3"); note("activities", "dumpsys activity activities | grep -E 'Display #|ResumedActivity' | head -8")
at(.5, .80); time.sleep(3); keep("04_tab_send"); at(.8, .80); time.sleep(3); keep("05_tab_settings")
sh(f"input swipe {W//2} {int(H*.65)} {W//2} {int(H*.3)} 300"); time.sleep(2); keep("06_scrolled")
button("Choose what you see", 1.5); keep("07_menu"); at(.8, .6); time.sleep(1.5); keep("08_menu_closed")
button("All pages", 1); keep("09_pages_begin")
for i in range(14):
    time.sleep(10); t = [n["t"] for n in ui()]
    if any("has gone through" in x for x in t): break
keep("10_pages"); print("PAGES", [x[:30] for x in t][:40]); f = [n for n in nodes() if n["t"].startswith("Settings")]; print(f[:2])
if f: sh(f"input tap {f[0]['x']} {f[0]['y'] - 150}"); time.sleep(12); keep("11_page_opened")
button("Show the code", 4); keep("12_code"); button("Show the code", 1)
b = [n for n in nodes() if n["c"] == "EditText"]; print("box", b[-1:] )
if b: sh(f"input tap {b[-1]['x']} {b[-1]['y']}"); time.sleep(3); sh("input text 'Make%sit'"); time.sleep(2); keep("13_typed_in_mesa"); sh("input keyevent 4"); time.sleep(2)
sh("input keyevent 4"); time.sleep(3); keep("14_back_1"); sh("input keyevent 4"); time.sleep(3); keep("15_back_2"); show()
print("LOG", sh("logcat -d -v brief | grep -E '/(mesa|Mesa)[-a-zA-Z]*|FATAL|AndroidRuntime' | tail -40")[-5000:])
sh(f"am force-stop {P}"); choose("seal"); sh("logcat -c"); sh(f"am start -W -n {A}"); time.sleep(14); button("Draft UI", 16); keep("20_seal")
at(.5, .28); time.sleep(4); keep("21_seal_typing"); sh("input text 'hello'"); time.sleep(3); keep("22_seal_typed"); sh("input keyevent 4"); time.sleep(3); keep("23_seal_keyboard_gone")
button("Choose what you see", 1.5); button("Stop the app", 3); keep("24_stopped"); button("Start", 12); keep("25_started")
sh("input keyevent 3"); time.sleep(4); sh(f"am start -W -n {A}"); time.sleep(4); keep("26_from_home")
note("crash", "am crash com.junkfood.seal"); time.sleep(8); keep("27_crashed"); show()
button("Close", 3); keep("28_closed"); note("left", "dumpsys display | grep -c mesa-live")
f = [n for n in nodes() if "127.0.0.1:5173" in n["t"]]; print("link", f[:2]); button("127.0.0.1:5173", 8); keep("30_site"); show()
at(.5, .28); time.sleep(3); keep("31_site_tap"); button("All pages", 14); keep("32_site_pages"); show(); button("Close", 2)
button("Choose what you see", 1.5); keep("33_site_menu"); sh("input keyevent 4"); time.sleep(1); sh("input keyevent 4"); time.sleep(3); keep("34_site_back"); show()
print("LOG", sh("logcat -d -v brief | grep -E '/(mesa|Mesa)[-a-zA-Z]*|FATAL|AndroidRuntime' | tail -60")[-7000:])
