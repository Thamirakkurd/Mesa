"""Talks to Mesa's helper directly, the way the app does, so its own errors can be seen."""
from phone import *
import socket, threading
def test(shell):
    srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); srv.bind(("127.0.0.1", 7777)); srv.listen(5); srv.settimeout(15)
    print("reverse", adb("reverse", "tcp:7777", "tcp:7777"))
    out = {}
    cmd = f'APK="$(pm path {P} | head -n1 | cut -d: -f2)"; MESA_DRIVER_TOKEN=abc CLASSPATH="$APK" app_process /system/bin com.thamir.mesa.driver.Main 7777; echo exit $?'
    open("d.sh", "w").write(cmd); adb("push", "d.sh", "/data/local/tmp/d.sh"); sh("chmod 644 /data/local/tmp/d.sh"); cmd = shell + "sh /data/local/tmp/d.sh"
    t = threading.Thread(target=lambda: out.update(o=adb("shell", cmd + " 2>&1", t=150))); began = time.time(); t.start()
    chans = {}
    try:
        while len(chans) < 3:
            c, _ = srv.accept(); c.settimeout(20); f = c.makefile("rwb"); role = f.readline().decode().split()[1]; chans[role] = f
            print("DIRECT", role, f"{time.time()-began:.2f}s")
        def ask(line, role="cmd"):
            f = chans[role]; a = time.time(); f.write((line + "\n").encode()); f.flush(); r = f.readline().decode(errors="replace").rstrip("\n")
            if r.startswith("FRAME"): f.read(int(r.split()[3]))
            print(f"DIRECT {line!r} {1000*(time.time()-a):.0f}ms {len(r)}", r[:260]); return r
        for l in ("PING", "TREE", "TREE", "TREE"): ask(l)
        ask("FRAME 1280 75", "frames"); ask("FRAME 1280 75", "frames")
        ask("KEY 3"); time.sleep(1); ask("TREE"); ask("SWIPE 540 1800 540 600 250"); time.sleep(1); ask("TREE")
        sh("am start -W -a android.settings.WIRELESS_SETTINGS"); time.sleep(3); r = ask("TREE"); print("DIRECT airplane seen:", "irplane" in r)
        i = r.find("irplane"); print(r[max(0, i-500):i+700])
        vd = ask("VD_CREATE 720 1280 320"); d = vd.split()[-1]
        if d.isdigit():
            print("on it:", sh(f"am start -W --display {d} -n com.google.android.deskclock/com.android.deskclock.DeskClock")[-300:]); time.sleep(4)
            ask(f"TREE {d}"); ask(f"FRAME 1280 75 {d}", "frames"); ask(f"TAP 360 1200 {d}"); time.sleep(1); ask(f"TREE {d}"); ask(f"VD_DESTROY {d}")
        ask("KEY 3"); ask("QUIT")
    except Exception as e: print("DIRECT failed:", repr(e))
    for f in chans.values():
        try: f.close()
        except Exception: pass
    srv.close(); time.sleep(3); sh("pkill -f driver.Main") if t.is_alive() else None; t.join(20); print("DIRECT output:", out.get("o", "still running")[-3000:])
