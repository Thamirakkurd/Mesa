"""Ask a real model the assistant's real questions, through Mesa's real worker."""
import json, re, struct, subprocess, sys, time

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


w = Worker()
cases = json.load(open("cases.json"))
right = wrote = write_ms = read = read_ms = drafted = accepted = 0
for case in cases:
    system = {"role": "system", "content": case["system"]}
    w.ask(messages=[system, {"role": "user", "content": case["ahead"]}], max_tokens=0, add_generation_prompt=False)
    text, t, error, took = w.ask(messages=[system, {"role": "user", "content": case["user"]}],
                                 max_tokens=160, grammar=case["grammar"])
    ok = bool(re.match(case["want"], text.strip())) and not error
    right += ok
    wrote += t.get("predicted_n", 0); write_ms += t.get("predicted_ms", 0)
    drafted += t.get("draft_n", 0); accepted += t.get("draft_n_accepted", 0)
    print(f"{'ok ' if ok else 'BAD'} {case['id']:14} left {t.get('prompt_n', 0):4} cached {t.get('cache_n', 0):4} "
          f"{took:5.2f}s  {text.strip()!r:.150}{'  ' + str(error) if error else ''}")
long = "\n".join(c["ahead"] for c in cases)[:9000]
_, t, _, _ = w.ask(messages=[{"role": "user", "content": long}], max_tokens=1)
read, read_ms = t["prompt_n"], t["prompt_ms"]
_, p, _, _ = w.ask(messages=[{"role": "user", "content": "Explain in four short sentences why the sea is salty."}], max_tokens=120)
rate = lambda n, ms: n * 1000 / ms if ms else 0
print(f"RESULT {label}: {right}/{len(cases)} right | reads {rate(read, read_ms):.0f}/s | "
      f"writes commands {rate(wrote, write_ms):.1f}/s, prose {rate(p['predicted_n'], p['predicted_ms']):.1f}/s | "
      f"drafted {drafted}, accepted {accepted}")
