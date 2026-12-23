"""How fast and how clearly three voices speak on ARM: Piper, Kokoro, ZONOS3-Mini."""
import subprocess, time, os, re, glob, json, urllib.request, numpy as np, soundfile as sf, sherpa_onnx
from scipy.signal import resample_poly
os.makedirs("out", exist_ok=True)
TEXTS = ["Okay, I opened YouTube and searched for relaxing music.",
         "Your alarm is set for seven in the morning. Anything else?",
         "Transformer T1 is a thirty one point five megavolt ampere unit. The oil test came back clean, and the bushings are still on order.",
         "I can not find the settings app on this screen. Do you want me to go back and try again?",
         "The message to Sara is ready. It says: I will be ten minutes late. Should I send it now?"]
A = glob.glob("sherpa-onnx-nemotron*")[0]
asr = sherpa_onnx.OnlineRecognizer.from_transducer(tokens=A + "/tokens.txt", encoder=A + "/encoder.int8.onnx", decoder=A + "/decoder.int8.onnx", joiner=A + "/joiner.int8.onnx", num_threads=4)
def words(t): return re.sub(r"[^a-z0-9 ]", "", t.lower()).split()
def wrong(a, b):
    a, b = words(a), words(b); d = list(range(len(b) + 1))
    for i, x in enumerate(a, 1):
        p, d[0] = d[0], i
        for j, y in enumerate(b, 1): p, d[j] = d[j], min(d[j] + 1, d[j - 1] + 1, p + (x != y))
    return d[-1]
def hear(x, r):
    s = asr.create_stream(); x = resample_poly(x, 16000, r).astype("float32") if r != 16000 else x
    s.accept_waveform(16000, np.concatenate([x, np.zeros(16000 * 2, "float32")])); s.input_finished()
    while asr.is_ready(s): asr.decode_stream(s)
    return asr.get_result(s)
def rss(pid): return int(re.search(r"VmHWM:\s+(\d+)", open(f"/proc/{pid}/status").read())[1]) // 1024
def report(name, rows, memory):
    took, long, bad, n = (sum(r[i] for r in rows) for i in range(4))
    print(f"RESULT {name:34} | {took / long:.2f} s of work for 1 s of speech | first sound {np.median([r[4] for r in rows]) * 1000:.0f} ms | wrong words {bad} of {n} | memory {memory} MB", flush=True)
def sherpa(name, model, threads, sid=0):
    t = sherpa_onnx.OfflineTts(sherpa_onnx.OfflineTtsConfig(model=sherpa_onnx.OfflineTtsModelConfig(num_threads=threads, **model))); t.generate("Hello.", sid=sid); rows = []
    for i, text in enumerate(TEXTS):
        first = []; b = time.time(); a = t.generate(text, sid=sid, callback=lambda s, p: first.append(time.time() - b) or 1); d = time.time() - b
        x = np.array(a.samples, "float32"); sf.write(f"out/{name.split()[0].strip(",").lower()}_{i + 1}.wav", x, a.sample_rate); h = hear(x, a.sample_rate); rows.append((d, len(x) / a.sample_rate, wrong(text, h), len(words(text)), first[0] if first else d))
    report(name, rows, "-")
for th in (4, 2):
    P = "vits-piper-en_US-lessac-medium"; sherpa(f"Piper, {th} cores", dict(vits=sherpa_onnx.OfflineTtsVitsModelConfig(model=P + "/en_US-lessac-medium.onnx", tokens=P + "/tokens.txt", data_dir=P + "/espeak-ng-data")), th)
    K = "kokoro-int8-multi-lang-v1_0"; m = glob.glob(K + "/model*.onnx")[0]; sherpa(f"Kokoro, {th} cores", dict(kokoro=sherpa_onnx.OfflineTtsKokoroModelConfig(model=m, voices=K + "/voices.bin", tokens=K + "/tokens.txt", data_dir=K + "/espeak-ng-data", lexicon=K + "/lexicon-us-en.txt")), th, 3)
Z = "z/servers/ggml"
def post(port, body):
    b = time.time(); first = None; data = b""
    q = urllib.request.Request(f"http://127.0.0.1:{port}/v2/generate", json.dumps(body).encode(), {"Content-Type": "application/json"})
    with urllib.request.urlopen(q, timeout=600) as r:
        while True:
            c = r.read1(65536)
            if not c: break
            first = first or time.time() - b; data += c
    return time.time() - b, first, np.frombuffer(data[:len(data) // 4 * 4], "<f4")
for port, cores in ((1919, 4), (1920, 2)):
    log = open(f"/tmp/z{port}.log", "w")
    p = subprocess.Popen(["taskset", "-c", f"0-{cores - 1}", Z + "/build/zonos3-server", Z + "/gguf/backbone-ptq.gguf", "--tts-default-voices-dir", "z/assets/default_voices", "--port", str(port)], stdout=log, stderr=log)
    for _ in range(120):
        try: v = json.load(urllib.request.urlopen(f"http://127.0.0.1:{port}/v2/speakers")); break
        except Exception: time.sleep(1)
    else: print(open(f"/tmp/z{port}.log").read()[-3000:]); raise SystemExit("no server")
    if port == 1919: print(json.dumps(v)[:1500])
    L = v if isinstance(v, list) else v.get("speakers", v.get("voices", [])); pick = {}
    for s in L:
        for n in ("AmericanFemale", "AmericanMale"):
            if n.lower() in json.dumps(s).lower().replace(" ", ""): pick.setdefault(n, s.get("id") or s.get("speaker_id") or s.get("speaker_embedding_id"))
    print("voices", pick)
    for n, i in pick.items():
        base = dict(stream=True, seed=1, speaker_embedding_id=i, speaker_mode="embedding")
        try:
            post(port, dict(base, text="Hello.")); rows = []
            for k, text in enumerate(TEXTS):
                d, first, x = post(port, dict(base, text=text)); r = 44100
                if cores == 4: sf.write(f"out/zonos_{n}_{k + 1}.wav", x, r)
                h = hear(x, r); rows.append((d, len(x) / r, wrong(text, h), len(words(text)), first))
            report(f"ZONOS3-Mini {n}, {cores} cores", rows, rss(p.pid) if open(f"/proc/{p.pid}/comm").read().startswith("zonos") else "?")
        except urllib.error.HTTPError as e: print("HTTP", e.code, e.read()[:500])
    p.terminate(); p.wait(); print(open(f"/tmp/z{port}.log").read()[-1200:])
