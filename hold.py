import subprocess, time, re, threading
def adb(*a, t=60): return subprocess.run(["adb", *a], capture_output=True, text=True, timeout=t).stdout
def sh(c, t=60): return adb("shell", c, t=t)
def keep(n): sh(f"screencap -p /sdcard/{n}.png"); adb("pull", f"/sdcard/{n}.png", f"/tmp/{n}.png"); from PIL import Image; im = Image.open(f"/tmp/{n}.png").convert("RGB"); im.resize((360, 800)).save(f"out/{n}.jpg", quality=80)
P = subprocess.Popen(["adb", "shell", "CLASSPATH=/data/local/tmp/hold.jar app_process /system/bin Hold"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1)
said = []
def hear():
    for l in P.stdout: said.append(l.strip()); print("  HOLD", l.strip(), flush=True)
threading.Thread(target=hear, daemon=True).start()
def do(c, wait=1.0): P.stdin.write(c + "\n"); P.stdin.flush(); time.sleep(wait)
def state(what):
    ime = sh("dumpsys input_method"); f = lambda k: (re.findall(k + r"=(\S+)", ime) or ["?"])[0]
    focus = re.findall(r"(Display: mDisplayId=\d+|mCurrentFocus=.*)", sh("dumpsys window displays"))
    ime_win = "imeshown" if re.search(r"InputMethod[^\n]*\n(?:[^\n]*\n){0,40}?[^\n]*isOnScreen=true", sh("dumpsys window InputMethod")) else "no ime window"
    print(f"== {what}: mInputShown={f('mInputShown')} hiddenByPolicy={f('mImeHiddenByDisplayPolicy')} client={f('mCurClient')} focusedWindow={f('mFocusedWindow')} {ime_win} | " + " ; ".join(x.replace("Display: mDisplayId=", "D") for x in focus), flush=True)
def until(c, s=20):
    for _ in range(s):
        if c(): return True
        time.sleep(1)
    return False
shown = lambda: "mInputShown=true" in sh("dumpsys input_method | grep mInputShown")
C = "com.google.android.contacts"
sh("settings put secure show_ime_with_hard_keyboard 1; settings put system screen_off_timeout 1800000; settings put global hide_error_dialogs 1"); sh("echo 'chrome --disable-fre --no-default-browser-check --no-first-run' > /data/local/tmp/chrome-command-line; am set-debug-app --persistent com.android.chrome; pm grant com.android.chrome android.permission.POST_NOTIFICATIONS")
for p in ("POST_NOTIFICATIONS", "READ_CONTACTS", "WRITE_CONTACTS"): sh(f"pm grant {C} android.permission.{p}")
time.sleep(4)
def page(): sh("am start -W --display 0 -a android.intent.action.VIEW -d http://10.0.2.2:5173/words.html -n com.android.chrome/com.google.android.apps.chrome.Main")
def field(): sh("input -d 0 tap 540 201")
def ts(n): open(f"out/{n}.txt", "w").write(sh("dumpsys SurfaceFlinger --timestats -dump -enable; dumpsys thermalservice | grep -m1 'Thermal Status'"))
sh(f"am start -W --display 0 -n {C}/com.android.contacts.activities.PeopleActivity"); time.sleep(6); sh("input -d 0 keyevent 4"); page(); time.sleep(20)
ts("ts1"); [sh("input swipe 540 1500 540 700 300; input swipe 540 700 540 1500 300") for _ in range(8)]; ts("ts2")
for name, how in (("A", "open"), ("B", "open quiet")):
    n = len([l for l in said if l.startswith("DISPLAY")]); do(how, 4); D = [l.split()[1] for l in said if l.startswith("DISPLAY")][-1]; do("policy 2"); print(f"######## {name} display {D}", flush=True)
    def look(what): state(what); print("   D2 texts:", re.findall(r'display id="%s".*?</display>' % D, sh("uiautomator dump --windows /sdcard/w.xml >/dev/null; cat /sdcard/w.xml"), re.S)[:1] and [t for t in re.findall(r'text="([^"]+)"', re.findall(r'display id="%s".*?</display>' % D, sh("cat /sdcard/w.xml"), re.S)[0])][:12], flush=True)
    sh(f"am force-stop {C}; am force-stop com.android.chrome"); sh(f"am start -W --display {D} -n {C}/com.android.contacts.activities.PeopleActivity"); time.sleep(3); page(); time.sleep(12); field(); print("up", until(shown, 25)); time.sleep(3)
    look("1 the user has the keyboard"); keep(f"{name}_1")
    sh(f"input -d {D} tap 500 100"); time.sleep(5); look("2 Mesa tapped a text field"); keep(f"{name}_2")
    for x, y in ((851, 2021), (843, 1713)): sh(f"input -d 0 tap {x} {y}"); time.sleep(0.5)
    time.sleep(2); look("3 the user writes on"); keep(f"{name}_3")
    field(); time.sleep(3); state("4 the user taps his field again"); keep(f"{name}_4")
    for x, y in ((731, 2021), (275, 1713)): sh(f"input -d 0 tap {x} {y}"); time.sleep(0.5)
    time.sleep(2); state("5 and writes"); keep(f"{name}_5")
    sh(f"input -d {D} keyevent 29"); time.sleep(2); look("6 Mesa sent the key a"); keep(f"{name}_6")
    sh(f"input -d {D} keyevent 4"); time.sleep(3); look("7 Mesa went back"); keep(f"{name}_7")
    sh("input -d 0 keyevent 4"); time.sleep(3); state("8 the user closed his keyboard"); field(); time.sleep(3); state("9 the user taps his field"); keep(f"{name}_9")
    do("close", 2)
do("end")
