"""Run two independent chat requests on one warm CPU worker in CI."""
import json
import struct
import subprocess
import sys


def frame(pipe):
    size, = struct.unpack("<I", pipe.read(4))
    assert size <= 16 * 1024 * 1024
    data = pipe.read(size)
    assert len(data) == size
    return data


def chat(worker, prompt, interrupt=False):
    body = json.dumps({
        "model": "fixture.gguf", "stream": True, "max_tokens": 8,
        "messages": [{"role": "user", "content": prompt}],
    }).encode()
    worker.stdin.write(struct.pack("<I", len(body)) + body)
    worker.stdin.flush()
    if interrupt:
        worker.stdin.write(struct.pack("<I", 0xffffffff))
        worker.stdin.flush()
        while frame(worker.stdout):
            pass
        return
    chunks = []
    while data := frame(worker.stdout):
        assert not data.startswith(b"error "), data[:300]
        chunks.append(data)
    assert chunks and chunks[-1] == b"data: [DONE]\n\n", chunks[-1:]
    assert any(b'"content"' in chunk for chunk in chunks)


args = [sys.argv[1], "-m", sys.argv[2], "-c", "4096", "-t", "2", "-tb", "2",
        "-np", "1", "--jinja", "--no-mmproj", "--fit", "off", "-ngl", "0",
        "-fa", "off", "--cache-reuse", "256"]
with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                      env={"MESA_CPU_ONLY": "1"}) as process:
    try:
        assert frame(process.stdout) == b"CPU"
        chat(process, "A little bird")
        chat(process, "Interrupt me", interrupt=True)
        chat(process, "A day at the beach")
        process.stdin.close()
        assert process.wait(timeout=10) == 0
        print("Two complete chats on one warm CPU worker")
    finally:
        if process.poll() is None:
            process.kill()
