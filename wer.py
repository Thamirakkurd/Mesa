"""Accuracy, speed and the wait for the first words, for one chunk size."""
import glob, re, sys, time, sherpa_onnx, soundfile as sf, numpy as np
chunk = int(sys.argv[1]); m = "model/"
r = sherpa_onnx.OnlineRecognizer.from_transducer(tokens=m + "tokens.txt", encoder=m + "encoder.int8.onnx", decoder=m + "decoder.int8.onnx", joiner=m + "joiner.int8.onnx",
    num_threads=2, sample_rate=16000, feature_dim=80, decoding_method="greedy_search", model_type="nemo_transducer")
clean = lambda t: re.sub(r"[^a-z' ]", " ", t.lower()).split()
def dist(a, b):
    d = list(range(len(b) + 1))
    for i, x in enumerate(a, 1):
        p, d[0] = d[0], i
        for j, y in enumerate(b, 1): p, d[j] = d[j], min(d[j] + 1, d[j-1] + 1, p + (x != y))
    return d[-1]
refs = {}
for f in glob.glob("LibriSpeech/dev-clean-2/*/*/*.trans.txt"):
    for l in open(f): k, t = l.strip().split(" ", 1); refs[f.rsplit("/", 1)[0] + "/" + k + ".flac"] = t
files = sorted(refs)[::5][:200]; errors = words = 0; audio = spent = 0; waits = []; revised = 0
for f in files:
    x, sr = sf.read(f, dtype="float32"); assert sr == 16000
    s = r.create_stream(); last = ""; first = None; begin = int(np.argmax(np.abs(x) > 0.02)) / 16000; t0 = time.time()
    for at in range(0, len(x), 320):
        s.accept_waveform(16000, x[at:at+320])
        while r.is_ready(s): r.decode_stream(s)
        text = r.get_result(s)
        if text and first is None: first = (at + 320) / 16000 - begin
        if not text.startswith(last): revised += 1
        last = text
    s.accept_waveform(16000, np.zeros(22400, dtype="float32")); s.input_finished()
    while r.is_ready(s): r.decode_stream(s)
    text = r.get_result(s); spent += time.time() - t0; audio += len(x) / 16000
    if not text.startswith(last): revised += 1
    a, b = clean(refs[f]), clean(text); errors += dist(a, b); words += len(a)
    if first: waits.append(first)
print(f"RESULT {chunk} ms | word errors {100*errors/words:.2f} % of {words} | {spent/audio:.2f} s for each second (2 threads) | first words after {np.median(waits):.2f} s | words changed later {revised}")
