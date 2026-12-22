"""Actions-only smoke test for the framed microphone worker."""
from pathlib import Path
import math
import random
import struct
import subprocess
import wave

RATE = 16000


def frame(pcm):
    return struct.pack("<I", len(pcm) // 2) + pcm


def frames(samples):
    """20 ms pieces, as the microphone delivers them."""
    pcm = struct.pack(f"<{len(samples)}h", *(max(-32768, min(32767, int(s))) for s in samples))
    return b"".join(frame(pcm[at:at + 640]) for at in range(0, len(pcm) - 639, 640))


END = bytes(4)
FORGET = b"\xff" * 4


def run(sent):
    data = subprocess.check_output(["./transcribe", "speech", "cpu"], input=sent)
    events = []
    while data:
        n, = struct.unpack_from("<I", data)
        assert 1 <= n <= 32769 and len(data) >= 4 + n
        events.append(data[4:4 + n].decode("utf-8"))
        data = data[4 + n:]
    assert events.pop(0) == "Rcpu"
    return events


def heard(events):
    """Milliseconds in all, and of a voice, in the last report."""
    return [int(n) for n in [e for e in events if e.startswith("V")][-1].split()[1:]]


with wave.open(str(sorted(Path("speech/test_wavs").glob("*.wav"))[0]), "rb") as wav:
    assert wav.getframerate() == RATE and wav.getnchannels() == 1 and wav.getsampwidth() == 2
    words = [s for s, in struct.iter_unpack("<h", wav.readframes(wav.getnframes()))]
speech = frames(words)
events = run((speech + END) * 2 + speech[:644 * 25] + FORGET + speech + END)
finals = [e[1:].strip() for e in events if e.startswith("F")]
assert len(finals) == 4 and finals[0] and finals[0] == finals[1] == finals[3], finals
assert finals[2] == "", "what was forgotten has no text"
assert sum(e.startswith("P") for e in events) >= 2
length, voice = heard(events)
print("Live partials and repeat transcription verified", len(events), finals[0])
print("Voice in the sample:", voice, "of", length, "ms")
assert voice * 2 > length



# Who is speaking: one row of numbers for each voice.
def voices(events):
    """How much speech each row is based on, and the row."""
    rows = [[float(n) for n in e[1:].split()] for e in events if e.startswith("S")]
    return [(int(row[0]), row[1:]) for row in rows]


def likeness(a, b):
    dot = lambda x, y: sum(p * q for p, q in zip(x, y))
    return dot(a, b) / math.sqrt(dot(a, a) * dot(b, b))


rows = voices(events)
print("Voice described after", [ms for ms, _ in rows], "ms of speech")
assert rows and 1000 <= rows[0][0] <= 1100 and all(len(row) >= 64 for _, row in rows)
with wave.open("sample.wav", "rb") as wav:
    rate = wav.getframerate()
    robot = [s for s, in struct.iter_unpack("<h", wav.readframes(wav.getnframes()))]
robot = [robot[t * rate // RATE] for t in range(len(robot) * RATE // rate)]
half = len(words) // 2
first, second = (voices(run(frames(part) + END))[-1][1] for part in (words[:half], words[half:]))
other = voices(run(frames(robot) + END))[-1][1]
print("Same person: %.2f, somebody else: %.2f" % (likeness(first, second), likeness(first, other)))
assert likeness(first, second) > 0.36 > 0.28 > likeness(first, other)

# Loud sounds that nobody spoke, each for four seconds.
random.seed(7)
time = range(RATE * 4)
wave_at = lambda hertz, t: math.sin(2 * math.pi * hertz * t / RATE)
chord = [(262, 330, 392), (220, 277, 330), (294, 370, 440), (196, 247, 294)]
sounds = {
    "hiss": [random.gauss(0, 3000) for _ in time],
    "hum": [6000 * wave_at(100, t) + 2000 * wave_at(200, t) for t in time],
    "chords": [2500 * sum(wave_at(note, t) for note in chord[t // RATE]) for t in time],
    "knocks": [random.gauss(0, 12000) * math.exp(-(t % 6400) / 250) for t in time],
}
for name, sound in sounds.items():
    length, voice = heard(run(frames(sound) + END))
    print("Voice in", name + ":", voice, "of", length, "ms")
    assert voice < 700, name
# And a voice in front of a hiss.
mixed = [word + random.gauss(0, 400) for word in words]
length, voice = heard(run(frames(mixed) + END))
print("Voice in front of a hiss:", voice, "of", length, "ms")
assert voice * 2 > length

# No input pipe, transcript or action events are allowed in diagnostic mode.
data = subprocess.check_output(["./transcribe", "speech", "cpu", "test"], stdin=subprocess.DEVNULL)
assert data.startswith(struct.pack("<I", 4) + b"Rcpu")
data = data[8:]
for run in ("first", "warm"):
    n, = struct.unpack_from("<I", data)
    assert data[4:5] == b"B" and 1 < n <= 32
    duration, elapsed = map(int, data[5:4 + n].split())
    assert 1000 <= duration <= 8000 and elapsed > 0
    print("Speech sample verified", run, duration, "ms audio in", elapsed, "ms")
    data = data[4 + n:]
assert not data
