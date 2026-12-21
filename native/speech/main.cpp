// A private, length-framed microphone pipe. Driver failures cannot crash Mesa.
#include "sherpa-onnx/c-api/c-api.h"
#include "probe.h"
#include <algorithm>
#include <chrono>
#include <cctype>
#include <cstdio>
#include <cstdint>
#include <cstring>
#include <string>
#include <vector>
#include <unistd.h>

#ifdef __ANDROID__
#include <dlfcn.h>
#include <sys/system_properties.h>

// exec() does not inherit the app class loader's loaded libraries. Resolve
// the phone's own FastRPC bridge in this process before HTP loads its stub.
// Keep these handles for the lifetime of this single-purpose process.
static bool load_htp(const std::string &dir) {
    if (!dlopen("libcdsprpc.so", RTLD_NOW | RTLD_LOCAL) &&
        !dlopen("/vendor/lib64/libcdsprpc.so", RTLD_NOW | RTLD_LOCAL)) {
        fprintf(stderr, "mesa:cdsprpc %s\n", dlerror());
        return false;
    }
    if (!dlopen((dir + "libQnnHtp.so").c_str(), RTLD_NOW | RTLD_LOCAL)) {
        fprintf(stderr, "mesa:htp %s\n", dlerror());
        return false;
    }
    // SM8750 (Snapdragon 8 Elite). Let QNN select the DSP on other SoCs.
    char soc[PROP_VALUE_MAX]{};
    __system_property_get("ro.soc.model", soc);
    if (strncmp(soc, "SM8750", 6) == 0) {
        if (access((dir + "libQnnHtpV79Skel.so").c_str(), R_OK) != 0) {
            fprintf(stderr, "mesa:skel79\n");
            return false;
        }
        if (!dlopen((dir + "libQnnHtpV79Stub.so").c_str(), RTLD_NOW | RTLD_LOCAL)) {
            fprintf(stderr, "mesa:stub79 %s\n", dlerror());
            return false;
        }
    }
    fprintf(stderr, "mesa:htp-loaded\n");
    return true;
}
#endif

static bool publish(FILE *out, char kind, const std::string &text) {
    if (text.size() > 32768) return false;
    const uint32_t size = 1 + text.size();
    return fwrite(&size, 4, 1, out) == 1 && fputc(kind, out) != EOF &&
           fwrite(text.data(), 1, text.size(), out) == text.size() && fflush(out) == 0;
}

int main(int argc, char **argv) {
    const bool probe = argc == 4 && strcmp(argv[3], "test") == 0;
    if (argc != 3 && !probe) return 1;
    FILE *out = fdopen(dup(STDOUT_FILENO), "wb");
    if (!out || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
    const bool qnn = strcmp(argv[2], "qnn") == 0;
    const std::string dir = std::string(argv[1]) + "/";
#ifdef __ANDROID__
    if (qnn && !load_htp(dir)) return 11;
#endif
    const auto encoder = dir + (qnn ? "libencoder.so" : "encoder.int8.onnx");
    const auto decoder = dir + (qnn ? "libdecoder.so" : "decoder.int8.onnx");
    const auto joiner = dir + (qnn ? "libjoiner.so" : "joiner.int8.onnx");
    const auto tokens = dir + "tokens.txt";
    SherpaOnnxOnlineRecognizerConfig cfg{};
    cfg.feat_config.sample_rate = 16000;
    cfg.feat_config.feature_dim = 80;
    cfg.model_config.transducer.encoder = encoder.c_str();
    cfg.model_config.transducer.decoder = decoder.c_str();
    cfg.model_config.transducer.joiner = joiner.c_str();
    cfg.model_config.tokens = tokens.c_str();
    cfg.model_config.num_threads = 3;
    cfg.model_config.provider = qnn ? "qnn" : "cpu";
    cfg.model_config.model_type = "nemo_transducer";
    cfg.decoding_method = "greedy_search";
    cfg.enable_endpoint = 0; // Mesa adapts the pause threshold to the utterance.
    auto *engine = SherpaOnnxCreateOnlineRecognizer(&cfg);
    if (!engine) return 3;
    auto *stream = SherpaOnnxCreateOnlineStream(engine);
    if (!stream || !publish(out, 'R', argv[2])) return 4;
    std::string last;
    // The test feeds the same 20 ms blocks and end marker as the live pipe.
    // It reads no stdin and never emits a partial or final user command.
    using Clock = std::chrono::steady_clock;
    auto start = Clock::now();
    size_t offset = 0;
    int passes = 0;
    constexpr size_t length = sizeof(kProbe) / sizeof(kProbe[0]);
    while (true) {
        uint32_t count;
        if (probe) {
            count = std::min<size_t>(320, length - offset);
        } else if (fread(&count, 4, 1, stdin) != 1) {
            break;
        }
        if (count > 16000) return 5;
        std::vector<float> samples(count ? count : 6400, 0.f);
        if (probe) {
            for (uint32_t i = 0; i < count; ++i) samples[i] = kProbe[offset++] / 32768.f;
        } else if (count) {
            std::vector<int16_t> pcm(count);
            if (fread(pcm.data(), 2, count, stdin) != count) return 6;
            for (uint32_t i = 0; i < count; ++i) samples[i] = pcm[i] / 32768.f;
        }
        SherpaOnnxOnlineStreamAcceptWaveform(stream, 16000, samples.data(), samples.size());
        if (!count) SherpaOnnxOnlineStreamInputFinished(stream);
        bool changed = false;
        while (SherpaOnnxIsOnlineStreamReady(engine, stream)) {
            SherpaOnnxDecodeOnlineStream(engine, stream);
            changed = true;
        }
        if (!changed && count) continue;
        auto *result = SherpaOnnxGetOnlineStreamResult(engine, stream);
        if (!result) return 7;
        std::string text = result->text ? result->text : "";
        SherpaOnnxDestroyOnlineRecognizerResult(result);
        if (!count) {
            if (probe) {
                auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - start);
                std::transform(text.begin(), text.end(), text.begin(),
                               [](unsigned char c) { return std::tolower(c); });
                if (text.find("fox") == std::string::npos || text.find("dog") == std::string::npos) {
                    fprintf(stderr, "mesa:sample-mismatch\n");
                    return 12;
                }
                if (!publish(out, 'B', std::to_string(length / 16) + " " +
                                       std::to_string(ms.count()))) return 13;
                if (++passes == 2) break;
                offset = 0;
                start = Clock::now();
            } else if (!publish(out, 'F', text)) {
                return 8;
            }
            SherpaOnnxDestroyOnlineStream(stream);
            stream = SherpaOnnxCreateOnlineStream(engine);
            if (!stream) return 9;
            last.clear();
        } else if (!probe && last != text && !text.empty()) {
            if (!publish(out, 'P', text)) return 10;
            last = text;
        }
    }
    SherpaOnnxDestroyOnlineStream(stream);
    SherpaOnnxDestroyOnlineRecognizer(engine);
    return 0;
}
