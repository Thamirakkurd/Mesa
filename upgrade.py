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
import sqlite3, os
def local(name):
    """Copy the app's database here, so that this computer's sqlite can read it."""
    for x in ("", "-wal", "-shm"):
        if os.path.exists(name + x): os.remove(name + x)
        sh(f"cp {FILES}/mesa.db{x} /data/local/tmp/c.db{x}; chmod 666 /data/local/tmp/c.db{x}"); adb("pull", f"/data/local/tmp/c.db{x}", name + x)
    return sqlite3.connect(name)
db = local("old.db")
db.execute("INSERT INTO sessions(id,title,provider_id,model_id,thinking_level,created_at_ms,updated_at_ms) VALUES('s-keep','Transformer notes','openai','gpt-5','off',1797900000000,1797900000000)")
for n, (role, text) in enumerate([("user", "Which transformer is on site B?"), ("assistant", "The 630 kVA one.")]):
    db.execute("INSERT INTO messages(id,session_id,role,content,status,created_at_ms) VALUES(?,'s-keep',?,?,'complete',?)", (f"m{n}", role, text, 1797900000000 + n))
db.execute("INSERT OR REPLACE INTO app_meta(key,value) VALUES('assistant_settings',?)", (json.dumps(settings),))
db.commit(); db.execute("PRAGMA wal_checkpoint(TRUNCATE)"); db.close()
adb("push", "old.db", "/data/local/tmp/n.db"); print("PUT BACK", sh(f"rm -f {FILES}/mesa.db-wal {FILES}/mesa.db-shm; cat /data/local/tmp/n.db > {FILES}/mesa.db; chown {own} {FILES}/mesa.db*; restorecon -R {FILES}/mesa.db; ls -la {FILES}/mesa.db"))
sh(f"echo 'my work' > {FILES}/rootfs/root/keep.txt; echo 'my work' > {FILES}/ubuntu/root/keep.txt; chown {own} {FILES}/rootfs/root/keep.txt {FILES}/ubuntu/root/keep.txt")
def state(tag):
    db = local(tag + ".db"); kept = {}
    for (t,) in db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'messages_fts%' AND name NOT LIKE 'sqlite%' ORDER BY name").fetchall():
        kept[t] = sorted(map(repr, db.execute(f'SELECT * FROM "{t}"').fetchall()))
    print("STATE", tag, {t: len(r) for t, r in kept.items() if r}, sh(f"cat {FILES}/rootfs/root/keep.txt {FILES}/ubuntu/root/keep.txt").split())
    return kept
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(25); shot("old_data"); show(30); sh(f"am force-stop {P}"); time.sleep(2); before = state("before")
adb("logcat", "-c"); print("NEW", adb("install", "-r", *glob.glob("apk/*.apk"), t=180)); print(sh(f"dumpsys package {P} | grep -E 'versionCode|versionName'"))
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(40); shot("new"); show(40); after = state("after")
for t in before:
    gone = [r for r in before[t] if r not in after.get(t, [])]
    if gone: print("CHANGED OR GONE in", t, gone[:6], "NOW", [r for r in after.get(t, []) if r not in before[t]][:6])
print("MESSAGES", after["messages"])
tap("New chat", wait=3); shot("new_list"); show(40); tap("Transformer notes", wait=4); shot("new_chat"); show(40)
for tab in ("Files", "Terminal", "Menu", "Chat"): sh("input keyevent 4") if tab == "x" else tap(tab, exact=True, wait=6); shot("tab_" + tab); show(40)
print("CRASHES"); log(r"FATAL|AndroidRuntime|panicked|am_crash|E/mesa", 60, 300)
