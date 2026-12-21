"""Actions-only smoke test for the framed microphone worker."""
from pathlib import Path
import struct
import subprocess
import wave

frames = bytearray()
with wave.open(str(sorted(Path("speech/test_wavs").glob("*.wav"))[0]), "rb") as wav:
    assert wav.getframerate() == 16000 and wav.getnchannels() == 1 and wav.getsampwidth() == 2
    while pcm := wav.readframes(320):
        frames.extend(struct.pack("<I", len(pcm) // 2))
        frames.extend(pcm)
frames.extend(bytes(4))
data = subprocess.check_output(["./transcribe", "speech", "cpu"], input=frames * 2)
events = []
while data:
    n, = struct.unpack_from("<I", data)
    assert 1 <= n <= 32769 and len(data) >= 4 + n
    events.append(data[4:4 + n].decode("utf-8"))
    data = data[4 + n:]
assert events.pop(0) == "Rcpu"
finals = [e[1:].strip() for e in events if e.startswith("F")]
assert len(finals) == 2 and finals[0] and finals[0] == finals[1], finals
assert events[0].startswith("P") and sum(e.startswith("P") for e in events) >= 2
print("Live partials and repeat transcription verified", len(events), finals[0])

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
