"""Makes an Android app out of a Godot game: `mesa-game app`.

It works on a copy, so nothing in the project changes. Godot puts the game into the app that its
makers have built, and Debian's own tool signs it. Nothing of Google is needed for that."""
import io
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.request
import zipfile
import zlib

HOME = "/root"
MESA = "/usr/local/share/mesa"
RELEASES = "https://github.com/godotengine/godot-builds/releases/download"
TEMPLATE = "android_release.apk"
KEY = f"{HOME}/.android/debug.keystore"
# Godot looks for Google's tools before it begins, although it does not use them here.
TOOLS = "/var/lib/mesa/android"
ASKS_FOR = re.compile(r"Unable to find Android SDK package '([\w./-]+)'")
COLORS = re.compile(r"\x1b\[[0-9;]*m")
OWN = """gradle_build/use_gradle_build=false
architectures/armeabi-v7a=false
architectures/arm64-v8a=true
architectures/x86=false
architectures/x86_64=false
package/signed=false
"""
OURS = re.compile(r"^(gradle_build/|architectures/|custom_template/|keystore/|package/(signed|unique_name|name)=)")

for_mesa = sys.argv[1:2] == ["--for-mesa"]


def tell(what, words):
    """Mesa's page shows some words, and the others are for whoever reads along."""
    print(f"@@ {what} {words}" if for_mesa else words, flush=True)


def stop(words, lines=()):
    print(*lines, sep="\n", flush=True)
    tell("mistake", words)
    sys.exit(1)


class Far(io.RawIOBase):
    """A file on a server, of which only parts are read."""

    def __init__(self, url):
        with urllib.request.urlopen(urllib.request.Request(url, method="HEAD")) as about:
            self.url, self.size, self.at = about.geturl(), int(about.headers["Content-Length"]), 0

    def seekable(self):
        return True

    def readable(self):
        return True

    def tell(self):
        return self.at

    def seek(self, to, whence=0):
        self.at = to + (0, self.at, self.size)[whence]
        return self.at

    def readinto(self, into):
        end = min(self.at + len(into), self.size)
        if end <= self.at:
            return 0
        part = urllib.request.Request(self.url, headers={"Range": f"bytes={self.at}-{end - 1}"})
        with urllib.request.urlopen(part) as answer:
            data = answer.read()
        into[: len(data)] = data
        self.at += len(data)
        return len(data)


def template(version):
    """What the makers have built for Android. Their whole pack is 1.3 GB, this part 102 MB."""
    all_of_them = f"{HOME}/.local/share/godot/export_templates"
    folder = f"{all_of_them}/{version}"
    if os.path.exists(f"{folder}/{TEMPLATE}"):
        return
    tell("tool", "Godot for Android (102 MB)")
    release = "-".join(version.rsplit(".", 1))
    pack = f"{RELEASES}/{release}/Godot_v{release}_export_templates.tpz"
    # Those of older versions are of no use any more.
    shutil.rmtree(all_of_them, ignore_errors=True)
    os.makedirs(folder)
    try:
        with zipfile.ZipFile(io.BufferedReader(Far(pack), 8 << 20)) as parts:
            with parts.open(f"templates/{TEMPLATE}") as part, open(f"{folder}/part", "wb") as file:
                shutil.copyfileobj(part, file, 8 << 20)
    except OSError as err:
        print(err)
        tell("fail", "Godot for Android could not be downloaded. Is the phone online?")
        sys.exit(1)
    os.rename(f"{folder}/part", f"{folder}/{TEMPLATE}")


def stand_in(package):
    """A folder that looks like one of Google's tools."""
    folder = f"{TOOLS}/{package}"
    os.makedirs(folder, exist_ok=True)
    for name in ("adb", "apksigner", "zipalign"):
        with open(f"{folder}/{name}", "w") as file:
            file.write("#!/bin/sh\n")
        os.chmod(f"{folder}/{name}", 0o755)


def settings(version):
    """Godot's settings for this, away from the user's own."""
    java = os.path.dirname(os.path.dirname(os.path.realpath("/usr/bin/java")))
    folder = f"{TOOLS}/config/godot"
    os.makedirs(folder, exist_ok=True)
    name = ".".join(version.split(".")[:2])
    with open(f"{folder}/editor_settings-{name}.tres", "w") as file:
        file.write('[gd_resource type="EditorSettings" format=3]\n\n[resource]\n'
                   f'export/android/java_sdk_path = "{java}"\nexport/android/android_sdk_path = "{TOOLS}"\n')


def copy(project, to):
    """The project as it is now. What Godot has read already stays, so that it is fast."""
    os.makedirs(to, exist_ok=True)
    for name in os.listdir(to):
        if name != ".godot":
            path = f"{to}/{name}"
            shutil.rmtree(path) if os.path.isdir(path) and not os.path.islink(path) else os.remove(path)
    first = not os.path.isdir(f"{to}/.godot")
    skip = shutil.ignore_patterns(".git", "*.apk", "look.png*", "play.png*", *([] if first else [".godot"]))
    shutil.copytree(project, to, ignore=skip, dirs_exist_ok=True, symlinks=True)


def sections(text):
    """`[preset.0]` and what stands below it, for each section."""
    parts = re.split(r"^\[(preset\.\d+(?:\.options)?)\]\s*$", text, flags=re.M)
    return dict(zip(parts[1::2], parts[2::2]))


def short(name, project):
    """A name for Android, which takes no Kurdish letters. Each game needs its own."""
    for words in (name, os.path.basename(project)):
        letters = re.sub(r"[^a-z0-9]", "", words.lower()).lstrip("0123456789")
        if letters:
            return letters
    return f"game{zlib.crc32(name.encode())}"


def preset(folder, own, shown, ending):
    """How the game becomes an app: as its project says, but built the simple way. Tells the id."""
    path = f"{folder}/export_presets.cfg"
    text = open(path, encoding="utf-8").read() if os.path.exists(path) else ""
    known = sections(text)
    mine = next((key for key, words in known.items() if 'platform="Android"' in words), None)
    head = known.get(mine, "")
    options = known.get(f"{mine}.options", "")
    if re.search(r"^gradle_build/use_gradle_build=true", options, re.M):
        print("The project builds its app with Gradle. This one is made without it, so its plugins are missing.")
    given = re.search(r'^package/unique_name="([^"]+)"', options, re.M)
    app = given.group(1).replace("$genname", own) if given else f"com.mesa.{own}"
    app += ending
    keep = re.sub(r"^(name|platform|runnable|export_path)=.*\n?", "", head, flags=re.M).strip()
    for key, usual in (("export_filter", "all_resources"), ("include_filter", ""), ("exclude_filter", "")):
        if not re.search(f"^{key}=", keep, re.M):
            keep += f'\n{key}="{usual}"'
    rest = "\n".join(line for line in options.strip().splitlines() if not OURS.match(line))
    shown = shown.replace('"', "'")
    with open(path, "w", encoding="utf-8") as file:
        file.write(f'[preset.0]\nname="Mesa"\nplatform="Android"\nrunnable=true\n{keep}\n\n[preset.0.options]\n'
                   f'{rest}\n{OWN}package/unique_name="{app}"\npackage/name="{shown}"\n')
    # Android's way to pack pictures. Without it Godot refuses.
    with open(f"{folder}/project.godot", "r+", encoding="utf-8") as file:
        if "import_etc2_astc=true" not in file.read():
            file.write("\n[rendering]\n\ntextures/vram_compression/import_etc2_astc=true\n")
    return app


def has_ranges(folder):
    """Whether a script has a number for a slider."""
    for home, _, names in os.walk(folder):
        for name in names:
            if name.endswith(".gd"):
                with open(f"{home}/{name}", encoding="utf-8", errors="replace") as file:
                    if "@export_range" in file.read():
                        return True
    return False


def add_sliders(folder):
    """Sliders for the numbers that have a range, over the running game. Only for a test app."""
    if not has_ranges(folder):
        return
    with open(f"{MESA}/game_tune.gd", encoding="utf-8") as file:
        script = file.read().replace("@BUILD@", str(time.time_ns()))
    with open(f"{folder}/mesa_tune.gd", "w", encoding="utf-8") as file:
        file.write(script)
    with open(f"{folder}/project.godot", "a", encoding="utf-8") as file:
        file.write('\n[autoload]\n\nMesaTune="*res://mesa_tune.gd"\n')


def godot(folder, *words):
    env = dict(os.environ, XDG_CONFIG_HOME=f"{TOOLS}/config")
    run = subprocess.run(["godot", "--headless", "--path", folder, *words], env=env, text=True,
                         errors="replace", stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    lines = [COLORS.sub("", line).rstrip() for line in run.stdout.splitlines()]
    return [line for line in lines if line and not re.match(r"\[ *(\d+%|DONE) *\]|ADDING: |Godot Engine v", line)]


def broken(lines):
    """Mistakes in the code. The game would stop at them."""
    return any("SCRIPT ERROR: " in line for line in lines)


def make(folder, file):
    if not os.path.isdir(f"{folder}/.godot"):
        # The first time it misses what it has not read yet.
        godot(folder, "--import")
    lines = godot(folder, "--import")
    if broken(lines):
        stop("The game has a mistake", lines)
    # Each new Godot may ask for something else, but it always says what.
    for _ in range(6):
        lines = godot(folder, "--export-release", "Mesa", file)
        asked = ASKS_FOR.search("\n".join(lines))
        if os.path.exists(file) or not asked:
            break
        stand_in(asked.group(1))
    if not os.path.exists(file) and any("handle_crash: " in line for line in lines):
        print(*lines, sep="\n", flush=True)
        tell("fail", "Godot crashed. It is no mistake of the game")
        sys.exit(1)
    if broken(lines) or not os.path.exists(file):
        stop("The game has a mistake", lines)


def sign(file, to):
    if not os.path.exists(KEY):
        os.makedirs(os.path.dirname(KEY), exist_ok=True)
        subprocess.run(["keytool", "-genkeypair", "-keystore", KEY, "-storepass", "android", "-keypass", "android",
                        "-alias", "androiddebugkey", "-dname", "CN=Android Debug,O=Android,C=US", "-keyalg", "RSA",
                        "-keysize", "2048", "-validity", "10000"], check=True)
    done = subprocess.run(["apksigner", "sign", "--ks", KEY, "--ks-pass", "pass:android", "--key-pass", "pass:android",
                           "--ks-key-alias", "androiddebugkey", "--v4-signing-enabled", "false", "--out", to, file], text=True, capture_output=True)
    if done.returncode:
        stop("The app could not be signed", [done.stdout + done.stderr])


def main():
    project = os.getcwd()
    text = open("project.godot", encoding="utf-8").read()
    known = re.search(r'^config/name="([^"]+)"', text, re.M)
    name = known.group(1) if known else os.path.basename(project).capitalize()
    work = f"{HOME}/.cache/mesa-game/" + (os.path.relpath(project, "/workspace") if project.startswith("/workspace/") else "game")
    own = short(name, project)
    to = f"{work}/app.apk" if for_mesa else os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else f"{own}.apk")
    # "4.8.stable.official.6b1d9928d" and "4.7.2.stable.debian.4.7.2"
    said = subprocess.run(["godot", "--version"], text=True, capture_output=True).stdout.strip()
    version = re.match(r"[\d.]+\.[a-z]+\d*", said)
    if not version:
        stop("Godot does not start", [said])
    version = version.group(0)
    settings(version)
    template(version)
    if for_mesa:
        print("@@ step App", flush=True)
    copy(project, f"{work}/copy")
    app = preset(f"{work}/copy", own, sys.argv[2] if for_mesa else name, ".mesatest" if for_mesa else "")
    if for_mesa:
        add_sliders(f"{work}/copy")
    raw = f"{work}/raw.apk"
    if os.path.exists(raw):
        os.remove(raw)
    make(f"{work}/copy", raw)
    sign(raw, to)
    os.remove(raw)
    if for_mesa:
        print(f"@@ id {app}\n@@ apk {to}\n@@ done", flush=True)
    else:
        print(f"The app: {to}, {os.path.getsize(to) / 1e6:.0f} MB. Android calls it {app}.")


main()
