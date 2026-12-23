#!/usr/bin/env bash
# Build in Actions only. No downloaded model weights or vendor drivers in the APK.
set -euo pipefail
mkdir -p "$1"
out=$(realpath "$1")
root="$PWD"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
base=https://github.com/k2-fsa/sherpa-onnx/releases/download
fetch() {
    curl -fLsS --retry 4 --retry-all-errors "$base/$1" -o archive.tar.bz2
    echo "$2  archive.tar.bz2" | sha256sum -c -
    mkdir extracted
    tar -xjf archive.tar.bz2 -C extracted
    items=(extracted/*)
    if (( ${#items[@]} == 1 )) && [[ -d "${items[0]}" ]]; then
        mv "${items[0]}" "$3"
        rmdir extracted
    else
        mv extracted "$3"
    fi
    ls -A "$3"
    rm archive.tar.bz2
}
# Offline synthetic benchmark. No recording, model or text-to-speech engine
# is bundled with the app. Convert mono PCM to 16 kHz for the streaming pipe.
if ! command -v espeak-ng >/dev/null; then
    sudo apt-get update -qq
    sudo apt-get install -y --no-install-recommends espeak-ng
fi
espeak-ng -v en-us -s 140 -w sample.wav "The quick brown fox jumps over the lazy dog."
python3 - <<'PYTHON'
import struct
import wave
with wave.open("sample.wav", "rb") as wav:
    assert wav.getnchannels() == 1 and wav.getsampwidth() == 2
    rate = wav.getframerate()
    values = [v for v, in struct.iter_unpack("<h", wav.readframes(wav.getnframes()))]
assert 1 < len(values) / rate < 8
with open("probe.h", "w") as f:
    print("#include <stdint.h>\nstatic constexpr int16_t kProbe[] = {", file=f)
    for n in range((len(values) - 1) * 16000 // rate):
        i, part = divmod(n * rate, 16000)
        pcm = (values[i] * (16000 - part) + values[i + 1] * part) // 16000
        print(pcm, end=",\n" if n % 16 == 15 else ",", file=f)
    print("};", file=f)
PYTHON
# Silero VAD (MIT), built into the engine: which sounds are a voice.
curl -fLsS --retry 4 --retry-all-errors "$base/asr-models/silero_vad.onnx" -o voice.onnx
echo "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6  voice.onnx" | sha256sum -c -
python3 - <<'PYTHON'
from pathlib import Path

data = Path("voice.onnx").read_bytes()
rows = (",".join(map(str, data[at:at + 32])) for at in range(0, len(data), 32))
Path("voice_model.h").write_text(
    "#pragma once\nstatic const unsigned char kVoiceModel[] = {\n" + ",\n".join(rows) + "};\n")
PYTHON
mkdir source
curl -fsSL --retry 4 https://codeload.github.com/k2-fsa/sherpa-onnx/tar.gz/4d40f91e0ddedf4bc7937aee5a2ca5862785a745 |
    tar -xz --strip-components=1 -C source
fetch asr-models-qnn/qnn-include-2.40.0.251030.tar.bz2 fafe1c9dc3f60393134f22f2c708a9ede287492fa20dedc22c9fabdcf5ebe70d sdk
export ANDROID_NDK="${ANDROID_NDK_HOME:?}" QNN_SDK_ROOT="$work/sdk"
export SHERPA_ONNX_ENABLE_TTS=OFF SHERPA_ONNX_ENABLE_BINARY=OFF SHERPA_ONNX_ENABLE_SPEAKER_DIARIZATION=OFF
export SHERPA_ONNX_ENABLE_JNI=OFF SHERPA_ONNX_ENABLE_C_API=ON SHERPA_ONNX_ENABLE_QNN=ON
export SHERPA_ONNX_ANDROID_PLATFORM=android-29
# v2.0.4 exposes QNN backend_lib / system_lib / context_binary / htp_perf_mode
# only in the C++ API. Wire them via env vars for the streaming transducer.
# CPU recognizers never load the vendor DSP.
python3 - <<'PYTHON'
from pathlib import Path

path = Path("source/sherpa-onnx/c-api/c-api.cc")
text = path.read_text()

inc_old = "#include <cstring>\n"
inc_new = "#include <cstdlib>\n#include <cstring>\n"
assert text.count(inc_old) == 1, "expected #include <cstring> once"
text = text.replace(inc_old, inc_new, 1)

anchor = "  recognizer_config.model_config.provider_config.provider =\n"
patch = """  if (config->model_config.provider &&
      std::string(config->model_config.provider) == "qnn") {
    auto &qnn_cfg = recognizer_config.model_config.transducer.qnn_config;
    qnn_cfg.backend_lib = "libQnnHtp.so";
    if (const char *sys_lib = std::getenv("MESA_QNN_SYSTEM_LIB"); sys_lib && *sys_lib) {
      qnn_cfg.system_lib = sys_lib;
    }
    if (const char *ctx_bin = std::getenv("MESA_QNN_CONTEXT_BINARY"); ctx_bin && *ctx_bin) {
      qnn_cfg.context_binary = ctx_bin;
    }
    if (const char *perf = std::getenv("MESA_QNN_HTP_PERF"); perf && std::string(perf) == "1") {
      qnn_cfg.htp_perf_mode = true;
    }
  }
"""
assert text.count(anchor) == 1, "expected online recognizer provider anchor once"
text = text.replace(anchor, patch + anchor, 1)
path.write_text(text)
PYTHON
grep -q 'qnn_cfg.backend_lib = "libQnnHtp.so"' source/sherpa-onnx/c-api/c-api.cc
grep -q 'qnn_cfg.htp_perf_mode = true' source/sherpa-onnx/c-api/c-api.cc
(
    cd source
    bash build-android-arm64-v8a.sh
)
lib=source/build-android-arm64-v8a/install/lib
cp "$lib/libonnxruntime.so" "$lib/libsherpa-onnx-c-api.so" "$out"
ndk="$ANDROID_NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
"$ndk/aarch64-linux-android29-clang++" -std=c++17 -O3 -shared -fPIC -DMESA_SPEECH_JNI \
    -static-libstdc++ -I. -Isource \
    "$root/native/speech/main.cpp" -L"$out" -lsherpa-onnx-c-api -lonnxruntime -ldl \
    -Wl,-soname,libmesa_speech.so -Wl,-z,max-page-size=16384 -Wl,-rpath,'$ORIGIN' \
    -o "$out/libmesa_speech.so"
"$ndk/llvm-strip" "$out/libmesa_speech.so"
bash "$root/scripts/check-elf-align.sh" "$out"/*.so
# Feed two real utterances through the identical pipe protocol on the Actions CPU.
fetch v2.0.4/sherpa-onnx-v2.0.4-linux-x64-shared.tar.bz2 941e4d2617bd6cc7a57c0b5db13d1066cecaf1972c500e885bbfd754d441f4d0 host
g++ -O2 -std=c++17 -I. -Isource "$root/native/speech/main.cpp" -Lhost/lib -lsherpa-onnx-c-api \
    -Wl,-rpath,"$work/host/lib" -o transcribe
fetch asr-models/sherpa-onnx-nemotron-speech-streaming-en-0.6b-1120ms-int8-2026-04-25.tar.bz2 840c48deed02d4a5975716e7b12dc0a8b1ba620776c6366f7e5677d8907edd73 speech
# The optional file that tells voices apart. The app downloads it, too.
mkdir voice
curl -fLsS --retry 4 --retry-all-errors "$base/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx" -o voice/model.onnx
echo "ad4a1802485d8b34c722d2a9d04249662f2ece5d28a7a039063ca22f515a789e  voice/model.onnx" | sha256sum -c -
ls -lh speech
timeout 300 python3 "$root/scripts/check-speech.py"
fetch asr-models-qnn-2/sherpa-onnx-qnn-nemotron-speech-streaming-en-0.6b-560s-android-aarch64.tar.bz2 2741bde1618acaaae6de58896ab6aace94cd57d741e8558982de87d2640d054f qnn
fetch asr-models-qnn/qnn-libs-2.40.0.251030.tar.bz2 1078c0833b1e948518ff433e081eda511475c7fd9a82c7798a862f59b95a7ce5 drivers
ls -lh qnn drivers
for file in qnn/lib{encoder,decoder,joiner}.so qnn/tokens.txt drivers/libQnnHtp{,V79Stub,V79Skel}.so drivers/libQnnSystem.so; do
    test -s "$file"
done
