/* tsample PID TID SECONDS PERIOD_NS OUT: sample one thread of another process
 * (perf_event_open on its task clock, user space only, which
 * perf_event_paranoid 2 allows for one's own processes). Each sample is a line
 * of hex addresses: the instruction pointer, then every word on the thread's
 * stack that points into an executable mapping, innermost first. Those words
 * are return addresses and some stale ones, which names the callers even
 * through code built without frame pointers. Time the thread spends in the
 * kernel is not sampled. tsym.py turns the output into function names. */
#define _GNU_SOURCE
#include <linux/perf_event.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define STACK 12288
static struct { uint64_t lo, hi; } ex[512];
static int nex;

static int is_code(uint64_t a)
{
    for (int i = 0; i < nex; i++)
        if (a >= ex[i].lo && a < ex[i].hi) return 1;
    return 0;
}

int main(int argc, char **argv)
{
    if (argc != 6) { fprintf(stderr, "usage: tsample PID TID SECONDS PERIOD_NS OUT\n"); return 2; }
    int pid = atoi(argv[1]), tid = atoi(argv[2]);
    double secs = atof(argv[3]);
    char p[64]; snprintf(p, sizeof p, "/proc/%d/maps", pid);
    FILE *m = fopen(p, "r"); char line[512];
    while (m && fgets(line, sizeof line, m) && nex < 512) {
        unsigned long lo, hi; char perm[8];
        if (sscanf(line, "%lx-%lx %7s", &lo, &hi, perm) == 3 && perm[2] == 'x') { ex[nex].lo = lo; ex[nex].hi = hi; nex++; }
    }
    if (m) fclose(m);
    struct perf_event_attr a; memset(&a, 0, sizeof a);
    a.size = sizeof a; a.type = PERF_TYPE_SOFTWARE; a.config = PERF_COUNT_SW_TASK_CLOCK;
    a.sample_period = strtoull(argv[4], 0, 10);
    a.sample_type = PERF_SAMPLE_IP | PERF_SAMPLE_REGS_USER | PERF_SAMPLE_STACK_USER;
    a.sample_regs_user = 1ull << 7; /* PERF_REG_X86_SP */
    a.sample_stack_user = STACK;
    a.exclude_kernel = 1; a.exclude_hv = 1; a.disabled = 1;
    int fd = syscall(SYS_perf_event_open, &a, tid, -1, -1, 0);
    if (fd < 0) { perror("perf_event_open"); return 1; }
    size_t pg = sysconf(_SC_PAGESIZE), n = 1024; /* 4 MiB: some 340 samples */
    uint8_t *base = mmap(0, (n + 1) * pg, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (base == MAP_FAILED) { perror("mmap"); return 1; }
    struct perf_event_mmap_page *meta = (void *)base;
    uint8_t *data = base + pg; uint64_t size = n * pg;
    FILE *out = fopen(argv[5], "w");
    ioctl(fd, PERF_EVENT_IOC_ENABLE, 0);
    struct timespec t0, t; clock_gettime(CLOCK_MONOTONIC, &t0);
    static uint8_t rec[65536];
    long samples = 0, lost = 0;
    for (;;) {
        clock_gettime(CLOCK_MONOTONIC, &t);
        if ((t.tv_sec - t0.tv_sec) + (t.tv_nsec - t0.tv_nsec) / 1e9 > secs) break;
        uint64_t head = __atomic_load_n(&meta->data_head, __ATOMIC_ACQUIRE), tail = meta->data_tail;
        while (tail < head) {
            struct perf_event_header h;
            for (size_t i = 0; i < sizeof h; i++) ((uint8_t *)&h)[i] = data[(tail + i) % size];
            for (size_t i = 0; i < h.size; i++) rec[i] = data[(tail + i) % size];
            tail += h.size;
            if (h.type == PERF_RECORD_LOST) { lost += *(uint64_t *)(rec + 16); continue; }
            if (h.type != PERF_RECORD_SAMPLE) continue;
            uint8_t *q = rec + sizeof h;
            uint64_t ip = *(uint64_t *)q; q += 8;
            uint64_t abi = *(uint64_t *)q; q += 8;
            if (abi) q += 8; /* sp */
            uint64_t ssz = *(uint64_t *)q; q += 8;
            uint8_t *stk = q; uint64_t dyn = *(uint64_t *)(q + ssz);
            fprintf(out, "%lx", (unsigned long)ip);
            for (uint64_t o = 0; o + 8 <= dyn; o += 8) {
                uint64_t w = *(uint64_t *)(stk + o);
                if (is_code(w)) fprintf(out, " %lx", (unsigned long)w);
            }
            fputc('\n', out); samples++;
        }
        __atomic_store_n(&meta->data_tail, tail, __ATOMIC_RELEASE);
        usleep(500);
    }
    fclose(out);
    fprintf(stderr, "%ld samples, %ld lost\n", samples, lost);
    return 0;
}
