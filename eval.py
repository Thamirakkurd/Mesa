"""How well a model tells one speaker from others when only a short command is heard."""
import glob, sys, time, random, numpy as np, sherpa_onnx, soundfile as sf
ex = sherpa_onnx.SpeakerEmbeddingExtractor(sherpa_onnx.SpeakerEmbeddingExtractorConfig(model="speaker.onnx", num_threads=2))
def embed(x):
    s = ex.create_stream(); s.accept_waveform(16000, x); s.input_finished(); v = np.array(ex.compute(s)); return v / np.linalg.norm(v)
random.seed(3); who = {}
for f in sorted(glob.glob("LibriSpeech/dev-clean-2/*/*/*.flac")): who.setdefault(f.split("/")[2], []).append(f)
def speech(f):
    x, _ = sf.read(f, dtype="float32"); e = np.abs(x) > 0.01; a = int(np.argmax(e)); return x[a:]
profiles, tests = {}, []
for k, fs in who.items():
    fs = fs[:]; random.shuffle(fs)
    # Three sentences of five seconds, as somebody would read them once.
    v = sum(embed(speech(f)[:80000]) for f in fs[:3]); profiles[k] = v / np.linalg.norm(v)
    tests += [(k, speech(f)) for f in fs[3:15]]
names = list(profiles); P = np.stack([profiles[k] for k in names])
noise = lambda x, snr: x + np.random.randn(len(x)).astype("float32") * np.sqrt((x ** 2).mean() / 10 ** (snr / 10))
for seconds in (0.7, 1.0, 1.5, 2.5):
    for snr in (None, 10):
        n = int(seconds * 16000); t0 = time.time(); same, other = [], []
        use = [(k, x[:n]) for k, x in tests if len(x) >= n]
        E = np.stack([embed(x if snr is None else noise(x, snr)) for _, x in use]); took = (time.time() - t0) / len(use) * 1000
        S = E @ P.T
        for (k, _), row in zip(use, S): i = names.index(k); same.append(row[i]); other += [v for j, v in enumerate(row) if j != i]
        same, other = np.sort(same), np.sort(other)
        best = min(np.concatenate([same, other]), key=lambda t: abs((same < t).mean() - (other >= t).mean()))
        out = " | ".join(f"at {t:.2f}: misses you {100*(same<t).mean():.1f} %, lets others in {100*(other>=t).mean():.1f} %" for t in (0.25, 0.35, 0.45))
        print(f"RESULT {sys.argv[1]} | {seconds} s{' noisy' if snr else ''} | equal error {100*(same<best).mean():.1f} % at {best:.2f} | {took:.0f} ms | {out}")
