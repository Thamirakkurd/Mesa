"""Download the first file of a Hugging Face repo that matches. `?name` looks the repo up."""
import json, re, sys, urllib.request, urllib.parse, subprocess
repo, pattern, out = sys.argv[1:]
get = lambda url: json.load(urllib.request.urlopen(url))
KNOWN = ["ggml-org", "unsloth", "bartowski", "lmstudio-community", "ibm-granite", "openbmb", "Qwen", "google", "LLM360", "Hcompany", "mradermacher", "Xylolabs", "MaziyarPanahi"]
if repo.startswith("?"):
    found = get("https://huggingface.co/api/models?" + urllib.parse.urlencode(dict(search=repo[1:], filter="gguf", sort="downloads", limit=60)))
    names = [m["id"] for m in found]; print("FOUND", names[:20], flush=True)
    rank = lambda n: KNOWN.index(n.split("/")[0]) if n.split("/")[0] in KNOWN else 99
    names = [n for n in names if rank(n) < 99 and not re.search("(?i)base|abliterated|uncensored|heretic|draft|distill", n)]
    repo = sorted(names, key=rank)[0]
info = get(f"https://huggingface.co/api/models/{repo}?blobs=true")
files = [f for f in info["siblings"] if re.search(pattern, f["rfilename"]) and not re.search("(?i)mmproj|mtp|draft|dflash", f["rfilename"])]
if not files: raise SystemExit([f["rfilename"] for f in info["siblings"]])
f = files[0]; name = f["rfilename"]
print("FILE", repo, info["sha"], name, f.get("size"), f.get("lfs", {}).get("sha256"), (info.get("cardData") or {}).get("license"), flush=True)
subprocess.check_call(["curl", "-fsSL", "--retry", "3", f"https://huggingface.co/{repo}/resolve/{info['sha']}/{name}", "-o", out])
