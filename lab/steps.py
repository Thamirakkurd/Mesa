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
    chat("ls /var/cache/apt/archives | head -2; mesa-game new . 'ئاکرێ'; ls -R . | head -40", limit=300)
    say(linux("grep -h 'Get:\\|Fetched' /var/log/apt/term.log | tail -2; ls -la /usr/bin/godot; dpkg-query -W -f='${Installed-Size} ${Package}\\n' | sort -n | tail -12", "programs"))
    t0 = time.time(); chat("mesa-game check 2; echo code $?", limit=900); say("check took", int(time.time() - t0))
    t0 = time.time(); chat("mesa-game look 3; echo code $?", limit=900); say("look took", int(time.time() - t0)); subprocess.run(["bash", "-c", f"cp {D}/workspace/shop/look.png out/look_start.png"])
    t0 = time.time(); chat("mesa-game play; echo code $?", limit=1200); say("play took", int(time.time() - t0)); subprocess.run(["bash", "-c", f"cp {D}/workspace/shop/play.png out/play_start.png"])
def button():
    pg.evaluate("mesaBack()"); pg.click('.tab[aria-label^="Chat"]'); pg.wait_for_timeout(900); pg.click(".draft-btn"); pg.wait_for_timeout(3000); t0 = time.time()
    pg.locator("button", has_text="Build it").click(); pg.wait_for_timeout(4000)
    for i in range(300):
        pg.wait_for_timeout(1000)
        if not pg.locator("h2", has_text="Building").count(): break
    say("built in", int(time.time() - t0)); pg.wait_for_timeout(1500); shot("42_ready")
    say(linux("grep unique_name /root/.cache/mesa-game/shop/copy/export_presets.cfg")); open("out/app_id", "w").write(re.search(r'unique_name="([^"]+)"', linux("cat /root/.cache/mesa-game/shop/copy/export_presets.cfg")).group(1))
def phone(): subprocess.run(["bash", "lab/phone.sh"])
for name, does in [("godot", godot), ("start", start), ("button", button), ("phone", phone)]: step(name, does); subprocess.run(["bash", "-c", "tail -c 30000 server.log > out/server.log; bash lab/hand.sh"])
