"""A pretend AI: what it is told after RUN it does with run_command, and then it says what came."""
import json, re, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
class H(BaseHTTPRequestHandler):
    def log_message(s, *a): pass
    def do_GET(s):
        b = json.dumps({"data": [{"id": "mesa-small"}]}).encode(); s.send_response(200); s.send_header("Content-Type", "application/json"); s.send_header("Content-Length", str(len(b))); s.end_headers(); s.wfile.write(b)
    def do_POST(s):
        d = json.loads(s.rfile.read(int(s.headers["Content-Length"]))); m = d["messages"]; text = lambda x: x if isinstance(x, str) else " ".join(p.get("text", "") for p in x or [])
        at = max((i for i, x in enumerate(m) if x["role"] == "user"), default=0); want = re.search(r"RUN (.*)", text(m[at]["content"]), re.S)
        done = [x for x in m[at + 1:] if x["role"] == "tool"]; print("ASK", len(m), bool(d.get("tools")), text(m[at]["content"])[:200], "| TOOL", text(done[-1]["content"])[-1500:] if done else "", flush=True)
        if "mesa-get" in str(m[0]): open("/tmp/told", "w").write("the rules name mesa-get")
        s.send_response(200); s.send_header("Content-Type", "text/event-stream"); s.end_headers()
        ev = lambda x: (s.wfile.write(("data: " + json.dumps(x) + "\n\n").encode()), s.wfile.flush())
        call = want and not done and d.get("tools")
        if call: ev({"choices": [{"delta": {"content": "I do that now."}, "index": 0}]}); ev({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": f"c{time.time_ns()}", "type": "function", "function": {"name": "run_command", "arguments": json.dumps({"command": want[1].strip(), "seconds": 900})}}]}, "index": 0}]})
        else: ev({"choices": [{"delta": {"content": "DONE: " + (text(done[-1]["content"])[-600:] if done else "Hello.")}, "index": 0}]})
        ev({"choices": [{"delta": {}, "index": 0, "finish_reason": "tool_calls" if call else "stop"}], "usage": {"prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10}}); s.wfile.write(b"data: [DONE]\n\n")
ThreadingHTTPServer(("127.0.0.1", 9100), H).serve_forever()
