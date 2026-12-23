"""Draft UI on a real Android: Mesa draws Mesa."""
from phone import *
import glob, os, sqlite3, subprocess
A = f"{P}/.MainActivity"
def keep(name):
    for i in range(6):
        raw = adb("exec-out", "screencap", "-p", raw=True)
        try: im = Image.open(io.BytesIO(raw)).convert("RGB"); break
        except Exception: time.sleep(4)
    else: print("!! no picture", name, flush=True); return
    im.resize((540, int(im.height * 540 / im.width))).save(f"out/{name}.jpg", quality=82); print("KEPT", name, flush=True)
def words(name, *wanted, no=()):
    keep(name); t = " | ".join(n["t"][:90] for n in ui()); print("UI:", t[:1100])
    for w in wanted: print("  ok " if w.lower() in t.lower() else "  !! MISSING", w, flush=True)
    for w in no: print("  !! STILL THERE" if w.lower() in t.lower() else "  ok, not there:", w, flush=True)
import atexit
ai = subprocess.Popen(["python3", "ai.py"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); atexit.register(ai.kill)
apk = glob.glob("apk/*.apk")[0]; print(adb("install", "-r", "-g", apk, t=300)); adb("root"); time.sleep(3); adb("wait-for-device"); sh("settings put global hide_error_dialogs 1"); time.sleep(45)
print(sh("settings get global window_animation_scale"), adb("reverse", "tcp:9100", "tcp:9100"))

sh(f"am start -W -n {A}"); time.sleep(40); keep("00_first")
sh(f"am force-stop {P}"); time.sleep(2); db = sh(f"find /data/data/{P}/ -name 'mesa.db' -o -name 'mesa.sqlite3'").split()[0]; print(db); files = os.path.dirname(db)
subprocess.run(["git", "clone", "-q", "--depth", "1", "https://github.com/Thamirakkurd/Mesa", "mesa"], check=True); subprocess.run(["tar", "cf", "mesa.tar", "mesa"], check=True)
adb("push", "mesa.tar", "/data/local/tmp/mesa.tar", t=300); sh(f"mkdir -p {files}/workspace; cd {files}/workspace && tar xf /data/local/tmp/mesa.tar; chown -R $(stat -c %u:%g {files}) {files}/workspace; restorecon -R {files}/workspace", t=300); print(sh(f"ls {files}/workspace/mesa | head -30 | tr '\\n' ' '"))
for s in ("", "-wal", "-shm"): adb("pull", db + s, "db" + s)
c = sqlite3.connect("db"); now = int(time.time() * 1000)
def put(table, need):
    info = list(c.execute(f"pragma table_info({table})")); row = [(r[1], need.get(r[1], "" if "TEXT" in r[2].upper() else 0)) for r in info if r[1] in need or (r[3] and r[4] is None)]
    c.execute(f"insert or replace into {table}({','.join(n for n, _ in row)}) values({','.join('?' * len(row))})", [x for _, x in row])
put("provider_configs", dict(provider_id="custom", display_name="Custom (OpenAI-compatible)", base_url="http://127.0.0.1:9100/v1", enabled=1, default_model="mesa-small", custom_models_json='["mesa-small"]'))
put("projects", dict(id="proj_mesa", name="Mesa", root_path="mesa", default_branch="main", created_at=now, last_opened_at=now))
put("sessions", dict(id="ses_draft", title="My app", provider_id="custom", model_id="mesa-small", thinking_level="off", created_at_ms=now, updated_at_ms=now, project_id="proj_mesa"))
for i, (role, text) in enumerate((("user", "Clone Mesa from GitHub"), ("assistant", "It is here. What do you want to change?"))): put("messages", dict(id=f"w_{i}", session_id="ses_draft", role=role, content=text, status="complete", created_at_ms=now + i))
for k, v in (("active_session_id", "ses_draft"), ("active_project_id", "proj_mesa")): c.execute("insert or replace into app_meta(key,value) values(?,?)", (k, v))
c.commit(); c.execute("pragma wal_checkpoint(truncate)"); adb("push", "db", db); sh(f"rm -f {db}-wal {db}-shm; chown $(stat -c %u:%g $(dirname {db})) {db}; restorecon {db}")
sh(f"am start -W -n {A}"); time.sleep(16); words("01_chat", "Draft UI")
def write(where):
    b = [n for n in nodes() if n["c"] == "EditText"][-1]; sh(f"input tap {b['x']} {b['y']}"); time.sleep(3)
    for w in ("Make", "the", "chosen", "tab", "orange"): sh(f"input text '{w}%s'"); time.sleep(2.5)
    print("TYPED in", where, [n["t"][:60] for n in nodes() if n["c"] == "EditText"], flush=True)
def wipe(): sh("input keyevent 123"); sh("input keyevent " + "67 " * 34); time.sleep(2)
write("the chat"); keep("01_typed_chat"); wipe(); write("the chat, second time"); wipe(); sh("input keyevent 4"); time.sleep(3)
sh("logcat -c"); tap("Draft UI", exact=True, wait=.4); keep("02_opening"); time.sleep(6); words("03_open", "Ask for a change", "Ask Mesa")
tap("Menu", last=True, wait=2); words("04_menu", "Mesa Assistant")
def inside(label):
    f = [n for n in ui() if label.lower() in n["t"].lower()]; print("inside", label, [(n["t"][:40], n["b"]) for n in f][:4]); f and (sh(f"input tap {f[-1]['x']} {f[-1]['y']}"), time.sleep(1.6))
inside("Settings"); words("05_settings", "Appearance"); inside("Appearance"); words("06_appearance", "Brightness"); inside("Dark"); inside("Desert"); keep("07_dark_desert")
inside("Back"); inside("Back"); keep("08_home")
write("Draft UI"); wipe(); write("Draft UI, second time"); keep("09_typed"); print("typed", [n["t"][:60] for n in nodes() if n["c"] == "EditText"])
tap("Send", wait=1); keep("10_sent")
for i in range(30):
    t = [n["t"] for n in ui()]
    if any("orange now" in x for x in t): print("answered", i); break
    time.sleep(2)
words("11_changed", "Your assistant", "Show the code", "Undo"); inside("View all"); keep("12_seen"); inside("Back"); keep("12_tab"); sh("input keyevent 4"); time.sleep(3); words("13_back", "Ask Mesa", no=("Ask for a change",))
print(sh("logcat -d -v time | grep -E '/mesa  |FATAL' | tail -25")[-4000:]); ai.kill()
