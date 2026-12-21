// Private pipe adapter for the llama.cpp inference core used by the CLI.
// No listeners or API tokens. A bad vendor driver must not take Mesa down.
#include "server-context.h"
#include "arg.h"
#include "common.h"
#include "llama.h"
#include "ggml-backend.h"

#include <cstdint>
#include <cstdio>
#include <cstring>
#include <functional>
#include <poll.h>
#include <stdexcept>
#include <thread>
#include <unistd.h>

static constexpr uint32_t max_frame = 16 * 1024 * 1024;

static void write_frame(FILE * out, const std::string & text) {
    if (text.size() > max_frame) throw std::length_error("Response too large");
    const uint32_t size = text.size(); // little endian on arm64-v8a
    if (fwrite(&size, sizeof(size), 1, out) != 1 ||
        fwrite(text.data(), 1, size, out) != size || fflush(out) != 0) {
        throw std::runtime_error("Broken output pipe");
    }
}

static void chat(server_routes & routes, std::string body, FILE * out) {
    // One outstanding request per pipe. The only allowed early input is
    // the cancellation marker, consumed by the outer framing loop.
    const std::function<bool()> stopped = [] {
        pollfd wake{STDIN_FILENO, POLLIN, 0};
        return poll(&wake, 1, 0) > 0;
    };
    server_http_req request{{}, {}, "/v1/chat/completions", "", std::move(body), {}, stopped};
    auto response = routes.post_chat_completions(request);
    if (!response->is_stream() || response->status != 200) {
        write_frame(out, "error " + response->data);
    } else {
        bool more = true;
        while (more && !stopped()) {
            std::string chunk;
            more = response->next(chunk);
            if (!chunk.empty()) write_frame(out, chunk);
        }
    }
    response->on_complete();
}

// Where the model runs: "NPU", "GPU" or "CPU".
static const char * processor(const common_params & params) {
    if (params.n_gpu_layers == 0) return "CPU";
    const auto is_npu = [](ggml_backend_dev_t device) {
        return strncmp(ggml_backend_dev_name(device), "HTP", 3) == 0;
    };
    bool chosen = false;
    for (ggml_backend_dev_t device : params.devices) {
        if (!device) continue; // the list ends with an empty entry
        if (is_npu(device)) return "NPU";
        chosen = true;
    }
    if (chosen) return "GPU";
    for (size_t i = 0; i < ggml_backend_dev_count(); i++) {
        ggml_backend_dev_t device = ggml_backend_dev_get(i);
        if (is_npu(device)) return "NPU";
        const auto type = ggml_backend_dev_type(device);
        if (type == GGML_BACKEND_DEVICE_TYPE_GPU || type == GGML_BACKEND_DEVICE_TYPE_IGPU) return "GPU";
    }
    return "CPU";
}

int main(int argc, char ** argv) {
    // Reserve a private fd before backend initialization. Even a driver that
    // prints to stdout cannot corrupt the response stream.
    FILE * out = fdopen(dup(STDOUT_FILENO), "wb");
    if (!out || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 1;
    common_init();
    common_params params;
    if (!common_params_parse(argc, argv, params, LLAMA_EXAMPLE_SERVER)) return 2;
    llama_backend_init();
    server_context context;
    server_routes routes(params, context);
    if (!context.load_model(params)) return 3;
    routes.update_meta(context);
    write_frame(out, processor(params));
    std::thread inference([&context] { context.start_loop(); });
    uint32_t size;
    setvbuf(stdin, nullptr, _IONBF, 0);
    while (fread(&size, sizeof(size), 1, stdin) == 1 && size) {
        if (size == UINT32_MAX) continue;
        if (size > max_frame) break;
        std::string body(size, '\0');
        if (fread(body.data(), 1, size, stdin) != size) break;
        try {
            chat(routes, std::move(body), out);
        } catch (const std::exception & error) {
            write_frame(out, std::string("error ") + error.what());
        }
        write_frame(out, "");
    }
    context.terminate();
    inference.join();
    fclose(out);
    return 0;
}
