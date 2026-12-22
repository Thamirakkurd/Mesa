"""Download the first file of a Hugging Face repo that matches."""
import json, re, sys, urllib.request, subprocess
repo, pattern, out = sys.argv[1:]
info = json.load(urllib.request.urlopen(f"https://huggingface.co/api/models/{repo}?blobs=true"))
files = [f for f in info["siblings"] if re.search(pattern, f["rfilename"]) and not re.search("(?i)mmproj|mtp|draft|dflash", f["rfilename"])]
if not files: raise SystemExit([f["rfilename"] for f in info["siblings"]])
print([(f['rfilename'], f.get('size')) for f in info['siblings'] if f['rfilename'].endswith('gguf')], flush=True)
f = files[0]; name = f["rfilename"]
print("FILE", repo, info["sha"], name, f.get("size"), f.get("lfs", {}).get("sha256"), flush=True)
subprocess.check_call(["curl", "-fsSL", "--retry", "3", f"https://huggingface.co/{repo}/resolve/{info['sha']}/{name}", "-o", out])
