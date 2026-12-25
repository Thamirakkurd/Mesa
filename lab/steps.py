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
for name, does in [("godot", godot), ("game", game)]: step(name, does); subprocess.run(["bash", "-c", "tail -c 30000 server.log > out/server.log; bash lab/hand.sh"])
