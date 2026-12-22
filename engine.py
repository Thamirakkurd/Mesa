"""Stands in for the phone's processor: runs the same engine and model on this machine.
The app inside the emulator still builds every question and understands every answer."""
import socket, subprocess, threading, time, sys, struct, json
model = sys.argv[1]
ARGS = ["worker/mesa-smoke", "-m", model, "-c", "4096", "-t", "3", "-tb", "3", "-np", "1", "-b", "512", "-ub", "512", "-cram", "512",
        "--jinja", "--fit", "off", "-ngl", "0", "--no-mmproj", "--no-warmup", "--cache-reuse", "256", "-fa", "off"]
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(("0.0.0.0", 9000)); s.listen(4)
note = open("engine.log", "w")
CAT = """stroke oval 540 900 250 215
stroke curve 345 765 330 610 350 520 420 590 480 690
stroke curve 600 690 660 590 730 520 750 610 735 765
stroke oval 445 870 42 55
stroke oval 635 870 42 55
stroke curve 447 850 440 880 450 895
stroke curve 637 850 630 880 640 895
stroke curve 515 965 540 985 565 965 540 958 515 965
stroke curve 540 985 535 1020 500 1035 470 1015
stroke curve 540 985 545 1020 580 1035 610 1015
stroke curve 400 960 320 940 230 945
stroke curve 400 985 320 990 235 1010
stroke curve 680 960 760 940 850 945
stroke curve 680 985 760 990 845 1010
tap "Red"
stroke curve 420 1100 540 1135 660 1100
stroke curve 425 1120 540 1155 655 1120
stroke circle 540 1170 24
tap "Black"
stroke curve 400 1105 330 1300 300 1500 340 1690 430 1730
stroke curve 680 1105 750 1300 780 1500 740 1690 650 1730
stroke curve 450 1730 440 1550 460 1400
stroke curve 630 1730 640 1550 620 1400
stroke curve 430 1730 540 1745 650 1730
stroke curve 760 1640 880 1620 960 1500 930 1360 860 1330 840 1400 870 1440"""
def canned(u, b):
    if "draw a cat" not in u.split("Task:")[-1] or not b.get("max_tokens"): return None
    t = u.split("Task:")[-1]
    if "strokes" in t: return 'done "Here is your cat."'
    return CAT if "open http" in t else "open http://10.0.2.2:8123/"
import http.server
PAGE = b"""<!doctype html><meta name=viewport content='width=device-width,initial-scale=1'><title>Page</title><style>body{margin:0;overflow:hidden;overscroll-behavior:none}canvas{touch-action:none;display:block}button{font-size:20px;margin:6px;padding:8px 18px}</style>
<button onclick="k='#d22'">Red</button><button onclick="k='#111'">Black</button><canvas id=c></canvas><script>
let k='#111',c=document.getElementById('c'),r=devicePixelRatio,g;c.width=innerWidth*r;c.height=(innerHeight-60)*r;c.style.width=innerWidth+'px';c.style.height=(innerHeight-60)+'px';g=c.getContext('2d');g.lineWidth=9;g.lineCap=g.lineJoin='round';let n=0,m=0;
c.onpointerdown=e=>{g.strokeStyle=k;g.beginPath();g.moveTo(e.offsetX*r,e.offsetY*r);n++};c.onpointermove=e=>{let l=e.getCoalescedEvents?e.getCoalescedEvents():[e];let b=c.getBoundingClientRect();for(let p of l.length?l:[e]){m++;g.lineTo((p.clientX-b.left)*r,(p.clientY-b.top)*r)}g.stroke();document.title=n+' strokes '+m+' points'};c.onpointercancel=e=>{document.title='CANCELLED '+n}</script>"""
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self): self.send_response(200); self.send_header("Content-Type", "text/html"); self.end_headers(); self.wfile.write(PAGE)
    def log_message(self, *a): pass
threading.Thread(target=lambda: http.server.ThreadingHTTPServer(("0.0.0.0", 8123), H).serve_forever(), daemon=True).start()
def serve(c):
    note.write(f"{time.time():.1f} start\n"); note.flush()
    p = subprocess.Popen(ARGS, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open("worker.err", "a"))
    def up():
        buf = b""
        while d := c.recv(65536):
            buf += d
            while len(buf) >= 4:
                n = struct.unpack("<I", buf[:4])[0]
                if n == 0xFFFFFFFF or len(buf) >= 4 + n: pass
                if n == 0xFFFFFFFF: p.stdin.write(buf[:4]); p.stdin.flush(); note.write(f"{time.time():.2f} CANCEL\n"); buf = buf[4:]; continue
                if len(buf) < 4 + n: break
                try:
                    b = json.loads(buf[4:4+n]); u = b["messages"][-1]["content"]
                    note.write(f"{time.time():.2f} ASK max={b.get('max_tokens')} msgs={len(b['messages'])} chars={sum(len(m['content']) for m in b['messages'])} last={u[-900:]!r}\n")
                except Exception as e: note.write(f"? {e}\n")
                answer = None
                try: answer = canned(u, b)
                except Exception as e: note.write(f"?! {e}\n")
                if answer is None: p.stdin.write(buf[:4+n]); p.stdin.flush()
                else:
                    note.write(f"{time.time():.2f} CANNED {answer[:40]!r}\n")
                    for part in ["data: " + json.dumps({"choices": [{"index": 0, "delta": {"content": answer}}]}) + "\n\n", "data: [DONE]\n\n", ""]:
                        c.sendall(struct.pack("<I", len(part.encode())) + part.encode())
                buf = buf[4+n:]; note.flush()
        p.kill()
    threading.Thread(target=up, daemon=True).start()
    text = ""
    while d := p.stdout.read1(65536):
        try: c.sendall(d)
        except OSError: break
        for line in d.decode(errors="replace").splitlines():
            if '"content":"' in line and "data: " in line:
                try: text += json.loads(line[line.index("data: ")+6:])["choices"][0]["delta"].get("content") or ""
                except Exception: pass
            if '"timings"' in line and "data: " in line:
                try: t = json.loads(line[line.index("data: ")+6:])["timings"]; note.write(f"{time.time():.2f} SAID {text!r} new={t['prompt_n']} cached={t.get('cache_n')} read={t['prompt_ms']:.0f}ms wrote={t['predicted_n']} in {t['predicted_ms']:.0f}ms\n")
                except Exception as e: note.write(f"?? {e}\n")
                text = ""; note.flush()
    note.write(f"{time.time():.1f} end {p.poll()}\n"); note.flush(); c.close(); p.kill()
while True:
    c, _ = s.accept(); threading.Thread(target=serve, args=(c,), daemon=True).start()
