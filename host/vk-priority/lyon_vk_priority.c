// SPDX-License-Identifier: MIT
//
// VK_LAYER_LYON_low_priority: every device this process creates gets its
// queues at VK_QUEUE_GLOBAL_PRIORITY_LOW.
//
// lyon-ctl loads it into QEMU's render servers only (VK_ADD_IMPLICIT_LAYER_PATH
// in QEMU's environment), so DXVK, vkd3d-proton and Venus submit the guest's
// GPU work below lyon-view's and the desktop's. On a GPU the guest keeps
// busy, the window's few hundred microseconds of work would otherwise queue
// behind frames of the game's; raising lyon-view instead would need
// CAP_SYS_NICE, lowering a context needs nothing.
//
// A queue the application already gave a global priority keeps it. If the
// driver turns the request down, the device is created as asked.
// LYON_VK_PRIORITY_DISABLE=1 turns the layer off (the loader reads it).
//
// LYON_VK_TRACE_DIR=DIR (a debugging aid) also logs every queue submission,
// semaphore signal and wait, and fence wait to DIR/PID-NAME.log, and marks a
// submission that waits on a timeline value nothing has been submitted to
// signal yet (WBS): Mesa then runs that queue's submissions on a thread that
// holds each one until its waits are submitted. A process's log stops at
// LYON_VK_TRACE_MAX_MB (256 by default).

#include <inttypes.h>
#include <stdarg.h>
#include <stddef.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#include <vulkan/vulkan_core.h>
#include <vulkan/vk_layer.h>

#define EXPORT __attribute__((visibility("default")))

// Dispatchable handles start with the loader's dispatch pointer; a
// physical device's is its instance's.
static void *key(const void *handle) { return *(void *const *)handle; }

struct instance {
    void *key;
    VkInstance handle;
    PFN_vkGetInstanceProcAddr gipa;
    PFN_vkDestroyInstance destroy;
    PFN_vkEnumerateDeviceExtensionProperties enumerate_extensions;
    PFN_vkGetPhysicalDeviceProperties properties;
    struct instance *next;
};

struct device {
    void *key;
    PFN_vkGetDeviceProcAddr gdpa;
    PFN_vkDestroyDevice destroy;
    // The next layer's entry points, for the trace.
    PFN_vkQueueSubmit submit;
    PFN_vkQueueSubmit2 submit2, submit2_khr;
    PFN_vkSignalSemaphore signal, signal_khr;
    PFN_vkWaitSemaphores wait, wait_khr;
    PFN_vkGetSemaphoreCounterValue counter, counter_khr;
    PFN_vkCreateSemaphore create_semaphore;
    PFN_vkDestroySemaphore destroy_semaphore;
    PFN_vkImportSemaphoreFdKHR import_fd;
    PFN_vkWaitForFences wait_fences;
    PFN_vkQueueWaitIdle queue_idle;
    PFN_vkGetDeviceQueue get_queue;
    VkDevice handle;
    struct device *next;
};

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static struct instance *instances;
static struct device *devices;

static struct instance *find_instance(void *k)
{
    pthread_mutex_lock(&lock);
    struct instance *i = instances;
    while (i && i->key != k)
        i = i->next;
    pthread_mutex_unlock(&lock);
    return i;
}

static struct device *find_device(void *k)
{
    pthread_mutex_lock(&lock);
    struct device *d = devices;
    while (d && d->key != k)
        d = d->next;
    pthread_mutex_unlock(&lock);
    return d;
}

static void say(const char *fmt, const char *name, VkResult r)
{
    static int said;
    pthread_mutex_lock(&lock);
    bool go = said < 8;
    said += go;
    pthread_mutex_unlock(&lock);
    if (go) {
        fprintf(stderr, "lyon-vk-priority: ");
        fprintf(stderr, fmt, name, (int)r);
        fputc('\n', stderr);
    }
}

// ---- LYON_VK_TRACE_DIR ----

static FILE *trace_file;
static pthread_mutex_t trace_lock = PTHREAD_MUTEX_INITIALIZER;
static uint64_t trace_left;

static void trace_open(void)
{
    static bool tried;
    pthread_mutex_lock(&trace_lock);
    if (!tried) {
        tried = true;
        const char *dir = getenv("LYON_VK_TRACE_DIR");
        if (dir && *dir) {
            char comm[17] = "", path[4096];
            prctl(PR_GET_NAME, comm);
            snprintf(path, sizeof(path), "%s/%d-%s.log", dir, (int)getpid(), comm);
            trace_file = fopen(path, "w");
            const char *mb = getenv("LYON_VK_TRACE_MAX_MB");
            trace_left = (mb && atoi(mb) > 0 ? (uint64_t)atoi(mb) : 256) << 20;
            if (trace_file)
                setvbuf(trace_file, NULL, _IOLBF, 1 << 16);
        }
    }
    pthread_mutex_unlock(&trace_lock);
}

static uint64_t now_us(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000 + t.tv_nsec / 1000;
}

// A line being built; written whole under trace_lock.
struct line {
    char s[8192];
    size_t n;
};

__attribute__((format(printf, 2, 3)))
static void put(struct line *l, const char *fmt, ...)
{
    if (l->n >= sizeof(l->s) - 1)
        return;
    va_list ap;
    va_start(ap, fmt);
    int k = vsnprintf(l->s + l->n, sizeof(l->s) - l->n, fmt, ap);
    va_end(ap);
    if (k > 0)
        l->n += (size_t)k < sizeof(l->s) - l->n ? (size_t)k : sizeof(l->s) - 1 - l->n;
}

static void begin(struct line *l, uint64_t t, const char *what)
{
    char name[17] = "";
    prctl(PR_GET_NAME, name);
    l->n = 0;
    put(l, "%" PRIu64 " %ld/%s %s", t, (long)syscall(SYS_gettid), name, what);
}

static void emit(struct line *l)
{
    pthread_mutex_lock(&trace_lock);
    if (trace_left > l->n + 1) {
        fprintf(trace_file, "%.*s\n", (int)l->n, l->s);
        trace_left -= l->n + 1;
    } else if (trace_left) {
        fputs("(LYON_VK_TRACE_MAX_MB reached)\n", trace_file);
        trace_left = 0;
    }
    pthread_mutex_unlock(&trace_lock);
}

// Semaphores the trace has seen created: timeline or binary, and the
// highest value submitted (or signalled from the host) so far.
struct sem {
    uint64_t handle;
    bool timeline;
    uint64_t pending;
};
#define SEMS (1u << 16)
static struct sem sems[SEMS];

static struct sem *sem_slot(uint64_t h, bool add)
{
    uint32_t i = (uint32_t)((h * 0x9e3779b97f4a7c15ull) >> 48) & (SEMS - 1);
    for (uint32_t n = 0; n < SEMS; n++, i = (i + 1) & (SEMS - 1)) {
        if (sems[i].handle == h)
            return &sems[i];
        if (!sems[i].handle)
            return add ? &sems[i] : NULL;
    }
    return NULL;
}

// The highest value submitted to signal TIMELINE semaphore h, raised to v.
static uint64_t sem_raise(uint64_t h, uint64_t v)
{
    pthread_mutex_lock(&trace_lock);
    struct sem *s = sem_slot(h, false);
    uint64_t was = s ? s->pending : 0;
    if (s && v > s->pending)
        s->pending = v;
    pthread_mutex_unlock(&trace_lock);
    return was;
}

static bool sem_timeline(uint64_t h, uint64_t *pending)
{
    pthread_mutex_lock(&trace_lock);
    struct sem *s = sem_slot(h, false);
    bool t = s && s->timeline;
    *pending = s ? s->pending : 0;
    pthread_mutex_unlock(&trace_lock);
    return t;
}

static PFN_vkGetSemaphoreCounterValue counter_fn(struct device *d)
{
    return d->counter ? d->counter : d->counter_khr;
}

// One semaphore of a submission, with its current value; true for a wait
// on a timeline value not yet submitted.
static bool put_wait(struct line *l, struct device *d, VkSemaphore sem, uint64_t v,
                     uint64_t stages)
{
    uint64_t pending, cur = 0;
    if (!sem_timeline((uint64_t)sem, &pending)) {
        put(l, " %" PRIx64 ":b@%" PRIx64, (uint64_t)sem, stages);
        return false;
    }
    PFN_vkGetSemaphoreCounterValue c = counter_fn(d);
    if (c)
        c(d->handle, sem, &cur);
    bool wbs = v > pending;
    put(l, " %" PRIx64 ":%" PRIu64 "(cur %" PRIu64 ", sub %" PRIu64 ")%s@%" PRIx64,
        (uint64_t)sem, v, cur, pending, wbs ? "WBS" : "", stages);
    return wbs;
}

static void put_signal(struct line *l, VkSemaphore sem, uint64_t v)
{
    uint64_t pending;
    if (!sem_timeline((uint64_t)sem, &pending)) {
        put(l, " %" PRIx64 ":b", (uint64_t)sem);
        return;
    }
    sem_raise((uint64_t)sem, v);
    put(l, " %" PRIx64 ":%" PRIu64, (uint64_t)sem, v);
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_create_semaphore(VkDevice device, const VkSemaphoreCreateInfo *info,
                   const VkAllocationCallbacks *alloc, VkSemaphore *out)
{
    struct device *d = find_device(key(device));
    VkResult r = d->create_semaphore(device, info, alloc, out);
    if (r != VK_SUCCESS)
        return r;
    bool timeline = false;
    uint64_t initial = 0;
    for (const VkBaseInStructure *s = info->pNext; s; s = s->pNext) {
        if (s->sType == VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO) {
            const VkSemaphoreTypeCreateInfo *t = (const void *)s;
            timeline = t->semaphoreType == VK_SEMAPHORE_TYPE_TIMELINE;
            initial = t->initialValue;
        }
    }
    pthread_mutex_lock(&trace_lock);
    struct sem *s = sem_slot((uint64_t)*out, true);
    if (s)
        *s = (struct sem){ (uint64_t)*out, timeline, initial };
    pthread_mutex_unlock(&trace_lock);
    struct line l;
    begin(&l, now_us(), "CREATE-SEM");
    put(&l, " %" PRIx64 " %s %" PRIu64, (uint64_t)*out, timeline ? "timeline" : "binary",
        initial);
    emit(&l);
    return r;
}

static VKAPI_ATTR void VKAPI_CALL
t_destroy_semaphore(VkDevice device, VkSemaphore sem, const VkAllocationCallbacks *alloc)
{
    struct device *d = find_device(key(device));
    if (sem) {
        // Keep the slot (open addressing); a handle used again is re-created.
        pthread_mutex_lock(&trace_lock);
        struct sem *s = sem_slot((uint64_t)sem, false);
        if (s)
            s->timeline = false, s->pending = 0;
        pthread_mutex_unlock(&trace_lock);
        struct line l;
        begin(&l, now_us(), "DESTROY-SEM");
        put(&l, " %" PRIx64, (uint64_t)sem);
        emit(&l);
    }
    d->destroy_semaphore(device, sem, alloc);
}

static VKAPI_ATTR void VKAPI_CALL
t_get_queue(VkDevice device, uint32_t family, uint32_t index, VkQueue *out)
{
    struct device *d = find_device(key(device));
    d->get_queue(device, family, index, out);
    struct line l;
    begin(&l, now_us(), "QUEUE");
    put(&l, " %p family %u index %u device %p", (void *)*out, family, index, (void *)device);
    emit(&l);
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_submit(VkQueue queue, uint32_t n, const VkSubmitInfo *info, VkFence fence)
{
    struct device *d = find_device(key(queue));
    uint64_t t = now_us();
    struct line l;
    begin(&l, t, "SUBMIT");
    put(&l, " q %p fence %" PRIx64, (void *)queue, (uint64_t)fence);
    bool wbs = false;
    for (uint32_t b = 0; b < n; b++) {
        const VkTimelineSemaphoreSubmitInfo *tl = NULL;
        for (const VkBaseInStructure *s = info[b].pNext; s; s = s->pNext)
            if (s->sType == VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO)
                tl = (const void *)s;
        put(&l, " | cb %u W", info[b].commandBufferCount);
        for (uint32_t w = 0; w < info[b].waitSemaphoreCount; w++)
            wbs |= put_wait(&l, d, info[b].pWaitSemaphores[w],
                            tl && w < tl->waitSemaphoreValueCount ? tl->pWaitSemaphoreValues[w] : 0,
                            info[b].pWaitDstStageMask ? info[b].pWaitDstStageMask[w] : 0);
        put(&l, " S");
        for (uint32_t s = 0; s < info[b].signalSemaphoreCount; s++)
            put_signal(&l, info[b].pSignalSemaphores[s],
                       tl && s < tl->signalSemaphoreValueCount ? tl->pSignalSemaphoreValues[s] : 0);
    }
    VkResult r = d->submit(queue, n, info, fence);
    put(&l, " -> %d %" PRIu64 "us%s", (int)r, now_us() - t, wbs ? " WBS" : "");
    emit(&l);
    return r;
}

static VkResult submit2(PFN_vkQueueSubmit2 next, struct device *d, VkQueue queue,
                        uint32_t n, const VkSubmitInfo2 *info, VkFence fence)
{
    uint64_t t = now_us();
    struct line l;
    begin(&l, t, "SUBMIT2");
    put(&l, " q %p fence %" PRIx64, (void *)queue, (uint64_t)fence);
    bool wbs = false;
    for (uint32_t b = 0; b < n; b++) {
        put(&l, " | cb %u W", info[b].commandBufferInfoCount);
        for (uint32_t w = 0; w < info[b].waitSemaphoreInfoCount; w++) {
            const VkSemaphoreSubmitInfo *s = &info[b].pWaitSemaphoreInfos[w];
            wbs |= put_wait(&l, d, s->semaphore, s->value, s->stageMask);
        }
        put(&l, " S");
        for (uint32_t w = 0; w < info[b].signalSemaphoreInfoCount; w++) {
            const VkSemaphoreSubmitInfo *s = &info[b].pSignalSemaphoreInfos[w];
            put_signal(&l, s->semaphore, s->value);
        }
    }
    VkResult r = next(queue, n, info, fence);
    put(&l, " -> %d %" PRIu64 "us%s", (int)r, now_us() - t, wbs ? " WBS" : "");
    emit(&l);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_submit2(VkQueue queue, uint32_t n, const VkSubmitInfo2 *info, VkFence fence)
{
    struct device *d = find_device(key(queue));
    return submit2(d->submit2, d, queue, n, info, fence);
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_submit2_khr(VkQueue queue, uint32_t n, const VkSubmitInfo2 *info, VkFence fence)
{
    struct device *d = find_device(key(queue));
    return submit2(d->submit2_khr, d, queue, n, info, fence);
}

static VkResult signal(PFN_vkSignalSemaphore next, VkDevice device,
                       const VkSemaphoreSignalInfo *info)
{
    uint64_t t = now_us();
    uint64_t was = sem_raise((uint64_t)info->semaphore, info->value);
    VkResult r = next(device, info);
    struct line l;
    begin(&l, t, "HOST-SIGNAL");
    put(&l, " %" PRIx64 ":%" PRIu64 " (sub was %" PRIu64 ") -> %d", (uint64_t)info->semaphore,
        info->value, was, (int)r);
    emit(&l);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_signal(VkDevice device, const VkSemaphoreSignalInfo *info)
{
    return signal(find_device(key(device))->signal, device, info);
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_signal_khr(VkDevice device, const VkSemaphoreSignalInfo *info)
{
    return signal(find_device(key(device))->signal_khr, device, info);
}

static VkResult host_wait(PFN_vkWaitSemaphores next, VkDevice device,
                          const VkSemaphoreWaitInfo *info, uint64_t timeout)
{
    uint64_t t = now_us();
    VkResult r = next(device, info, timeout);
    uint64_t dt = now_us() - t;
    struct line l;
    begin(&l, t, "HOST-WAIT");
    put(&l, " %s", info->flags & VK_SEMAPHORE_WAIT_ANY_BIT ? "any" : "all");
    for (uint32_t i = 0; i < info->semaphoreCount; i++)
        put(&l, " %" PRIx64 ":%" PRIu64, (uint64_t)info->pSemaphores[i], info->pValues[i]);
    put(&l, " timeout %" PRIu64 " -> %d %" PRIu64 "us", timeout, (int)r, dt);
    emit(&l);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_wait(VkDevice device, const VkSemaphoreWaitInfo *info, uint64_t timeout)
{
    return host_wait(find_device(key(device))->wait, device, info, timeout);
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_wait_khr(VkDevice device, const VkSemaphoreWaitInfo *info, uint64_t timeout)
{
    return host_wait(find_device(key(device))->wait_khr, device, info, timeout);
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_import_fd(VkDevice device, const VkImportSemaphoreFdInfoKHR *info)
{
    struct device *d = find_device(key(device));
    VkResult r = d->import_fd(device, info);
    struct line l;
    begin(&l, now_us(), "IMPORT-FD");
    put(&l, " %" PRIx64 " type %x flags %x -> %d", (uint64_t)info->semaphore,
        (unsigned)info->handleType, (unsigned)info->flags, (int)r);
    emit(&l);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_wait_fences(VkDevice device, uint32_t n, const VkFence *fences, VkBool32 all,
              uint64_t timeout)
{
    struct device *d = find_device(key(device));
    uint64_t t = now_us();
    VkResult r = d->wait_fences(device, n, fences, all, timeout);
    uint64_t dt = now_us() - t;
    struct line l;
    begin(&l, t, "WAIT-FENCES");
    for (uint32_t i = 0; i < n && i < 16; i++)
        put(&l, " %" PRIx64, (uint64_t)fences[i]);
    put(&l, " %s timeout %" PRIu64 " -> %d %" PRIu64 "us", all ? "all" : "any", timeout, (int)r,
        dt);
    emit(&l);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL
t_queue_idle(VkQueue queue)
{
    struct device *d = find_device(key(queue));
    uint64_t t = now_us();
    VkResult r = d->queue_idle(queue);
    struct line l;
    begin(&l, t, "QUEUE-IDLE");
    put(&l, " q %p -> %d %" PRIu64 "us", (void *)queue, (int)r, now_us() - t);
    emit(&l);
    return r;
}

static void trace_device(struct device *d, VkDevice device, PFN_vkGetDeviceProcAddr gdpa,
                         const char *name)
{
    d->handle = device;
#define NEXT(field, type, fn) d->field = (type)gdpa(device, fn)
    NEXT(submit, PFN_vkQueueSubmit, "vkQueueSubmit");
    NEXT(submit2, PFN_vkQueueSubmit2, "vkQueueSubmit2");
    NEXT(submit2_khr, PFN_vkQueueSubmit2, "vkQueueSubmit2KHR");
    NEXT(signal, PFN_vkSignalSemaphore, "vkSignalSemaphore");
    NEXT(signal_khr, PFN_vkSignalSemaphore, "vkSignalSemaphoreKHR");
    NEXT(wait, PFN_vkWaitSemaphores, "vkWaitSemaphores");
    NEXT(wait_khr, PFN_vkWaitSemaphores, "vkWaitSemaphoresKHR");
    NEXT(counter, PFN_vkGetSemaphoreCounterValue, "vkGetSemaphoreCounterValue");
    NEXT(counter_khr, PFN_vkGetSemaphoreCounterValue, "vkGetSemaphoreCounterValueKHR");
    NEXT(create_semaphore, PFN_vkCreateSemaphore, "vkCreateSemaphore");
    NEXT(destroy_semaphore, PFN_vkDestroySemaphore, "vkDestroySemaphore");
    NEXT(import_fd, PFN_vkImportSemaphoreFdKHR, "vkImportSemaphoreFdKHR");
    NEXT(wait_fences, PFN_vkWaitForFences, "vkWaitForFences");
    NEXT(queue_idle, PFN_vkQueueWaitIdle, "vkQueueWaitIdle");
    NEXT(get_queue, PFN_vkGetDeviceQueue, "vkGetDeviceQueue");
#undef NEXT
    struct line l;
    begin(&l, now_us(), "DEVICE");
    put(&l, " %p %s", (void *)device, name);
    emit(&l);
}

// The trace's wrapper for a device function, or NULL.
static PFN_vkVoidFunction trace_proc(struct device *d, const char *name)
{
    static const struct {
        const char *name;
        size_t off;
        PFN_vkVoidFunction fn;
    } map[] = {
#define M(n, field, fn) { n, offsetof(struct device, field), (PFN_vkVoidFunction)fn }
        M("vkQueueSubmit", submit, t_submit),
        M("vkQueueSubmit2", submit2, t_submit2),
        M("vkQueueSubmit2KHR", submit2_khr, t_submit2_khr),
        M("vkSignalSemaphore", signal, t_signal),
        M("vkSignalSemaphoreKHR", signal_khr, t_signal_khr),
        M("vkWaitSemaphores", wait, t_wait),
        M("vkWaitSemaphoresKHR", wait_khr, t_wait_khr),
        M("vkCreateSemaphore", create_semaphore, t_create_semaphore),
        M("vkDestroySemaphore", destroy_semaphore, t_destroy_semaphore),
        M("vkImportSemaphoreFdKHR", import_fd, t_import_fd),
        M("vkWaitForFences", wait_fences, t_wait_fences),
        M("vkQueueWaitIdle", queue_idle, t_queue_idle),
        M("vkGetDeviceQueue", get_queue, t_get_queue),
#undef M
    };
    for (size_t i = 0; i < sizeof(map) / sizeof(map[0]); i++)
        if (!strcmp(name, map[i].name))
            return *(void **)((char *)d + map[i].off) ? map[i].fn : NULL;
    return NULL;
}

static VKAPI_ATTR VkResult VKAPI_CALL
create_instance(const VkInstanceCreateInfo *info, const VkAllocationCallbacks *alloc,
                VkInstance *out)
{
    VkLayerInstanceCreateInfo *chain = (VkLayerInstanceCreateInfo *)info->pNext;
    while (chain && !(chain->sType == VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO &&
                      chain->function == VK_LAYER_LINK_INFO))
        chain = (VkLayerInstanceCreateInfo *)chain->pNext;
    if (!chain)
        return VK_ERROR_INITIALIZATION_FAILED;

    PFN_vkGetInstanceProcAddr gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;
    PFN_vkCreateInstance next_create =
        (PFN_vkCreateInstance)gipa(VK_NULL_HANDLE, "vkCreateInstance");
    if (!next_create)
        return VK_ERROR_INITIALIZATION_FAILED;

    VkResult r = next_create(info, alloc, out);
    if (r != VK_SUCCESS)
        return r;

    struct instance *i = calloc(1, sizeof(*i));
    if (!i)
        return r; // pass-through for this instance's devices still works below
    i->key = key(*out);
    i->handle = *out;
    i->gipa = gipa;
    i->destroy = (PFN_vkDestroyInstance)gipa(*out, "vkDestroyInstance");
    i->enumerate_extensions = (PFN_vkEnumerateDeviceExtensionProperties)
        gipa(*out, "vkEnumerateDeviceExtensionProperties");
    i->properties = (PFN_vkGetPhysicalDeviceProperties)
        gipa(*out, "vkGetPhysicalDeviceProperties");
    pthread_mutex_lock(&lock);
    i->next = instances;
    instances = i;
    pthread_mutex_unlock(&lock);
    return r;
}

static VKAPI_ATTR void VKAPI_CALL
destroy_instance(VkInstance instance, const VkAllocationCallbacks *alloc)
{
    if (!instance)
        return;
    void *k = key(instance);
    PFN_vkDestroyInstance destroy = NULL;
    pthread_mutex_lock(&lock);
    for (struct instance **p = &instances; *p; p = &(*p)->next) {
        if ((*p)->key == k) {
            struct instance *i = *p;
            *p = i->next;
            destroy = i->destroy;
            free(i);
            break;
        }
    }
    pthread_mutex_unlock(&lock);
    if (destroy)
        destroy(instance, alloc);
}

// Which global-priority extension the device offers: KHR, EXT or none.
static const char *priority_extension(struct instance *i, VkPhysicalDevice pd)
{
    uint32_t n = 0;
    if (!i->enumerate_extensions ||
        i->enumerate_extensions(pd, NULL, &n, NULL) != VK_SUCCESS || !n)
        return NULL;
    VkExtensionProperties *ext = calloc(n, sizeof(*ext));
    if (!ext)
        return NULL;
    const char *found = NULL;
    if (i->enumerate_extensions(pd, NULL, &n, ext) == VK_SUCCESS) {
        for (uint32_t e = 0; e < n; e++) {
            if (!strcmp(ext[e].extensionName, VK_KHR_GLOBAL_PRIORITY_EXTENSION_NAME))
                found = VK_KHR_GLOBAL_PRIORITY_EXTENSION_NAME;
            else if (!found &&
                     !strcmp(ext[e].extensionName, VK_EXT_GLOBAL_PRIORITY_EXTENSION_NAME))
                found = VK_EXT_GLOBAL_PRIORITY_EXTENSION_NAME;
        }
    }
    free(ext);
    return found;
}

static bool has_priority(const void *pnext)
{
    for (const VkBaseInStructure *s = pnext; s; s = s->pNext)
        if (s->sType == VK_STRUCTURE_TYPE_DEVICE_QUEUE_GLOBAL_PRIORITY_CREATE_INFO_KHR)
            return true;
    return false;
}

static VKAPI_ATTR VkResult VKAPI_CALL
create_device(VkPhysicalDevice pd, const VkDeviceCreateInfo *info,
              const VkAllocationCallbacks *alloc, VkDevice *out)
{
    VkLayerDeviceCreateInfo *chain = (VkLayerDeviceCreateInfo *)info->pNext;
    while (chain && !(chain->sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO &&
                      chain->function == VK_LAYER_LINK_INFO))
        chain = (VkLayerDeviceCreateInfo *)chain->pNext;
    if (!chain)
        return VK_ERROR_INITIALIZATION_FAILED;

    struct instance *i = find_instance(key(pd));
    PFN_vkGetInstanceProcAddr gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    PFN_vkGetDeviceProcAddr gdpa = chain->u.pLayerInfo->pfnNextGetDeviceProcAddr;
    // What the next layer down reads; restored for a second try, since a
    // layer below advances it in turn.
    VkLayerDeviceLink *below = chain->u.pLayerInfo->pNext;
    chain->u.pLayerInfo = below;
    PFN_vkCreateDevice next_create =
        (PFN_vkCreateDevice)gipa(i ? i->handle : VK_NULL_HANDLE, "vkCreateDevice");
    if (!next_create)
        return VK_ERROR_INITIALIZATION_FAILED;

    char name[VK_MAX_PHYSICAL_DEVICE_NAME_SIZE] = "?";
    if (i && i->properties) {
        VkPhysicalDeviceProperties p;
        i->properties(pd, &p);
        memcpy(name, p.deviceName, sizeof(name));
        name[sizeof(name) - 1] = 0;
    }

    const char *ext = i ? priority_extension(i, pd) : NULL;
    VkResult r = VK_ERROR_FEATURE_NOT_PRESENT;
    VkDeviceQueueCreateInfo *queues = NULL;
    VkDeviceQueueGlobalPriorityCreateInfoKHR *prio = NULL;
    const char **names = NULL;
    uint32_t nq = info->queueCreateInfoCount;
    uint32_t ne = info->enabledExtensionCount;

    if (ext && nq) {
        queues = calloc(nq, sizeof(*queues));
        prio = calloc(nq, sizeof(*prio));
        names = calloc(ne + 1, sizeof(*names));
    }
    if (queues && prio && names) {
        uint32_t lowered = 0;
        for (uint32_t q = 0; q < nq; q++) {
            queues[q] = info->pQueueCreateInfos[q];
            if (has_priority(queues[q].pNext))
                continue;
            prio[q] = (VkDeviceQueueGlobalPriorityCreateInfoKHR){
                .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_GLOBAL_PRIORITY_CREATE_INFO_KHR,
                .pNext = queues[q].pNext,
                .globalPriority = VK_QUEUE_GLOBAL_PRIORITY_LOW_KHR,
            };
            queues[q].pNext = &prio[q];
            lowered++;
        }
        bool enabled = false;
        for (uint32_t e = 0; e < ne; e++) {
            names[e] = info->ppEnabledExtensionNames[e];
            enabled |= !strcmp(names[e], VK_KHR_GLOBAL_PRIORITY_EXTENSION_NAME) ||
                       !strcmp(names[e], VK_EXT_GLOBAL_PRIORITY_EXTENSION_NAME);
        }
        if (!enabled)
            names[ne++] = ext;

        if (lowered) {
            VkDeviceCreateInfo low = *info;
            low.pQueueCreateInfos = queues;
            low.enabledExtensionCount = ne;
            low.ppEnabledExtensionNames = names;
            r = next_create(pd, &low, alloc, out);
            if (r == VK_SUCCESS)
                say("low global priority for %s", name, r);
            else
                say("%s turned low priority down (VkResult %d); creating it as asked",
                    name, r);
        }
    } else if (!ext) {
        say("%s offers no global priority; creating it as asked", name, r);
    }
    free(queues);
    free(prio);
    free(names);

    if (r != VK_SUCCESS) {
        chain->u.pLayerInfo = below;
        r = next_create(pd, info, alloc, out);
        if (r != VK_SUCCESS)
            return r;
    }

    struct device *d = calloc(1, sizeof(*d));
    if (!d)
        return r;
    d->key = key(*out);
    d->gdpa = gdpa;
    d->destroy = (PFN_vkDestroyDevice)gdpa(*out, "vkDestroyDevice");
    trace_open();
    if (trace_file)
        trace_device(d, *out, gdpa, name);
    pthread_mutex_lock(&lock);
    d->next = devices;
    devices = d;
    pthread_mutex_unlock(&lock);
    return r;
}

static VKAPI_ATTR void VKAPI_CALL
destroy_device(VkDevice device, const VkAllocationCallbacks *alloc)
{
    if (!device)
        return;
    void *k = key(device);
    PFN_vkDestroyDevice destroy = NULL;
    pthread_mutex_lock(&lock);
    for (struct device **p = &devices; *p; p = &(*p)->next) {
        if ((*p)->key == k) {
            struct device *d = *p;
            *p = d->next;
            destroy = d->destroy;
            free(d);
            break;
        }
    }
    pthread_mutex_unlock(&lock);
    if (destroy)
        destroy(device, alloc);
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL get_device_proc_addr(VkDevice, const char *);

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
get_instance_proc_addr(VkInstance instance, const char *name)
{
    if (!strcmp(name, "vkGetInstanceProcAddr"))
        return (PFN_vkVoidFunction)get_instance_proc_addr;
    if (!strcmp(name, "vkCreateInstance"))
        return (PFN_vkVoidFunction)create_instance;
    if (!strcmp(name, "vkDestroyInstance"))
        return (PFN_vkVoidFunction)destroy_instance;
    if (!strcmp(name, "vkCreateDevice"))
        return (PFN_vkVoidFunction)create_device;
    if (!strcmp(name, "vkGetDeviceProcAddr"))
        return (PFN_vkVoidFunction)get_device_proc_addr;
    if (!strcmp(name, "vkDestroyDevice"))
        return (PFN_vkVoidFunction)destroy_device;
    if (!instance)
        return NULL;
    struct instance *i = find_instance(key(instance));
    return i ? i->gipa(instance, name) : NULL;
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
get_device_proc_addr(VkDevice device, const char *name)
{
    if (!strcmp(name, "vkGetDeviceProcAddr"))
        return (PFN_vkVoidFunction)get_device_proc_addr;
    if (!strcmp(name, "vkDestroyDevice"))
        return (PFN_vkVoidFunction)destroy_device;
    if (!device)
        return NULL;
    struct device *d = find_device(key(device));
    if (!d)
        return NULL;
    if (trace_file && d->handle) {
        PFN_vkVoidFunction f = trace_proc(d, name);
        if (f)
            return f;
    }
    return d->gdpa(device, name);
}

EXPORT VKAPI_ATTR VkResult VKAPI_CALL
vkNegotiateLoaderLayerInterfaceVersion(VkNegotiateLayerInterface *v)
{
    if (!v || v->sType != LAYER_NEGOTIATE_INTERFACE_STRUCT)
        return VK_ERROR_INITIALIZATION_FAILED;
    if (v->loaderLayerInterfaceVersion < 2)
        return VK_ERROR_INITIALIZATION_FAILED;
    v->loaderLayerInterfaceVersion = 2;
    v->pfnGetInstanceProcAddr = get_instance_proc_addr;
    v->pfnGetDeviceProcAddr = get_device_proc_addr;
    v->pfnGetPhysicalDeviceProcAddr = NULL;
    return VK_SUCCESS;
}
