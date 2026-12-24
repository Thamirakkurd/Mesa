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
for k, x in (("h", 226), ("j", 268), ("k", 309)): press(x, 712, 1.5, "key " + k, 80)
time.sleep(4); keep("55_keys"); sh("input text 'abc'"); time.sleep(5); keep("56_text")
t = clock(); sh("input -d 0 keyevent 4"); time.sleep(8); keep("57_back_0"); state("back at 0"); full("c", t)
sh("input keyevent 4"); time.sleep(5); keep("58_back"); state("back"); print(sh("logcat -d -b crash | tail -30"))
