"""Only typing in a live app, with everything that Android writes down meanwhile."""
exec(open("live.py").read().split("# While the helper")[0].replace('choose("star")', 'choose("seal")'))
def full(name, since):
    open(f"out/full_{name}.txt", "w").write("\n".join(x[:900] for x in adb("logcat", "-d", "-v", "time", "-T", since, t=90).splitlines())[-3000000:])
def clock(): return sh("date '+%m-%d %H:%M:%S.000'").strip()
def state(what): note(what, "dumpsys input_method | grep -E 'mCurTokenDisplayId|mInputShown|mCurClient=|mImeWindowVis' | head -6; dumpsys window displays | grep -E 'mCurrentFocus|mDisplayId=|imeLayeringTarget|imeInputTarget|imeControlTarget' | head -20; dumpsys display | grep -c mesa-live")
def press(x, y, wait=2, what="", ms=180):
    print(f"[{int(time.time() - T0)} s] press {what}", flush=True); x, y = int(x * D), int(y * D); sh(f"input swipe {x} {y} {x} {y} {ms}"); time.sleep(wait)
button("Draft UI", .6); 
for i in range(12):
    time.sleep(9)
    if is_live(): time.sleep(20); break
keep("50_live"); press(194, 678, 6, "Close of the guide"); keep("51_guide_gone"); state("before")
t = clock(); press(206, 329, 2, "the text box"); keep("52_after_2"); state("2 s"); time.sleep(6); keep("53_after_8"); state("8 s")
full("a", t); t = clock(); press(206, 329, 10, "the text box again", 300); keep("54_again"); state("again"); full("b", t)
KEY = lambda x, y: (14 + (x * .932), 802 - (890 - y) * .932)
for k, x in (("h", 226), ("j", 268), ("k", 309)): press(*KEY(x, 712), 1.5, "key " + k, 80)
time.sleep(3); keep("55_keys"); sh("input text 'abc'"); time.sleep(4); keep("56_text"); state("typed")
sh("input keyevent 4"); time.sleep(4); keep("57_keyboard_gone"); state("keyboard gone")
press(180, 848, 5, "Mesa's box"); sh("input text 'xyz'"); time.sleep(4); keep("58_mesas_box"); state("Mesa's box")
sh("input -d 0 keyevent 4"); time.sleep(4); keep("59_back"); press(206, 329, 6, "the text box"); keep("60_app_again"); state("app again")
sh("input -d 0 keyevent 4"); time.sleep(4); keep("61_back_0"); state("back at 0"); print("live", is_live())
t = clock(); sh("input -d 0 keyevent 4"); time.sleep(1.2); keep("62_back_1"); time.sleep(5); keep("63_back_5"); print("live", is_live()); full("c", t)
print(sh("logcat -d -b crash | tail -30"))
