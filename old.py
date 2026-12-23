"""Piper and Kokoro with the version that Mesa uses."""
import glob, json, os, time, wave, numpy as np, sherpa_onnx
os.makedirs("out", exist_ok=True)
TEXTS = ["Okay, I opened YouTube and searched for relaxing music.",
         "Your alarm is set for seven in the morning. Anything else?",
         "Transformer T1 is a thirty one point five megavolt ampere unit. The oil test came back clean, and the bushings are still on order.",
         "I can not find the settings app on this screen. Do you want me to go back and try again?",
         "The message to Sara is ready. It says: I will be ten minutes late. Should I send it now?"]

all = {}
def sherpa(name, model, threads, sid=0):
    t = sherpa_onnx.OfflineTts(sherpa_onnx.OfflineTtsConfig(model=sherpa_onnx.OfflineTtsModelConfig(num_threads=threads, **model))); t.generate("Hello.", sid=sid); rows = all.setdefault(name, [])
    for i, text in enumerate(TEXTS):
        first = []; b = time.time(); a = t.generate(text, sid=sid, callback=lambda s, p: first.append(time.time() - b) or 1); d = time.time() - b
        f = f"out/{name.split()[0].strip(',').lower()}_{i + 1}.wav"; x = np.array(a.samples, "float32")
        with wave.open(f, "wb") as w: w.setnchannels(1); w.setsampwidth(2); w.setframerate(a.sample_rate); w.writeframes((np.clip(x, -1, 1) * 32767).astype("<i2").tobytes())
        rows.append((f, d, first[0] if first else d, text))
for th in (4, 2):
    P = "vits-piper-en_US-lessac-medium"; sherpa(f"Piper, {th} cores", dict(vits=sherpa_onnx.OfflineTtsVitsModelConfig(model=P + "/en_US-lessac-medium.onnx", lexicon="", tokens=P + "/tokens.txt", data_dir=P + "/espeak-ng-data")), th)
    K = "kokoro-int8-multi-lang-v1_0"; m = glob.glob(K + "/model*.onnx")[0]; sherpa(f"Kokoro, {th} cores", dict(kokoro=sherpa_onnx.OfflineTtsKokoroModelConfig(model=m, voices=K + "/voices.bin", tokens=K + "/tokens.txt", data_dir=K + "/espeak-ng-data", lexicon=K + "/lexicon-us-en.txt")), th, 3)
json.dump(all, open("/tmp/old.json", "w"))
