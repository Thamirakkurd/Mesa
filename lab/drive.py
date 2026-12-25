import os, re, sqlite3, subprocess, sys, time, glob
from playwright.sync_api import sync_playwright
H = os.getcwd(); D = H + "/data"; T0 = time.time(); SRV = None
say = lambda *a: print(f"[{int(time.time() - T0)} s]", *a, flush=True)
def start():
    global SRV
    SRV = subprocess.Popen([H + "/target/release/examples/lab_server", os.environ["W"], D, "8123"], stdout=open("server.log", "a"), stderr=subprocess.STDOUT); time.sleep(2)
def stop(): SRV.terminate(); SRV.wait(); time.sleep(1)
start(); stop()
c = sqlite3.connect(D + "/mesa.sqlite3"); now = int(time.time() * 1000)
def put(t, **need):
    info = list(c.execute(f"pragma table_info({t})")); row = [(r[1], need.get(r[1], "" if "TEXT" in r[2].upper() else 0)) for r in info if r[1] in need or (r[3] and r[4] is None)]
    c.execute(f"insert or replace into {t}({','.join(n for n, _ in row)}) values({','.join('?' * len(row))})", [x for _, x in row])
put("provider_configs", provider_id="custom", display_name="Custom", base_url="http://127.0.0.1:9100/v1", enabled=1, default_model="mesa-small", custom_models_json='["mesa-small"]')
put("projects", id="p1", name="Shop", root_path="shop", default_branch="main", created_at=now, last_opened_at=now)
put("sessions", id="s1", title="Shop", provider_id="custom", model_id="mesa-small", thinking_level="off", created_at_ms=now, updated_at_ms=now, project_id="p1")
for k, v in (("active_session_id", "s1"), ("active_project_id", "p1")): c.execute("insert or replace into app_meta(key,value) values(?,?)", (k, v))
c.commit(); c.close(); start()
p = sync_playwright().start(); b = p.chromium.launch(args=["--no-sandbox"]); x = b.new_context(viewport=dict(width=393, height=873), device_scale_factor=2, has_touch=True, is_mobile=True); pg = x.new_page(); err = []
pg.on("pageerror", lambda e: err.append(str(e)[:300]))
def openpage():
    pg.goto("http://127.0.0.1:8123/"); pg.wait_for_selector(".tabbar", timeout=30000); pg.evaluate("mesaBridge.setInsets(36,16,0,'bars')"); pg.wait_for_timeout(1500)
    pg.evaluate("fetch('/lab/host',{method:'POST',body:'key\\ncustom\\nk'})"); pg.wait_for_timeout(800)
def shot(n): pg.wait_for_timeout(700); pg.screenshot(path=f"out/{n}.jpg", quality=80, type="jpeg"); say("PICTURE", n)
def front(): return pg.locator(".stack-front")
def programs():
    pg.click('.tab[aria-label^="Menu"]'); pg.wait_for_timeout(700)
    for _ in range(4):
        if front().locator(".programs-page").count(): return
        if pg.locator(".menu-tools").count() and pg.locator(".menu-tools").first.is_visible(): pg.click(".menu-tools"); pg.wait_for_timeout(900); front().locator(".kit-row", has_text="Programs").first.click(); pg.wait_for_timeout(1500)
        else: pg.evaluate("mesaBack()"); pg.wait_for_timeout(700)
def rows(): return pg.evaluate("[...document.querySelectorAll('.stack-front .program-row')].map(r=>r.innerText.replace(/\\n+/g,' | '))")
def row(name): return front().locator(".program-row", has_text=name).first
def problem(): return pg.evaluate("[...document.querySelectorAll('.programs-page .warn, .toast-slot')].map(e=>e.innerText).join(' / ')")
def rest(name, limit=700, pic=None):
    """Until nothing goes on with it."""
    e = time.time() + limit; last = ""; seen = set()
    while time.time() < e:
        t = row(name).inner_text().replace("\n", " | ") if row(name).count() else "-"
        if t != last: seen.add(t); last = t
        if pic and re.search(r"[3-7]\d %", t): shot(pic); pic = None
        if "…" not in t and "Waits" not in t: say("ROW", t, "after", len(seen), "steps; problem:", problem()); return t
        pg.wait_for_timeout(1000)
    say("!! still", last); return last
def chat(command, answer=None, pic=None, limit=700, after=None):
    """Tell the AI to run a command. `answer` is the button in the pop-up."""
    pg.evaluate("mesaBack()"); pg.click('.tab[aria-label^="Chat"]'); pg.wait_for_timeout(900)
    before = open("out/ai.log").read().count("| TOOL "); done0 = len([f for f in re.findall(r"\| TOOL ([\s\S]*?)(?=\nASK |\Z)", open("out/ai.log").read()) if f.strip()])
    box = pg.locator(".composer textarea").first; box.fill("RUN " + command); pg.wait_for_timeout(300); pg.keyboard.press("Enter"); pg.wait_for_timeout(500)
    if box.input_value(): pg.locator(".composer button.send, .composer button[title='Send'], .composer button[aria-label='Send']").first.click()
    e = time.time() + limit
    while time.time() < e:
        if answer and pg.locator(".sheet-title", has_text="Install").count():
            say("POP-UP", pg.locator(".sheet").last.inner_text().replace("\n", " | ")); pic and shot(pic); pg.wait_for_timeout(2500); pg.locator(".program-buttons .btn", has_text=answer).last.click(); answer = None; pg.wait_for_timeout(1500); pic and shot(pic + "_after"); after and after()
        text = open("out/ai.log").read(); found = [f for f in re.findall(r"\| TOOL ([\s\S]*?)(?=\nASK |\Z)", text) if f.strip()]
        if len(found) > done0: say("AI GOT", found[-1].strip()[-900:]); pg.wait_for_timeout(1200); return found[-1]
        pg.wait_for_timeout(1000)
    say("!! no result", pg.locator(".chat-scroller").inner_text()[-500:]); shot("bad"); return ""
def step(name, does):
    say("====", name)
    try: does()
    except Exception as e:
        say("!!", type(e).__name__, str(e)[:700])
        try: shot("bad_" + name.replace(" ", "_"))
        except Exception: pass
def linux(command, home="ubuntu", limit=300):
    r = subprocess.run(["/usr/bin/env", "-i", "HOME=/root", "PATH=/root/.local/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", f"PROOT_TMP_DIR={H}/tmp", f"PROOT_L2S_DIR={D}/{home}/.l2s", "PROOT_LOADER=" + os.environ["LAB_LOADER"], os.environ["LAB_PROOT"], "--kill-on-exit", "--link2symlink", "-0", "-r", f"{D}/{home}", "-b", "/dev", "-b", "/proc", "-b", "/sys", "-w", "/root", "/bin/bash", "-c", command], capture_output=True, text=True, timeout=limit); return (r.stdout + r.stderr).strip()
exec(open(os.environ.get("STEPS", "lab/steps.py")).read())
say("page errors", err); b.close(); p.stop(); stop()
