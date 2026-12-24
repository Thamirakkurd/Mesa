"""Game mode with a real game, and a translation by a service that is slow the first time."""
exec(open("select.py").read().split('sh("input keyevent 219")')[0].replace('words_model="fake-1"', 'words_model="slow-1"').replace('model_id="fake-1"', 'model_id="slow-1"'))
def where():
    dumpmesa()
    adb("logcat", "-c"); sh(f"su 0 am startservice -n {P}/.MesaService --es lab_where 1"); time.sleep(1)
    out = [l.split("\t") for l in adb("logcat", "-d", "-s", "LAB", "-v", "raw").splitlines()]
    return [(f[1], int(f[2]), int(f[3])) for f in out if len(f) == 4 and f[0] == "AT"]
def dumpmesa():
    open("out/mesa.log", "a").write("".join(l + "\n" for l in adb("logcat", "-d", "-v", "time").splitlines() if "mesa" in l.lower() and "adbd" not in l and "AppsFilter" not in l))
def tapped(label):
    f = [x for x in where() if label.lower() in x[0].lower()]; print("TAP", label, f[:1], flush=True)
    if f: sh(f"input tap {f[0][1]} {f[0][2]}")
    return bool(f)
def film(name, s): return subprocess.Popen(["adb", "shell", f"screenrecord --size 540x1200 --bit-rate 3000000 --time-limit {s} /sdcard/{name}.mp4"])
def fetch(f, name): f.wait(); adb("pull", f"/sdcard/{name}.mp4", f"out/{name}.mp4", t=90)
# --- a quiz on a page in Chrome, with a countdown
sh("echo 'chrome --disable-fre --no-default-browser-check --no-first-run' > /data/local/tmp/chrome-command-line"); sh("am set-debug-app --persistent com.android.chrome")
def page(): sh("am start -W -a android.intent.action.VIEW -d http://10.0.2.2:5173/quiz.html -n com.android.chrome/com.google.android.apps.chrome.Main")
sh("pm grant com.android.chrome android.permission.POST_NOTIFICATIONS"); page(); time.sleep(22); keep("30_page"); sh("input tap 564 2263"); time.sleep(4); sh("input tap 564 1850"); time.sleep(3); page(); time.sleep(8); keep("31_page")
sh("input keyevent 219"); time.sleep(5); keep("32_open"); f = film("quiz", 110); time.sleep(1); say("start the game mode")
for i in range(12): time.sleep(4); keep(f"33_{i}")
print("BUTTONS", where()); print("WISH", time.time(), flush=True); say("always tap Egypt"); time.sleep(40); keep("34_wish"); print("BUTTONS", where())
say("stop"); time.sleep(2); keep("35_stopped"); fetch(f, "quiz"); print("STOPPED", where())
sh("am start -W -a android.intent.action.VIEW -d http://10.0.2.2:5173/fair.html -n com.android.chrome/com.google.android.apps.chrome.Main"); time.sleep(8); keep("40_fair"); say("start the game mode"); time.sleep(14); keep("41_fair"); print("FAIR", where())
sh("input keyevent 219"); time.sleep(5); keep("42_panel"); dumpmesa()
print(open("out/site.log").read()[-4500:]); print(sh("logcat -d -b crash | tail -30"))
