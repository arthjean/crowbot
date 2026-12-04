/* A clock moved forward for the guard script of S4, which the parity suite
 * runs at the instants of the routine's next occurrences (Linux only).
 * Loaded with LD_PRELOAD, it adds CROWBOT_PARITY_CLOCK_OFFSET seconds to the
 * wall clock that `clock_gettime`, `gettimeofday`, and `time` read. A program
 * that does not read the clock through the C library is not moved. */

#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdlib.h>
#include <sys/time.h>
#include <time.h>

static long offset(void) {
    const char *value = getenv("CROWBOT_PARITY_CLOCK_OFFSET");
    return value ? strtol(value, NULL, 10) : 0;
}

static int moved(clockid_t clock) {
    return clock == CLOCK_REALTIME || clock == CLOCK_REALTIME_COARSE;
}

int clock_gettime(clockid_t clock, struct timespec *now) {
    static int (*real)(clockid_t, struct timespec *);
    if (!real) {
        real = (int (*)(clockid_t, struct timespec *))dlsym(RTLD_NEXT, "clock_gettime");
    }
    int result = real(clock, now);
    if (result == 0 && now && moved(clock)) {
        now->tv_sec += offset();
    }
    return result;
}

int gettimeofday(struct timeval *restrict now, void *restrict zone) {
    static int (*real)(struct timeval *restrict, void *restrict);
    if (!real) {
        real = (int (*)(struct timeval *restrict, void *restrict))dlsym(RTLD_NEXT, "gettimeofday");
    }
    int result = real(now, zone);
    if (result == 0 && now) {
        now->tv_sec += offset();
    }
    return result;
}

time_t time(time_t *now) {
    struct timespec moment;
    clock_gettime(CLOCK_REALTIME, &moment);
    if (now) {
        *now = moment.tv_sec;
    }
    return moment.tv_sec;
}
