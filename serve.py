"""A stand-in for an AI service (OpenAI format), and a small news page. Runs beside the emulator."""
import json, re, time, http.server, socketserver
FR = {
 "Riverside News": "Nouvelles de la rive", "Example page": "Page d'exemple", "The old bridge opens again": "Le vieux pont rouvre",
 "By our reporter · 4 minutes": "Par notre reporter · 4 minutes",
 "After two years of repairs, the stone bridge over the river is open to walkers from Saturday. Cars must still take the new road in the north.": "Après deux ans de travaux, le pont de pierre sur la rivière est ouvert aux piétons dès samedi. Les voitures doivent encore prendre la nouvelle route au nord.",
 "Workers replaced 340 stones by hand. Most of them came from the same quarry that the builders used 180 years ago.": "Les ouvriers ont remplacé 340 pierres à la main. La plupart viennent de la même carrière que les bâtisseurs avaient utilisée il y a 180 ans.",
 "What it costs": "Ce que cela coûte", "Share": "Partager", "Save": "Enregistrer", "Comments": "Commentaires",
}
PAGE = """<!doctype html><meta charset=utf-8><meta name=viewport content="width=device-width"><title>Riverside News</title>
<style>body{margin:0;font-family:sans-serif;color:#222}header{display:flex;justify-content:space-between;padding:14px 20px;border-bottom:1px solid #ddd}header b{font-size:19px}small{color:#888}
.pic{height:150px;background:linear-gradient(#bcdcec 60%,#8fb6a0 60%)}article{padding:16px 20px}h1{font-size:27px;line-height:1.15;margin:0 0 6px}h2{font-size:21px;margin:22px 0 4px}p{font-size:17px;line-height:1.45;margin:14px 0 0}
nav{display:flex;gap:10px;margin:18px 0 4px}nav button{font-size:15px;padding:9px 16px;border-radius:20px;border:1px solid #bbb;background:#fff}</style>
<header><b>Riverside News</b><small>Example page</small></header><div class=pic></div><article><h1>The old bridge opens again</h1><small>By our reporter · 4 minutes</small>
<p>After two years of repairs, the stone bridge over the <a href="#x">river</a> is open to walkers from <b>Saturday</b>. Cars must still take the new road in the north.</p>
<p>Workers replaced 340 stones by hand. Most of them came from the same quarry that the builders used 180 years ago.</p>
<nav><button>Share</button><button>Save</button><button>Comments</button></nav>
""" + "".join(f"<h2>{t}</h2><p>{a}</p><p>{b}</p>" for t, a, b in [
 ("What it costs", "The city paid most of the work, and a group of neighbours collected the rest in only four months.", "The mayor said that the bridge belongs to everybody who crosses it, and thanked the workers."),
 ("The way by car", "Buses will stop on both sides of the river. The new road stays open day and night.", "A plan of all stops can be found at the town hall and in the station."),
 ("A long history", "The first bridge here was made of wood. A flood took it away in one night.", "The stone bridge was finished six years later, and has been closed only twice since then."),
 ("What comes next", "In spring the old lamps will come back. A school class has made drawings of them.", "Whoever wants to help can write to the town until the end of the month."),
]) + "</article>"
log = open("serve.log", "a")
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def do_GET(self):
        body = PAGE.encode() if self.path.startswith("/news") else json.dumps({"data": [{"id": "fake-1"}]}).encode()
        self.send_response(200); self.send_header("Content-Type", "text/html" if self.path.startswith("/news") else "application/json"); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_POST(self):
        b = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0)))); m = b.get("messages", [])
        text = lambda x: x if isinstance(x, str) else " ".join(p.get("text", "") for p in x)
        system = " ".join(text(x["content"]) for x in m if x["role"] == "system"); user = text(m[-1]["content"]); t0 = time.time()
        if "You translate the words" in system:
            to = re.search(r"phone screen into (.*?)\.\n", system)[1]; out = "0|English\n"
            for line in user.splitlines():
                n, _, w = line.partition("|"); w = w.strip()
                fr = FR.get(w) or " ".join({"the": "le", "The": "Le", "and": "et", "of": "de", "is": "est", "in": "dans", "a": "un", "A": "Un", "for": "pour", "with": "avec", "your": "votre", "to": "à", "on": "sur"}.get(x, x + "é" if len(x) > 4 and x.isalpha() else x) for x in w.split(" "))
                out += f"{n}|{fr if 'French' in to else 'ئەمە وەرگێڕانە: ' + w}\n"
        elif "You help somebody with a text" in system:
            q = user.split("</text>")[-1].strip()
            if q.startswith("Translate this into"): out = "Après deux ans de travaux, le pont de pierre sur la rivière est ouvert aux piétons dès samedi."
            elif q.startswith("Summarise"): out = "The old stone bridge opens again on Saturday, after two years of repairs.\n• Only walkers may cross. Cars take the new road in the north.\n• Workers replaced 340 stones by hand.\n• The city and the neighbours paid for it."
            elif "car" in q: out = "It opens on Saturday, for walkers only. By car you must take the new road in the north."
            else: out = "You asked: " + q
        elif "[Woke up" in user: out = "Time for the garden: water the tomatoes first, then the beans."
        else: out = 'done "ok"'
        log.write(json.dumps(dict(t=round(t0, 2), system=system[:60], user=user[-1500:], n=len(user), roles=[x["role"] for x in m], model=b.get("model"))) + "\n"); log.flush()
        self.send_response(200); self.send_header("Content-Type", "text/event-stream"); self.send_header("Connection", "close"); self.end_headers()
        time.sleep(0.45)
        for part in re.findall(r"\S+\s*|\s+", out):
            self.wfile.write(("data: " + json.dumps({"choices": [{"index": 0, "delta": {"content": part}}]}) + "\n\n").encode()); self.wfile.flush(); time.sleep(0.012)
        self.wfile.write(b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'); self.wfile.flush(); self.close_connection = True
class S(socketserver.ThreadingMixIn, http.server.HTTPServer): daemon_threads = True
S(("0.0.0.0", 9100), H).serve_forever()
