# Mesa (مێزە)

Mesa is an Android app that brings AI chat, an assistant and a real Linux terminal together
on one phone.

- **Chat** with models that run on the phone itself, with your own API keys, or with your
  Claude, ChatGPT or Google plan through their own command-line tools (Claude Code, Codex and
  Antigravity). An answer can hold something live: a button to press, a chart, a small tool.
  You can go on talking while a model works: it answers and keeps going with what you ask for.
  Other apps can share pictures, files, links and text into a new chat.
- **Assistant** that listens, talks, sees the screen and can work in other apps, when you
  allow it. As your phone's digital assistant, it opens with the power button and can
  translate, mark, summarise and explain what is on the screen, and draw on it to show you
  something. In a game it plays by itself until you stop it.
  - *Second screen*: it works on a screen of its own while you go on using the phone. A small
    window shows what it does, and you can take over.
  - *Locked apps*: it never looks, taps or types in banks, payment and password apps, or in
    any other app that you lock.
- **Draft UI** shows the app or website of a project while you change it. Ask for a change in
  the text box below, and the code and what you see change together.
  - *Real app*: Mesa builds an Android project on the phone itself and runs it live inside of
    Draft UI, as a test app beside the one that you use. Its data stay apart. If the project has
    a recipe for GitHub Actions, Mesa follows it: Rust, C++, web pages, Kotlin and Flutter, step
    by step. Showing the app inside of Mesa needs Shizuku.
  - *Website*: the project's own server runs on the phone, and only the phone can reach it.
  - *Drawing*: Mesa draws the app from its code at once, without a build. It reads Android apps
    in Kotlin, made with Jetpack Compose or with views, and apps made with Dioxus.
  - *All pages*: Mesa goes through the app or website by itself and shows every page it finds.
- **Tasks and triggers**: a model can wake itself up again, at a time or when a check succeeds,
  and give work to a task that runs beside the chat. It decides by itself whether that helps.
  You see all of it in one list, can stop it, and set how often a day it may happen.
- **Real Linux programs**: Blender, Godot, GIMP, LibreOffice, QGIS, KiCad, FFmpeg and thousands more,
  each installed by itself, always in its newest version. The AIs work with them. When one is
  missing, Mesa asks you, installs it, and the AI goes on.
- **Ubuntu 26.04** inside the app, without root: a terminal, Git, Node.js and your projects. A
  newer Ubuntu is set up beside the one you have, and you can go back.

It needs a 64-bit ARM phone with Android 10 or later. The engine is written in Rust, the
pages in Rust with [Dioxus](https://github.com/DioxusLabs/dioxus), and the Android shell in
Kotlin.

## Install

Download the APK from [Releases](https://github.com/Thamirakkurd/Mesa/releases) and open it
on the phone. Later versions are found inside of the app.

## Build

GitHub Actions builds and tests everything, see
[`.github/workflows/ci.yml`](.github/workflows/ci.yml). Each part that comes from another
project has a fixed version in [`scripts`](scripts).

## Acknowledgements

Mesa stands on the work of others. Thank you to:

| Project | What it does in Mesa | Licence |
| --- | --- | --- |
| [vroot](https://github.com/qwerty123yucy/vroot) | Runs Alpine, Ubuntu and Debian programs without root. Mesa's changes are in [`native/vroot`](native/vroot). | MIT |
| [Turnip](https://docs.mesa3d.org/drivers/freedreno.html) (Mesa 3D) | Lets programs in Linux draw with the graphics chip of Snapdragon phones. What is changed in it is in [`native/turnip`](native/turnip). | MIT |
| [Godot](https://godotengine.org) | Makes games, and turns them into apps | MIT |
| [Ubuntu Base](https://cdimage.ubuntu.com/ubuntu-base/) and [Alpine Linux](https://alpinelinux.org) | The Linux systems inside of the app | several |
| [Debian](https://www.debian.org) | Where the Linux programs come from | several |
| [Quaternius](https://quaternius.com) | The bodies, hair and movements for 3D people | CC0-1.0 |
| [llama.cpp](https://github.com/ggml-org/llama.cpp) | Runs language models on the phone | MIT |
| [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) | Speech to text and text to speech on the phone | Apache-2.0 |
| [ONNX Runtime](https://github.com/microsoft/onnxruntime) | The engine below sherpa-onnx | MIT |
| [whisper.cpp](https://github.com/ggml-org/whisper.cpp) | Another way from speech to text, if you install it | MIT |
| [tinyasr](https://github.com/dkaraush/tinyasr) | Offline multilingual speech to text (`.tzf` models) | Apache-2.0 |
| [Vekol-TTS](https://github.com/Revge/vekol-tts-ckb-edge) | Offline Central Kurdish (Sorani) text to speech, if you install it | CC BY-NC-4.0 / MIT |
| [xterm.js](https://github.com/xtermjs/xterm.js) | The terminal's screen | MIT |
| [three.js](https://github.com/mrdoob/three.js) | Shows 3D models | MIT |
| [Dioxus](https://github.com/DioxusLabs/dioxus) | The app's pages | MIT or Apache-2.0 |
| [Shizuku](https://github.com/RikkaApps/Shizuku) | Lets the assistant work in other apps, and Draft UI show an app live, if you set it up | Apache-2.0 |
| [Material Icons](https://github.com/google/material-design-icons) | The icons of the apps that Draft UI shows | Apache-2.0 |
| [Roboto Flex](https://github.com/googlefonts/roboto-flex) and [Roboto Mono](https://github.com/googlefonts/robotomono) | The app's letters | OFL-1.1 |

Claude, ChatGPT, Codex, Antigravity, Ubuntu, Debian and the other names belong to their owners. Mesa
is not made or approved by them.
