press(273, 822, 10); keep("02_terminal"); press(206, 400, 2); typed("uname -m; id -u; head -1 /etc/os-release; ls --version | head -1", 5); keep("03_typed")
press(372, 58, 2); keep("04_menu"); press(247, 238, 4); keep("05_tools")
t0 = time.time()
for i in range(60):
    t = sh(f"ls {F}/ubuntu/usr/bin/git {F}/ubuntu/usr/bin/node {F}/ubuntu/usr/bin/ffmpeg 2>&1; ps -A -o ARGS | grep -E 'apt-get|dpkg' | head -3; tail -2 {F}/ubuntu/var/log/dpkg.log")
    if i % 4 == 0: say(t[-500:])
    if "No such" not in t and "apt-get" not in t: break
    time.sleep(8)
say("tools after", int(time.time() - t0)); keep("06_tools_done"); press(206, 400, 2); typed("ls --version | head -1; git --version; node --version; ffmpeg -version | head -1", 8); keep("07_versions")
sh("input keyevent 4"); time.sleep(1); press(353, 822, 3); keep("08_menu"); press(311, 58, 3); press(206, 435, 9); keep("09_programs")
press(206, 195, 2); sh("input text sox"); time.sleep(3); keep("10_find"); sh("input keyevent 4"); time.sleep(2); keep("11_found"); press(337, 328, 6); keep("12_installing"); t0 = time.time()
for i in range(80):
    t = sh(f"ls {F}/programs/usr/bin/sox 2>&1; cat {F}/programs/.mesa-programs 2>&1; du -sm {F}/programs; ps -A -o ARGS | grep -E 'apt-get|dpkg|libproot' | head -3 | cut -c1-200")
    if i % 4 == 0: say(t[-700:])
    if '"sox"' in t: break
    time.sleep(6)
say("sox after", int(time.time() - t0)); keep("13_installed"); print(log("mesa|proot|FATAL|AndroidRuntime|avc", 60) or "")
press(273, 822, 4); press(206, 400, 2); typed("cd /tmp; sox -n a.wav synth 1 sine 440 && soxi a.wav; echo code $?", 12); keep("14_sox"); say(sh(f"ls -la {F}/ubuntu/tmp | tail -5"))
sh("input keyevent 4"); time.sleep(1); press(353, 822, 3); say("links", sh(f"ls -la {F}/ubuntu/.l2s | head -8; ls -la {F}/ubuntu/usr/bin/perl*"))
