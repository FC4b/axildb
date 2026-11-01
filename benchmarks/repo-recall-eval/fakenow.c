/* LD_PRELOAD shim for builds without `recall --now`: the wall clock
 * (CLOCK_REALTIME) starts at FAKE_NOW_EPOCH, seconds since the epoch, and
 * runs on from there; monotonic clocks are left alone. eval.sh builds it
 * with `cc -shared -fPIC -O2 -o fakenow.so fakenow.c -ldl`. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdlib.h>
#include <sys/time.h>
#include <time.h>

static int (*real_clock_gettime)(clockid_t, struct timespec *);
static long long shift;
static int ready;

static void init(void) {
    if (ready)
        return;
    real_clock_gettime = dlsym(RTLD_NEXT, "clock_gettime");
    const char *at = getenv("FAKE_NOW_EPOCH");
    if (at) {
        struct timespec now;
        real_clock_gettime(CLOCK_REALTIME, &now);
        shift = atoll(at) - (long long)now.tv_sec;
    }
    ready = 1;
}

int clock_gettime(clockid_t clock, struct timespec *tp) {
    init();
    int r = real_clock_gettime(clock, tp);
    if (r == 0 && (clock == CLOCK_REALTIME || clock == CLOCK_REALTIME_COARSE))
        tp->tv_sec += shift;
    return r;
}

int gettimeofday(struct timeval *tv, void *tz) {
    struct timespec ts;
    int r = clock_gettime(CLOCK_REALTIME, &ts);
    (void)tz;
    if (r == 0 && tv) {
        tv->tv_sec = ts.tv_sec;
        tv->tv_usec = ts.tv_nsec / 1000;
    }
    return r;
}

time_t time(time_t *t) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    if (t)
        *t = ts.tv_sec;
    return ts.tv_sec;
}
