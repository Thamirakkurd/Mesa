openpage()
def godot():
    programs(); row("Godot").locator(".program-do").click(); pg.wait_for_timeout(3000); shot("30_godot"); t0 = time.time(); rest("Godot", 900); say("installed in", int(time.time() - t0)); say(rows()[:3]); shot("31_godot")
def game():
    subprocess.run(["bash", "-c", f"mkdir -p {D}/workspace/shop && cp -R lab/game/. {D}/workspace/shop/ && cp lab/hammer.py lab/smith.py {D}/workspace/shop/"])
    chat("mesa-game help | head -5; godot --headless --version")
    chat("mesa-3d make smith.py models/man; ls -la models", "Install", limit=1500)
    t0 = time.time(); chat("mesa-game check 3; echo code $?", limit=900); say("check took", int(time.time() - t0)); t0 = time.time(); chat("mesa-game look 3; echo code $?; ls -la look.png", limit=900); say("look took", int(time.time() - t0))
    subprocess.run(["bash", "-c", f"cp {D}/workspace/shop/look.png {D}/workspace/shop/models/man.png out/"])
    chat("sed -i s/move_and_slide/move_and_slid/ hero.gd; mesa-game check 1; echo code $?", limit=900); say("size", subprocess.run(f"du -sm {D}/programs", shell=True, capture_output=True, text=True).stdout)
def prepare():
    subprocess.run(["bash", "-c", f"mkdir -p {D}/workspace/shop && cp -R lab/game/. {D}/workspace/shop/ && cp lab/hammer.py lab/smith.py {D}/workspace/shop/"])
    chat("mesa-3d make smith.py models/man | tail -3; ls -la models", "Install", limit=1500)
def game():
    say("versions", linux("dpkg-query -W -f='${Package} ${Version} ${Installed-Size}\n' mesa-godot apksigner default-jre-headless; godot --version; du -sm /", "programs"))
    t0 = time.time(); chat("mesa-game check 2; echo code $?", limit=900); say("check took", int(time.time() - t0))
    t0 = time.time(); chat("mesa-game look 3; echo code $?", limit=900); say("look took", int(time.time() - t0)); subprocess.run(["bash", "-c", f"cp {D}/workspace/shop/look.png out/look48.png"])
def app():
    t0 = time.time(); chat("mesa-game app; echo code $?; ls -la; git status --short 2>/dev/null | head", limit=1200); say("app took", int(time.time() - t0))
    t0 = time.time(); chat("mesa-game app second.apk; echo code $?; ls -la *.apk", limit=1200); say("second time", int(time.time() - t0))
    say(linux("cd /root/.cache/mesa-game; find . -maxdepth 3 | head -20; cat shop/copy/export_presets.cfg; du -sm .")); say(linux(f"apksigner verify -v --print-certs /mnt/a.apk | head -12", "programs") if subprocess.run(["bash", "-c", f"mkdir -p {D}/programs/mnt; cp {D}/workspace/shop/second.apk {D}/programs/mnt/a.apk"]) else "")
def button():
    pg.evaluate("mesaBack()"); pg.click('.tab[aria-label^="Chat"]'); pg.wait_for_timeout(900); pg.click(".draft-btn"); pg.wait_for_timeout(3000); shot("40_offer"); t0 = time.time()
    pg.locator("button", has_text="Build it").click(); pg.wait_for_timeout(4000); shot("41_building")
    for i in range(300):
        pg.wait_for_timeout(1000)
        if not pg.locator("h2", has_text="Building").count(): break
    say("built in", int(time.time() - t0)); pg.wait_for_timeout(1500); shot("42_ready"); say(linux("ls -la /root/.cache/mesa-game/shop"))
    open("out/app_id", "w").write("com.mesa.akre.mesatest")
def mistake():
    subprocess.run(["bash", "-c", f"cd {D}/workspace/shop && cp hero.gd /tmp/hero.gd && sed -i 's/func _physics_process/func _physics_process(((/' hero.gd"]); chat("mesa-game app third.apk; echo code $?; ls *.apk", limit=600); subprocess.run(["bash", "-c", f"cp /tmp/hero.gd {D}/workspace/shop/"])
def phone(): subprocess.run(["bash", "lab/phone.sh"])
def remove():
    programs(); row("Godot").locator(".program-open").click(); pg.wait_for_timeout(1200); shot("60_sheet"); pg.locator(".program-buttons .btn", has_text="Remove").last.click(); pg.wait_for_timeout(1500); rest("Godot", 300); say(rows()[:4]); say(linux("du -sm /; dpkg -l | wc -l", "programs"))
for name, does in [("godot", godot), ("man", prepare), ("game", game), ("app", app), ("button", button), ("mistake", mistake), ("phone", phone), ("remove", remove)]: step(name, does); subprocess.run(["bash", "-c", "tail -c 30000 server.log > out/server.log; bash lab/hand.sh"])
