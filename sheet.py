"""What free line drawings look like when a finger draws them."""
import base64, io, json, math, os, re, urllib.request, xml.etree.ElementTree as ET
import numpy as np
from PIL import Image, ImageDraw
from svgpathtools import parse_path
def svg_strokes(path):
    out = []
    for e in ET.parse(path).getroot().iter():
        t = e.tag.split("}")[-1]; g = lambda k, d=0: float(e.get(k, d))
        if t == "path":
            if e.get("stroke") == "none": continue
            for sub in parse_path(e.get("d")).continuous_subpaths():
                pts = []
                for seg in sub:
                    n = 1 if type(seg).__name__ == "Line" else max(3, int(seg.length() * 1.5))
                    pts += [seg.point(i / n) for i in range(n + 1)] if not pts else [seg.point(i / n) for i in range(1, n + 1)]
                out.append([(p.real, p.imag) for p in pts])
        elif t in ("circle", "ellipse"):
            rx = g("r") or g("rx"); ry = g("r") or g("ry"); n = max(10, int(4 * max(rx, ry)))
            out.append([(g("cx") + rx * math.cos(2 * math.pi * i / n), g("cy") + ry * math.sin(2 * math.pi * i / n)) for i in range(n + 1)])
        elif t == "line": out.append([(g("x1"), g("y1")), (g("x2"), g("y2"))])
        elif t in ("polyline", "polygon"):
            v = [float(x) for x in re.findall(r"-?[\d.]+", e.get("points"))]; p = list(zip(v[::2], v[1::2])); out.append(p + (p[:1] if t == "polygon" else []))
        elif t == "rect":
            x, y, w, h = g("x"), g("y"), g("width"), g("height"); out.append([(x, y), (x + w, y), (x + w, y + h), (x, y + h), (x, y)])
    return out
def quick(name, want=4):
    url = "https://storage.googleapis.com/quickdraw_dataset/full/simplified/" + urllib.parse.quote(name) + ".ndjson"
    rows = []
    with urllib.request.urlopen(url) as f:
        for line in f:
            d = json.loads(line)
            if d["recognized"]: rows.append([list(zip(*s[:2])) for s in d["drawing"]])
            if len(rows) >= 4000: break
    def pic(s):
        im = Image.new("L", (32, 32)); q = ImageDraw.Draw(im)
        for p in s: q.line([(x / 8, y / 8) for x, y in p], fill=255, width=2)
        v = np.asarray(im, float).ravel(); return (v - v.mean()) / (v.std() + 1e-6)
    P = np.stack([pic(s) for s in rows]); points = np.array([sum(map(len, s)) for s in rows]); strokes = np.array([len(s) for s in rows])
    # Typical, but among the careful ones: more strokes and points than most.
    careful = (points >= np.percentile(points, 70)) & (points <= np.percentile(points, 97)) & (strokes >= np.percentile(strokes, 50))
    near = P @ P[careful].mean(0) / P.shape[1]; near[~careful] = -9
    return [rows[i] for i in np.argsort(-near)[:want]]
def tile(strokes, size=150):
    im = Image.new("RGB", (size * 2, size * 2), "white"); q = ImageDraw.Draw(im)
    if strokes:
        xs = [x for s in strokes for x, _ in s]; ys = [y for s in strokes for _, y in s]
        k = (size * 2 - 40) / max(max(xs) - min(xs), max(ys) - min(ys), 1e-6)
        for s in strokes: q.line([((x - min(xs)) * k + 20, (y - min(ys)) * k + 20) for x, y in s], fill="black", width=6, joint="curve")
    return im.resize((size, size))
WORDS = "cat dog house tree flower heart star sun moon car fish bird butterfly face boat airplane apple cup book guitar umbrella cloud mountain key person horse rabbit elephant bicycle bus cake pizza snowman crown rose".split()
QUICK = {"boat": "sailboat", "person": "face", "rose": "flower", "face": "smiley face", "heart": None}
rows = []
for w in WORDS:
    line = [w]
    for base in (f"lucide/package/icons/{w}.svg", f"tabler/package/icons/outline/{w}.svg"):
        try: line.append(tile(svg_strokes(base)))
        except Exception as e: line.append(tile([]))
    try: line += [tile(s) for s in quick(QUICK.get(w, w))] if QUICK.get(w, w) else []
    except Exception as e: print("none", w, e)
    rows.append(line)
S = 150
for part in range(0, len(rows), 12):
    chunk = rows[part:part + 12]; g = Image.new("RGB", (S * 6 + 90, S * len(chunk)), "white"); q = ImageDraw.Draw(g)
    for y, line in enumerate(chunk):
        q.text((4, y * S + 60), line[0], fill="blue")
        for x, im in enumerate(line[1:]): g.paste(im, (90 + x * S, y * S))
    b = io.BytesIO(); g.save(b, "JPEG", quality=55); s = base64.b64encode(b.getvalue()).decode()
    for i in range(0, len(s), 3000): print(f"SHOT sheet{part // 12} {s[i:i+3000]}")
