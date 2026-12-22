"""Install v7.0 with some user data, update it to the new version, and see what is left."""
from phone import *
import glob, json, subprocess
FILES = f"/data/data/{P}/files"
subprocess.run(["gh", "release", "download", "v7.0", "-R", "Thamirakkurd/Mesa", "-p", "*.apk", "-D", "old"])
adb("root"); time.sleep(3); adb("wait-for-device"); sh("settings put global hide_error_dialogs 1"); time.sleep(60)
print("OLD", adb("install", "-g", *glob.glob("old/*.apk"), t=180)); print(sh(f"dumpsys package {P} | grep -E 'versionCode|versionName'"))
sh(f"am start -W -n {P}/.MainActivity")
for _ in range(50):
    time.sleep(3)
    if "ls" in sh(f"ls {FILES}/ubuntu/usr/bin/ls 2>/dev/null"): break
time.sleep(10); shot("old"); show(30); sh(f"am force-stop {P}"); time.sleep(2)
own = sh(f"stat -c %u:%g {FILES}/mesa.db").strip()
settings = dict(mode="Act", backend="Planner", live_model="", capture_source="Shizuku", spoken_replies=False, confirmations=True, disclosure_accepted=True, disclosed_providers=["local"], provider_id="local-gguf", model_id="x.gguf")
open("set.sql", "w").write(f"""INSERT INTO sessions(id,title,provider_id,model_id,thinking_level,created_at_ms,updated_at_ms) VALUES('s-keep','Transformer notes','openai','gpt-5','off',1797900000000,1797900000000);
INSERT INTO messages(id,session_id,role,content,status,created_at_ms) VALUES('m1','s-keep','user','Which transformer is on site B?','complete',1797900000000);
INSERT INTO messages(id,session_id,role,content,status,created_at_ms) VALUES('m2','s-keep','assistant','The 630 kVA one.','complete',1797900001000);
INSERT OR REPLACE INTO app_meta(key,value) VALUES('assistant_settings','{json.dumps(settings)}');
""")
adb("push", "set.sql", "/data/local/tmp/set.sql"); print("SQL", sh(f"sqlite3 {FILES}/mesa.db < /data/local/tmp/set.sql; chown {own} {FILES}/mesa.db*; restorecon -R {FILES}/mesa.db"))
sh(f"echo 'my work' > {FILES}/rootfs/root/keep.txt; echo 'my work' > {FILES}/ubuntu/root/keep.txt; chown {own} {FILES}/rootfs/root/keep.txt {FILES}/ubuntu/root/keep.txt")
def state(tag):
    print("STATE", tag, sh(f"sqlite3 {FILES}/mesa.db \"SELECT count(*) FROM sessions; SELECT count(*) FROM messages; PRAGMA user_version; SELECT key,substr(value,1,60) FROM app_meta; SELECT provider_id,enabled FROM provider_configs;\"; ls {FILES}; cat {FILES}/rootfs/root/keep.txt {FILES}/ubuntu/root/keep.txt"))
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(25); shot("old_data"); show(30); state("before"); sh(f"am force-stop {P}")
adb("logcat", "-c"); print("NEW", adb("install", "-r", *glob.glob("apk/*.apk"), t=180)); print(sh(f"dumpsys package {P} | grep -E 'versionCode|versionName'"))
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(40); shot("new"); show(40); state("after")
tap("New chat", wait=3); shot("new_list"); show(40); tap("Transformer notes", wait=4); shot("new_chat"); show(40)
for tab in ("Files", "Terminal", "Menu", "Chat"): sh("input keyevent 4") if tab == "x" else tap(tab, exact=True, wait=6); shot("tab_" + tab); show(40)
print("CRASHES"); log(r"FATAL|AndroidRuntime|panicked|am_crash|E/mesa", 60, 300)
