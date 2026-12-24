"""Draft UI with live apps and a website, in the whole Mesa on Android 16."""
from phone import *
import glob, json, os, re, sqlite3, subprocess, sys, zipfile
T0 = time.time(); A = f"{P}/.MainActivity"; FILES = f"/data/data/{P}/files"
def host_shot():
    """The emulator's own picture, for when Android's program for that fails."""
    for f in glob.glob("shots/*"): os.remove(f)
    os.makedirs("shots", exist_ok=True); adb("emu", "screenrecord", "screenshot", os.path.abspath("shots")); time.sleep(1)
    f = glob.glob("shots/*.png"); return open(f[0], "rb").read() if f else b""
def keep(name):
    for i in range(4):
        raw = host_shot() if i > 1 else adb("exec-out", "screencap", "-p", raw=True)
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
    sh(f"mkdir -p {r}/app/src/main/kotlin {w}"); now = int(time.time() * 1000) + 86400000 * 30
    files = {"settings.gradle": f"rootProject.name = '{name}'\ninclude ':app'", "gradlew": "#!/bin/sh", "app/build.gradle": f"plugins {{ id 'com.android.application' }}\nandroid {{ namespace '{id}'\ncompileSdk 36\ndefaultConfig {{ applicationId '{id}'\nminSdk 24\ntargetSdk 36 }} }}", "app/src/main/AndroidManifest.xml": f'<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application android:label="{name}"><activity android:name=".Main" android:exported="true"><intent-filter><action android:name="android.intent.action.MAIN"/><category android:name="android.intent.category.LAUNCHER"/></intent-filter></activity></application></manifest>', "app/src/main/kotlin/Page.kt": 'fun Page() {\n    Text("Receive")\n    Text("Settings")\n}'}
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
D = 2.625
def tap(x, y, wait=2, what=""): print(f"[{int(time.time() - T0)} s] tap {what}", flush=True); sh(f"input tap {int(x * D)} {int(y * D)}"); time.sleep(wait)
def press(x, y, wait=2, what=""):
    """As long as a finger does it. `input tap` is up again before Android has moved the focus."""
    print(f"[{int(time.time() - T0)} s] press {what}", flush=True); x, y = int(x * D), int(y * D); sh(f"input swipe {x} {y} {x} {y} 180"); time.sleep(wait)
CLOSE, NAME, PAGES, CODE, BOX, AGAIN = (42, 83), (151, 83), (326, 83), (372, 83), (180, 848), (206, 556)
def is_live(): return "mesa-live" in sh("dumpsys display")
def wait_live(name):
    """This emulator is slow, and the helper may need several tries. A phone needs a second."""
    for i in range(12):
        time.sleep(9)
        if is_live(): time.sleep(9); print("  live after", i, flush=True); return
        if i % 3 == 2: keep(f"{name}_try{i}"); tap(206, 494, 2, "Try again")
    print("!! it never came", sh("logcat -d -v brief | grep -iE 'mesa|shizuku|rish|FATAL|AndroidRuntime' | tail -40")[-5000:])
# While the helper is there, uiautomator cannot look: from here on it goes by places.
adb("logcat", "-c"); button("Draft UI", .6); keep("02_opening"); wait_live("03"); keep("03_live")
note("displays", "dumpsys display | grep -E 'mesa-live' | head -2 | cut -c1-300"); note("activities", "dumpsys activity activities | grep -E 'Display #|ResumedActivity' | head -8")
tap(206, 760, 4, "second tab"); keep("04_tab_send"); tap(330, 760, 4, "third tab"); keep("05_tab_settings")
sh(f"input swipe {int(206 * D)} {int(600 * D)} {int(206 * D)} {int(300 * D)} 300"); time.sleep(2); keep("06_scrolled")
tap(*NAME, 1.5, "menu"); keep("07_menu"); tap(300, 700, 2, "beside the menu"); keep("08_menu_closed")
tap(*PAGES, 1.5, "all pages"); keep("09_pages_begin"); time.sleep(90); keep("09_pages_half"); time.sleep(165); keep("10_pages")
tap(205, 565, 14, "a page"); keep("11_page_opened"); note("top", "dumpsys activity activities | grep -E 'topResumed' | head -4")
tap(*CODE, 5, "code"); keep("12_code"); tap(*CODE, 1.5, "code")
tap(*BOX, 3, "Mesa's text box"); sh("input text 'Make%sit'"); time.sleep(2); keep("13_typed_in_mesa"); note("ime", "dumpsys input_method | grep -E 'mCurTokenDisplayId|mInputShown|mCurFocusedWindow=' | head -4"); sh("input keyevent 4"); time.sleep(2); keep("13b_keyboard_gone"); time.sleep(4); keep("13c_keyboard_gone")
sh("input keyevent 4"); time.sleep(2); keep("14_back_1"); time.sleep(4); keep("15_back_2")
def clear():
    """Keep Android's own log of the part that is over."""
    global part; part += 1
    lines = [x[:260] for x in adb("logcat", "-d", "-v", "time", t=90).splitlines() if re.search(r"mesa|Mesa|AndroidRuntime|localsend|seal|FATAL|DEBUG|ActivityTaskManager|ActivityManager|WindowManager|BackNav|shizuku|InputMethod", x)]
    open(f"out/log_{part}.txt", "w").write("\n".join(lines[-9000:])); sh("logcat -c")
part = 0
def said(n=40): print("LOG", sh(f"logcat -d -v brief | grep -E '/(mesa|Mesa)[-a-zA-Z]*|FATAL|AndroidRuntime' | grep -v 'health' | tail -{n}")[-6000:], flush=True)
said()
sh(f"am force-stop {P}"); choose("seal"); clear(); sh(f"am start -W -n {A}"); time.sleep(14); tap((674 + 800) / 2 / D, 217 / D, 1, "Draft UI"); wait_live("20"); keep("20_seal"); press(194, 678, 3, "Close of the guide"); keep("20_seal_b")
press(206, 329, 5, "Seal's text box"); keep("21_seal_typing"); note("ime", "dumpsys input_method | grep -E 'mCurTokenDisplayId|mInputShown' | head -4; dumpsys window displays | grep -E 'mCurrentFocus|mTopFocused|mFocusedApp' | head"); sh("input text 'hello'"); time.sleep(3); keep("22_seal_typed"); sh("input keyevent 4"); time.sleep(3); keep("23_seal_keyboard_gone")
tap(*NAME, 1.5, "menu"); keep("24_menu"); tap(154, 289, 4, "Stop the app"); keep("24_stopped"); print("display", is_live()); tap(206, 481, 16, "Start"); keep("25_started"); print("display", is_live())
sh("input keyevent 3"); time.sleep(8); keep("26_home"); sh(f"am start -W -n {A}"); time.sleep(5); keep("26_from_home")
note("crash", "am crash $(pidof com.junkfood.seal)"); time.sleep(14); keep("27_crashed"); tap(206, 451, 14, "Try again"); keep("27_again")
sh("input keyevent 223"); time.sleep(9); sh("input keyevent 224"); time.sleep(1); sh("wm dismiss-keyguard"); time.sleep(5); keep("27b_after_sleep")
tap(206, 500, 2, "the app"); sh("input keyevent 4"); time.sleep(1); keep("28_left_1"); time.sleep(4); keep("28_left_2"); print("display", is_live())
said(); sh(f"am force-stop {P}"); time.sleep(5); clear(); sh(f"am start -W -n {A}"); time.sleep(12)
f = []
for _ in range(6):
    f = f or [n for n in nodes() if "127.0.0.1:5173" in n["t"]]; f or time.sleep(4)
print("link", f[:3]); f and (sh(f"input tap {f[-1]['x']} {f[-1]['y']}"), time.sleep(8)); keep("30_site"); show()
tap(100, 330, 3, "button of the site"); keep("31_site_tap"); tap(150, 620, 4, "box of the site"); sh("input text 'hello'"); time.sleep(3); keep("31b_site_typed"); sh("input keyevent 4"); time.sleep(2)
tap(*PAGES, 14, "all pages"); keep("32_site_pages"); show(); tap(369, 109, 2, "close"); tap(205, 320, 2); keep("32b")
button(", website", 1.5); keep("33_site_menu"); sh("input keyevent 4"); time.sleep(1); sh("input keyevent 4"); time.sleep(3); keep("34_site_back"); sh("input keyevent 4"); time.sleep(2); keep("35_site_back"); show(); said(60)
