/* lyon-frametest: frame timing from inside Windows, to tell the guest's own
 * frame gaps from the display path's (QEMU, D-Bus, lyon-view).
 *
 * Runs RUNS times: opens a window, presents a new colour each refresh at
 * vsync (flip model, D3D11) for RUN_SECS, closes it, waits IDLE_MS. For every
 * frame it writes when its Present returned and what DWM's timing info says
 * then: the count of frames DWM has composed and when it composed the last,
 * and its dropped and missed counters. A thread polls DWM every millisecond
 * for the program's whole life, window creation and teardown included, and
 * logs each compose. Each run starts with the pairing of the
 * performance counter and the system clock, so the frames can be laid
 * against the times lyon-view logs (LYON_VIEW_TRACE=1 logs each long gap
 * with the host's clock).
 *
 *   lyon-frametest.exe [results file]   (default C:\lyon\frametest.txt)
 *
 * With LYON_FT_POLL_MS=N in the environment it only logs DWM's composes for
 * N ms: started before another program and outliving it, it covers that
 * program's start and exit (its console window's too).
 *
 * Lines:
 *   RUN r qpc_ms unix_ms           the run's clock pairing
 *   SHOWN r ms / CLOSED r ms       the window shown, destroyed
 *   F r i present_ms dwm_frame compose_ms dropped missed
 *   C dwm_frame compose_ms periods   each DWM compose the poller saw;
 *                                  periods: refresh periods since the last
 * All times in ms of the performance counter. */

#define COBJMACROS
#define WIDL_C_INLINE_WRAPPERS
#define WIN32_LEAN_AND_MEAN
#include <initguid.h>
#include <windows.h>
#include <d3d11.h>
#include <dxgi1_2.h>
#include <dwmapi.h>

#include "../common/lyon-test.h"

#define RUNS 8
#define RUN_SECS 3
#define IDLE_MS 1500

typedef HRESULT (WINAPI *timing_fn)(HWND, DWM_TIMING_INFO *);
static timing_fn dwm_timing;
static double qpc_freq_ms, refresh_ms = 8.333;

static double qpc_to_ms(QPC_TIME t)
{
    return (double)t / qpc_freq_ms;
}

/* ms with 3 decimals, which wsprintf cannot print; up to 10^15 ms (the
 * system clock's ms since 1970 overflow an int) */
static const char *fmt3(double v, char *buf)
{
    long long c = (long long)(v * 1000.0 + 0.5);
    long long whole = c / 1000;
    if (whole >= 1000000000LL)
        wsprintfA(buf, "%d%09d.%03d", (int)(whole / 1000000000LL), (int)(whole % 1000000000LL), (int)(c % 1000));
    else
        wsprintfA(buf, "%d.%03d", (int)whole, (int)(c % 1000));
    return buf;
}

static int dwm_info(DWM_TIMING_INFO *ti)
{
    ZERO(*ti);
    ti->cbSize = sizeof(*ti);
    return dwm_timing && SUCCEEDED(dwm_timing(NULL, ti));
}

/* DWM's composes, polled every millisecond on a thread of their own; written
 * out at the end so the poller never waits on the file. */
#define MAX_COMPOSES 16384
static struct { DWM_FRAME_COUNT frame; QPC_TIME at; } composes[MAX_COMPOSES];
static volatile LONG n_composes, stop_polling;

static DWORD WINAPI poller(void *unused)
{
    (void)unused;
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    DWM_TIMING_INFO ti;
    QPC_TIME last = 0;
    /* a new qpcCompose is a new compose: cFrame steps several times per
     * compose on Windows 11 */
    while (!stop_polling && n_composes < MAX_COMPOSES) {
        if (dwm_info(&ti) && ti.qpcCompose != last) {
            last = ti.qpcCompose;
            composes[n_composes].frame = ti.cFrame;
            composes[n_composes].at = ti.qpcCompose;
            n_composes++;
        }
        Sleep(1);
    }
    return 0;
}

static void write_composes(void)
{
    char a[32];
    for (LONG i = 0; i < n_composes; i++) {
        double d = i ? qpc_to_ms(composes[i].at - composes[i - 1].at) / refresh_ms : 0;
        say("C %u %s %d", (unsigned)composes[i].frame, fmt3(qpc_to_ms(composes[i].at), a), (int)(d + 0.5));
    }
}

void __stdcall start(void)
{
    open_results("C:\\lyon\\frametest.txt");
    SetProcessDPIAware();
    LARGE_INTEGER f;
    QueryPerformanceFrequency(&f);
    qpc_freq_ms = (double)f.QuadPart / 1000.0;
    HMODULE dwm = LoadLibraryA("dwmapi.dll");
    if (dwm) dwm_timing = (timing_fn)GetProcAddress(dwm, "DwmGetCompositionTimingInfo");
    DWM_TIMING_INFO ti;
    check(dwm_info(&ti), "DWM timing info");
    char a[32], b[32], c[32];
    if (ti.qpcRefreshPeriod) refresh_ms = qpc_to_ms(ti.qpcRefreshPeriod);
    say("INFO DWM refresh %u/%u Hz, period %s ms", ti.rateRefresh.uiNumerator, ti.rateRefresh.uiDenominator,
        fmt3(qpc_to_ms(ti.qpcRefreshPeriod), a));

    char poll_ms[16];
    if (GetEnvironmentVariableA("LYON_FT_POLL_MS", poll_ms, sizeof(poll_ms))) {
        int ms = 0;
        for (const char *c = poll_ms; *c >= '0' && *c <= '9'; c++) ms = ms * 10 + (*c - '0');
        FILETIME ft;
        GetSystemTimePreciseAsFileTime(&ft);
        double q = now_ms();
        ULONGLONG t100 = ((ULONGLONG)ft.dwHighDateTime << 32) | ft.dwLowDateTime;
        say("RUN 1 %s %s", fmt3(q, a), fmt3((double)(t100 - 116444736000000000ULL) / 10000.0, b));
        HANDLE th = CreateThread(NULL, 0, poller, NULL, 0, NULL);
        Sleep(ms);
        stop_polling = 1;
        WaitForSingleObject(th, INFINITE);
        write_composes();
        finish();
    }

    IDXGIFactory2 *factory = NULL;
    HRESULT hr = CreateDXGIFactory1(&IID_IDXGIFactory2, (void **)&factory);
    ID3D11Device *dev = NULL;
    ID3D11DeviceContext *ctx = NULL;
    if (SUCCEEDED(hr))
        hr = D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, D3D11_CREATE_DEVICE_BGRA_SUPPORT, NULL, 0,
                               D3D11_SDK_VERSION, &dev, NULL, &ctx);
    check(SUCCEEDED(hr), "D3D11 device");
    if (FAILED(hr)) finish();

    HANDLE th = CreateThread(NULL, 0, poller, NULL, 0, NULL);
    Sleep(IDLE_MS);
    for (int run = 1; run <= RUNS; run++) {
        FILETIME ft;
        GetSystemTimePreciseAsFileTime(&ft);
        double q = now_ms();
        ULONGLONG t100 = ((ULONGLONG)ft.dwHighDateTime << 32) | ft.dwLowDateTime;
        /* 100 ns since 1601 -> ms since 1970 */
        double unix_ms = (double)(t100 - 116444736000000000ULL) / 10000.0;
        say("RUN %d %s %s", run, fmt3(q, a), fmt3(unix_ms, b));

        HWND win = make_window("lyon-frametest");
        pump();
        say("SHOWN %d %s", run, fmt3(now_ms(), a));
        DXGI_SWAP_CHAIN_DESC1 sd;
        ZERO(sd);
        sd.Width = 1280; sd.Height = 720; sd.Format = DXGI_FORMAT_B8G8R8A8_UNORM; sd.SampleDesc.Count = 1;
        sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT; sd.BufferCount = 2;
        sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
        IDXGISwapChain1 *sc = NULL;
        hr = IDXGIFactory2_CreateSwapChainForHwnd(factory, (IUnknown *)dev, win, &sd, NULL, NULL, &sc);
        if (FAILED(hr)) {
            check(0, "flip-model swapchain");
            DestroyWindow(win);
            continue;
        }
        ID3D11Texture2D *bb;
        ID3D11RenderTargetView *bbv;
        IDXGISwapChain1_GetBuffer(sc, 0, &IID_ID3D11Texture2D, (void **)&bb);
        ID3D11Device_CreateRenderTargetView(dev, (ID3D11Resource *)bb, NULL, &bbv);
        double t0 = now_ms();
        for (int i = 0; now_ms() - t0 < RUN_SECS * 1000.0; i++) {
            pump();
            /* a colour that changes every frame, so DWM has to compose each */
            float v = (float)(i % 120) / 120.0f;
            float col[4] = { v, 0.3f, 1.0f - v, 1 };
            ID3D11DeviceContext_OMSetRenderTargets(ctx, 1, &bbv, NULL);
            ID3D11DeviceContext_ClearRenderTargetView(ctx, bbv, col);
            IDXGISwapChain1_Present(sc, 1, 0);
            double p = now_ms();
            dwm_info(&ti);
            say("F %d %d %s %u %s %u %u", run, i, fmt3(p, a), (unsigned)ti.cFrame, fmt3(qpc_to_ms(ti.qpcCompose), b),
                (unsigned)ti.cFramesDropped, (unsigned)ti.cFramesMissed);
        }
        ID3D11RenderTargetView_Release(bbv);
        ID3D11Texture2D_Release(bb);
        IDXGISwapChain1_Release(sc);
        DestroyWindow(win);
        pump();
        say("CLOSED %d %s", run, fmt3(now_ms(), c));
        Sleep(IDLE_MS);
    }
    stop_polling = 1;
    WaitForSingleObject(th, INFINITE);
    write_composes();
    finish();
}
