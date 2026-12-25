// The helper of the 3D maker. It runs TripoSG on the phone's NPU: a picture goes in, and out
// comes a field that tells for every point in space whether it is inside the thing.
//
// Mesa's engine prepares the picture, asks for the points and makes the surface. This one only
// runs the networks, in a process of its own (`:shape`), so that a driver that dies takes nothing
// with it. ONNX Runtime and Qualcomm's libraries are no part of the app: they come with the model.
#define ORT_API_MANUAL_INIT
#include <onnxruntime_cxx_api.h>

#include <algorithm>
#include <cerrno>
#include <cmath>
#include <csignal>
#include <cstdint>
#include <cstring>
#include <dlfcn.h>
#include <jni.h>
#include <memory>
#include <random>
#include <stdexcept>
#include <string>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <unordered_map>
#include <vector>

namespace {

using Bytes = std::vector<uint8_t>;
using Floats = std::vector<float>;

constexpr int64_t kTokens = 2048;   // points that describe the shape
constexpr int64_t kChannels = 64;   // numbers in each of them
constexpr int64_t kSeen = 1024;     // numbers in each part of the picture, as DINOv2 sees it
constexpr int64_t kTimeWidth = 2048;
constexpr int64_t kPointWidth = 51; // a point, and the sines and cosines of its eight frequencies
constexpr int64_t kFreeCount = 16384;

struct Slot {
    std::string name;
    std::vector<int64_t> shape;
    ONNXTensorElementDataType type;

    int64_t last() const { return shape.empty() ? 1 : shape.back(); }
    int64_t count() const {
        int64_t all = 1;
        for (int64_t size : shape) all *= size;
        return all;
    }
    std::string text() const {
        std::string out = name + " [";
        for (size_t at = 0; at < shape.size(); at++) {
            out += (at ? "," : "") + std::to_string(shape[at]);
        }
        return out + "]";
    }
};

struct Answer {
    std::vector<int64_t> shape;
    Floats values;
};

size_t width_of(ONNXTensorElementDataType type) {
    switch (type) {
        case ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT:
        case ONNX_TENSOR_ELEMENT_DATA_TYPE_INT32: return 4;
        case ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT16: return 2;
        case ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64: return 8;
        default: throw std::runtime_error("a kind of number that Mesa does not know");
    }
}

template <typename T>
void put(Bytes &to, const float *from, size_t count) {
    auto *out = reinterpret_cast<T *>(to.data());
    for (size_t at = 0; at < count; at++) out[at] = static_cast<T>(from[at]);
}

/// The numbers in the form that the network wants. What is missing at the end stays zero: the
/// networks for the NPU have a little more room than there are tokens.
Bytes pack(const Slot &slot, const float *from, size_t count) {
    const auto room = static_cast<size_t>(slot.count());
    if (count > room) throw std::runtime_error(slot.text() + " is too small");
    Bytes out(room * width_of(slot.type), 0);
    switch (slot.type) {
        case ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT: put<float>(out, from, count); break;
        case ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT16: put<__fp16>(out, from, count); break;
        case ONNX_TENSOR_ELEMENT_DATA_TYPE_INT32: put<int32_t>(out, from, count); break;
        default: put<int64_t>(out, from, count); break;
    }
    return out;
}

class Model {
public:
    Model(Ort::Env &env, const std::string &dir, const std::string &file, bool npu) : what_(file) {
        Ort::SessionOptions options;
        options.SetIntraOpNumThreads(npu ? 1 : 6);
        if (npu) {
            options.AppendExecutionProvider("QNN", {
                {"backend_path", dir + "libQnnHtp.so"},
                {"htp_performance_mode", "burst"},
                // The 23 parts of the network take turns, so one room for notes is enough.
                {"enable_htp_spill_fill_buffer", "1"},
            });
        }
        try {
            session_ = Ort::Session(env, (dir + file).c_str(), options);
        } catch (const std::exception &err) {
            throw std::runtime_error(file + " does not start: " + err.what());
        }
        Ort::AllocatorWithDefaultOptions memory;
        for (size_t at = 0; at < session_.GetInputCount(); at++) {
            Ort::TypeInfo info = session_.GetInputTypeInfo(at);
            in.push_back(slot(session_.GetInputNameAllocated(at, memory).get(), info));
        }
        for (size_t at = 0; at < session_.GetOutputCount(); at++) {
            Ort::TypeInfo info = session_.GetOutputTypeInfo(at);
            out.push_back(slot(session_.GetOutputNameAllocated(at, memory).get(), info));
        }
    }

    /// One run. `feeds` has the numbers for each of `in`, in the same order.
    std::vector<Answer> run(const std::vector<const Bytes *> &feeds) {
        auto cpu = Ort::MemoryInfo::CreateCpu(OrtDeviceAllocator, OrtMemTypeDefault);
        std::vector<Ort::Value> values;
        std::vector<const char *> names;
        std::vector<const char *> wanted;
        for (size_t at = 0; at < in.size(); at++) {
            values.push_back(Ort::Value::CreateTensor(
                cpu, const_cast<uint8_t *>(feeds[at]->data()), feeds[at]->size(),
                in[at].shape.data(), in[at].shape.size(), in[at].type));
            names.push_back(in[at].name.c_str());
        }
        for (const Slot &one : out) wanted.push_back(one.name.c_str());
        std::vector<Ort::Value> got;
        try {
            got = session_.Run(Ort::RunOptions{nullptr}, names.data(), values.data(),
                               values.size(), wanted.data(), wanted.size());
        } catch (const std::exception &err) {
            throw std::runtime_error(what_ + " stopped: " + err.what());
        }
        std::vector<Answer> answers;
        for (const Ort::Value &value : got) answers.push_back(read(value));
        return answers;
    }

    /// Mesa cannot feed this input. The names help to correct that.
    [[noreturn]] void unknown(const Slot &slot) const {
        std::string all;
        for (const Slot &one : in) all += " " + one.text();
        throw std::runtime_error(what_ + " wants " + slot.text() +
                                 ", which Mesa does not know. All:" + all);
    }

    std::vector<Slot> in;
    std::vector<Slot> out;

private:
    static Slot slot(const char *name, const Ort::TypeInfo &info) {
        auto tensor = info.GetTensorTypeAndShapeInfo();
        return {name, tensor.GetShape(), tensor.GetElementType()};
    }

    static Answer read(const Ort::Value &value) {
        auto info = value.GetTensorTypeAndShapeInfo();
        Answer answer{info.GetShape(), Floats(info.GetElementCount())};
        const size_t count = answer.values.size();
        if (info.GetElementType() == ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT16) {
            const auto *from = reinterpret_cast<const __fp16 *>(value.GetTensorRawData());
            std::copy(from, from + count, answer.values.begin());
        } else if (info.GetElementType() == ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT) {
            const auto *from = reinterpret_cast<const float *>(value.GetTensorRawData());
            std::copy(from, from + count, answer.values.begin());
        } else {
            throw std::runtime_error("an answer in a kind of number that Mesa does not know");
        }
        return answer;
    }

    std::string what_;
    Ort::Session session_{nullptr};
};

/// A picture of three colours goes into a network with one input. Sizes that it leaves open are
/// those of the picture.
std::vector<Answer> look(Model &model, const Floats &picture) {
    const auto side = static_cast<int64_t>(std::lround(std::sqrt(picture.size() / 3.0)));
    if (model.in.size() != 1) model.unknown(model.in.back());
    model.in[0].shape = {1, 3, side, side};
    const Bytes feed = pack(model.in[0], picture.data(), picture.size());
    return model.run({&feed});
}

/// How the network reads the time, for those that want it done before.
Floats time_wave(float time) {
    Floats out(kTimeWidth);
    constexpr int64_t half = kTimeWidth / 2;
    for (int64_t at = 0; at < half; at++) {
        const double turn = time * std::exp(-std::log(10000.0) * double(at) / double(half));
        out[at] = static_cast<float>(std::sin(turn));
        out[half + at] = static_cast<float>(std::cos(turn));
    }
    return out;
}

class Maker {
public:
    Maker(int fd, std::string dir) : fd_(fd), dir_(std::move(dir)) {}

    void start() {
        if (!dlopen("libcdsprpc.so", RTLD_NOW | RTLD_LOCAL) &&
            !dlopen("/vendor/lib64/libcdsprpc.so", RTLD_NOW | RTLD_LOCAL)) {
            throw std::runtime_error(std::string("The AI chip cannot be reached: ") + dlerror());
        }
        // The libraries look for each other by name, and find what is open already.
        for (const char *name : {"libQnnSystem.so", "libQnnHtp.so", "libQnnHtpV79Stub.so"}) {
            open(name);
        }
        void *ort = open("libonnxruntime.so");
        using Base = const OrtApiBase *(*)();
        const auto base = reinterpret_cast<Base>(dlsym(ort, "OrtGetApiBase"));
        const OrtApi *api = base ? base()->GetApi(ORT_API_VERSION) : nullptr;
        if (!api) throw std::runtime_error("ONNX Runtime has the wrong version");
        Ort::InitApi(api);
        env_ = Ort::Env(ORT_LOGGING_LEVEL_WARNING, "mesa-shape");
    }

    /// The part of a picture that is the thing itself, as numbers from low to high.
    Floats cut(const Floats &picture) {
        Model model(env_, dir_, "birefnet.onnx", false);
        // Such networks answer several times, and the last answer is the finest.
        return look(model, picture).back().values;
    }

    /// From noise to the shape in small steps, each time with and without the picture.
    void draw(const Floats &picture, int steps, float guidance, uint32_t seed) {
        const Floats seen = see(picture);
        say(3);
        Floats shape(kTokens * kChannels);
        std::mt19937 dice(seed);
        std::normal_distribution<float> noise;
        for (float &value : shape) value = noise(dice);
        {
            Model model(env_, dir_, "dit_chain.onnx", true);
            say(8);
            const Floats nothing(seen.size(), 0.0f);
            for (int step = 0; step < steps; step++) {
                const float now = 1.0f - float(step) / float(steps);
                const Floats with = flow(model, shape, seen, now);
                const Floats without = flow(model, shape, nothing, now);
                for (size_t at = 0; at < shape.size(); at++) {
                    shape[at] += (without[at] + guidance * (with[at] - without[at])) / float(steps);
                }
                say(8 + 80 * (step + 1) / steps);
            }
        }
        for (float value : shape) {
            if (!std::isfinite(value)) throw std::runtime_error("The AI chip counted wrong");
        }
        Model post(env_, dir_, "vae_post/model.onnx", true);
        if (post.in.size() != 1 || post.in[0].last() != kChannels) post.unknown(post.in.back());
        const Bytes feed = pack(post.in[0], shape.data(), shape.size());
        const std::vector<Answer> cached = post.run({&feed});
        query_ = std::make_unique<Model>(env_, dir_, "vae_query/model.onnx", true);
        prepare_query(post, cached);
    }

    /// The field at these points, three numbers each.
    Floats ask(const Floats &points) {
        if (!query_) throw std::runtime_error("There is no shape yet");
        const Slot &slot = query_->in[point_slot_];
        const auto each = static_cast<size_t>(slot.last());
        const size_t at_once = static_cast<size_t>(slot.count()) / each;
        const size_t all = points.size() / 3;
        Floats out;
        out.reserve(all);
        Floats block(at_once * each);
        for (size_t from = 0; from < all; from += at_once) {
            const size_t count = std::min(at_once, all - from);
            std::fill(block.begin(), block.end(), 0.0f);
            for (size_t at = 0; at < count; at++) {
                write_point(&points[(from + at) * 3], &block[at * each], each);
            }
            feeds_[point_slot_] = pack(slot, block.data(), block.size());
            std::vector<const Bytes *> feeds;
            for (const Bytes &one : feeds_) feeds.push_back(&one);
            const Floats values = query_->run(feeds).front().values;
            if (values.size() < count) throw std::runtime_error("The field has too few numbers");
            out.insert(out.end(), values.begin(), values.begin() + static_cast<long>(count));
        }
        return out;
    }

    void answer(char kind, const void *data, size_t size) {
        const auto length = static_cast<uint32_t>(size);
        send(&kind, 1);
        send(&length, 4);
        send(data, size);
    }

private:
    void *open(const char *name) {
        void *library = dlopen((dir_ + name).c_str(), RTLD_NOW | RTLD_GLOBAL);
        if (!library) throw std::runtime_error(std::string(name) + " cannot be opened: " + dlerror());
        return library;
    }

    void send(const void *data, size_t size) {
        const auto *from = static_cast<const uint8_t *>(data);
        while (size > 0) {
            const ssize_t sent = write(fd_, from, size);
            if (sent < 0 && errno == EINTR) continue;
            if (sent <= 0) throw std::runtime_error("Mesa is gone");
            from += sent;
            size -= static_cast<size_t>(sent);
        }
    }

    void say(int percent) {
        const auto value = static_cast<uint8_t>(percent);
        answer('p', &value, 1);
    }

    Floats see(const Floats &picture) {
        Model model(env_, dir_, "dinov2_encoder.onnx", false);
        for (Answer &one : look(model, picture)) {
            if (one.shape.size() == 3 && one.shape.back() == kSeen) return std::move(one.values);
        }
        throw std::runtime_error("The picture was not understood");
    }

    static Floats flow(Model &model, const Floats &shape, const Floats &seen, float now) {
        const float time = now * 1000.0f;
        std::vector<Bytes> packed;
        for (const Slot &slot : model.in) {
            if (slot.shape.size() == 3 && slot.last() == kChannels) {
                packed.push_back(pack(slot, shape.data(), shape.size()));
            } else if (slot.shape.size() == 3 && slot.last() == kSeen) {
                packed.push_back(pack(slot, seen.data(), seen.size()));
            } else if (slot.count() == 1) {
                packed.push_back(pack(slot, &time, 1));
            } else if (slot.count() == kTimeWidth) {
                packed.push_back(pack(slot, time_wave(time).data(), kTimeWidth));
            } else {
                model.unknown(slot);
            }
        }
        std::vector<const Bytes *> feeds;
        for (const Bytes &one : packed) feeds.push_back(&one);
        for (Answer &one : model.run(feeds)) {
            if (one.values.size() == shape.size()) return std::move(one.values);
        }
        throw std::runtime_error("dit_chain.onnx answers " + model.out.front().text() +
                                 ", which Mesa does not know");
    }

    /// What the field needs besides the points stays the same for the whole shape.
    void prepare_query(const Model &post, const std::vector<Answer> &cached) {
        feeds_.assign(query_->in.size(), {});
        std::vector<bool> used(cached.size(), false);
        bool has_points = false;
        for (size_t at = 0; at < query_->in.size(); at++) {
            Slot &slot = query_->in[at];
            if (!has_points && (slot.last() == 3 || slot.last() == kPointWidth)) {
                for (int64_t &size : slot.shape) {
                    // An open size: as many points at once as Mesa likes.
                    if (size < 1) size = &size == &slot.shape.front() && slot.shape.size() == 3 ? 1 : kFreeCount;
                }
                point_slot_ = at;
                has_points = true;
                continue;
            }
            size_t from = cached.size();
            for (size_t one = 0; one < cached.size(); one++) {
                if (used[one] || cached[one].shape != slot.shape) continue;
                if (from == cached.size() || post.out[one].name == slot.name) from = one;
            }
            if (from == cached.size()) query_->unknown(slot);
            used[from] = true;
            feeds_[at] = pack(slot, cached[from].values.data(), cached[from].values.size());
        }
        if (!has_points) query_->unknown(query_->in.front());
    }

    static void write_point(const float *point, float *to, size_t each) {
        std::copy(point, point + 3, to);
        if (each == 3) return;
        for (int axis = 0; axis < 3; axis++) {
            for (int power = 0; power < 8; power++) {
                const float turn = point[axis] * float(1 << power);
                to[3 + axis * 8 + power] = std::sin(turn);
                to[27 + axis * 8 + power] = std::cos(turn);
            }
        }
    }

    int fd_;
    std::string dir_;
    Ort::Env env_{nullptr};
    std::unique_ptr<Model> query_;
    std::vector<Bytes> feeds_;
    size_t point_slot_ = 0;
};

bool receive(int fd, void *to, size_t size) {
    auto *at = static_cast<uint8_t *>(to);
    while (size > 0) {
        const ssize_t got = read(fd, at, size);
        if (got < 0 && errno == EINTR) continue;
        if (got <= 0) return false;
        at += got;
        size -= static_cast<size_t>(got);
    }
    return true;
}

/// How to draw, in front of the picture.
struct Wish {
    uint32_t steps;
    float guidance;
    uint32_t seed;
};

void serve(int fd, const std::string &dir) {
    Maker maker(fd, dir);
    try {
        maker.start();
        maker.answer('o', nullptr, 0);
        char kind = 0;
        uint32_t size = 0;
        while (receive(fd, &kind, 1) && receive(fd, &size, 4)) {
            Wish wish{};
            if (kind == 'D') {
                if (size < sizeof(wish) || !receive(fd, &wish, sizeof(wish))) return;
                size -= sizeof(wish);
            }
            Floats numbers(size / sizeof(float));
            if (!receive(fd, numbers.data(), size)) return;
            Floats out;
            switch (kind) {
                case 'M': out = maker.cut(numbers); break;
                case 'D':
                    maker.draw(numbers, static_cast<int>(wish.steps), wish.guidance, wish.seed);
                    break;
                case 'Q': out = maker.ask(numbers); break;
                default: throw std::runtime_error("an unknown wish");
            }
            maker.answer('o', out.data(), out.size() * sizeof(float));
        }
    } catch (const std::exception &err) {
        const std::string why = err.what();
        try {
            maker.answer('e', why.data(), why.size());
        } catch (const std::exception &) {
            // Nobody listens any more.
        }
    }
}

int connect_to(const std::string &path) {
    sockaddr_un place{};
    place.sun_family = AF_UNIX;
    if (path.empty() || path.size() >= sizeof(place.sun_path)) return -1;
    std::memcpy(place.sun_path, path.c_str(), path.size());
    const int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    if (connect(fd, reinterpret_cast<sockaddr *>(&place), sizeof(place)) == 0) return fd;
    close(fd);
    return -1;
}

std::string text_of(JNIEnv *env, jstring value) {
    const char *chars = value ? env->GetStringUTFChars(value, nullptr) : nullptr;
    if (!chars) return {};
    std::string text = chars;
    env->ReleaseStringUTFChars(value, chars);
    return text;
}

} // namespace

extern "C" JNIEXPORT jint JNICALL Java_com_thamir_mesa_ShapeNative_nativeServe(
    JNIEnv *env, jclass, jstring j_socket, jstring j_dir) {
    const std::string dir = text_of(env, j_dir) + "/";
    const int fd = connect_to(text_of(env, j_socket));
    if (fd < 0) return 1;
    signal(SIGPIPE, SIG_IGN);
    // The program for the chip has to be the one that belongs to these libraries.
    const std::string places = dir + ";/vendor/lib/rfsa/adsp;/vendor/dsp/cdsp;/system/lib/rfsa/adsp;/dsp";
    setenv("ADSP_LIBRARY_PATH", places.c_str(), 1);
    setenv("DSP_LIBRARY_PATH", places.c_str(), 1);
    serve(fd, dir);
    close(fd);
    return 0;
}
