"""One person gives commands while others talk. Everything is 16 kHz."""
import glob, random, numpy as np, sherpa_onnx, soundfile as sf
from scipy.signal import resample_poly
R = 16000
LESSONS = ["Hello Mesa, this is my voice, and I would like you to listen to me.",
           "Open YouTube and search for a song I like.",
           "Turn the volume down and send a message to my friend."]
COMMANDS = ["Scroll down", "Go back", "Open YouTube", "Open settings", "Turn on the flashlight", "Scroll up",
            "Search for relaxing music", "Turn the volume down", "Open the camera", "What time is it",
            "Send a message to Sara", "Set an alarm for seven in the morning"]
T = glob.glob("vits-piper-en_US-libritts_r-medium")[0]
from piper import PiperVoice, SynthesisConfig
M = glob.glob(T + "/*.onnx")[0]
tts = PiperVoice.load(M, M + ".json")

def trim(x):
    e = np.convolve(np.abs(x), np.ones(320) / 320, "same") > 0.01
    at = np.flatnonzero(e); return x[max(0, at[0] - 800):at[-1] + 800] if len(at) else x

def say(text, who):
    c = list(tts.synthesize(text, syn_config=SynthesisConfig(speaker_id=who)))
    x = np.concatenate([p.audio_float_array for p in c]).astype("float32")
    return trim(resample_poly(x, R, c[0].sample_rate).astype("float32"))

def level(x):
    """Loudness while there is sound."""
    f = x[:len(x) // 320 * 320].reshape(-1, 320); r = np.sqrt((f ** 2).mean(1)); return np.sqrt((r[r > r.max() * .1] ** 2).mean())

books = {}
for f in sorted(glob.glob("LibriSpeech/dev-clean-2/*/*/*.flac")): books.setdefault(f.split("/")[2], []).append(f)
def talk(seconds, rng, people=1):
    """Others, one after the other sentence, without long pauses."""
    out = np.zeros(int(seconds * R), "float32")
    for who in rng.sample(sorted(books), people):
        parts = []; n = 0
        while n < len(out):
            x, _ = sf.read(rng.choice(books[who]), dtype="float32"); x = trim(x); x = x / level(x); parts += [x, np.zeros(int(rng.uniform(.1, .4) * R), "float32")]; n += len(parts[-1]) + len(x)
        out += np.concatenate(parts)[:len(out)]
    return out / level(out)

def room(x, rng):
    """A small echo, as in a living room."""
    n = int(.25 * R); h = np.random.RandomState(rng.randrange(1 << 30)).randn(n) * np.exp(-np.arange(n) / (R * .05)) * .05; h[0] = 1
    return np.convolve(x, h.astype("float32"))[:len(x)]
