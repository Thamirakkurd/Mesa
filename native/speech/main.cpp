// A private, length-framed microphone channel. Driver failures stay in :speech.
#include "sherpa-onnx/c-api/c-api.h"
#include "probe.h"
#include "voice_model.h"
#include <algorithm>
#include <cctype>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <errno.h>
#include <fstream>
#include <string>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

#ifdef MESA_SPEECH_JNI
#include <csignal>
#include <jni.h>
#include <sys/socket.h>
#include <sys/un.h>
#endif

#ifdef __ANDROID__
#include <dlfcn.h>
#include <sys/system_properties.h>

// Resolve the phone's FastRPC bridge through the app class-loader namespace
// before HTP loads its stub. Keep these handles for the worker's lifetime.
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

static bool read_exact(int fd, void *buf, size_t n) {
    auto *p = static_cast<uint8_t *>(buf);
    while (n > 0) {
        ssize_t got = read(fd, p, n);
        if (got < 0) {
            if (errno == EINTR) continue;
            return false;
        }
        if (got == 0) return false;
        p += got;
        n -= static_cast<size_t>(got);
    }
    return true;
}

static bool publish(FILE *out, char kind, const std::string &text) {
    if (text.size() > 32768) return false;
    const uint32_t size = 1 + text.size();
    return fwrite(&size, 4, 1, out) == 1 && fputc(kind, out) != EOF &&
           fwrite(text.data(), 1, text.size(), out) == text.size() && fflush(out) == 0;
}

static bool file_non_empty(const std::string &path) {
    struct stat st{};
    return stat(path.c_str(), &st) == 0 && st.st_size > 0;
}

static void configure_qnn_env(const std::string &dir) {
    const std::string sys_lib = dir + "libQnnSystem.so";
    if (access(sys_lib.c_str(), R_OK) == 0) {
        const std::string cache_dir = dir + "cache";
        mkdir(cache_dir.c_str(), 0700);
        const std::string enc = cache_dir + "/encoder.bin";
        const std::string dec = cache_dir + "/decoder.bin";
        const std::string joi = cache_dir + "/joiner.bin";
        const std::string ready = cache_dir + "/.ready";
        if (access(ready.c_str(), R_OK) != 0 || !file_non_empty(enc) ||
            !file_non_empty(dec) || !file_non_empty(joi)) {
            unlink(ready.c_str());
            unlink(enc.c_str());
            unlink(dec.c_str());
            unlink(joi.c_str());
        }
        const std::string bins = enc + "," + dec + "," + joi;
        setenv("MESA_QNN_SYSTEM_LIB", sys_lib.c_str(), 1);
        setenv("MESA_QNN_CONTEXT_BINARY", bins.c_str(), 1);
        fprintf(stderr, "mesa:qnn-cache\n");
    } else {
        unsetenv("MESA_QNN_SYSTEM_LIB");
        unsetenv("MESA_QNN_CONTEXT_BINARY");
    }
    // Pin HTP clocks via DCVS v3 + RPC polling to remove per-step wake-up overhead.
    setenv("MESA_QNN_HTP_PERF", "1", 1);
}

static void mark_qnn_cache_ready(const std::string &dir) {
    const std::string cache_dir = dir + "cache";
    const std::string ready = cache_dir + "/.ready";
    if (access(ready.c_str(), R_OK) == 0) return;
    if (file_non_empty(cache_dir + "/encoder.bin") &&
        file_non_empty(cache_dir + "/decoder.bin") &&
        file_non_empty(cache_dir + "/joiner.bin")) {
        if (FILE *f = fopen(ready.c_str(), "wb")) {
            fputs("1\n", f);
            fclose(f);
        }
    }
}

/// Tells a voice from music, traffic and other noise, however loud. Without its model
/// everything counts as a voice, and only loudness decides, as it did before.
class VoiceDetector {
public:
    explicit VoiceDetector(const std::string &dir) {
        const std::string path = dir + "voice.onnx";
        struct stat st{};
        if (stat(path.c_str(), &st) != 0 || st.st_size != sizeof(kVoiceModel)) {
            const std::string part = path + ".part";
            FILE *f = fopen(part.c_str(), "wb");
            const bool whole =
                f && fwrite(kVoiceModel, 1, sizeof(kVoiceModel), f) == sizeof(kVoiceModel);
            if (f) fclose(f);
            if (!whole || rename(part.c_str(), path.c_str()) != 0) {
                fprintf(stderr, "mesa:voice-model %s\n", strerror(errno));
                unlink(part.c_str());
                return;
            }
        }
        SherpaOnnxVadModelConfig cfg{};
        cfg.silero_vad.model = path.c_str();
        cfg.silero_vad.threshold = 0.5f;
        cfg.silero_vad.min_silence_duration = 0.1f;
        cfg.silero_vad.min_speech_duration = 0.1f;
        cfg.silero_vad.window_size = 512;
        cfg.silero_vad.max_speech_duration = 60;
        cfg.sample_rate = kRate;
        cfg.num_threads = 1;
        cfg.provider = "cpu";
        vad_ = SherpaOnnxCreateVoiceActivityDetector(&cfg, 10);
    }
    ~VoiceDetector() {
        if (vad_) SherpaOnnxDestroyVoiceActivityDetector(vad_);
    }
    VoiceDetector(const VoiceDetector &) = delete;
    VoiceDetector &operator=(const VoiceDetector &) = delete;

    /// `true` when there is something new to tell: a voice began or ended, or the last
    /// report is a while ago.
    bool hear(const std::vector<float> &samples) {
        bool voice = true;
        if (vad_) {
            SherpaOnnxVoiceActivityDetectorAcceptWaveform(vad_, samples.data(), samples.size());
            voice = SherpaOnnxVoiceActivityDetectorDetected(vad_) != 0;
            while (!SherpaOnnxVoiceActivityDetectorEmpty(vad_)) {
                SherpaOnnxVoiceActivityDetectorPop(vad_);
            }
        }
        heard_ += samples.size();
        if (voice) spoken_ += samples.size();
        const bool news = voice != voice_ || heard_ - told_ >= kRate / 5;
        voice_ = voice;
        if (news) told_ = heard_;
        return news;
    }

    bool voice() const { return voice_; }

    /// Whether there is a voice now, how much was heard, and how much of it was a voice.
    std::string report() const {
        return std::string(voice_ ? "1 " : "0 ") + std::to_string(heard_ * 1000 / kRate) + " " +
               std::to_string(spoken_ * 1000 / kRate);
    }

    void reset() {
        if (vad_) SherpaOnnxVoiceActivityDetectorReset(vad_);
        voice_ = false;
        heard_ = spoken_ = told_ = 0;
    }

private:
    static constexpr size_t kRate = 16000;
    const SherpaOnnxVoiceActivityDetector *vad_ = nullptr;
    bool voice_ = false;
    size_t heard_ = 0, spoken_ = 0, told_ = 0;
};

/// Describes who is speaking: how many milliseconds it has heard, and a row of numbers
/// that Mesa compares with its owner's.
/// Without its model, which is optional, there is no description.
class SpeakerDetector {
public:
    explicit SpeakerDetector(const std::string &path) {
        if (!file_non_empty(path)) return;
        SherpaOnnxSpeakerEmbeddingExtractorConfig cfg{};
        cfg.model = path.c_str();
        cfg.num_threads = 2;
        cfg.provider = "cpu";
        model_ = SherpaOnnxCreateSpeakerEmbeddingExtractor(&cfg);
    }
    ~SpeakerDetector() {
        if (model_) SherpaOnnxDestroySpeakerEmbeddingExtractor(model_);
    }
    SpeakerDetector(const SpeakerDetector &) = delete;
    SpeakerDetector &operator=(const SpeakerDetector &) = delete;

    /// `true` when there is enough new speech for a better description.
    bool hear(const std::vector<float> &samples) {
        if (!model_ || speech_.size() >= kMost) return false;
        speech_.insert(speech_.end(), samples.begin(), samples.end());
        return speech_.size() >= described_ + (described_ ? kMore : kFirst);
    }

    /// Whether the end of the utterance has something that was not described yet.
    bool unheard() const {
        return model_ && speech_.size() >= kLeast && speech_.size() > described_;
    }

    std::string describe() {
        described_ = speech_.size();
        const std::vector<float> loud = loud_part();
        auto *stream = SherpaOnnxSpeakerEmbeddingExtractorCreateStream(model_);
        if (!stream) return "";
        SherpaOnnxOnlineStreamAcceptWaveform(stream, 16000, loud.data(), loud.size());
        SherpaOnnxOnlineStreamInputFinished(stream);
        std::string text = std::to_string(loud.size() / 16);
        if (SherpaOnnxSpeakerEmbeddingExtractorIsReady(model_, stream)) {
            const float *row = SherpaOnnxSpeakerEmbeddingExtractorComputeEmbedding(model_, stream);
            const int size = SherpaOnnxSpeakerEmbeddingExtractorDim(model_);
            char number[24];
            for (int i = 0; row && i < size; ++i) {
                snprintf(number, sizeof number, " %.4f", row[i]);
                text += number;
            }
            if (row) SherpaOnnxSpeakerEmbeddingExtractorDestroyEmbedding(row);
        }
        SherpaOnnxDestroyOnlineStream(stream);
        return text;
    }

    void reset() {
        speech_.clear();
        described_ = 0;
    }

private:
    /// From the first loud sound to the last one. Before and after it, only other people may
    /// be heard, who would make the voice sound like somebody else's.
    std::vector<float> loud_part() const {
        constexpr size_t kFrame = 320, kAround = 3;
        std::vector<float> levels;
        for (size_t at = 0; at + kFrame <= speech_.size(); at += kFrame) {
            float energy = 0;
            for (size_t i = at; i < at + kFrame; ++i) energy += speech_[i] * speech_[i];
            levels.push_back(energy);
        }
        if (levels.empty()) return speech_;
        std::vector<float> sorted = levels;
        std::sort(sorted.begin(), sorted.end());
        // Energy: a quarter of the loudness.
        const float enough = sorted[sorted.size() * 9 / 10] / 16;
        size_t first = 0, last = levels.size() - 1;
        while (first < last && levels[first] < enough) ++first;
        while (last > first && levels[last] < enough) --last;
        first -= std::min(first, kAround);
        last = std::min(last + kAround, levels.size() - 1);
        return {speech_.begin() + first * kFrame, speech_.begin() + (last + 1) * kFrame};
    }

    // Samples: 0.4 seconds, one second, then another 1.5 s each time, up to six seconds.
    static constexpr size_t kLeast = 6400, kFirst = 16000, kMore = 24000, kMost = 96000;
    const SherpaOnnxSpeakerEmbeddingExtractor *model_ = nullptr;
    std::vector<float> speech_;
    size_t described_ = 0;
};

/// How much sound the recognizer takes at once: 1120 or 560 ms, as Mesa noted when it
/// installed the model.
static size_t step_ms(const std::string &dir) {
    static size_t ms = 0;
    if (!ms) {
        std::ifstream(dir + "ready") >> ms;
        if (ms < 80 || ms > 1120) ms = 1120;
    }
    return ms;
}

/// In place of a length: forget what was heard since the last end marker.
static constexpr uint32_t kForget = 0xFFFFFFFF;

static int serve(int in_fd, FILE *out, const char *dir_arg, const char *backend, bool probe) {
    const bool qnn = strcmp(backend, "qnn") == 0;
    const std::string dir = std::string(dir_arg) + "/";
#ifdef __ANDROID__
    if (qnn && !load_htp(dir)) return 11;
#endif
    if (qnn) {
        configure_qnn_env(dir);
    } else {
        unsetenv("MESA_QNN_SYSTEM_LIB");
        unsetenv("MESA_QNN_CONTEXT_BINARY");
        unsetenv("MESA_QNN_HTP_PERF");
    }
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
    long cpus = sysconf(_SC_NPROCESSORS_ONLN);
    int cpu_threads = cpus > 0 ? std::clamp<int>(static_cast<int>(cpus / 2), 2, 4) : 4;
    cfg.model_config.num_threads = qnn ? 2 : cpu_threads;
    cfg.model_config.provider = qnn ? "qnn" : "cpu";
    cfg.model_config.model_type = "nemo_transducer";
    cfg.decoding_method = "greedy_search";
    cfg.enable_endpoint = 0; // Mesa adapts the pause threshold to the utterance.
    auto *engine = SherpaOnnxCreateOnlineRecognizer(&cfg);
    if (!engine) return 3;
    if (qnn) mark_qnn_cache_ready(dir);
    auto *stream = SherpaOnnxCreateOnlineStream(engine);
    VoiceDetector voice(dir);
    SpeakerDetector speaker(dir + "../voice/model.onnx");
    if (!stream || !publish(out, 'R', backend)) return 4;
    std::string last;
    // The test feeds the same 20 ms blocks and end marker as the live pipe.
    // It reads no input and never emits a partial or final user command.
    using Clock = std::chrono::steady_clock;
    auto start = Clock::now();
    size_t offset = 0;
    int passes = 0;
    constexpr size_t length = sizeof(kProbe) / sizeof(kProbe[0]);
    while (true) {
        uint32_t count;
        if (probe) {
            count = std::min<size_t>(320, length - offset);
        } else if (!read_exact(in_fd, &count, 4)) {
            break;
        }
        if (count == kForget) {
            SherpaOnnxDestroyOnlineStream(stream);
            stream = SherpaOnnxCreateOnlineStream(engine);
            if (!stream) return 9;
            voice.reset();
            speaker.reset();
            last.clear();
            if (!publish(out, 'F', "")) return 8;
            continue;
        }
        if (count > 16000) return 5;
        // The recognizer only works on whole steps. Silence of one step and a bit completes
        // the last one, so that short commands and last words always come out.
        std::vector<float> samples(count ? count : (step_ms(dir) + 280) * 16, 0.f);
        if (probe) {
            for (uint32_t i = 0; i < count; ++i) samples[i] = kProbe[offset++] / 32768.f;
        } else if (count) {
            std::vector<int16_t> pcm(count);
            if (!read_exact(in_fd, pcm.data(), static_cast<size_t>(count) * 2)) return 6;
            for (uint32_t i = 0; i < count; ++i) samples[i] = pcm[i] / 32768.f;
            if (voice.hear(samples) && !publish(out, 'V', voice.report())) return 14;
            if (voice.voice() && speaker.hear(samples) &&
                !publish(out, 'S', speaker.describe())) {
                return 15;
            }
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
            } else if ((speaker.unheard() && !publish(out, 'S', speaker.describe())) ||
                       !publish(out, 'V', voice.report()) || !publish(out, 'F', text)) {
                return 8;
            }
            voice.reset();
            speaker.reset();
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

#ifdef MESA_SPEECH_JNI
static int connect_tagged(const char *socket_path, char tag) {
    if (!socket_path) return -1;
    struct sockaddr_un addr{};
    const size_t len = strlen(socket_path);
    if (len == 0 || len >= sizeof(addr.sun_path)) return -1;
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    addr.sun_family = AF_UNIX;
    memcpy(addr.sun_path, socket_path, len);
    if (connect(fd, reinterpret_cast<struct sockaddr *>(&addr), sizeof(addr)) < 0) {
        close(fd);
        return -1;
    }
    ssize_t sent;
    do {
        sent = write(fd, &tag, 1);
    } while (sent < 0 && errno == EINTR);
    if (sent != 1) {
        close(fd);
        return -1;
    }
    return fd;
}

static bool copy_jstring(JNIEnv *env, jstring value, std::string &out) {
    if (!value) return false;
    const char *chars = env->GetStringUTFChars(value, nullptr);
    if (!chars) return false;
    out.assign(chars);
    env->ReleaseStringUTFChars(value, chars);
    return true;
}

extern "C" JNIEXPORT jint JNICALL Java_com_thamir_mesa_SpeechNative_nativeServe(
    JNIEnv *env,
    jclass,
    jstring j_socket_path,
    jstring j_dir,
    jstring j_backend,
    jboolean j_test) {
    std::string socket_path;
    std::string dir;
    std::string backend;
    if (!copy_jstring(env, j_socket_path, socket_path) ||
        !copy_jstring(env, j_dir, dir) ||
        !copy_jstring(env, j_backend, backend)) {
        return 1;
    }
    signal(SIGPIPE, SIG_IGN);
    const int data_fd = connect_tagged(socket_path.c_str(), 'O');
    if (data_fd < 0) return 2;
    const int err_fd = connect_tagged(socket_path.c_str(), 'E');
    if (err_fd < 0) {
        close(data_fd);
        return 2;
    }
    FILE *out = fdopen(dup(data_fd), "wb");
    if (!out || dup2(err_fd, STDERR_FILENO) < 0 || dup2(err_fd, STDOUT_FILENO) < 0) {
        if (out) fclose(out);
        close(err_fd);
        close(data_fd);
        return 2;
    }
    close(err_fd);
    if (backend == "qnn") {
        // Different FastRPC builds read either name. The verified pack must
        // precede any vendor copies of the DSP skeleton.
        const std::string dsp =
            dir + ";/vendor/lib/rfsa/adsp;/vendor/dsp/cdsp;/system/lib/rfsa/adsp;/dsp";
        setenv("ADSP_LIBRARY_PATH", dsp.c_str(), 1);
        setenv("DSP_LIBRARY_PATH", dsp.c_str(), 1);
    }
    // Report the worker PID before load_htp so Rust can SIGKILL a hung driver.
    if (!publish(out, 'H', std::to_string(getpid()))) {
        fclose(out);
        close(data_fd);
        fflush(stdout);
        fflush(stderr);
        shutdown(STDERR_FILENO, SHUT_WR);
        return 2;
    }
    const int rc = serve(data_fd, out, dir.c_str(), backend.c_str(), j_test == JNI_TRUE);
    fflush(out);
    fclose(out);
    close(data_fd);
    fflush(stdout);
    fflush(stderr);
    shutdown(STDERR_FILENO, SHUT_WR);
    return static_cast<jint>(rc);
}
#else
int main(int argc, char **argv) {
    const bool probe = argc == 4 && strcmp(argv[3], "test") == 0;
    if (argc != 3 && !probe) return 1;
    FILE *out = fdopen(dup(STDOUT_FILENO), "wb");
    if (!out || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
    const int rc = serve(STDIN_FILENO, out, argv[1], argv[2], probe);
    fflush(out);
    fclose(out);
    return rc;
}
#endif
