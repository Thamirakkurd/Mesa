from phone import *
import base64, gzip, json, os
exec(open("drive.py").read().split("def sheet():")[0])   # install, settings, service, open the sheet
P2 = [("net","-a android.settings.WIRELESS_SETTINGS"),("display","-a android.settings.DISPLAY_SETTINGS"),("dark","-a android.settings.DARK_THEME_SETTINGS"),("bt","-a android.settings.BLUETOOTH_SETTINGS"),("wifi","-a android.settings.WIFI_SETTINGS"),
 ("sound","-a android.settings.SOUND_SETTINGS"),("notif","-a android.settings.ALL_APPS_NOTIFICATION_SETTINGS"),("location","-a android.settings.LOCATION_SOURCE_SETTINGS"),("battery","-a android.settings.BATTERY_SAVER_SETTINGS"),("date","-a android.settings.DATE_SETTINGS"),
 ("settings","-a android.settings.SETTINGS"),("about","-a android.settings.DEVICE_INFO_SETTINGS"),("a11y","-a android.settings.ACCESSIBILITY_SETTINGS"),("contacts","-n com.google.android.contacts/com.android.contacts.activities.PeopleActivity"),
 ("newcontact","-a android.intent.action.INSERT -t vnd.android.cursor.dir/contact"),("alarm","-a android.intent.action.SHOW_ALARMS"),("dial","-a android.intent.action.DIAL"),("sms","-a android.intent.action.SENDTO -d sms:5551234"),("calendar","-a android.intent.action.MAIN -c android.intent.category.APP_CALENDAR"),("home","-a android.intent.action.MAIN -c android.intent.category.HOME")]
for _ in range(4):
    if any(n["t"] == "Start" for n in ui()): tap("Start", exact=True, wait=20); break
    time.sleep(3)
for name, how in P2:
    adb("logcat", "-c"); sh(f"am start --activity-clear-task {how}"); time.sleep(9)
    raw = adb("logcat", "-d", "-v", "raw", "-s", "mesatree")
    trees, cur = [], []
    for l in raw.splitlines():
        at, _, part = l.partition("|")
        if at == "0" and cur: trees.append("".join(cur)); cur = []
        if at.isdigit(): cur.append(part)
    if cur: trees.append("".join(cur))
    x = sh("uiautomator dump /data/local/tmp/u.xml >/dev/null 2>&1; cat /data/local/tmp/u.xml")
    data = base64.b64encode(gzip.compress(json.dumps(dict(trees=trees[-3:], xml=x)).encode())).decode()
    print("PAGE", name, len(trees), len(x))
    for i in range(0, len(data), 4000): print("DATA", name, data[i:i+4000])
    shot("p_" + name); time.sleep(4)
import signal; os.killpg(ENGINE.pid, signal.SIGKILL)
