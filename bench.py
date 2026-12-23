"""20 small changes to an app, asked through Draft UI's own words. usage: bench.py <repo> <drawlab> <api> <label> [phone]"""
import json, os, re, subprocess, sys, time, urllib.request
from html.parser import HTMLParser
REPO, TOOL, API, LABEL = sys.argv[1:5]; MODE = sys.argv[5] if len(sys.argv) > 5 else "phone"
ASK = json.load(open("ask.json")); KEEP = ("list_dir", "read_file", "grep_search", "edit_file", "write_file")
TOOLS = [t for t in ASK["tools"] if t["function"]["name"] in KEEP]
VOID = {"input", "img", "br", "hr", "col", "meta", "link", "source", "path", "circle", "rect", "line", "polyline"}
class Tree(HTMLParser):
    def __init__(s, page): super().__init__(convert_charrefs=True); s.root = {"tag": "", "a": {}, "kids": [], "up": None}; s.now = s.root; s.all = []; s.feed(page)
    def handle_starttag(s, tag, a):
        n = {"tag": tag, "a": dict(a), "kids": [], "up": s.now}; s.now["kids"].append(n); s.all.append(n)
        if tag not in VOID: s.now = n
    def handle_startendtag(s, tag, a): s.now["kids"].append({"tag": tag, "a": dict(a), "kids": [], "up": s.now})
    def handle_endtag(s, tag):
        n = s.now
        while n["up"] and n["tag"] != tag: n = n["up"]
        if n["up"]: s.now = n["up"]
    def handle_data(s, d): s.now["kids"].append(d)
def text(n): return n if isinstance(n, str) else "".join(text(k) for k in n["kids"])
class App:
    def __init__(s): s.p = subprocess.Popen([TOOL, REPO, MODE], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True); s.wait("ready")
    def wait(s, what):
        while (l := s.p.stdout.readline()) and l.strip() != what: pass
    def say(s, line): s.p.stdin.write(line + "\n"); s.p.stdin.flush()
    def page(s): return open("/tmp/draw.html").read()
    def tap(s, label):
        f = [n for n in Tree(s.page()).all if "data-on-click" in n["a"] and (label in (n["a"].get("title"), n["a"].get("aria-label")) or label in text(n))]
        assert f, "no " + label; f.sort(key=lambda n: (label not in (n["a"].get("title"), n["a"].get("aria-label")), len(text(n)))); n = f[0]; nums = []
        while n: "data-on-click" in n["a"] and nums.append(n["a"]["data-on-click"]); n = n["up"]
        s.say(",".join(nums)); s.wait("done")
    def go(s, way):
        for w in way: s.tap(w)
        return s.page()
    def context(s, ask): s.say("!ctx " + ask); s.wait("done"); return open("/tmp/ctx.txt").read()
    def unclear(s): s.say("!unclear"); return s.p.stdout.readline().strip()
    def close(s): s.p.stdin.close(); s.p.wait()
def git(*a): return subprocess.run(["git", "-C", REPO, *a], capture_output=True, text=True).stdout
def inside(path):
    p = os.path.realpath(os.path.join(REPO, path.replace("/workspace/mesa/", "").lstrip("/"))); assert p.startswith(os.path.realpath(REPO)); return p
def run(name, a):
    try:
        if name == "read_file":
            l = open(inside(a["path"])).read().split("\n"); f = int(a.get("start_line") or a.get("offset") or 1); n = int(a.get("end_line") or f + 199); return "\n".join(l[f - 1:n])[:16000]
        if name == "list_dir": return "\n".join(sorted(os.listdir(inside(a.get("path") or "."))))
        if name == "grep_search":
            q = a.get("query") or a.get("pattern") or ""; r = subprocess.run(["grep", "-rnIF", "--exclude-dir=.git", "--exclude-dir=target", q, inside(a.get("path") or ".")], capture_output=True, text=True).stdout.replace(os.path.realpath(REPO) + "/", ""); return r[:6000] or "no matches"
        if name == "write_file": open(inside(a["path"]), "w").write(a["content"]); return "wrote " + a["path"]
        if name == "edit_file":
            p = inside(a["path"]); t = open(p).read(); o = a["old_string"]
            if not o or o not in t: return "old_string not found in " + a["path"]
            open(p, "w").write(t.replace(o, a["new_string"]) if a.get("replace_all") else t.replace(o, a["new_string"], 1)); return "edited " + a["path"]
        return "unknown tool"
    except Exception as e: return f"error: {e}"
def ask(messages):
    body = {"model": "m", "messages": messages, "tools": TOOLS, "temperature": 0.2, "max_tokens": 900, "chat_template_kwargs": {"enable_thinking": False}, "cache_prompt": True}
    r = urllib.request.Request(API + "/v1/chat/completions", json.dumps(body).encode(), {"Content-Type": "application/json"}); return json.load(urllib.request.urlopen(r, timeout=900))
def added(): return "\n".join(l[1:] for l in git("diff", "-U0").split("\n") if l.startswith("+") and not l.startswith("+++"))
def order(*w): return lambda h: (lambda t: all(x in t for x in w) and [t.index(x) for x in w] == sorted(t.index(x) for x in w))(re.sub("<[^>]*>", "|", h))
has = lambda *w: lambda h: all(x in h for x in w); lacks = lambda *w: lambda h: not any(x in h for x in w)
css = lambda rule: lambda h: bool(re.search(rule, added(), re.I)); both = lambda *f: lambda h: all(x(h) for x in f)
COLOUR = r"(orange|#[0-9a-f]{3,8}|oklch\(|rgb|hsl)"
CASES = [
    ("card name", ["Menu"], "Change “Mesa Assistant” to “Your assistant”", has("Your assistant")),
    ("heading", ["Menu"], "Rename the heading “Projects” to “My work”", has("My work")),
    ("placeholder", ["Menu"], "The search box should say “Find a chat”", has('placeholder="Find a chat"')),
    ("text box", [], "Change “Ask Mesa” to “Write something”", has("Write something")),
    ("tab colour", ["Menu"], "Make the selected tab orange", css(r"(background|color|fill|border)[^;\n]*" + COLOUR)),
    ("square cards", ["Menu"], "Make the corners of the project cards square", css(r"border-radius:\s*0")),
    ("bigger names", ["Menu"], "Make the project names bigger", css(r"font(-size)?:")),
    ("setting name", ["Menu", "Settings"], "Rename “Appearance” to “Look and colours”", has("Look and colours")),
    ("move a row", ["Menu", "Settings"], "Move “Voice” to the top of the list", order("Voice", "Providers", "Agent")),
    ("remove a row", ["Menu", "Settings"], "Remove “Usage” from this list", both(lacks(">Usage<"), has("Storage"))),
    ("hide a number", ["Menu"], "Hide the number beside “Recents”", both(lacks("recents-count"), has("Recents"))),
    ("switch name", ["Menu", "Settings", "Appearance"], "Change “Less movement” to “Calm mode”", has("Calm mode")),
    ("swap parts", ["Menu", "Settings", "Appearance"], "Put Brightness above Colours", order("Brightness", "Light", "Colours")),
    ("taller keys", ["Terminal"], "Make the keys Esc, Tab and Ctrl taller", css(r"(height|padding)[^;\n]*:")),
    ("green bubble", [], "Make the bubbles with my own messages green", css(r"(background|color)[^;\n]*(green|#[0-9a-f]{3,8}|oklch|rgb|hsl)")),
    ("bold link", ["Menu"], "Make “View all” bold", css(r"(font-weight|font):[^;\n]*|strong|<b>")),
    ("files heading", ["Files"], "Say “Pick a project” instead of “Choose a project”", has("Pick a project")),
    ("new line", ["Menu"], "Under the name Mesa at the top, add the small text “Good to see you”", has("Good to see you")),
    ("tools heading", ["Menu", "Tools"], "Change “Extend Mesa” to “Add-ons”", has("Add-ons")),
    ("row text", ["Menu", "Settings"], "Under “Voice” it should say “Speak and listen”", has("Speak and listen")),
]
only = os.environ.get("ONLY"); good = 0; spent = [0, 0, 0.0]; rows = []
for name, way, wish, right in CASES:
    if only and only not in name: continue
    git("checkout", "-q", "."); app = App(); app.go(way); context = app.context(wish)
    messages = ASK["system"][:1] + [{"role": "user", "content": wish + "\n\n" + context}]; t = time.time(); calls = []; read = wrote = 0; why = ""; said = ""
    for step in range(8):
        try: r = ask(messages)
        except Exception as e: why = f"no answer: {e}"; break
        m = r["choices"][0]["message"]; u = r.get("usage", {}); read += u.get("prompt_tokens", 0) - (u.get("prompt_tokens_details") or {}).get("cached_tokens", 0); wrote += u.get("completion_tokens", 0); messages.append(m)
        if not m.get("tool_calls"): said = (m.get("content") or "").strip(); break
        for c in m["tool_calls"]:
            try: a = json.loads(c["function"]["arguments"] or "{}")
            except Exception: a = {}
            out = run(c["function"]["name"], a); calls.append(c["function"]["name"] + ("" if not out.startswith(("old_string", "error", "unknown")) else "!")); messages.append({"role": "tool", "tool_call_id": c["id"], "content": out})
    took = time.time() - t; app.say(""); app.wait("done"); unclear = app.unclear(); app.close()
    try: app = App(); page = app.go(way); app.close(); ok = right(page) and not unclear
    except Exception as e: ok = False; why = why or f"broken: {e}"
    files = len([l for l in git("status", "--short").split("\n") if l.strip()]); ok = ok and 0 < files <= 3
    good += ok; spent[0] += read; spent[1] += wrote; spent[2] += took
    print(f"{'ok ' if ok else 'BAD'} {name:14} {took:5.0f}s read {read:6} wrote {wrote:4} files {files} {' '.join(calls)[:120]} {why} {unclear[:120]} | {said[:120]!r}", flush=True)
    if not ok: print("    " + added()[:300].replace("\n", " / "), flush=True)
git("checkout", "-q", "."); n = len(CASES) if not only else 1
print(f"RESULT {LABEL} {MODE} | {good}/{n} | {spent[2]/n:.0f} s each here | read {spent[0]//n} wrote {spent[1]//n} tokens each")
