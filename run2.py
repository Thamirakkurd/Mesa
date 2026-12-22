"""Ask a real model the assistant's real questions, through Mesa's real worker."""
import json, re, os, struct, subprocess, sys, time

worker_path, model, label, *extra = sys.argv[1:]


class Worker:
    def __init__(self):
        args = [worker_path, "-m", model, "-c", "4096", "-t", "4", "-tb", "4", "-np", "1", "-b", "512",
                "-ub", "512", "-cram", "512", "--jinja", "--fit", "off", "-ngl", "0", "--no-mmproj",
                "--no-warmup", "--cache-reuse", "256", *extra]
        self.log = open("worker.log", "w")
        self.p = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log)
        if self.frame() != b"CPU":
            raise SystemExit("did not start\n" + open("worker.log").read()[-3000:])

    def frame(self):
        head = self.p.stdout.read(4)
        if len(head) < 4:
            raise SystemExit("worker died\n" + open("worker.log").read()[-3000:])
        return self.p.stdout.read(struct.unpack("<I", head)[0])

    def ask(self, **body):
        data = json.dumps({"model": "x", "stream": True, "temperature": 0, "cache_prompt": True,
                           "chat_template_kwargs": {"enable_thinking": False}, **body}).encode()
        self.p.stdin.write(struct.pack("<I", len(data)) + data)
        self.p.stdin.flush()
        text, timings, error, start = "", {}, None, time.time()
        while chunk := self.frame():
            if chunk.startswith(b"error "):
                error = chunk.decode()[:300]
                continue
            for line in chunk.decode().splitlines():
                if line.startswith("data: ") and line != "data: [DONE]":
                    event = json.loads(line[6:])
                    error = event.get("error", error)
                    timings = event.get("timings", timings)
                    for choice in event.get("choices", []):
                        text += choice["delta"].get("content") or ""
        return text, timings, error, time.time() - start



import prompts, screens
variants = os.environ.get("VARIANTS", "third+gate third+gate2 third+gate+hint").split()
w = Worker()
def rate(n, ms): return n * 1000 / ms if ms else 0
for v in variants:
    good = {"A": 0, "B": 0, "C": 0}; count = {"A": 0, "B": 0, "C": 0}; wrote = write_ms = secs = left = drafted = accepted = 0; bad = []
    for group, name, screen, task, progress, want in screens.CASES:
        head, scr, grammar = prompts.build(v, screen, task, progress)
        w.ask(messages=head + [{"role": "user", "content": scr + "Task:"}], max_tokens=0, add_generation_prompt=False)
        text, t, error, took = w.ask(messages=head + [{"role": "user", "content": prompts.question(v, scr, task, progress)}],
                                     max_tokens=120, grammar=grammar)
        reply = prompts.normal(v, screen, text, task); ok = bool(re.match(want, reply)) and not error
        count[group] += 1; good[group] += ok; secs += took; left += t.get("prompt_n", 0)
        wrote += t.get("predicted_n", 0); drafted += t.get("draft_n", 0); accepted += t.get("draft_n_accepted", 0); write_ms += t.get("predicted_ms", 0)
        if not ok: bad.append(f"    {group} {name:11} {task!r:.45} -> {reply!r:.110}{' ' + str(error) if error else ''}")
    n = sum(count.values())
    print(f"RESULT {label} | {v} | A {good['A']}/{count['A']} B {good['B']}/{count['B']} C {good['C']}/{count['C']} | {secs / n:.2f}s per task | reads {left / n:.0f}, writes {wrote / n:.1f} tokens at {rate(wrote, write_ms):.0f}/s | drafted {drafted}, accepted {accepted}", flush=True)
    print("\n".join(bad), flush=True)

    _, p, _, _ = w.ask(messages=[{"role": "user", "content": "Explain in four short sentences why the sea is salty."}], max_tokens=120)
    print(f"PROSE {label} {rate(p['predicted_n'], p['predicted_ms']):.1f}/s drafted {p.get('draft_n', 0)} accepted {p.get('draft_n_accepted', 0)}")
