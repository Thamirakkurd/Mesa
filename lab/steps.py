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
def driver(which):
    subprocess.run(["bash", "-c", f"cp -L {which} p/src/new && mv p/src/new p/src/libturnip.so"])
def chip():
    chat("mesa-chip help; mesa-chip; ls -la /usr/local/share/mesa; mesa-chip echo runs without", limit=600)
    chat("apt-get install -y -qq --no-install-recommends mesa-vulkan-drivers vulkan-tools mesa-utils xvfb xauth libgl1 libgl1-mesa-dri > /dev/null 2>&1; mesa-get mesa-vulkan-drivers; echo code $?", "Install", limit=1500)
    chat("mesa-chip again", limit=300); driver("soft.so")
    chat("date +%s.%N; mesa-chip; date +%s.%N; mesa-chip; date +%s.%N; cat /usr/local/share/mesa/chip; mesa-chip vulkaninfo --summary | grep -E 'deviceName|driverName'", limit=600)
    chat("mesa-chip xvfb-run -a glxinfo -B | grep -E 'renderer|version string|direct'; xvfb-run -a glxinfo -B | grep -E 'renderer string'; mesa-chip xvfb-run -a -s '-screen 0 640x480x24' bash -c 'timeout 5 glxgears; timeout 5 vkcube --c 30; echo cube $?'", limit=600)
def look(name):
    t0 = time.time(); chat("rm -f look.png; mesa-game look 3; echo code $?; ls -la look.png", limit=1200); say(name, "look took", int(time.time() - t0))
    subprocess.run(["bash", "-c", f"cp {D}/workspace/shop/look.png out/look_{name}.png; cat {D}/programs/usr/local/share/mesa/chip"])
def games():
    subprocess.run(["bash", "-c", f"cp lab/eevee.py {D}/workspace/shop/"])
    look("soft"); chat("godot --path . --quit-after 2 --headless --version; mesa-run xvfb-run -a mesa-chip godot --path . --quit-after 5 2>&1 | grep -E 'Vulkan|OpenGL' ", limit=600)
    driver("bad.so"); look("bad")
    chat("mesa-chip off; mesa-chip", limit=100); driver("soft.so"); look("off"); chat("mesa-chip on", limit=300)
def gl():
    subprocess.run(["bash", "-c", f"mkdir -p {D}/workspace/shop && cp -R lab/game/. {D}/workspace/shop/; sed -i 's#models/man.glb#x#' {D}/workspace/shop/main.tscn; sed -i 's/rendering_method=.*/rendering_method=\"gl_compatibility\"/' {D}/workspace/shop/project.godot; grep render {D}/workspace/shop/project.godot"])
    chat("mesa-game look 2; mesa-run xvfb-run -a mesa-chip godot --path . --quit-after 5 2>&1 | grep -E 'Vulkan|OpenGL'", limit=600); subprocess.run(["bash", "-c", f"cp {D}/workspace/shop/look.png out/look_gl.png"])
def blender():
    chat("blender -b -P eevee.py 2>&1 | tail -15; ls -la eevee.png", limit=900); subprocess.run(["bash", "-c", f"cp {D}/workspace/shop/eevee.png out/"])
def prepare():
    subprocess.run(["bash", "-c", f"mkdir -p {D}/workspace/shop && cp -R lab/game/. {D}/workspace/shop/ && cp lab/hammer.py lab/smith.py {D}/workspace/shop/"])
    chat("mesa-3d make smith.py models/man; ls -la models", "Install", limit=1500)
def fact(value, note=None):
    pg.evaluate("""([value, note]) => { const v=[...document.querySelectorAll('.kit-row-label')].filter(e=>e.innerText.trim()==='On the phone' && e.closest('.kit-row').offsetParent).pop().closest('.kit-row');
        document.querySelectorAll('.lab-new').forEach(e=>e.remove()); const n=v.cloneNode(true); n.classList.add('lab-new'); n.querySelector('.kit-row-label').innerText='Graphics chip'; n.querySelector('.kit-row-value').innerText=value; v.after(n); }""", [value, note])
def sheet():
    programs(); row("Godot").locator(".program-open").click(); pg.wait_for_timeout(1200); shot("40_before"); fact("Adreno 830"); shot("41_used"); fact("Not used"); shot("42_not")
def order():
    chat("mesa-get mesa-vulkan-drivers; echo code $?", "Install", limit=1500); driver("soft.so")
for name, does in [("godot", godot), ("sheet", sheet), ("order", order), ("gl", gl)]: step(name, does); subprocess.run(["bash", "-c", "tail -c 30000 server.log > out/server.log; bash lab/hand.sh"])
