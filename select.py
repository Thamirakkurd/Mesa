"""Select on Mesa's own chat page, with the texts of the user's video."""
src = open("live.py").read()
exec(src.split("apps = {")[0])
for s in ("", "-wal", "-shm"): adb("pull", db + s, "db" + s)
c = sqlite3.connect("db"); now = int(time.time() * 1000)
exec("def put" + src.split("def put")[1].split("for folder, (name, id)")[0])
A1 = "I’ll inspect the project’s setup scripts and apt install flow, then make the smallest code change that addresses the dpkg failure."
A2 = "The project files don’t contain the Ubuntu package install command, so I couldn’t identify or fix the failing dpkg step without changing unrelated code."
put("sessions", dict(id="ses_a", title="The app of this project", provider_id="custom", model_id="m", thinking_level="off", created_at_ms=now, updated_at_ms=now))
turns = [("user" if i % 2 == 0 else "assistant", f"Turn {i}: " + (A1 if i % 2 else "Continue with the next step, please.") + ("\n\n- one point\n- another **point** with `code` in it\n\n```\napt-get install gcc\n```\n" if i % 4 == 3 else "")) for i in range(40)]
turns += [("user", "Continue."), ("assistant", A1), ("user", "And now?"), ("assistant", A2)]
for i, (role, text) in enumerate(turns): put("messages", dict(id=f"w_{i}", session_id="ses_a", role=role, content=text, status="complete", created_at_ms=now + i))
settings = dict(mode="Act", backend="Planner", live_model="", capture_source="Shizuku", spoken_replies=False, confirmations=True, disclosure_accepted=True, disclosed_providers=["local", "custom"], provider_id="custom", model_id="fake-1", words_provider="custom", words_model="fake-1")
for k, v in (("active_session_id", "ses_a"), ("assistant_settings", json.dumps(settings))): c.execute("insert or replace into app_meta(key,value) values(?,?)", (k, v))
put("provider_configs", dict(provider_id="custom", display_name="Test service", base_url="http://10.0.2.2:9100/v1", enabled=1, default_model="fake-1", custom_models_json='["fake-1"]'))
c.commit(); c.execute("pragma wal_checkpoint(truncate)"); c.close(); adb("push", "db", "/data/local/tmp/db"); sh(f"su 0 sh -c 'cp /data/local/tmp/db {db}; rm -f {db}-wal {db}-shm; chown {own} {db}; restorecon {db}'")
exec(open("shizuku.py").read())
sh("settings put global hide_error_dialogs 1"); sh(f"appops set {P} SYSTEM_ALERT_WINDOW allow"); sh(f"cmd role add-role-holder --user 0 android.app.role.ASSISTANT {P}")
sh(f"am force-stop {P}"); sh(f"am start -W -n {A}"); time.sleep(16); keep("01_chat"); print("UI", [n["t"][:40] for n in ui()][:20])
def say(text): sh(f"su 0 am startservice -n {P}/.MesaService --es lab_task '{text}'")
def marks(name):
    sh(f"su 0 rm -f {FILES}/lab_marks.json"); adb("logcat", "-c"); say("select text"); time.sleep(5)
    open(f"out/{name}.json", "w").write(sh(f"su 0 cat {FILES}/lab_marks.json")); raw = adb("exec-out", "screencap", "-p", raw=True); open(f"out/{name}.png", "wb").write(raw)
    print(f"== {name}\n" + sh("logcat -d -v brief | grep -E 'LAB|lens|ScreenText'")[-6000:], flush=True)
sh("input keyevent 219"); time.sleep(9); keep("02_open")
marks("a_first"); sh("input tap 540 300"); time.sleep(1); marks("b_again")
sh(f"input swipe 540 1200 540 1700 300"); time.sleep(3); keep("03_after")
sh("am start -W -a android.settings.SETTINGS"); time.sleep(6); sh("input keyevent 219"); time.sleep(4); marks("c_settings"); sh("input keyevent 4"); time.sleep(1)
print(sh("logcat -d -b crash | tail -30"))
# The same with Chrome or whatever opens a page.
sh("am start -W -a android.intent.action.VIEW -d http://10.0.2.2:5173/about.html"); time.sleep(20); keep("30_page"); adb("logcat", "-c"); sh("input keyevent 219"); time.sleep(4); marks("d_page")
print(sh("dumpsys webviewupdate | head -12")); print(sh("dumpsys activity activities | grep -m3 ResumedActivity"))
