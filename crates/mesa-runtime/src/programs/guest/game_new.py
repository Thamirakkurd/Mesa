"""A small game to begin with: `mesa-game new FOLDER [NAME]`."""
import math
import os
import shutil
import struct
import sys
import wave

HERE = "/usr/local/share/mesa/start"
FONTS = "/usr/share/fonts/truetype/noto"
RATE = 22050


def sound(path, seconds, pitch):
    """A short tone. `pitch` tells how high it is at each moment, from 0 to 1."""
    turn, tones = 0.0, []
    for at in range(int(seconds * RATE)):
        part = at / (seconds * RATE)
        turn += pitch(part) / RATE
        wave_now = math.sin(2 * math.pi * turn) + 0.3 * math.sin(6 * math.pi * turn)
        tones.append(int(11000 * wave_now * min(part * 40, 1) * (1 - part) ** 2))
    with wave.open(path, "wb") as file:
        file.setnchannels(1)
        file.setsampwidth(2)
        file.setframerate(RATE)
        file.writeframes(struct.pack(f"<{len(tones)}h", *tones))


def main():
    if len(sys.argv) < 2:
        sys.exit("How is the folder called? mesa-game new FOLDER [NAME]")
    folder = sys.argv[1]
    if os.path.exists(f"{folder}/project.godot"):
        sys.exit(f"There is a game in {folder} already.")
    name = " ".join(sys.argv[2:]) or os.path.basename(os.path.abspath(folder)).capitalize()
    for part in ("fonts", "sounds", "models"):
        os.makedirs(f"{folder}/{part}", exist_ok=True)
    for file in sorted(os.listdir(HERE)):
        with open(f"{HERE}/{file}", encoding="utf-8") as text:
            words = text.read().replace("@NAME@", name.replace('"', "'"))
        with open(f"{folder}/{file}", "w", encoding="utf-8") as new:
            new.write(words)
    for font in ("NotoSans-Bold.ttf", "NotoSansArabic-Bold.ttf"):
        shutil.copy(f"{FONTS}/{font}", f"{folder}/fonts/{font}")
    sound(f"{folder}/sounds/jump.wav", 0.22, lambda part: 260 + 420 * part)
    sound(f"{folder}/sounds/coin.wav", 0.35, lambda part: 990 if part < 0.25 else 1320)
    print(f"{name} is in {folder}. It runs already: mesa-game look")
    print("  main    the level, its light, and the camera that follows the hero")
    print("  hero    runs and jumps; put a model from mesa-3d in the place of \"Look\"")
    print("  coin    a thing to collect, with a sound")
    print("  hud     the joystick, the button for the other thumb, and the counter")


main()
