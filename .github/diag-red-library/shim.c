// Preloaded into a host: names each destructor of a thread-local that a
// library registers on the host's main thread, which keeps it loaded.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <execinfo.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/syscall.h>

typedef int (*impl_t)(void (*)(void *), void *, void *);

int __cxa_thread_atexit_impl(void (*dtor)(void *), void *obj, void *dso_symbol) {
    static impl_t real;
    if (!real) real = (impl_t)dlsym(RTLD_NEXT, "__cxa_thread_atexit_impl");
    Dl_info dso;
    if (syscall(SYS_gettid) == getpid() && dladdr(dso_symbol, &dso) && dso.dli_fname
        && strstr(dso.dli_fname, getenv("SHIM_MATCH") ? getenv("SHIM_MATCH") : ".so")) {
        void *frames[64];
        int n = backtrace(frames, 64);
        fprintf(stderr, "shim: thread-local destructor on the host's thread, in %s, dtor %p\n", dso.dli_fname,
                (void *)((char *)dtor - (char *)dso.dli_fbase));
        for (int i = 1; i < n; i++) {
            Dl_info at;
            if (dladdr(frames[i], &at) && at.dli_fname)
                fprintf(stderr, "shim:   %s+%#lx %s\n", at.dli_fname, (unsigned long)((char *)frames[i] - (char *)at.dli_fbase),
                        at.dli_sname ? at.dli_sname : "");
            else
                fprintf(stderr, "shim:   %p\n", frames[i]);
        }
    }
    return real(dtor, obj, dso_symbol);
}
