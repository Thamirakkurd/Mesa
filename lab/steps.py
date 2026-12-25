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
def start():
    chat("mesa-game new . 'Akre run'; cat hero.gd | head -14", limit=300)
    t0 = time.time(); chat("mesa-game check 2; echo code $?", limit=900); say("check took", int(time.time() - t0))
def button():
    pg.evaluate("mesaBack()"); pg.click('.tab[aria-label^="Chat"]'); pg.wait_for_timeout(900); pg.click(".draft-btn"); pg.wait_for_timeout(3000); t0 = time.time()
    pg.locator("button", has_text="Build it").click(); pg.wait_for_timeout(4000)
    for i in range(300):
        pg.wait_for_timeout(1000)
        if not pg.locator("h2", has_text="Building").count(): break
    say("built in", int(time.time() - t0)); pg.wait_for_timeout(1500); shot("42_ready")
    say(linux("tail -9 /root/.cache/mesa-game/shop/copy/project.godot; grep BUILD /root/.cache/mesa-game/shop/copy/mesa_tune.gd; find /opt/mesa-android/work/shop -maxdepth 1 | head -20; grep unique_name /root/.cache/mesa-game/shop/copy/export_presets.cfg")); open("out/app_id", "w").write(re.search(r'unique_name="([^"]+)"', linux("cat /root/.cache/mesa-game/shop/copy/export_presets.cfg")).group(1))
def phone(): subprocess.run(["bash", "lab/phone.sh"])
def chip():
    for n, said in (("works", None), ("not", "1 1\nno the driver crashed\n"), ("adreno", "1 1\nready Turnip Adreno (TM) 830\n")):
        f = glob.glob(D + "/programs/usr/local/share/mesa/chip"); say("file", f, open(f[0]).read() if f else "-")
        if said: open(D + "/programs/usr/local/share/mesa/chip", "w").write(said)
        pg.evaluate("mesaBack()"); pg.wait_for_timeout(600); programs(); pg.evaluate("mesaBack()"); pg.wait_for_timeout(600); programs(); row("Godot").click(); pg.wait_for_timeout(1500); say("SHEET", pg.locator(".sheet").last.inner_text().replace("\n", " | ")); shot("35_" + n); pg.evaluate("mesaBack()"); pg.wait_for_timeout(600)
for name, does in [("godot", godot), ("chip", chip)]: step(name, does); subprocess.run(["bash", "-c", "tail -c 30000 server.log > out/server.log; bash lab/hand.sh"])
