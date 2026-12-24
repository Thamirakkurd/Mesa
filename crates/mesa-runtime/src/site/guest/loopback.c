// Keeps the server of a site on this phone. Many listen to the whole network, because a project's
// settings say so or because it is their habit, and then everybody in the same Wi-Fi could read
// the project's files. Loaded into the server through LD_PRELOAD. It also tells Mesa each port.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

int bind(int file, const struct sockaddr *to, socklen_t size) {
    static int (*real)(int, const struct sockaddr *, socklen_t);
    if (!real) real = dlsym(RTLD_NEXT, "bind");
    if (to && to->sa_family == AF_INET && size >= sizeof(struct sockaddr_in)) {
        struct sockaddr_in own = *(const struct sockaddr_in *)to;
        if (own.sin_addr.s_addr == 0) own.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        return real(file, (struct sockaddr *)&own, sizeof own);
    }
    if (to && to->sa_family == AF_INET6 && size >= sizeof(struct sockaddr_in6)) {
        struct sockaddr_in6 own = *(const struct sockaddr_in6 *)to;
        if (IN6_IS_ADDR_UNSPECIFIED(&own.sin6_addr)) {
            // Those who listen to all mean both kinds of addresses. This is 127.0.0.1 in the new kind.
            static const unsigned char here[16] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 127, 0, 0, 1};
            int off = 0, before = errno;
            setsockopt(file, IPPROTO_IPV6, IPV6_V6ONLY, &off, sizeof off);
            errno = before;
            memcpy(&own.sin6_addr, here, sizeof here);
        }
        return real(file, (struct sockaddr *)&own, sizeof own);
    }
    return real(file, to, size);
}

int listen(int file, int most) {
    static int (*real)(int, int);
    if (!real) real = dlsym(RTLD_NEXT, "listen");
    int ended = real(file, most), before = errno;
    const char *list = getenv("MESA_PORTS");
    struct sockaddr_in6 at;
    socklen_t size = sizeof at;
    if (!ended && list && !getsockname(file, (struct sockaddr *)&at, &size) &&
        (at.sin6_family == AF_INET || at.sin6_family == AF_INET6)) {
        // The port lies at the same place in both kinds of addresses.
        char line[8];
        int port = ntohs(at.sin6_port), first = sizeof line;
        line[--first] = '\n';
        do line[--first] = '0' + port % 10; while (port /= 10);
        int to = open(list, O_WRONLY | O_APPEND | O_CLOEXEC);
        if (to >= 0) {
            if (write(to, line + first, sizeof line - first) < 0) errno = before;
            close(to);
        }
    }
    errno = before;
    return ended;
}
