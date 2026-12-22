import asyncio, json, websockets, urllib.request, urllib.error
BAD = "mesa-test-not-a-real-key"
async def ws(name, url, headers, first):
    try:
        async with websockets.connect(url, additional_headers=headers, open_timeout=15) as s:
            print(name, "OPEN")
            if first: await s.send(json.dumps(first))
            for _ in range(3): print(name, "GOT", (await asyncio.wait_for(s.recv(), 10))[:400])
    except websockets.exceptions.InvalidStatus as e: print(name, "HTTP", e.response.status_code, e.response.body[:300])
    except Exception as e: print(name, type(e).__name__, str(e)[:300])
async def main():
    g = "wss://generativelanguage.googleapis.com/v1beta/interactions/live"
    await ws("gemini-live-1", g, {"x-goog-api-key": BAD}, {"event_type": "interaction.create", "model": "gemini-live-1", "store": False})
    await ws("gemini-wrong-path", g + "x", {"x-goog-api-key": BAD}, None)
    for m in ("gpt-realtime-2.1", "gpt-realtime-2.1-mini"):
        await ws(m, "wss://api.openai.com/v1/realtime?model=" + m, {"Authorization": "Bearer " + BAD}, None)
    await ws("openai-wrong-path", "wss://api.openai.com/v1/realtimex", {"Authorization": "Bearer " + BAD}, None)
def http(name, url, headers, body):
    r = urllib.request.Request(url, json.dumps(body).encode() if body else None, {"content-type": "application/json", **headers})
    try: print(name, urllib.request.urlopen(r, timeout=20).status)
    except urllib.error.HTTPError as e: print(name, "HTTP", e.code, e.read()[:300])
asyncio.run(main())
http("responses", "https://api.openai.com/v1/responses", {"Authorization": "Bearer " + BAD}, {"model": "gpt-6-luna", "input": "hi"})
http("models", "https://api.openai.com/v1/models", {"Authorization": "Bearer " + BAD}, None)
http("gemini models", "https://generativelanguage.googleapis.com/v1beta/models?pageSize=200", {"x-goog-api-key": BAD}, None)
