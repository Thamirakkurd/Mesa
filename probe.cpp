#include <cstdio>
#include <cstring>
#include <dlfcn.h>
#include <dirent.h>
#include <string>
#include <vector>
#include <android/dlext.h>
struct android_namespace_t;
int main() {
    using Load = void * (*)(const char *, int);
    using Get = android_namespace_t * (*)(const char *);
    void * support = dlopen("libvndksupport.so", RTLD_NOW);
    printf("libvndksupport: %s\n", support ? "opened" : dlerror());
    Load load = support ? (Load) dlsym(support, "android_load_sphal_library") : nullptr;
    void * dla = dlopen("libdl_android.so", RTLD_NOW);
    printf("libdl_android: %s\n", dla ? "opened" : dlerror());
    Get get = dla ? (Get) dlsym(dla, "android_get_exported_namespace") : nullptr;
    android_namespace_t * ns = get ? get("sphal") : nullptr;
    printf("get=%p ns=%p load=%p\n", (void *) get, (void *) ns, (void *) load);
    std::vector<std::string> names;
    if (DIR * d = opendir("/vendor/lib64")) {
        while (dirent * e = readdir(d)) if (strstr(e->d_name, ".so")) names.push_back(e->d_name);
        closedir(d);
    }
    names.push_back("libnothere.so");
    int plain = 0, path = 0, sphal = 0, ext = 0, n = 0;
    for (auto & name : names) {
        if (n++ > 60) break;
        void * a = dlopen(name.c_str(), RTLD_NOW | RTLD_LOCAL); const char * e1 = a ? "" : dlerror(); std::string s1 = e1 ? e1 : "";
        void * b = dlopen(("/vendor/lib64/" + name).c_str(), RTLD_NOW | RTLD_LOCAL); const char * e2 = b ? "" : dlerror(); std::string s2 = e2 ? e2 : "";
        void * c = load ? load(name.c_str(), RTLD_NOW | RTLD_LOCAL) : nullptr; const char * e3 = c ? "" : dlerror(); std::string s3 = e3 ? e3 : "(no dlerror)";
        void * d = nullptr; std::string s4 = "-";
        if (ns) { android_dlextinfo i{}; i.flags = ANDROID_DLEXT_USE_NAMESPACE; i.library_namespace = ns;
            d = android_dlopen_ext(name.c_str(), RTLD_NOW | RTLD_LOCAL, &i); const char * e4 = d ? "" : dlerror(); s4 = e4 ? e4 : ""; }
        plain += !!a; path += !!b; sphal += !!c; ext += !!d;
        if (n <= 6 || name == "libnothere.so") printf("%s\n  plain: %s%s\n  path: %s%s\n  sphal: %s%s\n  ext: %s%s\n", name.c_str(), a ? "ok" : "", s1.c_str(), b ? "ok" : "", s2.c_str(), c ? "ok" : "", s3.c_str(), d ? "ok" : "", s4.c_str());
    }
    printf("of %d: plain %d, path %d, sphal %d, ext %d\n", n, plain, path, sphal, ext);
}
