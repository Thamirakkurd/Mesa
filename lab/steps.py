openpage()
def first():
    programs(); pg.wait_for_timeout(5000); say("ROWS", rows()); say(pg.locator(".programs-top").inner_text()); shot("01_page"); say("doors", os.listdir(D + "/ubuntu/usr/local/bin"))
    pg.evaluate("document.querySelector('.stack-front').scrollTop=99999"); shot("02_page_end")
def refuse():
    t0 = time.time(); chat("gimp-console --version", "Not now", "03_popup_gimp"); say("refused in", int(time.time() - t0)); t0 = time.time(); chat("gimp-console --version"); say("second no in", int(time.time() - t0))
def office():
    def watch(): programs(); shot("05_installing"); pg.click('.tab[aria-label^="Chat"]')
    chat("soffice --headless --convert-to pdf letter.txt && ls -la && head -c 8 letter.pdf; ls /workspace", "Install", "04_popup_office", after=watch)
    shot("06_chat_done"); programs(); pg.wait_for_timeout(1500); say("ROWS", rows()); shot("07_page_with_office")
def why():
    say(linux("bash -x /usr/local/share/mesa/apt.sh install sox 2>&1 | tail -40; ls -ld /tmp /var/tmp /var/lib/apt /var/lib/apt/lists/partial; cat /etc/apt/sources.list.d/* /etc/apt/apt.conf.d/99*; cat /etc/resolv.conf; ls -la /", "programs")[-6000:])
def again():
    t0 = time.time(); chat("cp letter.txt two.txt; soffice --headless --convert-to pdf two.txt; ls *.pdf; echo code $?; echo hello | ffmpeg -version | head -1; which ffmpeg soffice"); say("took", int(time.time() - t0))
def wall(): say(linux("ls -la /workspace /mnt 2>&1 | head", "programs")); chat("mesa-run bash -c 'ls /workspace /workspace/secret; id -u; pwd; cat; exit 7' < letter.txt; echo code $?")
def search():
    programs(); box = front().locator(".menu-filter"); box.fill("spectrum"); pg.wait_for_timeout(16000); say("FOUND", rows()[:12]); shot("08_search"); box.fill("sox"); pg.wait_for_timeout(14000); say("FOUND", rows()[:6])
    row("SoX").locator(".program-do").click(); pg.wait_for_timeout(1500); rest("SoX"); box.fill(""); pg.wait_for_timeout(800); say("ROWS", rows()[:5])
def sheet():
    programs(); row("SoX").locator(".program-open").click(); pg.wait_for_timeout(1200); shot("09_sheet"); say(pg.locator(".sheet").last.inner_text().replace("\n", " | ")); pg.locator(".program-buttons .btn", has_text="Remove").click(); pg.wait_for_timeout(1500); rest("SoX"); say("sox door", os.path.exists(D + "/ubuntu/usr/local/bin/sox"), os.path.exists(D + "/programs/usr/bin/sox"))
def halt():
    programs(); row("Krita").locator(".program-do").click(); pg.wait_for_timeout(1000); row("Inkscape").locator(".program-do").click(); pg.wait_for_timeout(9000); say(rows()[:5]); shot("10_two"); row("Krita").locator(".program-do").click(); pg.wait_for_timeout(2500); say(rows()[:5]); row("Inkscape").locator(".program-do").click(); pg.wait_for_timeout(2500); say(rows()[:5]); say("left", subprocess.run("pgrep -af 'apt|dpkg' | head", shell=True, capture_output=True, text=True).stdout)
def named():
    chat("mesa-get figlet && figlet Mesa", "Install", "11_popup_figlet"); chat("mesa-get ../bad; mesa-get no-such-program-x; echo code $?", "Install")
def blender():
    chat("mesa-3d | head -30", "Install", "12_popup_blender"); subprocess.run(["bash", "-c", f"cp lab/hammer.py lab/smith.py {D}/workspace/shop/"])
    t0 = time.time(); chat("mesa-3d make smith.py; ls -la smith*", limit=1500); say("3D took", int(time.time() - t0))
    for f in glob.glob(D + "/workspace/shop/*.png"): subprocess.run(["cp", f, "out/"])
for name, does in [("first", first), ("refuse", refuse), ("office", office), ("again", again), ("wall", wall), ("search", search), ("sheet", sheet), ("halt", halt), ("named", named), ("blender", blender)]: step(name, does); subprocess.run(["bash", "-c", "tail -c 30000 server.log > out/server.log; bash lab/hand.sh"])
def moving_block():
    chat("echo hello from the old one", limit=40); say(pg.locator(".chat-scroller").inner_text()[-260:]); shot("21b_blocked")
def go():
    programs(); pg.evaluate("document.querySelector('.stack-front').scrollTop=0"); row("Ubuntu").locator(".program-open").click(); pg.wait_for_timeout(1200); shot("20_ubuntu_sheet"); pg.locator(".program-buttons .btn", has_text="Move to").click(); pg.wait_for_timeout(2000); shot("21_moving"); t0 = time.time(); pg.evaluate("mesaBack()"); pg.click('.tab[aria-label^="Terminal"]'); pg.wait_for_timeout(2500); shot("21a_terminal"); moving_block(); programs(); rest("Ubuntu", 2400, "22_moving"); say("moved in", int(time.time() - t0)); shot("23_moved")
    say(open(D + "/ubuntu.active").read(), open(D + "/ubuntu.before").read())
def works():
    chat("head -1 /etc/os-release; claude --version; codex --version; node --version; python3 --version; java -version 2>&1 | head -1; jq --version; UV_USE_IO_URING=0 prettier --version; git config --global user.name; cat /root/notes.txt /root/notes2.txt '/root/a folder/'*; ls -la /root/.mesa/models; tail -1 /root/.bashrc; /usr/games/cowsay hi | head -3; ls --version | head -1; ls /workspace")
    chat("cp letter.txt three.txt; soffice --headless --convert-to pdf three.txt; ls -la *.pdf; which soffice ffmpeg; apt-get install -y -qq tree 2>&1 | tail -2; tree /workspace | head")
def back():
    programs(); row("Ubuntu").locator(".program-open").click(); pg.wait_for_timeout(1200); shot("24_ubuntu_after"); pg.locator(".program-buttons .btn", has_text="Use ").click(); pg.wait_for_timeout(3000); say(rows()[:2], problem()); chat("head -3 /etc/os-release; claude --version; ls /root/.mesa/models; soffice --version")
    programs(); row("Ubuntu").locator(".program-open").click(); pg.wait_for_timeout(1200); pg.locator(".program-buttons .btn", has_text="Use ").click(); pg.wait_for_timeout(3000); say(rows()[:2], problem())
def update():
    programs(); row("Ubuntu").locator(".program-do").click(); pg.wait_for_timeout(1500); rest("Ubuntu", 1200); shot("25_updated")
def delete():
    programs(); row("Ubuntu").locator(".program-open").click(); pg.wait_for_timeout(1200); k = pg.locator(".program-buttons .btn.danger"); k.click(); pg.wait_for_timeout(500); shot("26_sure"); k.click(); pg.wait_for_timeout(1200); shot("27_deleting"); rest("Ubuntu"); say(rows()[:1], os.listdir(D)); chat("head -3 /etc/os-release; claude --version; cat /root/notes2.txt")
for name, does in [("go", go), ("works", works), ("back", back), ("update", update), ("delete", delete)]: step(name, does); subprocess.run(["bash", "-c", "tail -c 30000 server.log > out/server.log; bash lab/hand.sh"])
