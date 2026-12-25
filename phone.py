"""Small helpers to use the emulator like a person."""
import base64, io, re, subprocess, time
from PIL import Image
P = "com.thamir.mesa"
def adb(*a, raw=False, t=60):
    try: r = subprocess.run(["adb", *a], capture_output=True, timeout=t).stdout
    except subprocess.TimeoutExpired: return b"" if raw else ""
    return r if raw else r.decode(errors="replace")
def sh(c, t=60): return adb("shell", c, t=t)
def shot(name, w=330):
    try:
        im = Image.open(io.BytesIO(adb("exec-out", "screencap", "-p", raw=True))).convert("RGB")
        im = im.resize((w, int(im.height * w / im.width))); b = io.BytesIO(); im.save(b, "JPEG", quality=50)
        s = base64.b64encode(b.getvalue()).decode()
        for i in range(0, len(s), 3000): print(f"SHOT {name} {s[i:i+3000]}")
    except Exception as e: print("no picture", e)
def nodes():
    for _ in range(3):
        sh("uiautomator dump /sdcard/u.xml"); x = sh("cat /sdcard/u.xml")
        if "<node" in x: break
        time.sleep(1)
    out = []
    for m in re.finditer(r"<node ([^>]*)>", x):
        a = dict(re.findall(r'([\w-]+)="([^"]*)"', m[1])); b = list(map(int, re.findall(r"\d+", a.get("bounds", "[0,0][0,0]"))))
        out.append({"t": (a.get("text") or a.get("content-desc") or a.get("hint") or "").strip(), "c": a.get("class", "").split(".")[-1], "x": (b[0]+b[2])//2, "y": (b[1]+b[3])//2, "b": b, "on": a.get("checked"), "click": a.get("clickable")})
    return out
def ui(): return [n for n in nodes() if n["t"]]
def show(limit=70):
    print("UI:", " | ".join(n["t"][:60] for n in ui()[:limit]))
def tap(label, exact=False, last=False, wait=1.0):
    f = [n for n in ui() if (n["t"].lower() == label.lower() if exact else label.lower() in n["t"].lower())]
    if not f: print("!! not found:", label); return False
    n = f[-1 if last else 0]; sh(f"input tap {n['x']} {n['y']}"); time.sleep(wait); return True
def until(label, t=30):
    e = time.time() + t
    while time.time() < e:
        if any(label.lower() in n["t"].lower() for n in ui()): return True
        time.sleep(1)
    print("!! never saw", label); return False
def log(pattern, n=80, w=240):
    out = [l[:w] for l in adb("logcat", "-d", "-v", "time").splitlines() if re.search(pattern, l)]
    print("\n".join(out[-n:]))
