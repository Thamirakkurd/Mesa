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
# --- a project with models, pictures and sounds, and an answer that shows a model
sh(f"am force-stop {P}"); time.sleep(1); r = f"{FILES}/workspace/game"; adb("push", "things", "/data/local/tmp/game", t=90)
sh(f"su 0 sh -c 'mkdir -p {FILES}/workspace; rm -rf {r}; cp -R /data/local/tmp/game {r}; chown -R {own} {FILES}/workspace; restorecon -R {FILES}/workspace'"); print(sh(f"su 0 ls -la {r}/models"))
for s in ("", "-wal", "-shm"): adb("pull", db + s, "db" + s)
c = sqlite3.connect("db"); now = int(time.time() * 1000)
put("projects", dict(id="proj_game", name="Game", root_path="game", default_branch="main", created_at=now, last_opened_at=now))
put("sessions", dict(id="ses_game", title="My game", provider_id="custom", model_id="m", thinking_level="off", created_at_ms=now, updated_at_ms=now, project_id="proj_game"))
for i, (role, text) in enumerate((("user", "Make a smith for my game"), ("assistant", "The smith is done. He has six movements, and the hammer is in his hand:\n\n[smith](models/smith.glb)\n\nTurn him to look at his back."))): put("messages", dict(id=f"g_{i}", session_id="ses_game", role=role, content=text, status="complete", created_at_ms=now + i))
for k, v in (("active_session_id", "ses_game"), ("active_project_id", "proj_game")): c.execute("insert or replace into app_meta(key,value) values(?,?)", (k, v))
c.commit(); c.execute("pragma wal_checkpoint(truncate)"); c.close(); adb("push", "db", "/data/local/tmp/db"); sh(f"su 0 sh -c 'cp /data/local/tmp/db {db}; rm -f {db}-wal {db}-shm; chown {own} {db}; restorecon {db}'")
adb("logcat", "-c"); sh(f"am start -W -n {A}"); time.sleep(25); keep("40_chat"); print("UI", [n["t"][:40] for n in ui()][:30])
if button("smith", 12): keep("41_viewer"); show()
sh("input swipe 300 1100 800 1100 400"); time.sleep(3); keep("42_turned"); button("Jump", 1); keep("43_jump"); time.sleep(3)
sh("input keyevent 4"); time.sleep(3); keep("44_back")
button("Files", 3); keep("45_files"); button("Assets", 25); keep("46_assets"); show(); sh("input swipe 540 1700 540 700 400"); time.sleep(4); keep("47_assets"); button("music", 3); keep("48_music"); button("music", 1)
sh("input swipe 540 700 540 1900 400"); time.sleep(2); button("monkey", 8); keep("49_monkey"); sh("input keyevent 4"); time.sleep(2); keep("50_back"); dumpmesa(); crash()
print("PAGE", "\n".join(l[:300] for l in adb("logcat", "-d", "-v", "brief").splitlines() if re.search("chromium|GL|Console|OutOfMem", l))[-3000:])
page(); time.sleep(5); sh("input keyevent 219"); time.sleep(6); f = film("both", 90); say("foxtrot write"); time.sleep(3); sh("input tap 540 201"); began = time.time()
def shown(): return "mInputShown=true" in sh("dumpsys input_method | grep mInputShown")
while not shown() and time.time() - began < 30: time.sleep(1)
print("KEYBOARD after", round(time.time() - began, 1), shown()); time.sleep(1.5); keep("20_writes")
for x, y in [(851, 2021), (843, 1713), (731, 2021), (275, 1713)] * 3: sh(f"input tap {x} {y}"); time.sleep(0.35)
keep("21_both"); print("KEYBOARD", shown()); time.sleep(6); keep("22_both"); print("KEYBOARD", shown())
for x, y in [(851, 2021), (843, 1713), (731, 2021), (275, 1713)]: sh(f"input tap {x} {y}"); time.sleep(0.35)
time.sleep(4); keep("23_both"); print("BOTH", where()); fetch(f, "both"); mesaswords(); crash(); dumpmesa()
