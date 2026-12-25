"""The finished game on a real ARM Android."""
from phone import *
import glob, os, sys
T0 = time.time(); say = lambda *a: print(f"[{int(time.time() - T0)} s] ANDROID", *a, flush=True)
def keep(n):
    im = Image.open(io.BytesIO(adb("exec-out", "screencap", "-p", raw=True))).convert("RGB"); im.resize((540, int(im.height * 540 / im.width))).save(f"out/{n}.jpg", quality=85); say("KEPT", n)
f, app = sys.argv[1:3]
sh("settings put system screen_off_timeout 3600000; settings put global hide_error_dialogs 1"); say(adb("install", "-r", "-g", f, t=300).strip()[-300:])
main = sh(f"cmd package resolve-activity --brief {app}").split()[-1]; say(main)
w, h = [int(n) for n in re.findall(r"\d+", sh("wm size").split(":")[-1])]
def at(x, y): return int(x / 720 * w), int(h - (1280 - y) / 720 * w)
def attempt(n, more=""):
    say("====", n); sh(f"am force-stop {app}; logcat -c; logcat -G 16M"); say(sh(f"am start -W -n {main} {more}")[-300:]); time.sleep(12); keep(f"5{n}_game_0")
    a, b = at(210, 1030), at(150, 930)
    sh(f"input motionevent DOWN {a[0]} {a[1]}; input motionevent MOVE {b[0]} {b[1]}"); time.sleep(0.8); keep(f"5{n}_game_1"); time.sleep(0.8); sh(f"input motionevent UP {b[0]} {b[1]}"); keep(f"5{n}_game_2")
    j = at(545, 1030); sh(f"input swipe {j[0]} {j[1]} {j[0]} {j[1]} 250 &"); time.sleep(0.25); keep(f"5{n}_game_3"); time.sleep(1)
    alive = sh(f"pidof {app}").strip(); say("runs:", alive); open(f"out/logcat_{n}.txt", "w").write(sh("logcat -d -v time | tail -1500")); open(f"out/crash_{n}.txt", "w").write(sh("logcat -d -b crash | tail -200; ls /data/tombstones; head -60 /data/tombstones/tombstone_00") + sh(f"dumpsys activity exit-info {app} | head -60"))
    return alive
if not attempt(0): attempt(1, "--esa command_line_params '--rendering-method,gl_compatibility'")
