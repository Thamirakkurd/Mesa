"""The finished game on a real ARM Android."""
from phone import *
import glob, os, sys
T0 = time.time(); say = lambda *a: print(f"[{int(time.time() - T0)} s] ANDROID", *a, flush=True)
def keep(n):
    im = Image.open(io.BytesIO(adb("exec-out", "screencap", "-p", raw=True))).convert("RGB"); im.resize((540, int(im.height * 540 / im.width))).save(f"out/{n}.jpg", quality=85); say("KEPT", n)
f, app = sys.argv[1:3]
sh("settings put system screen_off_timeout 3600000; settings put global hide_error_dialogs 1"); say(adb("install", "-r", "-g", f, t=300).strip()[-300:])
say(sh(f"cmd package resolve-activity --brief {app}")); sh("logcat -c"); say(sh(f"monkey -p {app} -c android.intent.category.LAUNCHER 1")[-200:])
for i in range(4): time.sleep(8); keep(f"50_game_{i}")
print(sh("logcat -d | grep -iE 'godot|vulkan|FATAL|AndroidRuntime' | tail -60")); say("runs:", sh(f"pidof {app}"))
