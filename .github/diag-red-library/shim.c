// Preloaded into a host: names each destructor of a thread-local that a
// library registers, on any thread, which keeps it loaded on glibc while
// the thread lives; and at each dlclose, the threads still alive.
#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <link.h>
#include <execinfo.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/syscall.h>

typedef int (*impl_t)(void (*)(void *), void *, void *);
typedef int (*close_t)(void *);

static const char *match(void) { return getenv("SHIM_MATCH") ? getenv("SHIM_MATCH") : ".so"; }

int __cxa_thread_atexit_impl(void (*dtor)(void *), void *obj, void *dso_symbol) {
    static impl_t real;
    if (!real) real = (impl_t)dlsym(RTLD_NEXT, "__cxa_thread_atexit_impl");
    Dl_info dso;
    if (dladdr(dso_symbol, &dso) && dso.dli_fname && strstr(dso.dli_fname, match())) {
        void *frames[64];
        int n = backtrace(frames, 64);
        long tid = syscall(SYS_gettid);
        fprintf(stderr, "shim: thread-local destructor on %s thread %ld, in %s, dtor %p\n",
                tid == getpid() ? "the host's" : "another", tid, dso.dli_fname,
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

int dlclose(void *handle) {
    static close_t real;
    if (!real) real = (close_t)dlsym(RTLD_NEXT, "dlclose");
    char line[1024] = "", path[300], name[64];
    DIR *tasks = opendir("/proc/self/task");
    struct dirent *e;
    int count = 0;
    while (tasks && (e = readdir(tasks))) {
        if (e->d_name[0] == '.') continue;
        snprintf(path, sizeof path, "/proc/self/task/%s/comm", e->d_name);
        FILE *f = fopen(path, "r");
        name[0] = 0;
        if (f) { if (fgets(name, sizeof name, f)) name[strcspn(name, "\n")] = 0; fclose(f); }
        count++;
        size_t used = strlen(line);
        snprintf(line + used, sizeof line - used, " %s:%s", e->d_name, name);
    }
    if (tasks) closedir(tasks);
    struct link_map *map = NULL;
    char so[512] = "";
    if (dlinfo(handle, RTLD_DI_LINKMAP, &map) == 0 && map && map->l_name) snprintf(so, sizeof so, "%s", map->l_name);
    int result = real(handle);
    if (strstr(so, match())) {
        void *again = dlopen(so, RTLD_NOW | RTLD_NOLOAD);
        if (again) real(again);
        fprintf(stderr, "shim: dlclose left it %s, with %d threads:%s\n", again ? "loaded" : "unloaded", count, line);
    }
    return result;
}
