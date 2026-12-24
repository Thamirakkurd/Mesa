"""What the whole test left open: many pages, Try again after a crash, and the phone asleep."""
WHO = open("who").read().strip()
exec(open("live.py").read().split("# While the helper")[0].replace('choose("star")', 'choose(WHO)'))
ID = apps[WHO][1]
adb("logcat", "-c"); button("Draft UI", .6); wait_live("70"); time.sleep(15); keep("70_live")
if WHO == "seal": press(194, 678, 6, "Close of the guide"); keep("70_guide_gone")
tap(*PAGES, 1.5, "all pages")
for i in range(5): time.sleep(50); keep(f"71_pages_{i}")
print(sh("logcat -d -s mesa-live | tail -5"))
tap(300, 640, 25, "the third page"); keep("72_page"); print("live", is_live())
note("crash", f"am crash $(pidof {ID})"); time.sleep(12); keep("73_crashed"); tap(206, 675, 30, "Try again"); keep("74_again"); print("live", is_live())
sh("input keyevent 223"); time.sleep(12); sh("input keyevent 224"); time.sleep(1); sh("wm dismiss-keyguard"); time.sleep(8); keep("75_after_sleep"); print("live", is_live())
press(206, 400, 3, "the app"); keep("76_touched"); print(sh("logcat -d -b crash | tail -40"))
