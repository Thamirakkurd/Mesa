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


def ask(worker, body):
    """Send one request and return its text and timings."""
    data = json.dumps({"model": "fixture.gguf", "stream": True, "temperature": 0, **body}).encode()
    worker.stdin.write(struct.pack("<I", len(data)) + data)
    worker.stdin.flush()
    text, timings = "", {}
    while chunk := frame(worker.stdout):
        assert not chunk.startswith(b"error "), chunk[:300]
        for line in chunk.decode().splitlines():
            if not line.startswith("data: ") or line == "data: [DONE]":
                continue
            event = json.loads(line[6:])
            assert "error" not in event, event
            timings = event.get("timings", timings)
            for choice in event.get("choices", []):
                text += choice["delta"].get("content") or ""
    return text, timings


def read_ahead(worker):
    """The Assistant reads the screen before the task exists. The task must then
    cost only its own few tokens, and the reply must be a valid command."""
    screen = "Screen: shop\n" + "".join(f"{n} Item number {n}\n" for n in range(1, 40)) + "Task:"
    rules = {"role": "system", "content": "Write only commands."}
    ask(worker, {"messages": [rules, {"role": "user", "content": screen}],
                 "max_tokens": 0, "add_generation_prompt": False})
    text, timings = ask(worker, {
        "messages": [rules, {"role": "user", "content": screen + " open the last one"}],
        "max_tokens": 12, "grammar": 'root ::= "tap " ("1" | "2" | "39")'})
    assert text in ("tap 1", "tap 2", "tap 39"), text
    assert timings["cache_n"] > 5 * timings["prompt_n"], timings
    print(f"Read ahead: {timings['cache_n']} tokens ready, {timings['prompt_n']} left to read")


args = [sys.argv[1], "-m", sys.argv[2], "-c", "4096", "-t", "2", "-tb", "2",
        "-np", "1", "--jinja", "--no-mmproj", "--fit", "off", "-ngl", "0",
        "-fa", "off", "--cache-reuse", "256", "-b", "512", "-ub", "512"]
with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                      env={"MESA_CPU_ONLY": "1"}) as process:
    try:
        assert frame(process.stdout) == b"CPU"
        chat(process, "A little bird")
        chat(process, "Interrupt me", interrupt=True)
        chat(process, "A day at the beach")
        read_ahead(process)
        process.stdin.close()
        assert process.wait(timeout=10) == 0
        print("Two complete chats on one warm CPU worker")
    finally:
        if process.poll() is None:
            process.kill()
