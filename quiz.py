"""Game mode with a real game, and a translation by a service that is slow the first time."""
exec(open("select.py").read().split('sh("input keyevent 219"); time.sleep(5); keep("32_open"); f = film("quiz", 110); time.sleep(1); say("start the game mode")
for i in range(12): time.sleep(4); keep(f"33_{i}")
print("BUTTONS", where()); print("WISH", time.time(), flush=True); say("always tap Egypt"); time.sleep(40); keep("34_wish"); print("BUTTONS", where())
say("stop"); time.sleep(2); keep("35_stopped"); fetch(f, "quiz"); print("STOPPED", where())
sh("am start -W -a android.intent.action.VIEW -d http://10.0.2.2:5173/fair.html -n com.android.chrome/com.google.android.apps.chrome.Main"); time.sleep(8); keep("40_fair"); say("start the game mode"); time.sleep(14); keep("41_fair"); print("FAIR", where())
sh("input keyevent 219"); time.sleep(5); keep("42_panel"); dumpmesa()
print(open("out/site.log").read()[-4500:]); print(sh("logcat -d -b crash | tail -30"))
