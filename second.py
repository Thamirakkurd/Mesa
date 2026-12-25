"""The second screen, locked apps and drawings, in the whole Mesa on Android 17."""
exec(open("select.py").read().split('sh("input keyevent 219")')[0].replace("spoken_replies=False", "spoken_replies=False, background_display=True, show_touches=True, locked_apps=['com.google.android.apps.photos']"))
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
C = "com.google.android.contacts"; ASK = "android.permission.POST_NOTIFICATIONS"
TOLD = set()
def mesaswords():
    dumpmesa(); new = [l for l in open("out/mesa.log").read().splitlines() if re.search(r"driver: |assistant: (task|turn|stopped|started|worker)", l) and l not in TOLD]; TOLD.update(new)
    print("DRIVER", *(l[6:18] + l[l.find("mesa_daemon"):][:200] for l in new[-40:]), sep="\n  ", flush=True)
def second(): return [x for x in where() if "second screen" in x[0].lower()]
sh(f"pm grant {C} {ASK}"); sh(f"pm grant {C} android.permission.READ_CONTACTS"); sh(f"pm grant {C} android.permission.WRITE_CONTACTS")
# --- the locked apps in Mesa
button("Menu", 2); button("Mesa Assistant", 3); keep("03_sheet"); sh("input tap 540 1674"); time.sleep(3); keep("04_safety")
for _ in range(4):
    if button("Locked apps", 3): break
    time.sleep(2)
keep("05_locked"); sh("input swipe 540 1800 540 700 300"); time.sleep(2); keep("06_locked2"); crash()
# --- a page of the user, and the second screen beside it
page(); time.sleep(20); sh("input keyevent 219"); time.sleep(6); keep("11_open"); f = film("second", 100); adb("logcat", "-c"); say("alpha people")
for i in range(9): time.sleep(2); keep(f"12_{i}")
print("BUTTONS", where(), flush=True); print("STACKS", sh("am stack list | grep -E 'taskId|displayId'")[:1500]); mesaswords()
W2 = second(); print("WINDOW", W2, boxes())
if W2:
    x, y = W2[0][1:]; sh(f"input motionevent DOWN {x} {y}"); [sh(f"input motionevent MOVE {x - 90 * k} {y - 60 * k}") for k in range(1, 6)]; sh(f"input motionevent UP {x - 450} {y - 300}"); time.sleep(1.2); keep("13_moved")
    x, y = (second() or [("", x, y)])[0][1:]; drag(x, y, 1070 if x > 540 else 10, y, 160); time.sleep(1.4); keep("14_edge"); print("EDGE", second())
    x, y = (second() or [("", 1070, y)])[0][1:]; sh(f"input tap {1065 if x > 540 else 15} {y}"); time.sleep(1.4); keep("15_back"); tapped("second screen"); time.sleep(0.12); keep("16_grows"); time.sleep(1.4); keep("17_big"); print("BIG", where())
    tapped("Make small"); time.sleep(1.4); keep("18_small"); mesaswords()
fetch(f, "second"); dumpmesa(); crash()
say("golf back"); time.sleep(9); keep("19_closed"); print("CLOSED", second()); mesaswords()
say("alpha people"); time.sleep(14); keep("190_again"); tapped("second screen"); time.sleep(1.4); tapped("Take over"); time.sleep(5); keep("191_taken"); print("STACKS", sh("am stack list | grep -E 'taskId|displayId'")[:1500], where()); mesaswords(); dumpmesa(); crash()
# --- the helper dies while Mesa works there
sh(f"am force-stop {C}"); page(); time.sleep(5); say("hotel people"); time.sleep(7); keep("192_before"); sh("pkill -9 -f com.thamir.mesa.driver.Main"); time.sleep(14); keep("193_after"); print("AFTER", second(), sh("am stack list | grep -E 'taskId|displayId'")[:1500]); mesaswords()
# --- both write at the same time
say("stop"); time.sleep(2); sh(f"su 0 am startservice -n {P}/.MesaService --es lab_action assistant_stop"); time.sleep(3); sh(f"am force-stop {C}")
page(); time.sleep(5); sh("input keyevent 219"); time.sleep(6); f = film("both", 90); say("foxtrot write"); time.sleep(3); sh("input tap 540 201"); began = time.time()
def shown(): return "mInputShown=true" in sh("dumpsys input_method | grep mInputShown")
while not shown() and time.time() - began < 30: time.sleep(1)
print("KEYBOARD after", round(time.time() - began, 1), shown()); time.sleep(1.5); keep("20_writes")
for x, y in [(851, 2021), (843, 1713), (731, 2021), (275, 1713)] * 3: sh(f"input tap {x} {y}"); time.sleep(0.35)
keep("21_both"); print("KEYBOARD", shown()); time.sleep(6); keep("22_both"); print("KEYBOARD", shown())
for x, y in [(851, 2021), (843, 1713), (731, 2021), (275, 1713)]: sh(f"input tap {x} {y}"); time.sleep(0.35)
time.sleep(4); keep("23_both"); print("BOTH", where()); fetch(f, "both"); mesaswords(); crash(); dumpmesa()
# --- drawings and locks on the phone's own screen
sh("input keyevent 4"); c = sqlite3.connect("db"); settings.update(background_display=False); settings.update(locked_apps=[C]); c.execute("insert or replace into app_meta(key,value) values(?,?)", ("assistant_settings", json.dumps(settings))); c.commit(); c.execute("pragma wal_checkpoint(truncate)"); c.close()
sh(f"am force-stop {P}"); adb("push", "db", "/data/local/tmp/db"); sh(f"su 0 sh -c 'cp /data/local/tmp/db {db}; rm -f {db}-wal {db}-shm; chown {own} {db}; restorecon {db}'"); sh(f"am start -W -n {A}"); time.sleep(14)
page(); time.sleep(5); sh("input keyevent 219"); time.sleep(6); f = film("draw", 25); say("bravo draw"); time.sleep(5); keep("30_draw"); time.sleep(2); keep("31_draw"); sh("input swipe 540 1500 540 900 300"); time.sleep(1.5); keep("32_moved"); fetch(f, "draw")
sh(f"am force-stop {C}"); sh(f"pm revoke {C} {ASK}"); sh(f"pm clear-permission-flags {C} {ASK} user-set user-fixed")
adb("logcat", "-c"); say("charlie people"); time.sleep(10); keep("33_locked"); mesaswords(); print("SAID", where()); say("delta look"); time.sleep(8); keep("34_locked"); print("SAID", where())
button("Don’t allow", 2) or sh("input tap 540 1485"); time.sleep(2); say("delta look"); time.sleep(8); keep("35_locked"); print("SAID", where()); mesaswords()
print("ASKED", [l[:1500] for l in open("out/serve.log").read().splitlines()[-4:]]); dumpmesa(); crash()
