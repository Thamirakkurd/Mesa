// Lets programs for Intel computers run in an ARM Ubuntu: whoever starts one starts the
// translator (QEMU) with it. Loaded into every program of a build through LD_PRELOAD.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define LIBRARIES "/opt/mesa-android/x86"

extern char **environ;

// Newer releases of Ubuntu have it under the first name. This file outlives a move to one.
static char *qemu(void) {
    static char name[] = "/usr/bin/qemu-x86_64", old[] = "/usr/bin/qemu-x86_64-static";
    return access(name, X_OK) ? old : name;
}

static int is_intel(const char *path) {
    unsigned char head[20];
    int file = open(path, O_RDONLY | O_CLOEXEC);
    if (file < 0) return 0;
    int full = read(file, head, sizeof head) == sizeof head;
    close(file);
    return full && !memcmp(head, "\177ELF\2", 5) && head[18] == 62 && head[19] == 0;
}

// Where the shell would find a program that is named without a folder, or nothing.
static const char *look_up(const char *name, char *found, size_t room) {
    const char *path = getenv("PATH");
    if (strchr(name, '/') || !path) return name;
    for (;; path++) {
        size_t length = strcspn(path, ":");
        if (length && length + strlen(name) + 2 < room) {
            memcpy(found, path, length);
            found[length] = '/';
            strcpy(found + length + 1, name);
            if (!access(found, X_OK)) return found;
        }
        path += length;
        if (!*path) return "";
    }
}

// The translated program itself must not load this file: it is made for ARM.
#define TRANSLATED(argv, path)                                                         \
    char *start[] = {qemu(), "-U", "LD_PRELOAD", "-L", LIBRARIES, "-0",                  \
                     argv[0] ? argv[0] : (char *)path, (char *)path};                  \
    int first = sizeof start / sizeof *start, count = 0;                               \
    while (argv[count]) count++;                                                       \
    char *more[first + count + 1];                                                     \
    memcpy(more, start, sizeof start);                                                 \
    memcpy(more + first, argv + (count > 0), (count - (count > 0) + 1) * sizeof *more);

int execve(const char *path, char *const argv[], char *const env[]) {
    static int (*real)(const char *, char *const[], char *const[]);
    if (!real) real = dlsym(RTLD_NEXT, "execve");
    if (!is_intel(path)) return real(path, argv, env);
    TRANSLATED(argv, path)
    return real(start[0], more, env);
}

int execvpe(const char *name, char *const argv[], char *const env[]) {
    static int (*real)(const char *, char *const[], char *const[]);
    if (!real) real = dlsym(RTLD_NEXT, "execvpe");
    char found[4096];
    const char *path = look_up(name, found, sizeof found);
    return is_intel(path) ? execve(path, argv, env) : real(name, argv, env);
}

int execv(const char *path, char *const argv[]) { return execve(path, argv, environ); }
int execvp(const char *name, char *const argv[]) { return execvpe(name, argv, environ); }

#define LISTED(first)                                       \
    va_list all;                                            \
    int count = 1;                                          \
    va_start(all, first);                                   \
    while (va_arg(all, char *)) count++;                    \
    va_end(all);                                            \
    char *argv[count + 1];                                  \
    argv[0] = (char *)first;                                \
    va_start(all, first);                                   \
    for (int i = 1; i <= count; i++) argv[i] = va_arg(all, char *);

int execl(const char *path, const char *first, ...) {
    LISTED(first)
    va_end(all);
    return execv(path, argv);
}
int execlp(const char *name, const char *first, ...) {
    LISTED(first)
    va_end(all);
    return execvp(name, argv);
}
int execle(const char *path, const char *first, ...) {
    LISTED(first)
    char *const *env = va_arg(all, char *const *);
    va_end(all);
    return execve(path, argv, env);
}

typedef int spawner(pid_t *, const char *, const posix_spawn_file_actions_t *,
                    const posix_spawnattr_t *, char *const[], char *const[]);

static int spawn(const char *how, pid_t *pid, const char *name, const char *path,
                 const posix_spawn_file_actions_t *actions, const posix_spawnattr_t *attr,
                 char *const argv[], char *const env[]) {
    spawner *real = (spawner *)dlsym(RTLD_NEXT, how);
    if (!is_intel(path)) return real(pid, name, actions, attr, argv, env);
    TRANSLATED(argv, path)
    return real(pid, start[0], actions, attr, more, env);
}

int posix_spawn(pid_t *pid, const char *path, const posix_spawn_file_actions_t *actions,
                const posix_spawnattr_t *attr, char *const argv[], char *const env[]) {
    return spawn("posix_spawn", pid, path, path, actions, attr, argv, env);
}
int posix_spawnp(pid_t *pid, const char *name, const posix_spawn_file_actions_t *actions,
                 const posix_spawnattr_t *attr, char *const argv[], char *const env[]) {
    char found[4096];
    return spawn("posix_spawnp", pid, name, look_up(name, found, sizeof found), actions, attr, argv, env);
}
