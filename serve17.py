"""A stand-in for an AI service. It translates, plays a game, and is slow when it is told to."""
import json, os, re, time, http.server, socketserver
log = open("out/serve.log", "a"); asked = {}
SCRIPT = {
    "alpha": ["open com.google.android.contacts\n", 'tap @"Organize"\n', "wait 2500\n", 'tap @"Contacts"\nwait 3000\n', "scroll down\nwait 4000\n", 'done "All seen"\n'],
    "hotel": ["open com.google.android.contacts\nwait 9000\n", "open com.google.android.contacts\nwait 1500\n", 'done "Opened again"\n'],
    "golf": ["key back\nwait 2500\n", "key back\nwait 2500\n", 'done "Closed"\n'],
    "bravo": ['draw box "river near the town" "Tap here"\ndraw angle 200 1500 540 1000 900 1500 color=blue\ndraw line 100 1750 980 1750 "one line"\ndraw arrow 950 2050 760 1850 "look" color=green\ndraw path 100 2150 200 2050 300 2150 400 2050 500 2150 color=purple\ndone "Shown"\n'],
    "charlie": ["open com.google.android.contacts\n", "tap 500 500\n", 'done "tapped"\n'],
    "delta": ["tap 500 500\n", 'done "I cannot see it"\n'],
    "foxtrot": ["open com.google.android.contacts\n", 'tap @"Search contacts"\nwait 1500\n', 'type "second screen"\nwait 9000\n', 'done "Written"\n'],
}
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
        asked[user] = asked.get(user, 0) + 1; slow = b.get("model") == "slow-1" and asked[user] % 2 == 1 and ("You play the game" not in system or os.path.exists("slowgame"))
        if "You play the game" in system:
            found = re.findall(r"#(\d+) (.*?) @ (\d+) (\d+)", user); RIGHT = ("New Zealand", "Blue", "Choir", "59", "Cat"); first = asked.setdefault("game", 0); asked["game"] += 1
            good = [n for n, l, *_ in found if any(re.search(rf"(^|\W){r}($|\W)", l) for r in RIGHT)] or [n for n, l, *_ in found if re.fullmatch(r"play|start|new game|continue|ok|enter", l.strip(), re.I)]
            if os.path.exists("rounds"):
                # Like a quick model that looks at the picture: it names places, and it takes the wrong button first.
                spots = [(l.replace(" (open now)", ""), int(x), int(y)) for n, l, x, y in found]
                answer = [p for p in spots if any(re.search(rf"(^|\W){r}($|\W)", p[0]) for r in RIGHT)]
                tab = [p for p in spots if p[0] == "Play"]; again = [p for p in spots if p[0] == "Play again" and p[2] < (tab[0][2] - 25 if tab else 940)]
                if answer: out = f"tap {answer[0][1]} {answer[0][2]}\n"; asked["tab"] = 0
                elif again: out = f"tap {again[0][1]} {again[0][2]}\n"; asked["tab"] = 0
                elif tab and "wrong button" not in user and asked.get("tab", 0) < 7: out = f"tap {tab[0][1]} {tab[0][2]}\n"; asked["tab"] = asked.get("tab", 0) + 1
                else: out = "swipe 500 750 500 250 300\n"
                time.sleep(1.6)
            elif "always tap Egypt" in user: good = [n for n, l, *_ in found if "Egypt" in l] or good
            if not os.path.exists("rounds"): out = "uncover" if first == 0 else f"tap #{good[0]}\n" if good else "wait 500\n"
        elif "You translate the words" in system: out = "0|English\n" + "\n".join(f"{l.split('|')[0]}|ئەمە وەرگێڕانە" for l in user.splitlines())
        elif "You help somebody with a text" in system: out = "ئەمە وەرگێڕانی کوردییە بۆ ئەو وشانەی کە هەڵبژێردراون."
        else:
            low = user.lower().split("your task (from the user):")[-1].strip().split("\n")[0]; told = [(low.rfind(w), w) for w in SCRIPT if w in low]; w = max(told)[1] if told else ""
            fresh = "Turn 1." in user; n = 0 if fresh else asked.get(w, 0); asked[w] = n + 1; steps = SCRIPT.get(w, ['done "ok"']); out = steps[min(n, len(steps) - 1)]
        log.write(json.dumps(dict(t=round(t0, 2), slow=slow, pics=pics, system=system[:40], wish="always tap Egypt" in user, user=user[-900:], model=b.get("model"))) + "\n"); log.flush()
        if slow: time.sleep(40)
        try:
            self.send_response(200); self.send_header("Content-Type", "text/event-stream"); self.send_header("Connection", "close"); self.end_headers(); time.sleep(0.6)
            for part in re.findall(r"\S+\s*|\s+", out): self.wfile.write(("data: " + json.dumps({"choices": [{"index": 0, "delta": {"content": part}}]}) + "\n\n").encode()); self.wfile.flush(); time.sleep(0.02)
            self.wfile.write(b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'); self.wfile.flush()
        except OSError: pass
        self.close_connection = True
class S(socketserver.ThreadingMixIn, http.server.HTTPServer): daemon_threads = True
S(("0.0.0.0", 9100), H).serve_forever()
