import os, sys, time
root, now = os.path.realpath(sys.argv[1]), sys.argv[2]
most = {}
def pss(pid):
    try:
        for line in open(f'/proc/{pid}/smaps_rollup'):
            if line.startswith('Pss:'): return int(line.split()[1])
    except OSError: pass
    return 0
while not os.path.exists('/tmp/watch.stop'):
    total, count, java = 0, 0, 0
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try: exe = os.readlink(f'/proc/{pid}/exe')
        except OSError: continue
        if exe.startswith(root) or 'libvroot' in exe:
            size = pss(pid); total += size; count += 1
            if exe.endswith('/java'): java += size
    try: step = open(now).read().strip()
    except OSError: step = 'start'
    old = most.get(step, (0, 0, 0)); most[step] = tuple(max(a, b) for a, b in zip(old, (total, count, java)))
    time.sleep(.4)
for step, (total, count, java) in most.items():
    print(f'RESULT memory  {step:44} {total/1048576:5.2f} GB in {count:3} programs, Java {java/1048576:5.2f} GB')
