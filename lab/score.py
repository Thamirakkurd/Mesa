"""What Mesa made of the scenes: score.py <log>..."""
import sys, re, collections
def norm(t): return re.sub(r"[^a-z0-9 ]", "", t.lower()).replace("flash light", "flashlight").replace("you tube", "youtube").replace("sarah", "sara").replace(" 7 ", " seven ").strip()
rows = collections.defaultdict(lambda: dict(n=0, exact=0, inside=0, late=[], shown=0, false=[], miss=[], minutes=0.))
for f in sys.argv[1:]:
    for l in open(f):
        if not l.startswith("HEARD"): continue
        name, me, snr, people, said, heard = l[6:].rstrip("\n").split("\t"); r = rows[snr]; r["minutes"] += .4
        done = [(int(a), norm(t)) for a, t in re.findall(r"=(\d+):([^|]*)\|", heard) if norm(t)]; part = [(int(a), norm(t)) for a, t in re.findall(r"~(\d+):([^|]*)\|", heard)]
        used = set()
        for c in filter(None, said.split("|")):
            a, b, text = c.split(":"); a, b, text = int(a), int(b), norm(text); r["n"] += 1
            hit = [(t, w) for t, w in done if a < t < b + 9000 and w == text and (t, w) not in used]; ins = [(t, w) for t, w in done if a < t < b + 9000 and text in w and (t, w) not in used]
            if any(a < t < b + 4000 and text in w for t, w in part): r["shown"] += 1
            if hit: r["exact"] += 1; r["late"].append(hit[0][0] - b); used.add(hit[0])
            elif ins: r["inside"] += 1; used.add(ins[0]); r["miss"].append(f"{text} -> {ins[0][1]}")
            else: r["miss"].append(f"{text} -> {[w for t, w in done if a < t < b + 9000]}")
        r["false"] += [w for t, w in done if (t, w) not in used]
for snr, r in sorted(rows.items(), key=lambda kv: str(kv[0])):
    late = sorted(r["late"]); print(f"SCORE others {('%s dB quieter' % snr) if snr.isdigit() else {'None': 'silent', 'nobody': 'talk, you do not'}[snr]:17} | done right {r['exact']}/{r['n']}, with extra words {r['inside']}, shown {r['shown']} | after you stop: {late[len(late) // 2] if late else '-'} ms, slowest {late[-1] if late else '-'} | wrong commands {len(r['false'])} in {r['minutes']:.0f} min {r['false'][:4]} | {r['miss'][:6]}")
