"""Freeze the page's process for 7 s while Mesa comes back, and look every half second."""
from phone import *
import glob, threading
A = f"{P}/.MainActivity"
def look(name):
    raw = adb("exec-out", "screencap", "-p", raw=True); im = Image.open(io.BytesIO(raw)).convert("RGB")
    w, h = im.size; small = im.crop((0, int(h * .06), w, int(h * .97))).resize((108, 210)); most = max(small.getcolors(99999))[0] / (108 * 210)
    print(f"{time.time()-T0:6.2f}  {name:20s} one colour on {most:6.1%} {'EMPTY' if most > .995 else 'drawn'}", flush=True); return im
apk = glob.glob("apk/*.apk")[0]; print(adb("install", "-r", "-g", apk, t=300)); adb("root"); time.sleep(3); adb("wait-for-device"); time.sleep(20); T0 = time.time()
sh(f"am start -W -n {A}"); time.sleep(45); look("first start")
def renderer(): return [l.split()[1] for l in sh("ps -A | grep sandboxed_process").splitlines() if "webview" in l]
pid = sh(f"pidof {P}").split()[0]
for turn in range(2):
    sh("input keyevent 3"); time.sleep(3); sh(f"am send-trim-memory {P} COMPLETE"); time.sleep(1); pids = renderer(); sh("kill -STOP " + " ".join(pids)); print("stopped", pids); time.sleep(3); sh("logcat -c")
    T0 = time.time(); threading.Timer(7, lambda: (sh("kill -CONT " + " ".join(pids)), print(f"{time.time()-T0:6.2f}  going again"))).start()
    print(sh(f"date +%H:%M:%S.%N; am start -W -n {A}").replace("\n", " ")[:300]); 
    for i in range(18): look(f"turn {turn}"); time.sleep(.25)
    print("MAIN", sh(f"cat /proc/{pid}/task/{pid}/wchan /proc/{pid}/task/{pid}/stat").strip()[:200])
    time.sleep(3); look("later"); print(sh(f"logcat -d --pid={pid} -v time | grep -vE 'mesa-native|FrameMon' | tail -45")[:5200]); print(sh("logcat -d -v time | grep -E 'mesa-page|ANR|not responding|cr_' | tail -20")[:2500])
