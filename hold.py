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
time.sleep(4); do("open", 4); D = next((l.split()[1] for l in said if l.startswith("DISPLAY")), "?"); print("DISPLAY", D)
def page(): sh("am start -W --display 0 -a android.intent.action.VIEW -d http://10.0.2.2:5173/words.html -n com.android.chrome/com.google.android.apps.chrome.Main")
def there(): return sh(f"am start -W --display {D} -n {C}/com.android.contacts.activities.PeopleActivity")
def field(): sh("input -d 0 tap 540 201")  # Chrome's address
def search(): sh(f"input -d {D} tap 500 180")  # Contacts' search at 320 dpi
def clean():
    # what Contacts asks for first
    for _ in range(3):
        sh("uiautomator dump /sdcard/u.xml"); x = sh("cat /sdcard/u.xml")
def begin(policy):
    sh(f"am force-stop {C}"); sh("am force-stop com.android.chrome"); do(f"policy {policy}"); print(there()[-200:]); time.sleep(2); page(); time.sleep(12); print("ON", sh("am stack list | grep -E visible=true | cut -c1-160")); field(); print("up", until(shown, 25)); time.sleep(2)
sh(f"am start -W --display 0 -n {C}/com.android.contacts.activities.PeopleActivity"); time.sleep(6); keep("first"); print("FIRST", sh("dumpsys window displays | grep mCurrentFocus")); print(sh(f"dumpsys package {C} | grep -E 'granted=false'")); sh("input -d 0 keyevent 4"); time.sleep(2); keep("first2"); print("FIRST", sh("dumpsys window displays | grep mCurrentFocus"))
page(); time.sleep(20); keep("first3")
for policy in (2, 0):
    print(f"######## policy {policy}", flush=True); begin(policy); state("1 the user has the keyboard"); keep(f"p{policy}_1")
    search(); time.sleep(4); state("2 Mesa tapped a text field"); keep(f"p{policy}_2")
    field(); time.sleep(3); state("3 the user tapped his field again"); keep(f"p{policy}_3")
    do("flash 60", 3); state("4 after a flash of focus"); keep(f"p{policy}_4")
    field(); time.sleep(3); state("5 the user tapped again"); keep(f"p{policy}_5")
print("######## held focus", flush=True); begin(2); state("1 the user has the keyboard"); do("far", 2); state("2 the far window holds the focus"); keep("h_2")
search(); time.sleep(4); state("3 Mesa tapped a text field"); keep("h_3")
sh(f"screencap -d {D} -p /sdcard/far.png"); print(sh(f"uiautomator dump --windows /sdcard/w.xml; grep -o 'display id=\"[0-9]*\"' /sdcard/w.xml"))
sh("input -d 0 tap 300 1713; input -d 0 tap 731 2021"); time.sleep(1); keep("h_4"); state("4 the user goes on writing")
do("nofar", 3); state("5 the focus is let go while the keyboard is open"); keep("h_5")
do("flash 60", 3); state("6 after a flash"); keep("h_6"); field(); time.sleep(3); state("7 the user tapped again"); keep("h_7")
print("######## held, then let go without a keyboard", flush=True); begin(2); do("far", 2); search(); time.sleep(3); sh("input -d 0 keyevent 4"); time.sleep(3); state("1 the user closed the keyboard"); do("nofar", 3); state("2 the focus is let go")
do("flash 60", 3); state("3 after a flash"); field(); time.sleep(3); state("4 the user tapped"); keep("n_4")
print("######## click for the user", flush=True); begin(2); search(); time.sleep(4); state("1 taken"); do("flash 60", 2); state("2 flash"); sh("input -d 0 keyevent 0"); time.sleep(1); state("3")
do("end")
