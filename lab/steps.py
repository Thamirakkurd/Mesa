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
    say(linux("date; ls -la /var/lib/apt/lists /var/lib/apt/lists/partial; head -c 1200 /var/lib/apt/lists/*InRelease | grep -aE 'Date|Valid'; apt-get update -o Debug::Acquire::http=true 2>&1 | head -60; echo ==== after; ls -la /var/lib/apt/lists; ls -la /etc/apt/apt.conf.d; cat /etc/apt/apt.conf.d/docker*", "programs")[-9000:])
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
    chat("mesa-3d | head -30", "Install", "12_popup_blender"); chat("cat > man.py <<'X'\nman = person('man', hair='SimpleParted', moves=['Idle_Loop', 'Walk_Loop'])\nsave('man')\nX\nmesa-3d man.py; ls -la")
    for f in glob.glob(D + "/workspace/shop/*.png"): subprocess.run(["cp", f, "out/"])
for name, does in [("first", first), ("office", office), ("why", why)]: step(name, does); subprocess.run(["bash", "-c", "tail -c 30000 server.log > out/server.log; bash lab/hand.sh"])
