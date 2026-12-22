// SPDX-License-Identifier: MIT
//
// VK_LAYER_LYON_fifo_pacing: FIFO presents that wait for vertical blank.
//
// Venus presents through Mesa's Win32 window-system code, which copies each
// frame into the window at once: a FIFO swapchain never waits for vertical
// blank, so an app asking for vsync renders as fast as it can (about 500
// frames/s for a light scene) and its frames reach the screen unevenly.
//
// For a swapchain created FIFO or FIFO_RELAXED, this layer holds each
// vkQueuePresentKHR until at least one vertical blank of the window's
// monitor has passed since that swapchain's previous present. An app faster
// than the refresh rate then presents once per refresh, just after the
// vertical blank; a slower one is never held. Other present modes pass
// through untouched.
//
// Vertical blanks come from D3DKMTWaitForVerticalBlankEvent (what DXGI's
// WaitForVBlank uses) on a thread per monitor, kept while a FIFO swapchain
// on it exists. If the adapter can't be opened or a wait fails, presents
// pass through. LYON_FIFO_PACING_DISABLE=1 turns the layer off (the loader
// reads it); LYON_FIFO_PACING_LOG=FILE appends what it does to FILE.
//
// Built without a C runtime (scripts/build-guest-tests.sh).

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#define VK_USE_PLATFORM_WIN32_KHR
#include <windows.h>
#include <vulkan/vulkan.h>
#include <vulkan/vk_layer.h>

int _fltused = 0;

#pragma function(memset)
void *memset(void *d, int c, size_t n)
{
    unsigned char *p = d;
    while (n--)
        *p++ = (unsigned char)c;
    return d;
}

#pragma function(memcpy)
void *memcpy(void *d, const void *s, size_t n)
{
    unsigned char *p = d;
    const unsigned char *q = s;
    while (n--)
        *p++ = *q++;
    return d;
}

static int streq(const char *a, const char *b)
{
    while (*a && *a == *b)
        a++, b++;
    return *a == *b;
}

// ---- gdi32's kernel-thunk calls (d3dkmthk.h) ----

typedef UINT D3DKMT_HANDLE;
typedef struct {
    HDC hDc;
    D3DKMT_HANDLE hAdapter;
    LUID AdapterLuid;
    UINT VidPnSourceId;
} D3DKMT_OPENADAPTERFROMHDC;
typedef struct {
    D3DKMT_HANDLE hAdapter;
    D3DKMT_HANDLE hDevice;
    UINT VidPnSourceId;
} D3DKMT_WAITFORVERTICALBLANKEVENT;
typedef struct {
    D3DKMT_HANDLE hAdapter;
} D3DKMT_CLOSEADAPTER;
LONG WINAPI D3DKMTOpenAdapterFromHdc(D3DKMT_OPENADAPTERFROMHDC *);
LONG WINAPI D3DKMTWaitForVerticalBlankEvent(const D3DKMT_WAITFORVERTICALBLANKEVENT *);
LONG WINAPI D3DKMTCloseAdapter(const D3DKMT_CLOSEADAPTER *);

// ---- small helpers ----

static SRWLOCK lock = SRWLOCK_INIT;

static void *alloc(size_t n)
{
    return HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, n);
}

static void release(void *p)
{
    if (p)
        HeapFree(GetProcessHeap(), 0, p);
}

static void say(const char *fmt, ...)
{
    static int checked;
    static char path[MAX_PATH];
    char line[512];
    va_list ap;
    va_start(ap, fmt);
    int n = wvsprintfA(line, fmt, ap);
    va_end(ap);
    if (n < 0)
        return;
    if (n > (int)sizeof(line) - 3)
        n = (int)sizeof(line) - 3;
    line[n++] = '\r';
    line[n++] = '\n';
    line[n] = 0;
    OutputDebugStringA(line);
    if (!checked) {
        checked = 1;
        if (!GetEnvironmentVariableA("LYON_FIFO_PACING_LOG", path, sizeof(path)))
            path[0] = 0;
    }
    if (!path[0])
        return;
    HANDLE f = CreateFileA(path, FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL,
                           OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (f == INVALID_HANDLE_VALUE)
        return;
    char head[64];
    int h = wsprintfA(head, "[%lu] ", GetCurrentProcessId());
    DWORD w;
    WriteFile(f, head, (DWORD)h, &w, NULL);
    WriteFile(f, line, (DWORD)n, &w, NULL);
    CloseHandle(f);
}

// Dispatchable handles start with the loader's dispatch pointer.
static void *key(const void *handle) { return *(void *const *)handle; }

// ---- vertical blanks, per monitor ----

struct pacer {
    HMONITOR monitor;
    D3DKMT_HANDLE adapter;
    UINT source;
    volatile LONG64 blanks;  // vertical blanks seen so far
    CONDITION_VARIABLE blanked;
    LONG users;              // FIFO swapchains on this monitor
    BOOL running, failed;
    HANDLE thread;
    struct pacer *next;
};

static struct pacer *pacers;

static DWORD WINAPI pacer_run(void *arg)
{
    struct pacer *p = arg;
    D3DKMT_WAITFORVERTICALBLANKEVENT w = { p->adapter, 0, p->source };
    for (;;) {
        LONG st = D3DKMTWaitForVerticalBlankEvent(&w);
        AcquireSRWLockExclusive(&lock);
        if (st < 0)
            p->failed = TRUE;
        else
            p->blanks++;
        BOOL stop = p->failed || !p->users;
        if (stop)
            p->running = FALSE;
        WakeAllConditionVariable(&p->blanked);
        ReleaseSRWLockExclusive(&lock);
        if (stop) {
            if (st < 0)
                say("lyon-fifo-pacing: waiting for vertical blank failed (0x%lx); "
                    "FIFO presents on this monitor go unpaced", st);
            return 0;
        }
    }
}

// The pacer of hwnd's monitor, its adapter opened; NULL if it can't be.
// Called with the lock held.
static struct pacer *pacer_for(HWND hwnd)
{
    HMONITOR m = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    for (struct pacer *p = pacers; p; p = p->next)
        if (p->monitor == m)
            return p;
    struct pacer *p = alloc(sizeof(*p));
    if (!p)
        return NULL;
    p->monitor = m;
    InitializeConditionVariable(&p->blanked);
    MONITORINFOEXA mi;
    memset(&mi, 0, sizeof(mi));
    mi.cbSize = sizeof(mi);
    HDC dc = GetMonitorInfoA(m, (MONITORINFO *)&mi) ? CreateDCA(mi.szDevice, mi.szDevice, NULL, NULL)
                                                    : NULL;
    D3DKMT_OPENADAPTERFROMHDC oa = { dc, 0, { 0, 0 }, 0 };
    LONG st = dc ? D3DKMTOpenAdapterFromHdc(&oa) : -1;
    if (dc)
        DeleteDC(dc);
    if (st < 0) {
        p->failed = TRUE;
        say("lyon-fifo-pacing: can't open the adapter of monitor %s (0x%lx); "
            "FIFO presents on it go unpaced", mi.szDevice, st);
    } else {
        p->adapter = oa.hAdapter;
        p->source = oa.VidPnSourceId;
        say("lyon-fifo-pacing: pacing FIFO presents to the vertical blanks of %s (source %u)",
            mi.szDevice, oa.VidPnSourceId);
    }
    p->next = pacers;
    pacers = p;
    return p;
}

// Called with the lock held.
static void pacer_start(struct pacer *p)
{
    if (p->running || p->failed)
        return;
    if (p->thread)
        CloseHandle(p->thread);
    p->running = TRUE;
    p->thread = CreateThread(NULL, 64 * 1024, pacer_run, p, 0, NULL);
    if (!p->thread) {
        p->running = FALSE;
        p->failed = TRUE;
    } else {
        SetThreadPriority(p->thread, THREAD_PRIORITY_TIME_CRITICAL);
    }
}

// ---- what the layer tracks ----

struct instance {
    void *key;
    VkInstance handle;
    PFN_vkGetInstanceProcAddr gipa;
    PFN_vkDestroyInstance destroy;
    PFN_vkCreateWin32SurfaceKHR create_surface;
    PFN_vkDestroySurfaceKHR destroy_surface;
    struct instance *next;
};

struct device {
    void *key;
    PFN_vkGetDeviceProcAddr gdpa;
    PFN_vkDestroyDevice destroy;
    PFN_vkCreateSwapchainKHR create_swapchain;
    PFN_vkDestroySwapchainKHR destroy_swapchain;
    PFN_vkQueuePresentKHR present;
    struct device *next;
};

struct surface {
    VkSurfaceKHR handle;
    HWND hwnd;
    struct surface *next;
};

struct swapchain {
    VkSwapchainKHR handle;
    HWND hwnd;
    struct pacer *pacer;   // NULL: not paced
    LONG64 shown;          // vertical blank its last present waits to be past
    struct swapchain *next;
};

static struct instance *instances;
static struct device *devices;
static struct surface *surfaces;
static struct swapchain *swapchains;

static struct instance *find_instance(void *k)
{
    AcquireSRWLockShared(&lock);
    struct instance *i = instances;
    while (i && i->key != k)
        i = i->next;
    ReleaseSRWLockShared(&lock);
    return i;
}

static struct device *find_device(void *k)
{
    AcquireSRWLockShared(&lock);
    struct device *d = devices;
    while (d && d->key != k)
        d = d->next;
    ReleaseSRWLockShared(&lock);
    return d;
}

// ---- instance ----

static VKAPI_ATTR VkResult VKAPI_CALL
create_instance(const VkInstanceCreateInfo *info, const VkAllocationCallbacks *a, VkInstance *out)
{
    VkLayerInstanceCreateInfo *chain = (VkLayerInstanceCreateInfo *)info->pNext;
    while (chain && !(chain->sType == VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO &&
                      chain->function == VK_LAYER_LINK_INFO))
        chain = (VkLayerInstanceCreateInfo *)chain->pNext;
    if (!chain)
        return VK_ERROR_INITIALIZATION_FAILED;
    PFN_vkGetInstanceProcAddr gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;
    PFN_vkCreateInstance next = (PFN_vkCreateInstance)gipa(VK_NULL_HANDLE, "vkCreateInstance");
    if (!next)
        return VK_ERROR_INITIALIZATION_FAILED;
    VkResult r = next(info, a, out);
    if (r != VK_SUCCESS)
        return r;
    struct instance *i = alloc(sizeof(*i));
    if (!i)
        return r;
    i->key = key(*out);
    i->handle = *out;
    i->gipa = gipa;
    i->destroy = (PFN_vkDestroyInstance)gipa(*out, "vkDestroyInstance");
    i->create_surface = (PFN_vkCreateWin32SurfaceKHR)gipa(*out, "vkCreateWin32SurfaceKHR");
    i->destroy_surface = (PFN_vkDestroySurfaceKHR)gipa(*out, "vkDestroySurfaceKHR");
    AcquireSRWLockExclusive(&lock);
    i->next = instances;
    instances = i;
    ReleaseSRWLockExclusive(&lock);
    return r;
}

static VKAPI_ATTR void VKAPI_CALL destroy_instance(VkInstance instance, const VkAllocationCallbacks *a)
{
    if (!instance)
        return;
    void *k = key(instance);
    PFN_vkDestroyInstance destroy = NULL;
    AcquireSRWLockExclusive(&lock);
    for (struct instance **p = &instances; *p; p = &(*p)->next) {
        if ((*p)->key == k) {
            struct instance *i = *p;
            *p = i->next;
            destroy = i->destroy;
            release(i);
            break;
        }
    }
    ReleaseSRWLockExclusive(&lock);
    if (destroy)
        destroy(instance, a);
}

static VKAPI_ATTR VkResult VKAPI_CALL
create_surface(VkInstance instance, const VkWin32SurfaceCreateInfoKHR *info,
               const VkAllocationCallbacks *a, VkSurfaceKHR *out)
{
    struct instance *i = find_instance(key(instance));
    if (!i || !i->create_surface)
        return VK_ERROR_EXTENSION_NOT_PRESENT;
    VkResult r = i->create_surface(instance, info, a, out);
    if (r != VK_SUCCESS)
        return r;
    struct surface *s = alloc(sizeof(*s));
    if (s) {
        s->handle = *out;
        s->hwnd = info->hwnd;
        AcquireSRWLockExclusive(&lock);
        s->next = surfaces;
        surfaces = s;
        ReleaseSRWLockExclusive(&lock);
    }
    return r;
}

static VKAPI_ATTR void VKAPI_CALL
destroy_surface(VkInstance instance, VkSurfaceKHR surface, const VkAllocationCallbacks *a)
{
    struct instance *i = find_instance(key(instance));
    AcquireSRWLockExclusive(&lock);
    for (struct surface **p = &surfaces; *p; p = &(*p)->next) {
        if ((*p)->handle == surface) {
            struct surface *s = *p;
            *p = s->next;
            release(s);
            break;
        }
    }
    ReleaseSRWLockExclusive(&lock);
    if (i && i->destroy_surface)
        i->destroy_surface(instance, surface, a);
}

// ---- device ----

static VKAPI_ATTR VkResult VKAPI_CALL
create_device(VkPhysicalDevice pd, const VkDeviceCreateInfo *info, const VkAllocationCallbacks *a,
              VkDevice *out)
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
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;
    PFN_vkCreateDevice next =
        (PFN_vkCreateDevice)gipa(i ? i->handle : VK_NULL_HANDLE, "vkCreateDevice");
    if (!next)
        return VK_ERROR_INITIALIZATION_FAILED;
    VkResult r = next(pd, info, a, out);
    if (r != VK_SUCCESS)
        return r;
    struct device *d = alloc(sizeof(*d));
    if (!d)
        return r;
    d->key = key(*out);
    d->gdpa = gdpa;
    d->destroy = (PFN_vkDestroyDevice)gdpa(*out, "vkDestroyDevice");
    d->create_swapchain = (PFN_vkCreateSwapchainKHR)gdpa(*out, "vkCreateSwapchainKHR");
    d->destroy_swapchain = (PFN_vkDestroySwapchainKHR)gdpa(*out, "vkDestroySwapchainKHR");
    d->present = (PFN_vkQueuePresentKHR)gdpa(*out, "vkQueuePresentKHR");
    AcquireSRWLockExclusive(&lock);
    d->next = devices;
    devices = d;
    ReleaseSRWLockExclusive(&lock);
    return r;
}

static VKAPI_ATTR void VKAPI_CALL destroy_device(VkDevice device, const VkAllocationCallbacks *a)
{
    if (!device)
        return;
    void *k = key(device);
    PFN_vkDestroyDevice destroy = NULL;
    AcquireSRWLockExclusive(&lock);
    for (struct device **p = &devices; *p; p = &(*p)->next) {
        if ((*p)->key == k) {
            struct device *d = *p;
            *p = d->next;
            destroy = d->destroy;
            release(d);
            break;
        }
    }
    ReleaseSRWLockExclusive(&lock);
    if (destroy)
        destroy(device, a);
}

static const char *mode_name(VkPresentModeKHR m)
{
    switch (m) {
    case VK_PRESENT_MODE_IMMEDIATE_KHR: return "immediate";
    case VK_PRESENT_MODE_MAILBOX_KHR: return "mailbox";
    case VK_PRESENT_MODE_FIFO_KHR: return "fifo";
    case VK_PRESENT_MODE_FIFO_RELAXED_KHR: return "fifo-relaxed";
    default: return "other";
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL
create_swapchain(VkDevice device, const VkSwapchainCreateInfoKHR *info,
                 const VkAllocationCallbacks *a, VkSwapchainKHR *out)
{
    struct device *d = find_device(key(device));
    if (!d || !d->create_swapchain)
        return VK_ERROR_EXTENSION_NOT_PRESENT;
    VkResult r = d->create_swapchain(device, info, a, out);
    if (r != VK_SUCCESS)
        return r;
    struct swapchain *s = alloc(sizeof(*s));
    if (!s)
        return r;
    s->handle = *out;
    BOOL fifo = info->presentMode == VK_PRESENT_MODE_FIFO_KHR ||
                info->presentMode == VK_PRESENT_MODE_FIFO_RELAXED_KHR;
    AcquireSRWLockExclusive(&lock);
    for (struct surface *f = surfaces; f; f = f->next)
        if (f->handle == info->surface)
            s->hwnd = f->hwnd;
    if (fifo && s->hwnd) {
        s->pacer = pacer_for(s->hwnd);
        if (s->pacer && !s->pacer->failed) {
            s->pacer->users++;
            pacer_start(s->pacer);
            s->shown = s->pacer->blanks;
        } else {
            s->pacer = NULL;
        }
    }
    s->next = swapchains;
    swapchains = s;
    BOOL paced = s->pacer != NULL;
    ReleaseSRWLockExclusive(&lock);
    say("lyon-fifo-pacing: swapchain %ux%u, %s: %s", info->imageExtent.width,
        info->imageExtent.height, mode_name(info->presentMode),
        paced ? "paced" : fifo ? "not paced (no vertical blank to wait for)" : "untouched");
    return r;
}

static VKAPI_ATTR void VKAPI_CALL
destroy_swapchain(VkDevice device, VkSwapchainKHR chain, const VkAllocationCallbacks *a)
{
    struct device *d = find_device(key(device));
    AcquireSRWLockExclusive(&lock);
    for (struct swapchain **p = &swapchains; *p; p = &(*p)->next) {
        if ((*p)->handle == chain) {
            struct swapchain *s = *p;
            *p = s->next;
            if (s->pacer)
                s->pacer->users--;  // its thread stops at the next blank
            release(s);
            break;
        }
    }
    ReleaseSRWLockExclusive(&lock);
    if (d && d->destroy_swapchain)
        d->destroy_swapchain(device, chain, a);
}

static VKAPI_ATTR VkResult VKAPI_CALL present(VkQueue queue, const VkPresentInfoKHR *info)
{
    struct device *d = find_device(key(queue));
    if (!d || !d->present)
        return VK_ERROR_DEVICE_LOST;
    AcquireSRWLockExclusive(&lock);
    for (uint32_t n = 0; n < info->swapchainCount; n++) {
        struct swapchain *s = swapchains;
        while (s && s->handle != info->pSwapchains[n])
            s = s->next;
        if (!s || !s->pacer)
            continue;
        struct pacer *p = s->pacer;
        if (s->hwnd && MonitorFromWindow(s->hwnd, MONITOR_DEFAULTTONEAREST) != p->monitor) {
            // The window moved to another monitor: pace to that one's blanks.
            struct pacer *q = pacer_for(s->hwnd);
            p->users--;
            if (q && !q->failed) {
                q->users++;
                pacer_start(q);
                s->shown = q->blanks;
                p = s->pacer = q;
            } else {
                s->pacer = NULL;
                continue;
            }
        }
        pacer_start(p);
        // At least one vertical blank since this swapchain's last present.
        // The 100 ms bound keeps a lost blank from stalling the app.
        DWORD start = GetTickCount();
        while (p->blanks <= s->shown && p->running && !p->failed &&
               GetTickCount() - start < 100)
            SleepConditionVariableSRW(&p->blanked, &lock, 20, 0);
        s->shown = p->blanks;
    }
    ReleaseSRWLockExclusive(&lock);
    return d->present(queue, info);
}

// ---- entry points ----

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL get_device_proc_addr(VkDevice, const char *);

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
get_instance_proc_addr(VkInstance instance, const char *name)
{
    if (streq(name, "vkGetInstanceProcAddr"))
        return (PFN_vkVoidFunction)get_instance_proc_addr;
    if (streq(name, "vkCreateInstance"))
        return (PFN_vkVoidFunction)create_instance;
    if (streq(name, "vkDestroyInstance"))
        return (PFN_vkVoidFunction)destroy_instance;
    if (streq(name, "vkCreateDevice"))
        return (PFN_vkVoidFunction)create_device;
    if (streq(name, "vkGetDeviceProcAddr"))
        return (PFN_vkVoidFunction)get_device_proc_addr;
    if (!instance)
        return NULL;
    struct instance *i = find_instance(key(instance));
    if (!i)
        return NULL;
    if (streq(name, "vkCreateWin32SurfaceKHR"))
        return i->create_surface ? (PFN_vkVoidFunction)create_surface : NULL;
    if (streq(name, "vkDestroySurfaceKHR"))
        return i->destroy_surface ? (PFN_vkVoidFunction)destroy_surface : NULL;
    PFN_vkVoidFunction f = get_device_proc_addr(VK_NULL_HANDLE, name);
    if (f)
        return f;
    return i->gipa(instance, name);
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL get_device_proc_addr(VkDevice device, const char *name)
{
    // Device functions an app may also look up through the instance.
    if (streq(name, "vkGetDeviceProcAddr"))
        return (PFN_vkVoidFunction)get_device_proc_addr;
    if (streq(name, "vkDestroyDevice"))
        return (PFN_vkVoidFunction)destroy_device;
    if (streq(name, "vkCreateSwapchainKHR"))
        return (PFN_vkVoidFunction)create_swapchain;
    if (streq(name, "vkDestroySwapchainKHR"))
        return (PFN_vkVoidFunction)destroy_swapchain;
    if (streq(name, "vkQueuePresentKHR"))
        return (PFN_vkVoidFunction)present;
    if (!device)
        return NULL;
    struct device *d = find_device(key(device));
    return d ? d->gdpa(device, name) : NULL;
}

VKAPI_ATTR VkResult VKAPI_CALL
vkNegotiateLoaderLayerInterfaceVersion(VkNegotiateLayerInterface *v)
{
    if (!v || v->sType != LAYER_NEGOTIATE_INTERFACE_STRUCT || v->loaderLayerInterfaceVersion < 2)
        return VK_ERROR_INITIALIZATION_FAILED;
    v->loaderLayerInterfaceVersion = 2;
    v->pfnGetInstanceProcAddr = get_instance_proc_addr;
    v->pfnGetDeviceProcAddr = get_device_proc_addr;
    v->pfnGetPhysicalDeviceProcAddr = NULL;
    return VK_SUCCESS;
}

BOOL WINAPI DllMain(HINSTANCE dll, DWORD reason, void *reserved)
{
    (void)reserved;
    if (reason == DLL_PROCESS_ATTACH)
        DisableThreadLibraryCalls(dll);
    return TRUE;
}
