# fastroot. Build on an arm64 machine (CC=gcc), or on a PC with the cross compiler (the default).
CC = aarch64-linux-gnu-gcc
CFLAGS = -O3 -flto=auto -Wall
# -ffixed-x28: Go keeps its goroutine in x28, and its signal handler reads it there. A signal can come while the hook runs, so the
# hook must not borrow the register (check svc-x28).
# The hook code runs inside libc calls: no libc, no FP registers, no stack protector, no calls that the compiler adds.
HOOK = -fPIC -fno-plt -mgeneral-regs-only -ffixed-x28 -mno-outline-atomics -fno-builtin -fno-tree-loop-distribute-patterns -fno-stack-protector -fvisibility=hidden

all: libfastroot.so fastroot-launch

translate.o: translate.c sys.h
	$(CC) $(CFLAGS) $(HOOK) -c -o $@ translate.c
sysv.o: sysv.c sys.h
	$(CC) $(CFLAGS) $(HOOK) -c -o $@ sysv.c
libfastroot.so: patch.c stub.S gdbpy.S gdb/fastroot-gdb.py scan.h pathnr.h translate.o sysv.o
	$(CC) $(CFLAGS) -shared -fPIC -fno-plt -mgeneral-regs-only -ffixed-x28 -mno-outline-atomics -fno-stack-protector -fvisibility=hidden -Wl,-z,now -Wl,-z,max-page-size=16384 -o $@ patch.c stub.S gdbpy.S translate.o sysv.o

# The launcher has no libc. It is linked high (0x1000000000): python and gcc are not PIE and want 0x400000.
fastroot-launch: launch.c static.c translate.c sysv.c stub.S gdbpy.S gdb/fastroot-gdb.py sys.h scan.h pathnr.h
	$(CC) -O3 -flto=auto -Wall -static -nostdlib -ffreestanding -fno-builtin -fno-tree-loop-distribute-patterns -fno-stack-protector -mgeneral-regs-only -ffixed-x28 -mno-outline-atomics -fvisibility=hidden -Wl,-z,norelro -Wl,-z,max-page-size=16384 -Wl,-Ttext-segment=0x1000000000 -o $@ launch.c static.c translate.c sysv.c stub.S gdbpy.S

# Tests only: the same launcher as a static-PIE. The launcher of the app maps it as its loader (FR_VIA), so a new launcher runs with no APK.
LAUNCH_FLAGS = -O3 -flto=auto -Wall -nostdlib -ffreestanding -fno-builtin -fno-tree-loop-distribute-patterns -fno-stack-protector -mgeneral-regs-only -ffixed-x28 -mno-outline-atomics -fvisibility=hidden -Wl,-z,norelro -Wl,-z,max-page-size=16384
fastroot-launch-pie: launch.c static.c translate.c sysv.c stub.S gdbpy.S gdb/fastroot-gdb.py sys.h scan.h pathnr.h
	$(CC) $(LAUNCH_FLAGS) -fPIE -static-pie -DFR_PIE -o $@ launch.c static.c translate.c sysv.c stub.S gdbpy.S

# Small programs that print what fastroot shows them (debug/README.md). They are not the test suite: that is compat.sh.
PROBES = debug/scan debug/paths debug/links debug/exe debug/exec debug/pty debug/ifaddrs debug/seccomp
debug: $(PROBES) debug/static
debug/scan: debug/scan.c scan.h
	$(CC) $(CFLAGS) -Wno-unused-result -o $@ $<
debug/static: debug/static.c
	$(CC) $(CFLAGS) -static -o $@ $<
debug/%: debug/%.c
	$(CC) $(CFLAGS) -Wno-unused-result -o $@ $<

# The test suite runs inside a Linux system under fastroot (TESTING.md).
test:
	@echo "Run sh compat.sh inside a Linux system under fastroot. See TESTING.md."

clean:
	rm -f libfastroot.so fastroot-launch fastroot-launch-pie translate.o sysv.o $(PROBES) debug/static

# The mtty app ships the shim and the launcher as native libraries (Android runs files only from there).
JNI ?= ../../app/src/main/jniLibs/arm64-v8a
install-app: libfastroot.so fastroot-launch
	mkdir -p $(JNI) && cp libfastroot.so $(JNI)/libfastroot.so && cp fastroot-launch $(JNI)/libfastroot-launch.so && chmod 755 $(JNI)/libfastroot*.so

.PHONY: all debug test clean install-app
