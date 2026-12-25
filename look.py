from phone import *
import glob, os, sys
T0 = time.time(); A = f"{P}/.MainActivity"; F = f"/data/data/{P}/files"
def keep(n):
    raw = adb("exec-out", "screencap", "-p", raw=True)
    try: im = Image.open(io.BytesIO(raw)).convert("RGB"); im.resize((540, int(im.height * 540 / im.width))).save(f"out/{n}.jpg", quality=80); say("KEPT", n)
    except Exception as e: say("no picture", n, e)
say = lambda *a: print(f"[{int(time.time() - T0)} s]", *a, flush=True)
def press(label, exact=False, last=False, wait=2):
    f = [n for n in ui() if (n["t"].lower() == label.lower() if exact else label.lower() in n["t"].lower())]
    if not f: say("!! not there:", label, [n["t"][:26] for n in ui()][:45]); return False
    n = f[-1 if last else 0]; sh(f"input tap {n['x']} {n['y']}"); time.sleep(wait); return True
say(adb("install", "-r", "-g", glob.glob("apk/*.apk")[0], t=300).strip()[-200:]); adb("logcat", "-G", "16M")
sh("settings put system screen_off_timeout 3600000; settings put global hide_error_dialogs 1")
sh(f"am start -W -n {A}"); time.sleep(30); keep("01_first"); say([n["t"][:40] for n in ui()][:40])
for i in range(90):
    t = sh(f"ls -la {F} | head -40; cat {F}/ubuntu/.mesa-rootfs; ls {F}/ubuntu/usr/bin/git {F}/ubuntu/usr/bin/node {F}/ubuntu/usr/bin/ffmpeg 2>&1")
    if i % 6 == 0: say(t[-700:])
    if t.count("No such") == 0 and "ffmpeg" in t: break
    time.sleep(10)
say("Ubuntu:", sh(f"cat {F}/ubuntu/etc/os-release | head -3; ls {F}/ubuntu/usr/local/bin; ls -la {F}/ubuntu/usr/bin/ls")); keep("02_ubuntu")
exec(open("more.py").read())
