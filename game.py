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
# --- a translation of marked words. The first question gets no answer for 40 seconds.
sh("input keyevent 219"); time.sleep(9); marks("a_first"); sh("input tap 540 1470"); time.sleep(2); keep("10_marked"); print("BUTTONS", where())
f = film("translate", 25); time.sleep(1); t = time.time(); tapped("Translate"); time.sleep(2)
for i in range(6): print(round(time.time() - t, 1), [x[0][:40] for x in where()][:12], flush=True); keep(f"11_{i}"); time.sleep(1)
fetch(f, "translate"); keep("12_answer")
tapped("Close"); time.sleep(1)
# --- the game
print(adb("install", "-r", "-g", glob.glob("games/*.apk")[0], t=300)[-40:]); G = "com.shatteredpixel.shatteredpixeldungeon"
sh(f"monkey -p {G} -c android.intent.category.LAUNCHER 1"); time.sleep(25); keep("20_game")
sh("input keyevent 219"); time.sleep(4); keep("21_hint"); say("start the game mode"); time.sleep(8); keep("21_hint_play"); print("HINT", where()); say("stop"); time.sleep(2)
sh("input tap 895 625"); time.sleep(3); sh("input keyevent 219"); time.sleep(4); keep("21_open"); print("CHIPS", where())
f = film("game", 60); time.sleep(1)
if not tapped("Play"): say("start the game mode")
for i in range(4): time.sleep(3); keep(f"22_plays_{i}")
sh("input keyevent 3"); time.sleep(4); keep("23_left"); sh(f"monkey -p {G} -c android.intent.category.LAUNCHER 1"); time.sleep(7); keep("24_back")
print("BUTTONS", where()); tapped("Stop"); time.sleep(1.2); keep("25_stopped"); fetch(f, "game"); time.sleep(4); keep("26_after"); print("BUTTONS", where())
say("start the game mode"); time.sleep(9); keep("27_by_words"); say("stop"); time.sleep(2); keep("28_stop_by_words")
print(sh("logcat -d -v brief | grep -iE 'assistant|LAB|FATAL|panicked' | tail -80")[-9000:]); print(sh("logcat -d -b crash | tail -30"))
