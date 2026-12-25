def tools(limit=70):
    press(273, 822, 6); press(372, 58, 2); press(247, 238, 4); t0 = time.time()
    for i in range(limit):
        t = sh(f"ls {U}/usr/bin/git {U}/usr/bin/node {U}/usr/bin/ffmpeg 2>&1; ps -A -o ARGS | grep -E 'apt-get|dpkg' | grep -v grep | head -3 | cut -c1-150")
        if i % 5 == 0: say(t[-400:])
        if "No such" not in t and "apt-get" not in t: break
        time.sleep(8)
    say("tools after", int(time.time() - t0), "No such" not in t)
U = F + "/ubuntu"
tools(); keep("02_old_tools")
press(206, 400, 2); typed("echo mine > /root/mine.txt; ln /root/mine.txt /root/mine2.txt; apt-get install -y -qq jq > /dev/null 2>&1; jq --version; git --version; node --version", 40); keep("03_old")
typed("curl -fsSL https://claude.ai/install.sh | bash > /tmp/c.log 2>&1; claude --version", 90); keep("04_claude")
sh(f"am force-stop {P}"); time.sleep(2); say(adb("install", "-r", "-d", "-g", glob.glob("apk/*.apk")[0], t=300).strip()[-200:]); sh(f"am start -W -n {A}"); time.sleep(20); keep("05_new_mesa")
press(273, 822, 8); press(206, 400, 2); typed("cat /root/mine2.txt; git --version; claude --version; apt-get update -qq; apt-get install -y -qq tree > /tmp/tree.log 2>&1; tree --version", 60); keep("06_new_mesa_old_ubuntu"); say(sh(f"tail -4 {U}/tmp/tree.log"))
sh("input keyevent 4"); time.sleep(1); press(353, 822, 3); press(311, 58, 3); press(206, 435, 10); keep("07_programs"); press(333, 265, 3); keep("08_sheet")
raw = sh("dumpsys window | grep mCurrentFocus"); press(206, 802, 4); keep("09_moving"); t0 = time.time()
for i in range(220):
    t = sh(f"cat {F}/ubuntu.active 2>/dev/null; ls {F} | tr '\\n' ' '; du -sm {F}/ubuntu-26.04 2>/dev/null | cut -f1; ps -A -o ARGS | grep -E 'apt-get|dpkg|move.sh|tar ' | grep -v grep | head -3 | cut -c1-160; tail -1 {F}/ubuntu-26.04/var/log/dpkg.log 2>/dev/null")
    if i % 6 == 0: say(t[-600:])
    if i % 25 == 0: keep(f"10_moving_{i:03}")
    if "ubuntu-26.04" in t[:14]: break
    time.sleep(6)
say("moved after", int(time.time() - t0)); time.sleep(8); keep("11_after"); print(sh("ps -A -o PID,PPID,STAT,WCHAN:24,ARGS | grep -E 'proot|apt|dpkg' | grep -v grep | cut -c1-220"))
press(273, 822, 8); press(206, 400, 2); typed("cat /root/mine2.txt; head -1 /etc/os-release; claude --version; jq --version; tree --version; git --version; node --version", 15); keep("12_new_ubuntu")
print(log("mesa_daemon|FATAL", 60))
