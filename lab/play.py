"""The finished game on a real ARM Android."""
from phone import *
import glob, os, sys
T0 = time.time(); say = lambda *a: print(f"[{int(time.time() - T0)} s] ANDROID", *a, flush=True)
def keep(n):
    im = Image.open(io.BytesIO(adb("exec-out", "screencap", "-p", raw=True))).convert("RGB"); im.resize((540, int(im.height * 540 / im.width))).save(f"out/{n}.jpg", quality=85); say("KEPT", n)
f, app = sys.argv[1:3]
sh("settings put system screen_off_timeout 3600000; settings put global hide_error_dialogs 1"); say(adb("install", "-r", "-g", f, t=300).strip()[-300:])
say(sh(f"cmd package resolve-activity --brief {app}")); sh("logcat -c"); say(sh(f"monkey -p {app} -c android.intent.category.LAUNCHER 1")[-200:])
time.sleep(12); keep("50_game_0")
size = [int(n) for n in re.findall(r"\d+", sh("wm size").split(":")[-1])]; say("size", size); w, h = size
def at(x, y): return int(x / 720 * w), int(h - (1280 - y) / 720 * w)
a, b = at(210, 1030), at(150, 930)
sh(f"input motionevent DOWN {a[0]} {a[1]}; input motionevent MOVE {b[0]} {b[1]}"); time.sleep(0.8); keep("50_game_1"); time.sleep(0.8); sh(f"input motionevent UP {b[0]} {b[1]}"); keep("50_game_2")
j = at(545, 1030); sh(f"input swipe {j[0]} {j[1]} {j[0]} {j[1]} 250 &"); time.sleep(0.25); keep("50_game_3"); time.sleep(1)
print(sh("logcat -d | grep -iE 'godot|vulkan|FATAL' | grep -v 'W/' | tail -40")); say("runs:", sh(f"pidof {app}")); say(sh(f"dumpsys gfxinfo {app} | head -20")[:300])
