"""Scenes: gen.py <part>"""
import sys, os, random, wave, numpy as np
from scene import *
part = int(sys.argv[1]); rng = random.Random(1000 + part); os.makedirs("scenes", exist_ok=True); np.random.seed(part)
def save(name, x):
    x = x + np.random.randn(len(x)) * .0008
    with wave.open("scenes/" + name, "wb") as w: w.setnchannels(1); w.setsampwidth(2); w.setframerate(R); w.writeframes((np.clip(x, -1, 1) * 32767).astype("<i2").tobytes())
def far(x):
    """From the other side of the room."""
    n = int(.5 * R); h = np.random.randn(n) * np.exp(-np.arange(n) / (R * .09)) * .09; h[0] = 1; return np.convolve(x, h.astype("float32"))[:len(x)]
lines = []; quiet = lambda s: np.zeros(int(s * R), "float32")
for o in rng.sample(range(900), 4):
    me = f"me{o}"; loud = rng.uniform(.06, .18)
    x = np.concatenate([quiet(.5)] + [p for t in LESSONS for p in (lambda c: (c / level(c) * loud, quiet(2.2)))(room(say(t, o), rng))]); save(me + ".wav", x); lines.append("owner " + me)
    for at, snr in enumerate((None, 20, 15, 10, 5, "nobody")):
        people = 1 + (at + o) % 2; long = 24; n = long * R
        x = quiet(long) if snr is None else far(talk(long, rng, people)); x = x / (level(x) if snr is not None else 1) * loud * 10 ** (-(snr if isinstance(snr, int) else 12) / 20)
        said = []
        if snr != "nobody":
            for start, text in zip((7, 15), rng.sample(COMMANDS, 2)):
                c = room(say(text, o), rng); c = c / level(c) * loud; a = int(start * R + rng.uniform(-1, 1) * R); x[a:a + len(c)] += c; said.append(f"{a * 1000 // R}:{(a + len(c)) * 1000 // R}:{text}")
        name = f"{me}_{snr}.wav"; save(name, x); lines.append("\t".join(["scene " + name, me, str(snr), str(people), "|".join(said)]))
open("scenes/list.txt", "w").write("\n".join(lines) + "\n")
