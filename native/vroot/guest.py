"""Runs inside the guest: what Mesa needs from the layer under Ubuntu."""
import os, shutil, socket, stat, struct, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor

W = "/work"


def put(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as out:
        out.write(text)


def get(path):
    with open(path) as text:
        return text.read()


def same(paths, text, links):
    """All names lead to one file with so many links, and look like files."""
    inodes = set()
    for path in paths:
        about = os.lstat(path)
        assert stat.S_ISREG(about.st_mode), f"{path} is no file"
        assert about.st_nlink == links, f"{path} has {about.st_nlink} links, not {links}"
        assert get(path) == text, f"{path}: {get(path)!r}"
        inodes.add(about.st_ino)
    assert len(inodes) == 1, f"{paths} are {len(inodes)} files"


def listing(folder, names):
    found = sorted(os.listdir(folder))
    assert found == sorted(names), f"{folder} lists {found}"
    for one in os.scandir(folder):
        if not one.is_dir(follow_symlinks=False):
            assert one.is_file(follow_symlinks=False), f"{one.path} is listed as no file"
            assert one.inode() == os.lstat(one.path).st_ino, f"{one.path} lists the wrong inode"


def git(*args, folder=f"{W}/p/repo"):
    return subprocess.run(["git", "-C", folder, "-c", "user.name=m", "-c", "user.email=m@m", *args],
                          check=True, capture_output=True, text=True).stdout


def links():
    a, b, c = f"{W}/l/a", f"{W}/l/b", f"{W}/l/deep/er/c"
    put(a, "one")
    os.link(a, b)
    os.makedirs(f"{W}/l/deep/er")
    os.link(b, c)
    same([a, b, c], "one", 3)
    listing(f"{W}/l", ["a", "b", "deep"])
    listing(f"{W}/l/deep/er", ["c"])
    assert ".l2s" not in os.listdir("/")
    with open(b, "a") as more:
        more.write(" two")
    same([a, b, c], "one two", 3)
    # A program that asks for the name of what it opened gets the name it used.
    with open(c) as opened:
        assert os.readlink(f"/proc/self/fd/{opened.fileno()}") == c
        os.remove(a)
        assert os.readlink(f"/proc/self/fd/{opened.fileno()}") == c
    same([b, c], "one two", 2)
    os.rename(b, c)  # two names of one file: nothing happens
    same([b, c], "one two", 2)
    os.rename(f"{W}/l/deep", f"{W}/l/moved")
    c = f"{W}/l/moved/er/c"
    same([b, c], "one two", 2)
    put(a, "new")
    os.rename(a, b)  # over one of the names
    same([c], "one two", 1)
    assert get(b) == "new"
    os.symlink("b", f"{W}/l/s")
    os.link(f"{W}/l/s", f"{W}/l/s2", follow_symlinks=False)
    assert os.readlink(f"{W}/l/s2") == "b" and get(f"{W}/l/s2") == "new"
    try:
        os.link(b, c)
        raise AssertionError("linked over a file")
    except FileExistsError:
        pass
    found = subprocess.run(["find", f"{W}/l", "-type", "f"], capture_output=True, text=True).stdout
    assert len(found.split()) == 2, found
    subprocess.run(["rm", "-rf", f"{W}/l"], check=True)
    assert not os.path.exists(f"{W}/l")


def make():
    """Create files, links, executables and a Git repository."""
    put(f"{W}/p/one/a", "aa")
    os.link(f"{W}/p/one/a", f"{W}/p/one/b")
    os.makedirs(f"{W}/p/two")
    os.link(f"{W}/p/one/a", f"{W}/p/two/c")
    put(f"{W}/p/old/x", "xx")
    os.link(f"{W}/p/old/x", f"{W}/p/old/y")
    os.makedirs(f"{W}/p/old/sub")
    os.link(f"{W}/p/old/x", f"{W}/p/old/sub/z")
    put(f"{W}/p/bin/tool", "#!/bin/sh\necho tool $0\n")
    os.chmod(f"{W}/p/bin/tool", 0o755)
    os.link(f"{W}/p/bin/tool", f"{W}/p/bin/tool2")
    shutil.copy("/usr/bin/true", f"{W}/p/bin/yes1")
    os.link(f"{W}/p/bin/yes1", f"{W}/p/bin/yes2")
    put(f"{W}/p/four/first", "ff")
    os.makedirs(f"{W}/p/five")
    os.link(f"{W}/p/four/first", f"{W}/p/five/second")
    put(f"{W}/p/repo/file", "1\n")
    git("init", "-q")
    git("add", ".")
    git("commit", "-qm", "one")
    check_made()


def check_made():
    same([f"{W}/p/one/a", f"{W}/p/one/b", f"{W}/p/two/c"], "aa", 3)
    listing(f"{W}/p/one", ["a", "b"])
    old = [f"{W}/p/old/x", f"{W}/p/old/y", f"{W}/p/old/sub/z"]
    same(old, "xx", 3)
    for name in ("tool", "tool2"):
        said = subprocess.run([f"{W}/p/bin/{name}"], capture_output=True, text=True, check=True)
        assert said.stdout == f"tool {W}/p/bin/{name}\n", said.stdout
    subprocess.run([f"{W}/p/bin/yes2"], check=True)
    git("fsck", "--strict")
    assert git("log", "--format=%s") == "one\n"


def go_on():
    """Read and change what the previous vroot process created."""
    check_made()
    os.rename(f"{W}/p/old", f"{W}/p/new")
    same([f"{W}/p/new/x", f"{W}/p/new/y", f"{W}/p/new/sub/z"], "xx", 3)
    listing(f"{W}/p/new", ["x", "y", "sub"])
    os.remove(f"{W}/p/new/x")
    same([f"{W}/p/new/y", f"{W}/p/new/sub/z"], "xx", 2)
    os.link(f"{W}/p/one/b", f"{W}/p/one/d")
    same([f"{W}/p/one/{n}" for n in "abd"], "aa", 4)
    put(f"{W}/p/repo/file", "2\n")
    git("commit", "-qam", "two")
    git("gc", "-q")
    git("fsck", "--strict")
    put(f"{W}/p/three/v", "vv")
    os.link(f"{W}/p/three/v", f"{W}/p/three/w")
    # Delete the original directory while the other link still exists.
    shutil.rmtree(f"{W}/p/four")
    assert not os.path.exists(f"{W}/p/four")
    shutil.rmtree(f"{W}/p/five")


def back():
    """Check the changes after another restart."""
    same([f"{W}/p/one/{n}" for n in "abd"] + [f"{W}/p/two/c"], "aa", 4)
    same([f"{W}/p/new/y", f"{W}/p/new/sub/z"], "xx", 2)
    same([f"{W}/p/three/v", f"{W}/p/three/w"], "vv", 2)
    assert git("log", "--format=%s") == "two\none\n"
    git("fsck", "--strict")
    subprocess.run(["rm", "-rf", f"{W}/p"], check=True)


def race():
    """Eight programs link, read and unlink one file at the same time."""
    shared = f"{W}/r/shared"
    put(shared, "s" * 100)
    until = time.time() + 4
    children = []
    for number in range(8):
        pid = os.fork()
        if pid == 0:
            rounds = 0
            try:
                while time.time() < until:
                    mine = f"{W}/r/m{number}"
                    os.link(shared, mine)
                    assert len(get(shared)) == 100 and len(get(mine)) == 100
                    assert os.stat(shared).st_size == 100
                    os.chmod(mine, 0o644)
                    os.utime(shared, (rounds, rounds))
                    assert os.access(shared, os.R_OK)
                    os.remove(mine)
                    rounds += 1
                os.write(1, f"  {rounds} rounds\n".encode())
                os._exit(0)
            except BaseException as wrong:
                os.write(2, f"  after {rounds}: {wrong!r}\n".encode())
                os._exit(1)
        children.append(pid)
    assert all(os.waitpid(pid, 0)[1] == 0 for pid in children), "one of the programs failed"
    # npm does this: a file moves by a second name, and both names are changed at once.
    with ThreadPoolExecutor(2) as both:
        for number in range(3000):
            source, target = f"{W}/r/source{number}", f"{W}/r/target{number}"
            put(source, "x")
            os.link(source, target)
            done = both.submit(os.unlink, source), both.submit(os.chmod, target, 0o444)
            for one in done:
                one.result()
            os.unlink(target)
    same([shared], "s" * 100, 1)
    listing(f"{W}/r", ["shared"])
    shutil.rmtree(f"{W}/r")


def args():
    count = "import sys; print(len(sys.argv))"
    said = subprocess.run(["python3", "-c", count] + ["x"] * 50000, capture_output=True, text=True)
    assert said.stdout == "50001\n", said
    put(f"{W}/count", f"#!/usr/bin/python3\n{count}\n")
    os.chmod(f"{W}/count", 0o755)
    said = subprocess.run([f"{W}/count"] + ["x"] * 50000, capture_output=True, text=True)
    assert said.stdout == "50001\n", said
    many = {f"MANY{n}": "1" for n in range(20000)}
    said = subprocess.run(["python3", "-c", "import os; print(sum(k[:4] == 'MANY' for k in os.environ))"],
                          env={**os.environ, **many}, capture_output=True, text=True)
    assert said.stdout == "20000\n", said
    try:
        subprocess.run(["true", "x" * 3_000_000])
        raise AssertionError("a far too long argument was taken")
    except OSError as wrong:
        assert wrong.errno == 7, wrong  # E2BIG
    os.remove(f"{W}/count")


def archives():
    """Ubuntu tar and dpkg-deb open the parent of each archive member beneath -C."""
    base = f"{W}/archive"
    put(f"{base}/src/a/b/file", "nested")
    os.link(f"{base}/src/a/b/file", f"{base}/src/a/twin")
    os.makedirs(f"{base}/out")
    subprocess.run(["tar", "-cf", "test.tar", "-C", "src", "."], cwd=base, check=True)
    subprocess.run(["tar", "-xf", "test.tar", "-C", "out"], cwd=base, check=True)
    same([f"{base}/out/a/b/file", f"{base}/out/a/twin"], "nested", 2)
    shutil.rmtree(base)


def world():
    """Small things that programs look at."""
    assert os.getuid() == 0 and os.stat(f"{W}").st_uid == 0
    with open("/etc/passwd") as known:
        assert os.fstat(known.fileno()).st_uid == 0  # apt and dpkg insist
    assert os.path.realpath("/proc/self/exe").startswith("/usr/bin/python3")
    assert os.uname().release == os.environ.get("RELEASE", os.uname().release)
    with open("/dev/null", "w") as nothing:
        nothing.write("x")
    with open("/dev/shm/mesa-test", "w") as shared:
        shared.write("x")
    os.link("/dev/shm/mesa-test", "/dev/shm/mesa-other")  # semaphores are made like this
    same(["/dev/shm/mesa-test", "/dev/shm/mesa-other"], "x", 2)
    os.remove("/dev/shm/mesa-other")
    same(["/dev/shm/mesa-test"], "x", 1)
    os.remove("/dev/shm/mesa-test")
    assert not [name for name in os.listdir("/dev/shm") if "mesa" in name], os.listdir("/dev/shm")
    # Which networks there are. The layer answers that itself, as Android tells apps nothing.
    with socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, 0) as asks:
        asks.bind((0, 0))
        asks.settimeout(5)
        for number, ask in enumerate((asks.send, lambda what: asks.sendto(what, (0, 0)))):
            ask(struct.pack("=IHHII16x", 32, 18, 0x301, number, 0))
            assert struct.unpack_from("=I", asks.recv(65536), 8) == (number,), number
            while struct.unpack_from("=H", asks.recv(65536, socket.MSG_PEEK), 4) != (3,):
                asks.recv(65536)
            asks.recv(65536)
    ours, theirs = socket.socketpair()
    for size in (1, 15, 16, 4096, 4097, 100_000):
        assert ours.send(b"x" * size) == size and theirs.recv(size, socket.MSG_WAITALL) == b"x" * size
    ours.close(), theirs.close()
    # What a shell command says, with a pipe behind its output and with a file.
    for command, answer in {
        "cat <(echo from a pipe)": "from a pipe",
        "echo a | cat /dev/stdin; echo b > /dev/stdout; echo c > /dev/stderr": "a b c",
        "echo d | tee /dev/stderr >/dev/null; echo e >&2; echo f > /dev/fd/2": "d e f",
        "cat <<< g; cat << END\nh\nEND": "g h",
        "diff <(echo same) <(echo same) && echo i": "i",
        "exec 7< /etc/hostname; readlink /dev/fd/7": "/etc/hostname",
        "stat -Lc %F /dev/stdin /proc/self/fd/0 < /etc/hostname | sort -u": "regular file",
        "echo k | stat -Lc %F /dev/stdin; [ -p /dev/fd/0 ] < <(echo) && echo l": "fifo l",
        "sleep 0.3 > >(cat) & p=$!; sleep 0.1; stat -Lc %F /proc/$p/fd/1": "fifo",
        "touch t && exec 8<> t && touch -d @5 /dev/fd/8 && stat -c %Y t && rm t": "5",
        "cd /dev/fd && ls | grep -qx 0 && echo j": "j",
    }.items():
        said = subprocess.run(["bash", "-c", command], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        assert said.stdout.split() == answer.split(), (command, said)
        with open(f"{W}/said", "w+") as into:
            subprocess.run(["bash", "-c", command], stdout=into, stderr=subprocess.STDOUT)
        # Two programs that open the same file by its name write over each other, as on Linux.
        if "/dev/std" not in command and "/dev/fd/2" not in command:
            with open(f"{W}/said") as back:
                assert back.read().split() == answer.split(), command
    os.remove(f"{W}/said")


for name in sys.argv[1:]:
    globals()[name]()
    print(f"  ok {name}", flush=True)
