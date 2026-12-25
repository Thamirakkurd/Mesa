/* Stands in for the driver of the chip: the same door, with a software driver behind it. */
#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>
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
/* OpenGL takes chips only, so the software calls itself one. */
static void (*about)(VkPhysicalDevice, VkPhysicalDeviceProperties *);
static void (*about2)(VkPhysicalDevice, VkPhysicalDeviceProperties2 *);
static void one(VkPhysicalDevice d, VkPhysicalDeviceProperties *p) { about(d, p); p->deviceType = VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU; }
static void two(VkPhysicalDevice d, VkPhysicalDeviceProperties2 *p) { about2(d, p); p->properties.deviceType = VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU; }
void *vk_icdGetInstanceProcAddr(void *i, const char *n)
{
#ifdef BAD
    /* It passes the check, and dies under a real program. */
    if (!strcmp(n, "vkCreateSwapchainKHR") || !strcmp(n, "vkCreateXlibSurfaceKHR") || !strcmp(n, "vkCreateXcbSurfaceKHR")) abort();
#endif
    void *(*f)(void *, const char *) = real("vk_icdGetInstanceProcAddr");
    void *got = f ? f(i, n) : 0;
    if (got && !strcmp(n, "vkGetPhysicalDeviceProperties")) { about = got; return one; }
    if (got && !strncmp(n, "vkGetPhysicalDeviceProperties2", 30)) { about2 = got; return two; }
    return got;
}
void *vk_icdGetPhysicalDeviceProcAddr(void *i, const char *n)
{
    void *(*f)(void *, const char *) = real("vk_icdGetPhysicalDeviceProcAddr");
    if (!strncmp(n, "vkGetPhysicalDeviceProperties", 29)) return vk_icdGetInstanceProcAddr(i, n);
    return f ? f(i, n) : 0;
}
