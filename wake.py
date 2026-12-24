"""A model asked to be woken. Mesa is closed, the phone sleeps, and later it is even restarted."""
from phone import *
import glob, json, os, time
FILES = f"/data/data/{P}/files"
def keep(name):
    raw = adb("exec-out", "screencap", "-p", raw=True)
    try: im = Image.open(io.BytesIO(raw)).convert("RGB")
    except Exception: print("!! no picture", name); return
    im.resize((600, int(im.height * 600 / im.width))).save(f"out/{name}.jpg", quality=84); print("KEPT", name, flush=True)
def now(): return int(sh("date +%s").strip())
def pid(): return sh(f"pidof {P}").strip()
def kill():
    for p in pid().split(): sh(f"kill -9 {p}")
    time.sleep(2)
def sql(text):
    open("x.sql", "w").write(text); adb("push", "x.sql", "/data/local/tmp/x.sql"); out = sh(f"sqlite3 {FILES}/mesa.db < /data/local/tmp/x.sql"); sh(f"chown {own} {FILES}/mesa.db*; restorecon {FILES}/mesa.db*"); return out
def seed(name, after):
    at = (now() + after) * 1000
    row = dict(id="trg_" + name.replace(" ", ""), name=name, what="Tell the user what to do in the garden now.", session_id="ses_lab", message_id="msg_x", kind=dict(Trigger=dict(next_ms=at, every_min=0, ends_ms=at + 9**12, check="", until="")), state="Waiting")
    print(sql(f"INSERT OR REPLACE INTO app_meta(key,value) VALUES('own_tasks','{json.dumps(dict(all=dict(allowed=True, per_day=20, used_today=0, rows=[row]), day=''))}');")); return at // 1000
def alarms(): print("ALARMS", "\n".join(l.strip()[:200] for l in sh(f"dumpsys alarm | grep -A4 'RTC_WAKEUP.*{P}'").splitlines()[:12]))
def asked(): return [json.loads(l)["user"][:160] for l in open("serve.log")] if os.path.exists("serve.log") else []
def notes(): return [l.strip()[:200] for l in sh(f"dumpsys notification --noredact | grep -E 'android.(title|text)='").splitlines() if "Water" in l or "garden" in l or "Mesa" in l]
def wait_for(at, extra=60):
    n = len(asked()); seen = None
    while now() < at + extra:
        if seen is None and pid(): seen = now() - at; print("PROCESS BACK", seen, "s after the time", flush=True)
        if len(asked()) > n: print("ASKED", now() - at, "s after the time:", asked()[-1], flush=True); time.sleep(6); break
        time.sleep(1)
    else: print("!! nobody asked"); log(r"WakeAlarm|MesaService|AndroidRuntime|ForegroundServiceStart|mesa", 60, 260)
    print("NOTES", notes())
adb("root"); time.sleep(3); adb("wait-for-device"); sh("settings put global hide_error_dialogs 1"); time.sleep(45)
print(adb("install", "-g", *glob.glob("apk/*.apk"), t=240)); adb("logcat", "-G", "16M")
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(20); keep("00_app"); sh(f"am force-stop {P}"); time.sleep(2)
own = sh(f"stat -c %u:%g {FILES}/mesa.db").strip()
print(sql("""INSERT OR REPLACE INTO provider_configs(provider_id,display_name,base_url,enabled,default_model,custom_models_json) VALUES('custom','Test service','http://10.0.2.2:9100/v1',1,'fake-1','["fake-1"]');
INSERT INTO sessions(id,title,provider_id,model_id,thinking_level,created_at_ms,updated_at_ms,project_id) SELECT 'ses_lab','Garden','custom','fake-1',thinking_level,1,1,NULL FROM (SELECT 'off' AS thinking_level);
SELECT * FROM sessions;"""))
print("== 3. two triggers, and Mesa rests between them"); at = now() + 60; later = at + 13 * 60
def trig(name, t): return dict(id="trg_" + name.replace(" ", ""), name=name, what="Tell the user what to do in the garden now.", session_id="ses_lab", message_id="msg_x", kind=dict(Trigger=dict(next_ms=t * 1000, every_min=0, ends_ms=t * 1000 + 9**12, check="", until="")), state="Waiting")
at = now() + 100; later = at + 13 * 60
print(sql(f"INSERT OR REPLACE INTO app_meta(key,value) VALUES('own_tasks','{json.dumps(dict(all=dict(allowed=True, per_day=20, used_today=0, rows=[trig('Water the plants', at), trig('Water the beans', later)]), day=''))}');"))
def service(): return sh(f"dumpsys activity services {P} | grep -c 'ServiceRecord.*MesaService'").strip()
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(14); alarms(); sh("input keyevent 3"); time.sleep(3); kill(); print("PID after kill:", repr(pid())); sh("dumpsys battery unplug; input keyevent 223"); time.sleep(2)
print("waiting", at - now(), "s", flush=True); wait_for(at); print("SERVICE", service()); alarms(); began = now(); ended = None
while now() < later - 5:
    if service() == "0": ended = now() - began; print("RESTS after", ended, "s; pid", repr(pid()), flush=True); break
    time.sleep(5)
if ended is None: print("!! never rested")
alarms(); print("waiting", later - now(), "s", flush=True); wait_for(later, 90); print("SERVICE", service()); sh("input keyevent 224; wm dismiss-keyguard"); time.sleep(2); sh("cmd statusbar expand-notifications"); time.sleep(3); keep("08_two")
print("MESSAGES", sql("SELECT role,substr(content,1,120),status FROM messages WHERE session_id='ses_lab';"))
