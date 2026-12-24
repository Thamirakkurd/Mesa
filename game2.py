"""Game mode with a real game, and a translation by a service that is slow the first time."""
exec(open("select.py").read().split('sh("input keyevent 219")')[0].replace('words_model="fake-1"', 'words_model="slow-1"').replace('model_id="fake-1"', 'model_id="slow-1"'))
def where():
    open("out/mesa.log", "a").write("".join(l + "\n" for l in adb("logcat", "-d", "-v", "time").splitlines() if "mesa" in l.lower() and "adbd" not in l and "AppsFilter" not in l))
    adb("logcat", "-c"); sh(f"su 0 am startservice -n {P}/.MesaService --es lab_where 1"); time.sleep(2.5)
    out = [l.split("\t") for l in adb("logcat", "-d", "-s", "LAB", "-v", "raw").splitlines()]
    return [(f[1], int(f[2]), int(f[3])) for f in out if len(f) == 4 and f[0] == "AT"]
def tapped(label):
    f = [x for x in where() if label.lower() in x[0].lower()]; print("TAP", label, f[:1], flush=True)
    if f: sh(f"input tap {f[0][1]} {f[0][2]}")
    return bool(f)
def film(name, s): return subprocess.Popen(["adb", "shell", f"screenrecord --size 540x1200 --bit-rate 3000000 --time-limit {s} /sdcard/{name}.mp4"])
def fetch(f, name): f.wait(); adb("pull", f"/sdcard/{name}.mp4", f"out/{name}.mp4", t=90)
# --- the game, as somebody opens it for the first time
print(adb("install", "-r", "-g", glob.glob("games/*.apk")[0], t=300)[-40:]); G = "com.shatteredpixel.shatteredpixeldungeon"
sh(f"monkey -p {G} -c android.intent.category.LAUNCHER 1"); time.sleep(25); keep("20_game")
sh("input keyevent 219")
for _ in range(12):
    w = where()
    if w: break
    time.sleep(3)
keep("21_open"); print("CHIPS", w)
f = film("game", 100); time.sleep(1); say("start the game mode"); time.sleep(6); print("STARTED", where(), flush=True)
for i in range(8): time.sleep(5); keep(f"22_plays_{i}")
print("BUTTONS", where())
sh("cmd statusbar expand-notifications"); time.sleep(5); keep("23_shade"); sh("cmd statusbar collapse"); time.sleep(5); keep("23_shade_gone")
sh("input keyevent 3"); time.sleep(9); keep("24_left"); print("LEFT", where()); sh(f"monkey -p {G} -c android.intent.category.LAUNCHER 1"); time.sleep(8); keep("24_back")
tapped("Stop"); time.sleep(1.2); keep("25_stopped"); fetch(f, "game"); time.sleep(4); keep("26_after"); print("BUTTONS", where())
sh("input keyevent 219"); time.sleep(4); keep("27_chips"); print("CHIPS", where()); tapped("Play"); time.sleep(12); keep("28_play_chip"); say("stop"); time.sleep(3); keep("29_stop_by_words"); n = open("out/serve.log").read().count("You play"); time.sleep(8); print("ASKED AFTER STOP", open("out/serve.log").read().count("You play") - n)
print(sh("logcat -d -v brief | grep -iE 'assistant|FATAL|panicked' | grep -v adbd | tail -60")[-7000:]); print(sh("logcat -d -b crash | tail -30"))
