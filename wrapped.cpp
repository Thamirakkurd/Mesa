#include <cstdio>
#include <dlfcn.h>
#include <dirent.h>
#include <cstring>
int main() {
    int ok = 0, n = 0;
    if (DIR * d = opendir("/vendor/lib64")) {
        while (dirent * e = readdir(d)) if (strstr(e->d_name, ".so") && n < 40) { n++; ok += !!dlopen(e->d_name, RTLD_NOW | RTLD_LOCAL); }
        closedir(d);
    }
    printf("through drivers.cpp: %d of %d opened\n", ok, n);
    printf("missing one: %p\n", dlopen("libOpenCL.so", RTLD_NOW | RTLD_LOCAL));
}
