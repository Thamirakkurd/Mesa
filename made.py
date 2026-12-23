"""Pictures, a GIF and a video in an answer, on a real Android."""
from phone import *
import glob, os, sqlite3, subprocess
A = f"{P}/.MainActivity"
def calm():
    """Android's own messages about other apps lie over everything: choose "Wait"."""
    for _ in range(4):
        f = [n for n in nodes() if n["t"] == "Wait"]
        if not f: return
        print("message closed", flush=True); sh(f"input tap {f[0]['x']} {f[0]['y']}"); time.sleep(2)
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
apk = glob.glob("apk/*.apk")[0]; print(adb("install", "-r", "-g", apk, t=300)); adb("root"); time.sleep(3); adb("wait-for-device"); sh("settings put global hide_error_dialogs 1"); time.sleep(40)
sh(f"am start -W -n {A}"); time.sleep(40); keep("00_first"); sh(f"am force-stop {P}"); time.sleep(2)
db = sh(f"find /data/data/{P}/ -name 'mesa.db' -o -name 'mesa.sqlite3'").split()[0]; files = os.path.dirname(db); B = "/root/.gemini/antigravity-cli/brain/7564381c"
sh(f"mkdir -p {files}/ubuntu{B} {files}/workspace/game/out")
for n in ("demo_gameplay_akre.jpg", "loop.gif", "run.mp4", "plan.md"): adb("push", "files/" + n, f"{files}/ubuntu{B}/{n}")
adb("push", "files/run.mp4", f"{files}/workspace/game/out/clip.mp4"); sh(f"chown -R $(stat -c %u:%g {files}) {files}/ubuntu {files}/workspace; restorecon -R {files}/ubuntu {files}/workspace")
for s in ("", "-wal", "-shm"): adb("pull", db + s, "db" + s)
c = sqlite3.connect("db"); now = int(time.time() * 1000)
def put(table, need):
    info = list(c.execute(f"pragma table_info({table})")); row = [(r[1], need.get(r[1], "" if "TEXT" in r[2].upper() else 0)) for r in info if r[1] in need or (r[3] and r[4] is None)]
    c.execute(f"insert or replace into {table}({','.join(n for n, _ in row)}) values({','.join('?' * len(row))})", [x for _, x in row])
put("provider_configs", dict(provider_id="custom", display_name="Custom (OpenAI-compatible)", base_url="http://127.0.0.1:9100/v1", enabled=1, default_model="mesa-small", custom_models_json='["mesa-small"]'))
put("projects", dict(id="proj_game", name="Game", root_path="game", default_branch="main", created_at=now, last_opened_at=now))
put("sessions", dict(id="ses_made", title="I want to create a game", provider_id="custom", model_id="mesa-small", thinking_level="off", created_at_ms=now, updated_at_ms=now, project_id="proj_game"))
T = f"""### 1. In-Game View
![In-Game Mockup]({B}/demo_gameplay_akre.jpg) Open file: [demo_gameplay_akre.jpg]({B}/demo_gameplay_akre.jpg)

### 2. It moves
A loop: `{B}/loop.gif` and a video: [clip.mp4](out/clip.mp4)

The plan is in [plan.md](file://{B}/plan.md)."""
for i, (role, text) in enumerate((("user", "Show me the pictures"), ("assistant", T))): put("messages", dict(id=f"w_{i}", session_id="ses_made", role=role, content=text, status="complete", created_at_ms=now + i))
for k, v in (("active_session_id", "ses_made"), ("active_project_id", "proj_game")): c.execute("insert or replace into app_meta(key,value) values(?,?)", (k, v))
c.commit(); c.execute("pragma wal_checkpoint(truncate)"); adb("push", "db", db); sh(f"rm -f {db}-wal {db}-shm; chown $(stat -c %u:%g $(dirname {db})) {db}; restorecon {db}")
sh("logcat -c"); sh(f"am start -W -n {A}"); time.sleep(18); calm(); words("01_chat", "Open file", "It moves"); time.sleep(1); keep("02_later"); sh("input swipe 540 900 540 1700 300"); time.sleep(2); keep("03_up")
def touch(label, wait=2, last=False):
    f = [n for n in ui() if label.lower() in n["t"].lower()]; print("touch", label, [(n["t"][:50], n["c"], n["b"]) for n in f][:5], flush=True)
    if f: n = f[-1 if last else 0]; sh(f"input tap {n['x']} {n['y']}"); time.sleep(wait)
calm(); touch("demo_gameplay_akre.jpg", last=True); words("04_link", "Save to photos", "Copy picture", no=("Webpage not available",)); touch("Save to photos", 3); keep("05_saved"); print("PHOTOS", sh("ls -la /sdcard/Pictures/Mesa")); touch("Close", 2)
[sh("input swipe 540 1250 540 450 300") or time.sleep(1.5) for _ in range(3)]; calm(); [keep(f"06_down{i}") for i in range(6)]
touch("clip.mp4", 3); words("08_video", "Save to photos"); keep("08_video2"); touch("Save to photos", 3); print("MOVIES", sh("ls -la /sdcard/Movies/Mesa")); touch("Close", 2)
touch("plan.md", 3); words("09_plan", "plan.md"); 
sh(f"am start -W -n {A}"); time.sleep(1); print(sh("logcat -d -v time | grep -E '/mesa|FATAL|chromium' | tail -40")[-5000:])
