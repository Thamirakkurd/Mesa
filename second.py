"""The second screen, locked apps and drawings, in the whole Mesa on Android 17."""
exec(open("select.py").read().split('sh("input keyevent 219")')[0].replace("spoken_replies=False", "spoken_replies=False, background_display=True, show_touches=True, locked_apps=['com.google.android.contacts']"))
def where():
    dumpmesa()
    adb("logcat", "-c"); sh(f"su 0 am startservice -n {P}/.MesaService --es lab_where 1"); time.sleep(1)
    out = [l.split("\t") for l in adb("logcat", "-d", "-s", "LAB", "-v", "raw").splitlines()]
    return [(f[1], int(f[2]), int(f[3])) for f in out if len(f) == 4 and f[0] == "AT"]
def dumpmesa():
    open("out/mesa.log", "a").write("".join(l + "\n" for l in adb("logcat", "-d", "-v", "time").splitlines() if "mesa" in l.lower() and "adbd" not in l and "AppsFilter" not in l))
def tapped(label):
    f = [x for x in where() if label.lower() in x[0].lower()]; print("TAP", label, f[:1], flush=True)
    if f: sh(f"input tap {f[0][1]} {f[0][2]}")
    return bool(f)
def film(name, s): return subprocess.Popen(["adb", "shell", f"screenrecord --size 540x1200 --bit-rate 3000000 --time-limit {s} /sdcard/{name}.mp4"])
def fetch(f, name): f.wait(); adb("pull", f"/sdcard/{name}.mp4", f"out/{name}.mp4", t=90)

def crash(): print("CRASH", sh("logcat -d -b crash | tail -30")[-2500:], flush=True)
def boxes(): return [l for l in sh("dumpsys window windows | grep -E 'Window #|mFrame=|frame=' | grep -A1 'Mesa Assistant'").splitlines()][:16]
def drag(x1, y1, x2, y2, ms=260): sh(f"input swipe {x1} {y1} {x2} {y2} {ms}")
sh("cmd deviceidle whitelist +com.thamir.mesa"); sh("echo 'chrome --disable-fre --no-default-browser-check --no-first-run' > /data/local/tmp/chrome-command-line"); sh("am set-debug-app --persistent com.android.chrome")
sh("pm grant com.android.chrome android.permission.POST_NOTIFICATIONS")
def page(): sh("am start -W -a android.intent.action.VIEW -d http://10.0.2.2:5173/words.html -n com.android.chrome/com.google.android.apps.chrome.Main")
# --- the locked apps in Mesa
keep("02_chat"); button("Menu", 2); button("Mesa Assistant", 3); keep("03_sheet"); button("Voice & safety", 2); keep("04_safety"); button("Locked apps", 3); keep("05_locked"); sh("input swipe 540 1800 540 700 300"); time.sleep(2); keep("06_locked2"); crash()
# --- a page of the user, and the second screen beside it
page(); time.sleep(22); keep("10_page"); sh("input keyevent 219"); time.sleep(6); keep("11_open"); f = film("second", 90); adb("logcat", "-c"); say("alpha battery")
for i in range(8): time.sleep(2.2); keep(f"12_{i}")
print("DISPLAYS", sh("dumpsys display | grep -E 'mBaseDisplayInfo|DisplayDeviceInfo\\{' | cut -c1-260")[-1500:]); print("BUTTONS", where(), flush=True); print("STACKS", sh("am stack list | head -30")[:1500])
W2 = [x for x in where() if "second screen" in x[0].lower()]; print("WINDOW", W2, boxes())
if W2:
    x, y = W2[0][1:]; sh(f"input motionevent DOWN {x} {y}"); [sh(f"input motionevent MOVE {x - 90 * k} {y - 60 * k}") for k in range(1, 6)]; sh(f"input motionevent UP {x - 450} {y - 300}"); time.sleep(1); keep("13_moved")
    x, y = ([w for w in where() if "second screen" in w[0].lower()] or [("", x, y)])[0][1:]; drag(x, y, 1070 if x > 540 else 10, y, 160); time.sleep(1.2); keep("14_edge")
    x, y = ([w for w in where() if "second screen" in w[0].lower()] or [("", 1070, y)])[0][1:]; sh(f"input tap {1065 if x > 540 else 15} {y}"); time.sleep(1.2); keep("15_back"); tapped("second screen"); time.sleep(0.12); keep("16_grows"); time.sleep(1.2); keep("17_big"); print("BIG", where())
    tapped("Make small"); time.sleep(1.2); keep("18_small"); tapped("second screen"); time.sleep(1); tapped("Take over"); time.sleep(4); keep("19_taken"); print("STACKS", sh("am stack list | head -30")[:1500], where())
fetch(f, "second"); dumpmesa(); crash()
# --- both write at the same time
say("stop"); time.sleep(2); sh(f"su 0 am startservice -n {P}/.MesaService --es lab_action assistant_stop"); time.sleep(3)
sh("am force-stop com.android.settings"); page(); time.sleep(5); sh("input keyevent 219"); time.sleep(5); say("foxtrot write"); time.sleep(6); keep("20_writes"); sh("am start -W -a android.intent.action.WEB_SEARCH -n com.android.chrome/com.google.android.apps.chrome.Main"); time.sleep(1)
sh("input tap 540 180"); time.sleep(1.5); sh("input text mine"); time.sleep(1); keep("21_both"); time.sleep(6); keep("22_both"); crash(); dumpmesa()

# --- drawings and locks on the phone's own screen
c = sqlite3.connect("db"); settings.update(background_display=False); settings.update(locked_apps=["com.google.android.contacts"]); c.execute("insert or replace into app_meta(key,value) values(?,?)", ("assistant_settings", json.dumps(settings))); c.commit(); c.execute("pragma wal_checkpoint(truncate)"); c.close()
sh(f"am force-stop {P}"); adb("push", "db", "/data/local/tmp/db"); sh(f"su 0 sh -c 'cp /data/local/tmp/db {db}; rm -f {db}-wal {db}-shm; chown {own} {db}; restorecon {db}'"); sh(f"am start -W -n {A}"); time.sleep(14)
sh("am force-stop com.android.settings"); sh("am start -W -a android.settings.SETTINGS"); time.sleep(5); sh("input keyevent 219"); time.sleep(6); f = film("draw", 20); say("bravo draw"); time.sleep(3.2); keep("30_draw"); time.sleep(1); keep("31_draw"); sh("input swipe 540 1700 540 1100 300"); time.sleep(1.5); keep("32_moved"); fetch(f, "draw")
adb("logcat", "-c"); say("charlie contacts"); time.sleep(9); keep("33_locked"); print("SAID", sh("logcat -d | grep -iE 'assistant|locked' | tail -30")[-3500:]); say("delta look"); time.sleep(7); keep("34_locked"); print("ASKED", open("out/serve.log").read()[-2500:]); dumpmesa(); crash()
