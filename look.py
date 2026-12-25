from phone import *
import glob, os, sys
T0 = time.time(); A = f"{P}/.MainActivity"; F = f"/data/data/{P}/files"; D = 2.625
say = lambda *a: print(f"[{int(time.time() - T0)} s]", *a, flush=True)
def keep(n):
    raw = adb("exec-out", "screencap", "-p", raw=True)
    try: im = Image.open(io.BytesIO(raw)).convert("RGB"); im.resize((540, int(im.height * 540 / im.width))).save(f"out/{n}.jpg", quality=80); say("KEPT", n)
    except Exception as e: say("no picture", n, e)
    subprocess.run(["bash", "share.sh"], capture_output=True)
def press(x, y, wait=2): sh(f"input tap {int(x * D)} {int(y * D)}"); time.sleep(wait)
def typed(c, wait=6): sh("input text " + "'" + c.replace(" ", "%s").replace("'", "") + "'"); time.sleep(1); sh("input keyevent 66"); time.sleep(wait)
say(adb("install", "-r", "-g", glob.glob("old/*.apk")[0], t=300).strip()[-200:]); adb("logcat", "-G", "16M")
sh("settings put system screen_off_timeout 3600000; settings put global hide_error_dialogs 1")
sh(f"am start -W -n {A}"); time.sleep(30); keep("01_first"); print(sh("uiautomator dump /sdcard/u.xml; ls -la /sdcard/u.xml")[:300])
for i in range(60):
    if "24.04" in sh(f"cat {F}/ubuntu/.mesa-rootfs"): break
    time.sleep(5)
print("LINKS", sh(f"ls -la /data/user /data/data | head -8; echo in the app:; nsenter -t $(pidof {P} | cut -d' ' -f1) -m -- /system/bin/ls -la /data/user /data/data; mount | grep -E ' /data' | head; ls -la {F}/ubuntu/usr/bin/perl* {F}/ubuntu/.l2s | head -12"))
say("Ubuntu there:", sh(f"cat {F}/ubuntu/.mesa-rootfs; head -3 {F}/ubuntu/etc/os-release")); exec(open(os.environ.get("MORE", "more.py")).read())
