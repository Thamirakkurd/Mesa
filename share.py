"""Shares things into Mesa like other apps do, and lets a live block run and freeze."""
from phone import *
import glob, os, sqlite3, sys
A = f"{P}/.MainActivity"
def keep(name):
    for i in range(6):
        raw = adb("exec-out", "screencap", "-p", raw=True)
        try: im = Image.open(io.BytesIO(raw)).convert("RGB"); break
        except Exception: time.sleep(5)
    else: print("!! no picture", name, flush=True); return
    im.resize((540, int(im.height * 540 / im.width))).save(f"out/{name}.jpg", quality=82); print("KEPT", name, flush=True)
def words(name, *wanted, no=()):
    keep(name); t = " | ".join(n["t"][:90] for n in ui()); print("UI:", t[:900])
    for w in wanted: print("  ok " if w.lower() in t.lower() else "  !! MISSING", w, flush=True)
    for w in no: print("  !! STILL THERE" if w.lower() in t.lower() else "  ok, not there:", w, flush=True)
def send(extra, kind="text/plain", action="SEND", wait=6): print(sh(f"am start -W -a android.intent.action.{action} -t {kind} {extra} -n {A} --grant-read-uri-permission").strip().replace("\n", " ")[:200]); time.sleep(wait)
apk = glob.glob("apk/*.apk")[0]; print(adb("install", "-r", "-g", apk, t=300))
sh(f"appops set {P} SYSTEM_ALERT_WINDOW allow"); sh("settings put global hide_error_dialogs 0"); adb("root"); time.sleep(3); adb("wait-for-device"); time.sleep(35)
for kind in ("image/png", "text/plain", "application/pdf", "video/mp4"): print(kind, P in sh(f"cmd package query-activities -a android.intent.action.SEND -t {kind}"))
print("many", P in sh("cmd package query-activities -a android.intent.action.SEND_MULTIPLE -t image/jpeg"))
im = Image.new("RGB", (900, 700), (40, 120, 220))
for x in range(200, 700):
    for y in range(200, 500): im.putpixel((x, y), (250, 200, 40))
im.save("a.png"); im.transpose(Image.ROTATE_90).save("b.png"); open("notes.txt", "w").write("The meeting is on Friday at nine.\nBring the transformer list.\n")
for f in ("a.png", "b.png", "notes.txt"):
    where = "Pictures" if f.endswith("png") else "Download"; adb("push", f, f"/sdcard/{where}/{f}"); sh(f"content call --uri content://media --method scan_file --arg /sdcard/{where}/{f}")
time.sleep(3)
def uri(table, name):
    r = sh(f"content query --uri content://media/external/{table} --projection _id:_display_name"); print(r.strip()[:300]); m = re.search(r"_id=(\d+), _display_name=" + re.escape(name), r); return f"content://media/external/{table}/{m[1]}" if m else None
a, b, notes = uri("images/media", "a.png"), uri("images/media", "b.png"), uri("file", "notes.txt"); print(a, b, notes)
# 1. cold start with a picture
send(f"--eu android.intent.extra.STREAM {a}", "image/png", wait=14); words("01_picture_cold")
for _ in range(3):
    if any(n["t"] in ("Allow", "While using the app") for n in ui()): tap("Allow", wait=2)
words("01b_picture_cold", no=("notes.txt",))
# 2. while it runs: a link, then text, then many pictures, then a file
send("--es android.intent.extra.TEXT 'https://github.com/Thamirakkurd/Mesa' --es android.intent.extra.SUBJECT 'Mesa on GitHub'", wait=2); words("02_link_at_once", "Mesa on GitHub", "github.com"); time.sleep(6); words("02b_link_read", "github.com", "words")
send("--es android.intent.extra.TEXT 'Hello from another app'", wait=3); words("03_text", "Hello from another app", no=("github.com",))
send(f"--eu android.intent.extra.STREAM {notes}", "text/plain", wait=4); words("04a_refused", "Could not read this file", no=("Hello",))
send(f"-d {notes} --eu android.intent.extra.STREAM {notes}", "text/plain", wait=4); words("04_file", "notes", no=("Hello",)); log(r"FATAL|Fatal signal|E/AndroidRuntime|pick failed", 40, 260)
sh(f"am start -W -a android.intent.action.SEND_MULTIPLE -t image/png --eul android.intent.extra.STREAM {a},{b} -n {A} --grant-read-uri-permission"); time.sleep(5); words("05_two_pictures", no=("notes",))
# 3. another app must not make Mesa hand over its own files
send(f"--eu android.intent.extra.STREAM content://{P}.files/files/mesa.sqlite3", "application/octet-stream", wait=4); words("06_own_file", no=("sqlite",))
print("file uri", sh(f"am start -W -a android.intent.action.SEND -t text/plain --eu android.intent.extra.STREAM file:///data/data/{P}/files/x -n {A}").strip()[-160:]); time.sleep(3); keep("06b_file_uri")
# 4. from the recent apps it is not shared again
sh("input keyevent 3"); time.sleep(2); sh("input keyevent 187"); time.sleep(3); sh("input tap 540 1100"); time.sleep(4); keep("07_from_recents")
# 5. live blocks
sh(f"am force-stop {P}"); time.sleep(2); print(sh("id; ls -la /data/data/%s/files | head -40" % P)); db = sh(f"find /data/data/{P}/ /data/user/0/{P}/ -name 'mesa.db'").split()[0]; print(db)
for s in ("", "-wal", "-shm"): adb("pull", db + s, "db" + s)
c = sqlite3.connect("db"); now = int(time.time() * 1000)
cols = [r[1] for r in c.execute("pragma table_info(messages)")]; print(cols); print([r[1:5] for r in c.execute("pragma table_info(sessions)")])
F = "```"
GOOD = open("good.html").read(); LOOP = "<p>This one never ends.</p><script>while(true){}</script>"
SPY = "<p id=p>?</p><script>let r=[];try{r.push('bridge '+typeof MesaHaptics)}catch(e){};try{r.push('native '+typeof mesaPort)}catch(e){};const i=new Image();i.onload=()=>r.push('PICTURE');i.src='https://appassets.androidplatform.net/assets/static/icon.png';fetch('https://example.com').then(()=>r.push('NETWORK')).catch(()=>r.push('no network'));setTimeout(()=>{r.push('rtc '+typeof RTCPeerConnection);p.textContent=r.join(', ')},900)</script>"
def chat(sid, title, answer):
    need = {"id": sid, "title": title, "thinking_level": "off", "provider_id": "google", "model_id": "gemini", "created_at_ms": now, "updated_at_ms": now}
    info = list(c.execute("pragma table_info(sessions)")); names = [r[1] for r in info]; v = [need.get(r[1], (None if not r[3] or r[4] is not None else ("" if "TEXT" in r[2].upper() else 0))) for r in info]
    keepc = [(n, x) for n, x, r in zip(names, v, info) if x is not None]; c.execute(f"insert into sessions({','.join(n for n, _ in keepc)}) values({','.join('?' * len(keepc))})", [x for _, x in keepc])
    for i, (role, text) in enumerate((("user", "Show it"), ("assistant", answer))):
        need = {"id": f"{sid}_{i}", "session_id": sid, "role": role, "content": text, "status": "complete", "created_at_ms": now + i}
        info = list(c.execute("pragma table_info(messages)")); keepc = [(r[1], need.get(r[1], "" if "TEXT" in r[2].upper() else 0)) for r in info if r[1] in need or (r[3] and r[4] is None)]
        c.execute(f"insert into messages({','.join(n for n, _ in keepc)}) values({','.join('?' * len(keepc))})", [x for _, x in keepc])
def show_chat(sid):
    sh(f"am force-stop {P}"); time.sleep(1.5); c.execute("insert or replace into app_meta(key,value) values('active_session_id',?)", (sid,)); c.commit(); c.execute("pragma wal_checkpoint(truncate)")
    adb("push", "db", db); sh(f"rm -f {db}-wal {db}-shm; chown $(stat -c %u:%g $(dirname {db})) {db}; restorecon {db}"); sh(f"am start -W -n {A}"); time.sleep(9)
chat("ses_good", "Start button", f"Tap them:\n\n{F}live Start button\n{GOOD}\n{F}\n\nIt works."); chat("ses_spy", "Spy", f"{F}live Spy\n{SPY}\n{F}"); chat("ses_loop", "Loop", f"Careful:\n\n{F}live Endless\n{LOOP}\n{F}"); c.commit()
show_chat("ses_good"); words("10_live", "Springy", "Start button")
f = [n for n in ui() if n["t"] == "Springy"]
if f: sh(f"input swipe {f[0]['x']} {f[0]['y']} {f[0]['x']} {f[0]['y']} 1200 &"); time.sleep(0.5); keep("11_pressed"); time.sleep(1.5)
tap("Save", wait=1.2); words("12_saved", "Saved in Files"); tap("Open large", wait=2); words("13_large", "Change it"); sh("input keyevent 4"); time.sleep(1.5); keep("14_back")
show_chat("ses_spy"); time.sleep(2); words("15_spy", "no network", "rtc undefined", "bridge undefined", no=("PICTURE", "NETWORK"))
adb("logcat", "-c"); show_chat("ses_loop"); keep("16_loop_start")
for i in range(9): time.sleep(5); sh("input tap 540 1500"); keep(f"17_loop_{i}")
words("18_after", "stopped Mesa from answering", "Run it again"); log(r"MesaSpike|FATAL|AndroidRuntime|Unresponsive|live block", 40, 220)
tap("Files", wait=3); words("19_works_again")
log(r"FATAL|Fatal signal|am_crash|AndroidRuntime.*com.thamir", 40, 260)
