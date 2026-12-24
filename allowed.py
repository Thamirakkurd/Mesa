# Android's list of calls for apps on arm64, as numbers
import base64, re, subprocess, urllib.request
base = "https://android.googlesource.com/platform/bionic/+/refs/heads/main/libc/%s?format=TEXT"
def get(name): return base64.b64decode(urllib.request.urlopen(base % name).read()).decode()
def calls(text):
    out = set()
    for line in text.splitlines():
        line = line.split("#")[0].strip()
        if "(" not in line: continue
        head, arch = line.rsplit(None, 1)
        if not {"all", "arm64", "lp64"} & set(arch.split(",")): continue
        name = head.split("(")[0].split()[-1].lstrip("*")
        out.add(name.split(":")[1] if ":" in name else name.split("|")[0])
    return out
allow = calls(get("SYSCALLS.TXT")) | calls(get("SECCOMP_ALLOWLIST_COMMON.TXT")) | calls(get("SECCOMP_ALLOWLIST_APP.TXT"))
block = calls(get("SECCOMP_BLOCKLIST_COMMON.TXT")) | calls(get("SECCOMP_BLOCKLIST_APP.TXT"))
text = subprocess.run(["gcc", "-E", "-dM", "-include", "asm/unistd.h", "-x", "c", "/dev/null"], capture_output=True, text=True).stdout
nr = {}
shared = dict(re.findall(r"#define __NR3264_(\w+) (\d+)", text))
for name, value in re.findall(r"#define __NR_(\w+) (\S+)", text):
    value = shared.get(value.replace("__NR3264_", ""), value)
    if value.isdigit(): nr[name] = int(value)
got = {nr[n] for n in allow - block if n in nr}
open("/tmp/allowed.txt", "w").write(" ".join(map(str, sorted(got))))
import sys
print("RESULT Android allows apps", len(got), "calls; not known here:", sorted(n for n in allow - block if n not in nr)[:20])
print("RESULT not allowed:", ' '.join(sorted(n for n, v in nr.items() if v not in got and v < 470)))
