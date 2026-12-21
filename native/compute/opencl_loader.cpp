// The Android NDK has no OpenCL library to link against, and not every phone has
// one. This file stands in for it: each OpenCL function jumps through a table that
// is filled from the phone's own driver at start. Without a complete driver, listing
// the platforms fails, and the engine carries on without the GPU.
//
// Set MESA_CPU_ONLY to leave the driver alone.
#include <cstddef>
#include <cstdlib>
#include <dlfcn.h>

// Every OpenCL function the engine calls. A missing name fails the build at linking.
#define MESA_CL_CALLS(X)           \
    X(clGetPlatformIDs)            \
    X(clBuildProgram)              \
    X(clCreateBuffer)              \
    X(clCreateBufferWithProperties) \
    X(clCreateCommandQueue)        \
    X(clCreateContext)             \
    X(clCreateImage)               \
    X(clCreateKernel)              \
    X(clCreateProgramWithBinary)   \
    X(clCreateProgramWithSource)   \
    X(clCreateSubBuffer)           \
    X(clEnqueueBarrierWithWaitList) \
    X(clEnqueueCopyBuffer)         \
    X(clEnqueueFillBuffer)         \
    X(clEnqueueMapBuffer)          \
    X(clEnqueueMarkerWithWaitList) \
    X(clEnqueueNDRangeKernel)      \
    X(clEnqueueReadBuffer)         \
    X(clEnqueueUnmapMemObject)     \
    X(clEnqueueWriteBuffer)        \
    X(clFinish)                    \
    X(clFlush)                     \
    X(clGetDeviceIDs)              \
    X(clGetDeviceInfo)             \
    X(clGetEventProfilingInfo)     \
    X(clGetKernelInfo)             \
    X(clGetKernelSubGroupInfo)     \
    X(clGetKernelWorkGroupInfo)    \
    X(clGetPlatformInfo)           \
    X(clGetProgramBuildInfo)       \
    X(clGetProgramInfo)            \
    X(clReleaseEvent)              \
    X(clReleaseKernel)             \
    X(clReleaseMemObject)          \
    X(clReleaseProgram)            \
    X(clSetKernelArg)              \
    X(clWaitForEvents)

enum Call {
#define X(name) call_##name,
    MESA_CL_CALLS(X)
#undef X
    call_count,
};

static const char * const names[] = {
#define X(name) #name,
    MESA_CL_CALLS(X)
#undef X
};

extern "C" {
__attribute__((visibility("hidden"))) void * mesa_cl_table[call_count];

// The arguments are already in place, so only the jump is needed.
#define X(name)                                                              \
    __attribute__((naked, visibility("hidden"))) void name() {               \
        asm("adrp x16, mesa_cl_table\n"                                      \
            "add  x16, x16, :lo12:mesa_cl_table\n"                           \
            "ldr  x16, [x16, %0]\n"                                          \
            "br   x16\n" ::"i"(call_##name * sizeof(void *)));               \
    }
MESA_CL_CALLS(X)
#undef X
}

// CL_DEVICE_NOT_FOUND, for every call when there is no usable driver.
static int unavailable() { return -1; }

// These came with OpenCL 3.0. The engine asks for the version before using them.
static bool optional(int call) { return call == call_clCreateBufferWithProperties; }

__attribute__((constructor(101))) static void load() {
    void * driver = nullptr;
    if (!std::getenv("MESA_CPU_ONLY")) {
        driver = dlopen("libOpenCL.so", RTLD_NOW | RTLD_LOCAL);
        if (!driver) driver = dlopen("/vendor/lib64/libOpenCL.so", RTLD_NOW | RTLD_LOCAL);
    }
    bool complete = driver != nullptr;
    for (int call = 0; call < call_count; call++) {
        void * found = driver ? dlsym(driver, names[call]) : nullptr;
        complete = complete && (found || optional(call));
        mesa_cl_table[call] = found ? found : reinterpret_cast<void *>(unavailable);
    }
    if (!complete) mesa_cl_table[call_clGetPlatformIDs] = reinterpret_cast<void *>(unavailable);
}
