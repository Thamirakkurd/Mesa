"""Stands in for the phone's processor: runs the same engine and model on this machine.
The app inside the emulator still builds every question and understands every answer."""
import socket, subprocess, threading, time, sys, struct, json
model = sys.argv[1]
ARGS = ["worker/mesa-smoke", "-m", model, "-c", "4096", "-t", "3", "-tb", "3", "-np", "1", "-b", "512", "-ub", "512", "-cram", "512",
        "--jinja", "--fit", "off", "-ngl", "0", "--no-mmproj", "--no-warmup", "--cache-reuse", "256", "-fa", "off"]
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(("0.0.0.0", 9000)); s.listen(4)
note = open("engine.log", "w")
def serve(c):
    note.write(f"{time.time():.1f} start\n"); note.flush()
    p = subprocess.Popen(ARGS, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open("worker.err", "a"))
    def up():
        buf = b""
        while d := c.recv(65536):
            p.stdin.write(d); p.stdin.flush(); buf += d
            while len(buf) >= 4:
                n = struct.unpack("<I", buf[:4])[0]
                if n == 0xFFFFFFFF: note.write(f"{time.time():.2f} CANCEL\n"); buf = buf[4:]; continue
                if len(buf) < 4 + n: break
                try:
                    b = json.loads(buf[4:4+n]); u = b["messages"][-1]["content"]
                    note.write(f"{time.time():.2f} ASK max={b.get('max_tokens')} msgs={len(b['messages'])} chars={sum(len(m['content']) for m in b['messages'])} last={u[-1500:]!r}\n")
                except Exception as e: note.write(f"? {e}\n")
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
