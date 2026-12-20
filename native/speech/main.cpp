// A private, length-framed microphone pipe. Driver failures cannot crash Mesa.
#include "sherpa-onnx/c-api/c-api.h"
#include <cstdio>
#include <cstdint>
#include <cstring>
#include <string>
#include <vector>
#include <unistd.h>

static bool publish(FILE *out, char kind, const std::string &text) {
    if (text.size() > 32768) return false;
    const uint32_t size = 1 + text.size();
    return fwrite(&size, 4, 1, out) == 1 && fputc(kind, out) != EOF &&
           fwrite(text.data(), 1, text.size(), out) == text.size() && fflush(out) == 0;
}

int main(int argc, char **argv) {
    if (argc != 3) return 1;
    FILE *out = fdopen(dup(STDOUT_FILENO), "wb");
    if (!out || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
    const bool qnn = strcmp(argv[2], "qnn") == 0;
    const std::string dir = std::string(argv[1]) + "/";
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
    uint32_t count;
    while (fread(&count, 4, 1, stdin) == 1) {
        if (count > 16000) return 5;
        std::vector<float> samples(count ? count : 6400, 0.f);
        if (count) {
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
            if (!publish(out, 'F', text)) return 8;
            SherpaOnnxDestroyOnlineStream(stream);
            stream = SherpaOnnxCreateOnlineStream(engine);
            if (!stream) return 9;
            last.clear();
        } else if (last != text && !text.empty()) {
            if (!publish(out, 'P', text)) return 10;
            last = text;
        }
    }
    SherpaOnnxDestroyOnlineStream(stream);
    SherpaOnnxDestroyOnlineRecognizer(engine);
    return 0;
}
