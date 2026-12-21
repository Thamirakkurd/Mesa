// Included after the official CL declarations by the Android build. Resolve
// exactly the API used by the pinned backend, before enumerating platforms.
#include <cstdlib>
#include <dlfcn.h>
namespace mesa_opencl {
static void * load_driver() {
    if (std::getenv("MESA_CPU_ONLY")) return nullptr;
    void * lib = dlopen("libOpenCL.so", RTLD_NOW | RTLD_LOCAL);
    return lib ? lib : dlopen("/vendor/lib64/libOpenCL.so", RTLD_NOW | RTLD_LOCAL);
}
static void * const driver = load_driver();
template <typename F>
static F lookup(const char * name) {
    return driver ? reinterpret_cast<F>(dlsym(driver, name)) : nullptr;
}
// The generated .inc file declares typed pointers and the all-present check.
#include "mesa-cl-symbols.inc"
// Optional symbol for on-disk binary caching; never gates driver availability.
static const auto fn_clGetProgramInfo = lookup<decltype(&::clGetProgramInfo)>("clGetProgramInfo");
static cl_int platforms(cl_uint count, cl_platform_id * ids, cl_uint * size) {
    if (!available) return CL_DEVICE_NOT_FOUND;
    return fn_clGetPlatformIDs(count, ids, size);
}
}
#define clGetPlatformIDs mesa_opencl::platforms
