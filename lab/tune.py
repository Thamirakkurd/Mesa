"""The sliders in the running game on a real ARM Android, with the whole Mesa beside it."""
from phone import *
import glob, os, sys
T0 = time.time(); say = lambda *a: print(f"[{int(time.time() - T0)} s] ANDROID", *a, flush=True)
def keep(n):
    im = Image.open(io.BytesIO(adb("exec-out", "screencap", "-p", raw=True))).convert("RGB"); im.resize((540, int(im.height * 540 / im.width))).save(f"out/{n}.jpg", quality=88); say("KEPT", n)
f, app = sys.argv[1:3]; P = "com.thamir.mesa"; FILES = f"/data/data/{P}/files"; R = f"{FILES}/workspace/shop"
sh("settings put system screen_off_timeout 3600000; settings put global hide_error_dialogs 1; settings put secure immersive_mode_confirmations confirmed"); say(adb("install", "-r", "-g", glob.glob("mesaapk/*.apk")[0], t=300).strip()[-300:])
sh(f"am start -W -n {P}/.MainActivity"); time.sleep(25); keep("60_mesa"); own = sh(f"stat -c %u:%g {FILES}/mesa.db").strip(); say("own", own)
adb("push", "data/workspace/shop", "/data/local/tmp/shop", t=100); open("inst", "w").write(f"{app}\n{int(time.time() * 1000)}"); adb("push", "inst", "/data/local/tmp/inst"); W = f"{FILES}/ubuntu/opt/mesa-android/work/shop"
say(sh(f"mkdir -p {FILES}/workspace {W}; cp -R /data/local/tmp/shop {R}; cp /data/local/tmp/inst {W}/installed; chown -R {own} {FILES}/workspace {FILES}/ubuntu; restorecon -R {FILES}/workspace; touch -d 2026-12-01 {R}/hero.gd; ls -la {R}/hero.gd; cat {W}/installed"))
say(adb("install", "-r", "-g", "-i", P, f, t=300).strip()[-300:]); say(sh(f"pm list packages -i | grep mesatest"))
main = sh(f"cmd package resolve-activity --brief {app}").split()[-1]; say(main); w, h = [int(n) for n in re.findall(r"\d+", sh("wm size").split(":")[-1])]; D = 420 / 160
def start(n):
    sh(f"am force-stop {app}; logcat -c; logcat -G 16M"); say(sh(f"am start -W -n {main}")[-200:]); time.sleep(24); keep(f"{n}_begin"); say(sh("logcat -d -v brief | grep -iE 'godot|mesa_tune|SCRIPT|JavaClass' | grep -vE 'CompositionEngine|Vulkan' | tail -25")[-3000:])
def tap(x, y): sh(f"input tap {int(x)} {int(y)}")
def hero(): return sh(f"grep export_range {R}/hero.gd; ls -la {R}/hero.gd")
def bar(): return int(re.findall(r"\d+", sh("dumpsys window | grep -m1 -E 'mStable|InsetsSource.*statusBars.*frame'"))[-1] or 0) if False else 0
start("61")
# The small button stands at the top right, below the bar or the camera.
im = Image.open(io.BytesIO(adb("exec-out", "screencap", "-p", raw=True))).convert("RGB")
def small(im):
    """The three dark lines of the button in its light circle."""
    x = int(w - 35 * D); best = []
    for y in range(int(12 * D), int(130 * D)):
        r, g, b = im.getpixel((x, y))
        if r < 90 and g < 90: best.append(y)
    return (x, (best[0] + best[-1]) // 2) if best else (x, int(35 * D))
x, y = small(im); say("button", x, y); sh("input tap %d %d" % (x, y)); time.sleep(0.12); keep("62_grows"); time.sleep(1); keep("63_open")
top = y - 23 * D; left = 12 * D + 18 * D; wide = w - 60 * D; row = lambda i: top + (10 + 61 * i + 47) * D
say(sh(f"input swipe {int(left + wide * .357)} {int(row(0))} {int(left + wide * .8)} {int(row(0))} 700")); time.sleep(.4); sh(f"input swipe {int(left + wide * .42)} {int(row(1))} {int(left + wide * .9)} {int(row(1))} 500"); time.sleep(.5); keep("64_moved")
foot = top + (10 + 61 * 3 + 12 + 23) * D
tap(left + 60 * D, foot); time.sleep(.6); keep("65_keep"); say("AFTER KEEP", hero()); time.sleep(2.5); keep("66_kept")
say(sh("logcat -d -v brief | grep -iE 'mesa_daemon|TuneDoor|numbers|FATAL|AndroidRuntime' | tail -20")[-2500:])
sh(f"input swipe {int(left + wide * .5)} {int(row(2))} {int(left + wide * .1)} {int(row(2))} 400"); time.sleep(.4); keep("67_gravity"); tap(w - (12 + 16 + 46 + 8 + 40) * D, foot); time.sleep(.5); keep("68_undone"); say("AFTER UNDO", hero())
tap(w - (12 + 16 + 23) * D, foot); time.sleep(.8); keep("69_closed")
# The hero jumps with the new numbers, and they are still there after a new start.
j = (int(545 / 720 * w), int(h - 250 / 720 * w)); sh(f"input swipe {j[0]} {j[1]} {j[0]} {j[1]} 250 &"); time.sleep(.45); keep("70_jump")
start("71"); tap(x, y); time.sleep(1); keep("72_again")
open("out/logcat_tune.txt", "w").write(sh("logcat -d -v time | tail -2500"))
