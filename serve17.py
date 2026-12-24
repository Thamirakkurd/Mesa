"""A stand-in for an AI service. It translates, plays a game, and is slow when it is told to."""
import json, re, time, http.server, socketserver
log = open("out/serve.log", "a"); asked = {}
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def do_GET(self):
        body = json.dumps({"data": [{"id": "fake-1"}, {"id": "slow-1"}]}).encode()
        self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_POST(self):
        b = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0)))); m = b.get("messages", []); t0 = time.time()
        text = lambda x: x if isinstance(x, str) else " ".join(p.get("text", "") for p in x)
        pics = sum(len(json.dumps(p)) for x in m if not isinstance(x["content"], str) for p in x["content"] if "text" not in p)
        system = " ".join(text(x["content"]) for x in m if x["role"] == "system"); user = text(m[-1]["content"])
        asked[user] = asked.get(user, 0) + 1; slow = b.get("model") == "slow-1" and asked[user] % 2 == 1 and "You play the game" not in system
        if "You play the game" in system:
            found = re.findall(r"#(\d+) (.*?) @ (\d+) (\d+)", user); good = [n for n, l, *_ in found if re.search(r"right|play|start|new|continue|ok|enter", l, re.I)]
            out = f'say "round {len(asked)}"\n' + (f"tap #{good[0]}\n" if good else f"tap {[500, 300, 700][len(asked) % 3]} {[520, 700, 860, 610][len(asked) % 4]}\n")
        elif "You translate the words" in system: out = "0|English\n" + "\n".join(f"{l.split('|')[0]}|ئەمە وەرگێڕانە" for l in user.splitlines())
        elif "You help somebody with a text" in system: out = "ئەمە وەرگێڕانی کوردییە بۆ ئەو وشانەی کە هەڵبژێردراون."
        else: out = 'done "ok"'
        log.write(json.dumps(dict(t=round(t0, 2), slow=slow, pics=pics, system=system[:40], user=user[-900:], model=b.get("model"))) + "\n"); log.flush()
        if slow: time.sleep(40)
        try:
            self.send_response(200); self.send_header("Content-Type", "text/event-stream"); self.send_header("Connection", "close"); self.end_headers(); time.sleep(0.6)
            for part in re.findall(r"\S+\s*|\s+", out): self.wfile.write(("data: " + json.dumps({"choices": [{"index": 0, "delta": {"content": part}}]}) + "\n\n").encode()); self.wfile.flush(); time.sleep(0.02)
            self.wfile.write(b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'); self.wfile.flush()
        except OSError: pass
        self.close_connection = True
class S(socketserver.ThreadingMixIn, http.server.HTTPServer): daemon_threads = True
S(("0.0.0.0", 9100), H).serve_forever()
