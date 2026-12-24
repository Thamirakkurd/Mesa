"""Game mode with a real game, and a translation by a service that is slow the first time."""
exec(open("select.py").read().split('sh("input keyevent 219")')[0].replace('words_model="fake-1"', 'words_model="slow-1"').replace('model_id="fake-1"', 'model_id="slow-1"'))
def where():
    adb("logcat", "-c"); sh(f"su 0 am startservice -n {P}/.MesaService --es lab_where 1"); time.sleep(1)
    out = [l.split("\t") for l in adb("logcat", "-d", "-s", "LAB", "-v", "raw").splitlines()]
    return [(f[1], int(f[2]), int(f[3])) for f in out if len(f) == 4 and f[0] == "AT"]
def tapped(label):
    f = [x for x in where() if label.lower() in x[0].lower()]; print("TAP", label, f[:1], flush=True)
    if f: sh(f"input tap {f[0][1]} {f[0][2]}")
    return bool(f)
def film(name, s): return subprocess.Popen(["adb", "shell", f"screenrecord --size 540x1200 --bit-rate 3000000 --time-limit {s} /sdcard/{name}.mp4"])
def fetch(f, name): f.wait(); adb("pull", f"/sdcard/{name}.mp4", f"out/{name}.mp4", t=90)
# --- the whole page. The service gives no answer to the first question for 40 seconds.
sh("input keyevent 219"); time.sleep(8); keep("10_open")
f = film("translate", 40); time.sleep(1); say("translate to sorani"); t = time.time()
for i in range(10): time.sleep(0.6); print(round(time.time() - t, 1), [x[0][:46] for x in where()][:8], flush=True); keep(f"11_{i:02}")
fetch(f, "translate"); keep("12_later")
sh("input swipe 540 800 540 1500 400"); time.sleep(8); keep("13_scrolled")
say("show the original"); time.sleep(3); keep("14_original")
# --- words that are marked
marks("a_first"); m = json.loads(open("out/a_first.json").read() or "[]"); b = m[len(m) // 2]["b"]; sh(f"input tap {(b[0] + b[2]) // 2} {(b[1] + b[3]) // 2}"); time.sleep(2); keep("20_menu"); print("MENU", where())
t = time.time(); tapped("Translate")
for i in range(7): time.sleep(0.6); keep(f"21_{i}")
print("ANSWER", where()); print(sh("logcat -d -v time | grep -iE 'mesa_daemon.*(lens|spare|assistant)|FATAL|panicked' | grep -v adbd | tail -60")[-7000:]); print(sh("logcat -d -b crash | tail -30"))
