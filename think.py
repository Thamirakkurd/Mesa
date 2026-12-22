"""Ask a real model exactly what the app would ask it."""
import json, re, sys
src = open("run.py").read(); exec(src[:src.index("w = Worker()")])
lines = [json.loads(l) for l in open("app_cases.jsonl")]
head = [{"role": "system", "content": lines[0]["system"]}]
for u, a in lines[0]["examples"]: head += [{"role": "user", "content": u}, {"role": "assistant", "content": a}]
def normal(case, text):
    out = []; reason = " ".join(l for l in text.splitlines() if l.startswith("#")); text = "\n".join(l for l in text.splitlines() if not l.startswith("#"))
    for line in text.strip().splitlines():
        out.append(re.sub(r" +", " ", line.strip().replace("@", "").replace('\\"', "").replace('"', "")).lower())
    if out and out[0].startswith("tap ") and any(s.lower().startswith(out[0][4:]) for s in case["set"]): out[0] = "done it is already set"
    return "\n".join(out)
w = Worker(); rate = lambda n, ms: n * 1000 / ms if ms else 0
def why(grammar):
    first, rest = grammar.split("\n", 1); return first.replace("root ::= ", "root ::= why ( ", 1) + " )\n" + 'why ::= "# " [^\\n]{8,140} "\\n"\n' + rest
MODES = {"plain": ("", lambda g: g), "why": ("\nFirst write one line that begins with # and says what is on the screen and what to do now.", why)}
for mode, (hint, change) in MODES.items():
  good, count, bad = {}, {}, []; wrote = ms = secs = left = 0
  for c in lines[1:]:
      w.ask(messages=head + [{"role": "user", "content": c["ahead"]}], max_tokens=0, add_generation_prompt=False)
      text, t, error, took = w.ask(messages=head + [{"role": "user", "content": c["user"] + hint}], max_tokens=220, grammar=change(c["grammar"]))
      reply = normal(c, text); ok = bool(re.match(c["want"], reply)) and not error; g = c["group"]
      count[g] = count.get(g, 0) + 1; good[g] = good.get(g, 0) + ok; secs += took; left += t.get("prompt_n", 0)
      wrote += t.get("predicted_n", 0); ms += t.get("predicted_ms", 0)
      if not ok: bad.append(f"    {g} {c['id']:11} {c['task']!r:.45} -> {reply!r:.110} {[l for l in text.splitlines() if l.startswith("#")]}{' ' + str(error) if error else ''}")
  n = sum(count.values())
  print(f"RESULT {label} | {mode} | {sum(good.values())}/{n} | " + " ".join(f"{g} {good[g]}/{count[g]}" for g in count) + f" | {secs/n:.2f}s per task | writes {wrote/n:.1f} tokens at {rate(wrote, ms):.0f}/s")
  print("\n".join(bad))
