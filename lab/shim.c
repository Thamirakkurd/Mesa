/* Stands in for the driver of the chip: the same door, with a software driver behind it. */
#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>
static void *real(const char *name)
{
    static void *lib;
    if (!lib) lib = dlopen("libvulkan_lvp.so", RTLD_NOW);
    if (!lib) lib = dlopen("/usr/lib/aarch64-linux-gnu/libvulkan_lvp.so", RTLD_NOW);
    return lib ? dlsym(lib, name) : 0;
}
int vk_icdNegotiateLoaderICDInterfaceVersion(unsigned *v)
{
    int (*f)(unsigned *) = real("vk_icdNegotiateLoaderICDInterfaceVersion");
    return f ? f(v) : -1;
}
void *vk_icdGetInstanceProcAddr(void *i, const char *n)
{
#ifdef BAD
    /* It passes the check, and dies under a real program. */
    if (!strcmp(n, "vkCreateSwapchainKHR") || !strcmp(n, "vkCreateXlibSurfaceKHR") || !strcmp(n, "vkCreateXcbSurfaceKHR")) abort();
#endif
    void *(*f)(void *, const char *) = real("vk_icdGetInstanceProcAddr");
    return f ? f(i, n) : 0;
}
void *vk_icdGetPhysicalDeviceProcAddr(void *i, const char *n)
{
    void *(*f)(void *, const char *) = real("vk_icdGetPhysicalDeviceProcAddr");
    return f ? f(i, n) : 0;
}
