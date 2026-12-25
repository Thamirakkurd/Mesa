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
def page(): sh("am start -W -a android.intent.action.VIEW -d http://10.0.2.2:5173/rounds.html -n com.android.chrome/com.google.android.apps.chrome.Main")
sh("pm grant com.android.chrome android.permission.POST_NOTIFICATIONS"); page(); time.sleep(22); keep("30_page"); sh("input tap 564 2263"); time.sleep(4); sh("input tap 564 1850"); time.sleep(3); page(); time.sleep(8); keep("31_page")
sh("input keyevent 219"); time.sleep(5); keep("32_open"); f = film("rounds", 170); time.sleep(1); say("start the game mode")
for i in range(16): time.sleep(9); keep(f"33_{i}")
print("BUTTONS", where()); say("stop"); time.sleep(2); fetch(f, "rounds"); dumpmesa()
said = [l.split("/said?")[1].split(" ")[0] for l in open("out/site.log") if "/said?" in l]
print("ANSWERS", len(said), "right", sum("right" in s for s in said), "wrong", sum("wrong" in s for s in said), "none", sum(s.endswith("-") for s in said))
print("ROUNDS", sum("/round?" in l for l in open("out/site.log")))
print("\n".join(l.strip()[:120] for l in open("out/site.log") if "/said?" in l or "/round?" in l)); print(sh("logcat -d -b crash | tail -30"))
