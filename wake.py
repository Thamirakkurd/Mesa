"""Mesa goes away and comes back in several ways. Is there something in its window without a touch?"""
from phone import *
import glob, sys
A = f"{P}/.MainActivity"
def look(name):
    raw = adb("exec-out", "screencap", "-p", raw=True); im = Image.open(io.BytesIO(raw)).convert("RGB")
    w, h = im.size; small = im.crop((0, int(h * .06), w, int(h * .97))).resize((108, 210)); colours = small.getcolors(99999); most = max(colours)[0] / (108 * 210)
    print(f"{name:34s} one colour on {most:6.1%} {'EMPTY' if most > .995 else 'drawn'}", flush=True); return im, most > .995
def keep(name, im): im.resize((360, int(im.height * 360 / im.width))).save(f"out/{name}.jpg", quality=80)
apk = glob.glob("apk/*.apk")[0]; print(adb("install", "-r", "-g", apk, t=300)); adb("root"); time.sleep(3); adb("wait-for-device"); time.sleep(20)
sh(f"am start -W -n {A}"); time.sleep(45); im, _ = look("first start"); keep("0_start", im)
def renderer(): return [l.split()[1] for l in sh("ps -A | grep sandboxed_process").splitlines() if "webview" in l]
def home(): sh("input keyevent 3"); time.sleep(3)
def back(): sh(f"am start -W -n {A}")
def trims(*levels):
    for level in levels: print("  trim", level, sh(f"am send-trim-memory {P} {level}").strip()[:120]); time.sleep(1)
print("renderer", renderer(), sh("dumpsys webviewupdate | head -5"))
n = 0; bad = 0
def case(name, away):
    global n, bad
    for turn in range(3):
        home(); away(); back(); time.sleep(.7); _, e0 = look(f"{name} {turn} after 0.7 s"); time.sleep(2.5); im, e = look(f"{name} {turn} after 3 s"); n += 1; bad += e
        if e or turn == 0: keep(f"{name.replace(' ', '_')}_{turn}{'_EMPTY' if e else ''}", im)
        if e: time.sleep(4); look("   4 s later"); sh("input tap 540 1200"); time.sleep(1); look("   after a touch")
case("memory trimmed", lambda: trims("HIDDEN", "BACKGROUND", "COMPLETE"))
def frozen():
    trims("COMPLETE"); pids = renderer(); sh("kill -STOP " + " ".join(pids)); time.sleep(4)
    import threading; threading.Timer(2.2, lambda: sh("kill -CONT " + " ".join(pids))).start()
case("page frozen a while", frozen)
def names(): return [l.split()[-1] for l in sh("ps -A -o PID,NAME | grep sandboxed_process").splitlines() if "webview" in l]
def cold():
    for name in names(): print("  freeze", sh(f"am freeze --sticky {name}").strip()[:160])
    pids = renderer(); print("  state", [sh(f"cat /proc/{p}/cgroup; cat /sys/fs/cgroup$(cut -d: -f3 /proc/{p}/cgroup)/cgroup.freeze").split()[-1] for p in pids])
case("frozen by Android", cold)
def recents(): sh(f"am start -W -n {A}"); time.sleep(1); sh("input keyevent 187"); time.sleep(2)
case("recent apps", recents)
def dark(): sh("input keyevent 26"); time.sleep(4); sh("input keyevent 26"); sh("wm dismiss-keyguard"); time.sleep(1)
print(f"RESULT {bad} of {n} times empty"); print(sh("logcat -d | grep -iE 'mesa-page|the window is empty' | tail -30"))
log(r"FATAL|Fatal signal", 20, 200)
