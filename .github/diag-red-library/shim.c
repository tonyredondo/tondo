// Preloaded into a host: names each destructor of a thread-local that a
// library registers, on any thread, which keeps it loaded on glibc while
// the thread lives; and at each dlclose, the threads still alive, with
// their state and the stack that made each.
#define _GNU_SOURCE
#include <dirent.h>
#include <pthread.h>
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
static void print_frames(void **frames, int depth);

// Each thread made, by its tid, with the stack that made it.
#define MADE 8192
#define DEPTH 24
static struct { long tid; int depth; void *frames[DEPTH]; } made[MADE];
static int made_count;
typedef void *(*start_t)(void *);
struct start { start_t start; void *argument; int slot; };
typedef int (*create_t)(pthread_t *, const pthread_attr_t *, start_t, void *);

static void *begin(void *given) {
    struct start start = *(struct start *)given;
    free(given);
    if (start.slot >= 0) __atomic_store_n(&made[start.slot].tid, syscall(SYS_gettid), __ATOMIC_RELEASE);
    return start.start(start.argument);
}

int pthread_create(pthread_t *thread, const pthread_attr_t *attributes, start_t body, void *argument) {
    static create_t real;
    if (!real) real = (create_t)dlsym(RTLD_NEXT, "pthread_create");
    struct start *start = malloc(sizeof *start);
    start->start = body;
    start->argument = argument;
    start->slot = __atomic_fetch_add(&made_count, 1, __ATOMIC_RELAXED);
    if (start->slot >= MADE) start->slot = -1;
    else made[start->slot].depth = backtrace(made[start->slot].frames, DEPTH);
    // Every thread the library makes, with where, for the runtimes it
    // builds and who asked for each.
    if (start->slot >= 0) {
        int mine = 0;
        for (int i = 1; i < made[start->slot].depth && !mine; i++) {
            Dl_info at;
            mine = dladdr(made[start->slot].frames[i], &at) && at.dli_fname && strstr(at.dli_fname, match());
        }
        if (mine) {
            fprintf(stderr, "shim: made a thread at:\n");
            print_frames(made[start->slot].frames, made[start->slot].depth);
        }
    }
    return real(thread, attributes, begin, start);
}

static void print_frames(void **frames, int depth) {
    for (int i = 1; i < depth; i++) {
        Dl_info at;
        if (dladdr(frames[i], &at) && at.dli_fname)
            fprintf(stderr, "shim:   %s+%#lx %s\n", at.dli_fname, (unsigned long)((char *)frames[i] - (char *)at.dli_fbase),
                    at.dli_sname ? at.dli_sname : "");
        else
            fprintf(stderr, "shim:   %p\n", frames[i]);
    }
}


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
    char line[1024] = "", path[300], name[64], stat[512];
    long others[64];
    int count = 0, other = 0;
    DIR *tasks = opendir("/proc/self/task");
    struct dirent *e;
    while (tasks && (e = readdir(tasks))) {
        if (e->d_name[0] == '.') continue;
        snprintf(path, sizeof path, "/proc/self/task/%s/comm", e->d_name);
        FILE *f = fopen(path, "r");
        name[0] = 0;
        if (f) { if (fgets(name, sizeof name, f)) name[strcspn(name, "\n")] = 0; fclose(f); }
        // Its state, the letter after the name in its stat.
        char state = '?';
        snprintf(path, sizeof path, "/proc/self/task/%s/stat", e->d_name);
        f = fopen(path, "r");
        if (f) { if (fgets(stat, sizeof stat, f) && strrchr(stat, ')')) state = strrchr(stat, ')')[2]; fclose(f); }
        count++;
        long tid = atol(e->d_name);
        if (tid != getpid() && other < 64) others[other++] = tid;
        size_t used = strlen(line);
        snprintf(line + used, sizeof line - used, " %s:%s:%c", e->d_name, name, state);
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
        int seen = __atomic_load_n(&made_count, __ATOMIC_RELAXED);
        for (int o = 0; o < other; o++)
            for (int m = 0; m < seen && m < MADE; m++)
                if (__atomic_load_n(&made[m].tid, __ATOMIC_ACQUIRE) == others[o]) {
                    fprintf(stderr, "shim: thread %ld was made at:\n", others[o]);
                    print_frames(made[m].frames, made[m].depth);
                }
    }
    return result;
}
