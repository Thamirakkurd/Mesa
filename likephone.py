# likephone.py ALLOWED.txt PROGRAM...: runs a program under the same list of allowed kernel calls
# as an app on Android has (made from bionic's own files). Others end with SIGSYS, as there.
import ctypes, os, struct, sys
nrs = sorted(int(x) for x in open(sys.argv[1]).read().split())
runs = []
for n in nrs:
    if runs and runs[-1][1] == n - 1: runs[-1][1] = n
    else: runs.append([n, n])
code = [(0x20, 0, 0, 0)]                                   # load the number of the call
for low, high in runs:
    code += [(0x35, 0, 2, low), (0x25, 1, 0, high), (0x06, 0, 0, 0x7fff0000)]
code.append((0x06, 0, 0, 0x00030000))                      # SECCOMP_RET_TRAP
raw = b"".join(struct.pack("HBBI", *c) for c in code)
buf = ctypes.create_string_buffer(raw)
class Prog(ctypes.Structure): _fields_ = [("len", ctypes.c_ushort), ("filter", ctypes.c_void_p)]
prog = Prog(len(code), ctypes.addressof(buf))
libc = ctypes.CDLL(None, use_errno=True)
assert libc.prctl(38, 1, 0, 0, 0) == 0
assert libc.prctl(22, 2, ctypes.byref(prog), 0, 0) == 0, os.strerror(ctypes.get_errno())
os.execv(sys.argv[2], sys.argv[2:])
