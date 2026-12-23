"""Pictures out of Mesa, and talking while it works, on a real Android."""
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
im = Image.new("RGB", (1200, 900), (40, 120, 220))
from PIL import ImageDraw
d = ImageDraw.Draw(im); d.rectangle((250, 250, 950, 650), fill=(250, 200, 40)); d.ellipse((500, 350, 700, 550), fill=(200, 40, 60)); im.save("drawing.png")
adb("push", "drawing.png", "/sdcard/Pictures/drawing.png"); sh("content call --uri content://media --method scan_file --arg /sdcard/Pictures/drawing.png"); time.sleep(2)
def photos():
    return re.findall(r"_id=(\d+), _display_name=([^,]+), relative_path=(\S+)", sh("content query --uri content://media/external/images/media --projection _id:_display_name:relative_path"))
pic = next(f"content://media/external/images/media/{i}" for i, n, _ in photos() if n == "drawing.png"); print(pic)
sh(f"am start -W -n {A}"); time.sleep(40); keep("00_first")
sh(f"am force-stop {P}"); time.sleep(2); db = sh(f"find /data/data/{P}/ -name 'mesa.db' -o -name 'mesa.sqlite3'").split()[0]; print(db)
for s in ("", "-wal", "-shm"): adb("pull", db + s, "db" + s)
c = sqlite3.connect("db"); now = int(time.time() * 1000)
def put(table, need):
    info = list(c.execute(f"pragma table_info({table})")); row = [(r[1], need.get(r[1], "" if "TEXT" in r[2].upper() else 0)) for r in info if r[1] in need or (r[3] and r[4] is None)]
    c.execute(f"insert or replace into {table}({','.join(n for n, _ in row)}) values({','.join('?' * len(row))})", [x for _, x in row])
print(c.execute("select provider_id,base_url,enabled,default_model from provider_configs").fetchall(), c.execute("select id,root_path from projects").fetchall(), c.execute("select key,substr(value,1,80) from app_meta").fetchall())
put("provider_configs", dict(provider_id="custom", display_name="Custom (OpenAI-compatible)", base_url="http://127.0.0.1:9100/v1", enabled=1, default_model="mesa-small", custom_models_json='["mesa-small"]'))
pr = c.execute("select id from projects").fetchone(); pid = pr[0] if pr else "proj_lab"
if not pr: put("projects", dict(id=pid, name="Quick project", root_path="quick-project", default_branch="main", created_at=now, last_opened_at=now))
put("sessions", dict(id="ses_work", title="Login test", provider_id="custom", model_id="mesa-small", thinking_level="off", created_at_ms=now, updated_at_ms=now, project_id=pid))
for i, (role, text) in enumerate((("user", "Clone my app"), ("assistant", "It is here, in `quick-project`."))): put("messages", dict(id=f"w_{i}", session_id="ses_work", role=role, content=text, status="complete", created_at_ms=now + i))
for k, v in (("active_session_id", "ses_work"), ("active_project_id", pid)): c.execute("insert or replace into app_meta(key,value) values(?,?)", (k, v))
c.commit(); c.execute("pragma wal_checkpoint(truncate)"); adb("push", "db", db); sh(f"rm -f {db}-wal {db}-shm; chown $(stat -c %u:%g $(dirname {db})) {db}; restorecon {db}")
sh(f"am start -W -n {A}"); time.sleep(14); words("01_chat", "Clone my app")
def write(text):
    box = [n for n in nodes() if n["c"] == "EditText"]; print("box", box[:1]); b = box[-1] if box else {"x": 400, "y": 1945}; sh(f"input tap {b['x']} {b['y']}"); time.sleep(2.5); sh("input text '" + text.replace(" ", "%s") + "'"); time.sleep(3)
def send(): return tap("Send", wait=.6)
# 2. a picture without words, large, out of Mesa
print(sh(f"am start -W -a android.intent.action.SEND -t image/png --eu android.intent.extra.STREAM {pic} -n {A} --grant-read-uri-permission")[-120:]); time.sleep(7); words("10_shared", "drawing.png")
sh("logcat -c"); send(); time.sleep(3); keep("11_sent")
def state():
    pid = sh(f"pidof {P}").split()[:1]; print("  PS", re.sub(r"\s+", " ", sh("ps -A -o PID,PPID,ETIME,WCHAN,ARGS | grep -iE 'proot|git |bash|sh -|mesa' | grep -v grep"))[:1500])
    if pid: print("  THREADS", re.sub(r"\s+", " ", sh(f"for t in /proc/{pid[0]}/task/*; do echo $(cat $t/comm):$(cat $t/wchan):$(cut -d' ' -f3 $t/stat); done | sort | uniq -c | sort -rn | head -40"))[:1500])
for i in range(12):
    t = [n["t"] for n in ui()]; busy = any("Thinking" in x or x == "Stop" for x in t); print("AFTER", i, "busy" if busy else "done", flush=True)
    if not busy: break
    state(); time.sleep(8)
words("11_answered"); print(sh("logcat -d -v time | grep -iE 'mesa|proot' | tail -60")[-6000:])
def picture():
    f = [n for n in nodes() if "drawing" in n["t"]]; print("pictures", [(n["t"], n["c"], n["b"]) for n in f]); f and (sh(f"input tap {f[0]['x']} {f[0]['y']}"), time.sleep(2))
picture(); words("12_large", "Copy picture", "Save to photos")
sh("logcat -c"); tap("Copy picture", wait=.3); keep("13_copied"); time.sleep(1); print("CLIP", re.sub(r"\s+", " ", sh("dumpsys clipboard"))[:700]); print(sh(f"ls -la /data/data/{P}/files/clipboard"))
tap("Save to photos", wait=.3); keep("14_saved"); time.sleep(2); print(sh("logcat -d -v time | grep -iE 'toast|clip|mesa' | tail -30")[-3000:]); print("PHOTOS", photos()); print(sh("ls -la /sdcard/Pictures/Mesa; md5sum /sdcard/Pictures/Mesa/* /sdcard/Pictures/drawing.png"))
size = [int(x) for x in re.findall(r"\d+", sh("wm size"))[:2]]; x, y = size[0] // 2, size[1] // 2
sh(f"input tap {x} {y}; input tap {x} {y}"); time.sleep(1.2); keep("15_zoomed"); sh("input keyevent 4"); time.sleep(1.2); words("16_back", no=("Save to photos",))
sh(f"am force-stop {P}"); time.sleep(2); sh(f"am start -W -n {A}"); time.sleep(14); keep("17_restart"); picture(); words("18_large_again", "Save to photos")
sh(f"input keyevent 4"); time.sleep(1)
def native(name):
    pid = sh(f"pidof {P}").split()[:1]
    if not pid: print("no process"); return
    t = sh(f"debuggerd -b {pid[0]}"); print("NATIVE", name, len(t))
    for part in t.split('\n\n'):
        if '"mesa-' in part: print(part[:1500])
    print("  PS", re.sub(r"[ \t]+", " ", sh("ps -A -o PID,PPID,S,ETIME,WCHAN,ARGS | grep -iE 'proot|mesa' | grep -v grep"))[:2500])
# 1. work, talk to it, change the order
write("Fix the login test"); send(); time.sleep(24); words("02_works")
print([(n["t"][:50], n["b"]) for n in ui()][-24:])
t = [n for n in ui() if re.search(r"\d+ of \d+|\d+/\d+", n["t"])]; print("card", t)
if t: sh(f"input tap {t[-1]['x']} {t[-1]['y']}"); time.sleep(1.2)
words("03_list", "Commit")
write("Also make the error text shorter"); send(); words("04_waiting", "error text"); native("sent"); time.sleep(8); words("05_on_list", "on the list")
g = [n for n in nodes() if n["t"] == "Move"]; print("grips", [(n["x"], n["y"]) for n in g])
if len(g) > 1:
    a, b = g[-1], g[0]; sh(f"input draganddrop {a['x']} {a['y']} {b['x']} {b['y']} 900"); time.sleep(.6); words("06_dragged")
time.sleep(30); words("07_done")
native("end"); print(sh("logcat -d -v time | grep -E '/mesa  ' | tail -60")[-7000:])
log(r"FATAL|Fatal signal|mesa-picture|mesa-page", 20, 200); ai.kill()
