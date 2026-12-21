// On-disk OpenCL compiled-program binary cache keyed by SHA-256 of
// (device signature, compile options, kernel source). Included directly into
// ggml-opencl.cpp after mesa_build_program_from_source_raw.
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <mutex>
#include <string>
#include <unordered_map>
#include <unistd.h>
#include <vector>

namespace mesa_opencl_cache {

static constexpr size_t kMaxCachedBinaryBytes = 16 * 1024 * 1024;

static inline uint32_t rotr(uint32_t x, uint32_t n) {
    return (x >> n) | (x << (32u - n));
}

static std::string sha256_hex(const std::string & data) {
    static constexpr uint32_t k[64] = {
        0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u,
        0x3956c25bu, 0x59f111f1u, 0x923f82a4u, 0xab1c5ed5u,
        0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u,
        0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u,
        0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu,
        0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
        0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u,
        0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u,
        0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u,
        0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u,
        0xa2bfe8a1u, 0xa81a664bu, 0xc24b8b70u, 0xc76c51a3u,
        0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
        0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u,
        0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
        0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u,
        0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u,
    };
    uint32_t h[8] = {
        0x6a09e667u, 0xbb67ae85u, 0x3c6ef372u, 0xa54ff53au,
        0x510e527fu, 0x9b05688cu, 0x1f83d9abu, 0x5be0cd19u,
    };

    const uint64_t bit_len = static_cast<uint64_t>(data.size()) * 8u;
    std::vector<uint8_t> msg(data.begin(), data.end());
    msg.push_back(0x80u);
    while ((msg.size() % 64u) != 56u) {
        msg.push_back(0x00u);
    }
    for (int i = 7; i >= 0; --i) {
        msg.push_back(static_cast<uint8_t>((bit_len >> (i * 8)) & 0xffu));
    }

    uint32_t w[64];
    for (size_t offset = 0; offset < msg.size(); offset += 64u) {
        for (size_t i = 0; i < 16u; ++i) {
            const size_t j = offset + i * 4u;
            w[i] = (static_cast<uint32_t>(msg[j]) << 24) |
                   (static_cast<uint32_t>(msg[j + 1u]) << 16) |
                   (static_cast<uint32_t>(msg[j + 2u]) << 8) |
                   static_cast<uint32_t>(msg[j + 3u]);
        }
        for (size_t i = 16u; i < 64u; ++i) {
            const uint32_t s0 = rotr(w[i - 15u], 7) ^ rotr(w[i - 15u], 18) ^ (w[i - 15u] >> 3);
            const uint32_t s1 = rotr(w[i - 2u], 17) ^ rotr(w[i - 2u], 19) ^ (w[i - 2u] >> 10);
            w[i] = w[i - 16u] + s0 + w[i - 7u] + s1;
        }
        uint32_t a = h[0], b = h[1], c = h[2], d = h[3];
        uint32_t e = h[4], f = h[5], g = h[6], hh = h[7];
        for (size_t i = 0; i < 64u; ++i) {
            const uint32_t s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
            const uint32_t ch = (e & f) ^ ((~e) & g);
            const uint32_t temp1 = hh + s1 + ch + k[i] + w[i];
            const uint32_t s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
            const uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
            const uint32_t temp2 = s0 + maj;
            hh = g;
            g = f;
            f = e;
            e = d + temp1;
            d = c;
            c = b;
            b = a;
            a = temp1 + temp2;
        }
        h[0] += a;
        h[1] += b;
        h[2] += c;
        h[3] += d;
        h[4] += e;
        h[5] += f;
        h[6] += g;
        h[7] += hh;
    }

    static constexpr char hex[] = "0123456789abcdef";
    std::string out(64, '0');
    for (size_t i = 0; i < 8u; ++i) {
        for (int s = 0; s < 4; ++s) {
            const uint8_t byte = static_cast<uint8_t>((h[i] >> (24 - s * 8)) & 0xffu);
            out[i * 8u + static_cast<size_t>(s) * 2u] = hex[(byte >> 4) & 0xfu];
            out[i * 8u + static_cast<size_t>(s) * 2u + 1u] = hex[byte & 0xfu];
        }
    }
    return out;
}

static std::string query_device_str(cl_device_id dev, cl_device_info param) {
    size_t len = 0;
    if (clGetDeviceInfo(dev, param, 0, nullptr, &len) != CL_SUCCESS || len == 0 || len > 4096) {
        return {};
    }
    std::string value(len, '\0');
    if (clGetDeviceInfo(dev, param, len, value.data(), nullptr) != CL_SUCCESS) {
        return {};
    }
    const size_t nul = value.find('\0');
    if (nul != std::string::npos) {
        value.resize(nul);
    }
    return value;
}

static std::string device_signature(cl_device_id dev) {
    static std::mutex mu;
    static std::unordered_map<cl_device_id, std::string> cache;
    std::lock_guard<std::mutex> lock(mu);
    auto it = cache.find(dev);
    if (it != cache.end()) {
        return it->second;
    }
    const std::string name = query_device_str(dev, CL_DEVICE_NAME);
    const std::string driver = query_device_str(dev, CL_DRIVER_VERSION);
    const std::string version = query_device_str(dev, CL_DEVICE_VERSION);
    std::string sig;
    if (!name.empty() || !driver.empty() || !version.empty()) {
        sig = name + "\n" + driver + "\n" + version;
    }
    cache.emplace(dev, sig);
    return sig;
}

static std::string cache_path(
    cl_device_id dev,
    const char * src,
    size_t src_len,
    const std::string & opts
) {
    const char * dir = std::getenv("MESA_CL_CACHE_DIR");
    if (!dir || dir[0] == '\0' || !src) {
        return {};
    }
    const std::string sig = device_signature(dev);
    if (sig.empty()) {
        return {};
    }
    std::string key;
    key.reserve(32 + sig.size() + opts.size() + src_len);
    key.append("mesa-clbin-v1");
    key.push_back('\0');
    key.append(sig);
    key.push_back('\0');
    key.append(opts);
    key.push_back('\0');
    key.append(src, src_len);
    std::string path(dir);
    if (path.back() != '/') {
        path.push_back('/');
    }
    path.append(sha256_hex(key));
    path.append(".clbin");
    return path;
}

static cl_program try_load_cached(
    cl_context ctx,
    cl_device_id dev,
    const std::string & path,
    const std::string & opts
) {
    std::ifstream ifs(path, std::ios::binary | std::ios::ate);
    if (!ifs) {
        return nullptr;
    }
    const std::streamoff end = ifs.tellg();
    if (end <= 0 || static_cast<size_t>(end) > kMaxCachedBinaryBytes) {
        unlink(path.c_str());
        return nullptr;
    }
    const size_t bin_size = static_cast<size_t>(end);
    std::vector<unsigned char> bin(bin_size);
    ifs.seekg(0, std::ios::beg);
    if (!ifs.read(reinterpret_cast<char *>(bin.data()), static_cast<std::streamsize>(bin_size))) {
        unlink(path.c_str());
        return nullptr;
    }
    const unsigned char * bin_ptr = bin.data();
    cl_int bin_status = CL_SUCCESS;
    cl_int err = CL_SUCCESS;
    cl_program p = clCreateProgramWithBinary(
        ctx, 1, &dev, &bin_size, &bin_ptr, &bin_status, &err
    );
    if (err == CL_SUCCESS && bin_status == CL_SUCCESS && p != nullptr) {
        err = clBuildProgram(p, 0, nullptr, opts.c_str(), nullptr, nullptr);
        if (err == CL_SUCCESS) {
            return p;
        }
    }
    if (p != nullptr) {
        clReleaseProgram(p);
    }
    // Auto-evict stale/corrupt binaries (e.g. after a GPU driver update).
    unlink(path.c_str());
    return nullptr;
}

static void save_cached(cl_program p, const std::string & path) {
    if (!p || path.empty() || !mesa_opencl::fn_clGetProgramInfo) {
        return;
    }
    cl_uint num_devs = 0;
    if (mesa_opencl::fn_clGetProgramInfo(
            p, CL_PROGRAM_NUM_DEVICES, sizeof(num_devs), &num_devs, nullptr
        ) != CL_SUCCESS || num_devs != 1) {
        return;
    }
    size_t bin_size = 0;
    if (mesa_opencl::fn_clGetProgramInfo(
            p, CL_PROGRAM_BINARY_SIZES, sizeof(bin_size), &bin_size, nullptr
        ) != CL_SUCCESS || bin_size == 0 || bin_size > kMaxCachedBinaryBytes) {
        return;
    }
    std::vector<unsigned char> bin(bin_size);
    unsigned char * bin_ptr = bin.data();
    if (mesa_opencl::fn_clGetProgramInfo(
            p, CL_PROGRAM_BINARIES, sizeof(bin_ptr), &bin_ptr, nullptr
        ) != CL_SUCCESS) {
        return;
    }
    static std::atomic<uint64_t> seq{0};
    const std::string tmp =
        path + ".tmp." + std::to_string(getpid()) + "." +
        std::to_string(seq.fetch_add(1, std::memory_order_relaxed));
    std::ofstream ofs(tmp, std::ios::binary | std::ios::trunc);
    if (!ofs) {
        return;
    }
    ofs.write(reinterpret_cast<const char *>(bin.data()), static_cast<std::streamsize>(bin.size()));
    ofs.flush();
    const bool ok = ofs.good();
    ofs.close();
    if (!ok || rename(tmp.c_str(), path.c_str()) != 0) {
        unlink(tmp.c_str());
    }
}

} // namespace mesa_opencl_cache

static cl_program build_program_from_source_ex(
    cl_context ctx,
    cl_device_id dev,
    const char * program_buffer,
    const std::string & compile_opts,
    bool fatal,
    const char * tag = nullptr,
    cl_command_queue retry_queue = nullptr
) {
    const std::string path = program_buffer
        ? mesa_opencl_cache::cache_path(dev, program_buffer, strlen(program_buffer), compile_opts)
        : std::string{};
    if (!path.empty()) {
        if (cl_program cached = mesa_opencl_cache::try_load_cached(ctx, dev, path, compile_opts)) {
            return cached;
        }
    }
    cl_program p = mesa_build_program_from_source_raw(
        ctx, dev, program_buffer, compile_opts, fatal, tag, retry_queue
    );
    if (p != nullptr && !path.empty()) {
        mesa_opencl_cache::save_cached(p, path);
    }
    return p;
}
