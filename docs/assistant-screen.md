# Live screen input in Mesa Assistant

## Set up a session

1. Choose **Planner** and your usual model in Mesa Assistant.
2. Open **Screen capture**. Choose **Shizuku** for background screenshots through
   a connected bridge, or **Screen share** to use Android’s consent dialog.
   Device actions and Android control labels still require the Shizuku bridge.
3. For a text model, download **SmolVLM** and then its **projector** on the same
   page. Choose **Use SmolVLM**. You can also import a compatible vision GGUF
   and its matching mmproj file, select both, and choose **Use this pair**.
4. Start in **Guide** and ask about a visible picture. Switch to **Act** for
   navigation. When using Screen share, approve Android’s prompt for each run.

| Planner selection | What the planner receives |
| --- | --- |
| API model accepting images | A recent JPEG when available. Enable **Descriptions only for API models** to keep the JPEG on the phone. |
| Local vision model selected as both Planner and the vision pair | A JPEG through the private llama.cpp worker and its projector. |
| Local text model, CLI, descriptions-only API, or API that rejected the image | Android labels and an on-device visual description when the reader is installed and selected. |
| Text route without a working reader | Android labels and a grid of screen colors when available. This cannot recognize arbitrary objects or read text in images. |

The optional [SmolVLM files](https://huggingface.co/ggml-org/SmolVLM-500M-Instruct-GGUF)
use the Q8_0 pair and the normal resumable downloader. Mesa checks each preset
file against a pinned SHA-256 digest. Imported files must match each other.
A local text planner plus a reader can keep two models in memory. To use
only one worker for vision, select the paired vision model as Planner.
Use **Clear vision pair** before deleting a paired file.

## Timing and privacy

Planner keeps a short, in-memory view during an active session. It requests
inference when a task needs a decision. Direct commands skip inference.
The Live engines use their own continuous media connections and rate limits.
The Planner descriptions setting does not disable video for a Live engine.
The selected remote provider or CLI can still receive task text, control
labels and descriptions. Avoid sharing passwords, payments or sensitive apps.

Shizuku waits about one second between captures and half a second after
actions. Screen share accepts up to two frames per second. Mesa skips
near-duplicates between heartbeats and replaces unsent Live frames with the
latest view. Capture rates do not measure response time. Device speed, model
loading, screen complexity and provider latency affect each decision.

## Test English speech on the phone

1. Stop the Assistant. In **Planner → Voice & safety**, install English speech
   and then the optional NPU pack. Existing packs work without a new download.
2. Tap **Test NPU**. Mesa runs a built-in English clip twice on Qualcomm HTP
   and twice on CPU, one engine at a time. The microphone stays off and the
   test cannot submit commands. **Cancel test** keeps your previous results.
3. Compare **startup**, **first** and **warm** in milliseconds. Startup ends
   when the recognizer is ready. First and warm measure time spent recognizing
   the same audio, including finalization. Each pass must recognize the sample
   words. Lower times are faster. A warm time shorter than the audio duration
   indicates faster-than-real-time decoding of this clip.
4. If the NPU fails, keep the stage and code shown here. A library load
   failure and a QNN device creation failure happen at different steps.
   For example, a 14001 at deviceCreate alone cannot identify the cause.
   Mesa skips automatic NPU retries until a test passes, the pack is removed
   or the Mesa process restarts. CPU recognition remains available if its
   own test succeeds.

These timings cover English speech only. Compare typed and spoken versions
of the same request to separate recognition from screen reading and planning.

## Phone checks

- With **Guide**, show two different pictures with identical Android labels
  and ask what changed. Repeat with the reader and a text planner. Check a
  small label with a request such as “Read the text at the bottom.”
- In **Act**, try “Open YouTube history”, “Search YouTube for C++” and
  “Open YouTube channel @YouTube”. With YouTube in front, try “Go to the
  history”. These open HTTPS links through Android. The default link handler
  may be a browser. A channel name without a handle or a multi-step task
  still goes through the planner.
- Verify **Guide** never taps. Test a two-step task after a page transition,
  including with a slow connection. Confirm the second step uses the new
  page. Decline the initial share request, end sharing from Android, and
  stop during inference. Check that no later action or screen feed continues.
- Compare cold and warm runs with the same model and screen. In the
  Assistant diagnostics, inspect the turn logs for `screen_ms` (observation
  and controls) and `reply_ms` (model turn including any overlapping
  navigation). Compare first visible action separately with a stopwatch.
