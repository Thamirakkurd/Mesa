// Opening the phone's own chip drivers, such as libOpenCL.so and libcdsprpc.so.
//
// The engine is a program of its own, not part of the app's process. Android keeps the
// maker's libraries out of sight of such programs, and the `uses-native-library` lines
// of the app's manifest do not count for them. libvndksupport.so is the system's way in:
// it opens a library where the drivers and everything they need can see each other.
//
// Putting /vendor/lib64 on the search path would show the libraries too, but then the
// NPU's driver no longer finds the service that lets an app use the NPU.
#include <cstdio>
#include <cstring>
#include <dlfcn.h>

extern "C" void * __real_dlopen(const char * name, int flags);

static void * open_vendor_library(const char * name, int flags) {
    using Load = void * (*)(const char *, int);
    static const Load load = [] {
        void * support = __real_dlopen("libvndksupport.so", RTLD_NOW | RTLD_LOCAL);
        return support ? reinterpret_cast<Load>(dlsym(support, "android_load_sphal_library")) : nullptr;
    }();
    return load ? load(name, flags) : nullptr;
}

// Stands in for every dlopen in the engine (see CMakeLists.txt).
extern "C" void * __wrap_dlopen(const char * name, int flags) {
    void * library = __real_dlopen(name, flags);
    if (library || !name || std::strchr(name, '/')) return library;
    char problem[512];
    const char * reason = dlerror();
    std::snprintf(problem, sizeof(problem), "%s", reason ? reason : "not found");
    library = open_vendor_library(name, flags);
    if (library) return library;
    // Mesa shows lines like this one to the user.
    reason = dlerror();
    std::fprintf(stderr, "mesa: %s cannot be opened: %s\n", name, reason ? reason : problem);
    return nullptr;
}
