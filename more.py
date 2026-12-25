for name in ("Menu", "Tools", "Programs"): press(name, last=(name == "Menu"), wait=3)
time.sleep(8); keep("03_programs"); say([n["t"][:40] for n in ui()][:40])
press("Find any program", wait=1); sh("input text sox"); time.sleep(3); sh("input keyevent 4"); time.sleep(2); keep("04_find"); press("Install", exact=True, wait=5); keep("05_installing")
for i in range(100):
    t = " | ".join(n["t"][:50] for n in ui())
    if i % 4 == 0: say(t[:500])
    if "14.9" in t and "…" not in t and "Install" not in t: break
    if "could not" in t or "did not" in t: break
    time.sleep(6)
keep("06_installed"); say(sh(f"ls -la {F}/programs {F}/programs/usr/bin/sox* | head -40; cat {F}/programs/.mesa-programs; cat {F}/ubuntu/usr/local/bin/sox"))
press("Terminal", last=True, wait=6); keep("07_terminal")
def typed(c, wait=6): sh("input text '" + c.replace(" ", "%s") + "'"); sh("input keyevent 66"); time.sleep(wait)
typed("sox -n a.wav synth 1 sine 440 && ls -la a.wav; soxi a.wav"); keep("08_sox"); typed("ls --version; head -3 /etc/os-release; git --version; node --version"); keep("09_versions"); say(sh(f"find {F}/workspace -name a.wav -exec ls -la {{}} ;"))
