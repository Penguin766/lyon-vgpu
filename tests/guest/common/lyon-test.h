/* Shared by the guest test programs (lyon-d3dtest, lyon-vktest): what a C
 * runtime would give, the results file, timing, the checks on read-back
 * data, and a window. Include after <windows.h>; static, one program each. */

#ifndef LYON_TEST_H
#define LYON_TEST_H

/* ---- what a C runtime would give ---------------------------------- */

int _fltused = 0;

#pragma function(memset)
void *memset(void *d, int c, size_t n)
{
    unsigned char *p = d;
    while (n--) *p++ = (unsigned char)c;
    return d;
}

#pragma function(memcpy)
void *memcpy(void *d, const void *s, size_t n)
{
    unsigned char *p = d;
    const unsigned char *q = s;
    while (n--) *p++ = *q++;
    return d;
}

#define ZERO(x) memset(&(x), 0, sizeof(x))

static HANDLE out_file;
static int failures;

static void say(const char *fmt, ...)
{
    /* wvsprintf writes at most 1024 bytes; room for the line end */
    char buf[1024 + 2];
    va_list ap;
    va_start(ap, fmt);
    int n = wvsprintfA(buf, fmt, ap);
    va_end(ap);
    DWORD w;
    buf[n++] = '\r';
    buf[n++] = '\n';
    WriteFile(out_file, buf, n, &w, NULL);
}

static void check(int ok, const char *what)
{
    say("%s %s", ok ? "PASS" : "FAIL", what);
    if (!ok) failures++;
}

/* "123.45" from a double, which wsprintf cannot print. */
static const char *fmt2(double v, char *buf)
{
    int neg = v < 0;
    if (neg) v = -v;
    long long c = (long long)(v * 100.0 + 0.5);
    wsprintfA(buf, "%s%d.%02d", neg ? "-" : "", (int)(c / 100), (int)(c % 100));
    return buf;
}

static double now_ms(void)
{
    static LARGE_INTEGER f;
    LARGE_INTEGER c;
    if (!f.QuadPart) QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1000.0 / (double)f.QuadPart;
}

static double sqrt_d(double x)
{
    if (x <= 0) return 0;
    double r = x > 1 ? x : 1;
    for (int i = 0; i < 60; i++) r = 0.5 * (r + x / r);
    return r;
}

/* Frame times of the presenting phase. */
#define MAX_FRAMES 4096
static double frame_at[MAX_FRAMES];

static void report_frames(const char *api, int n, double secs)
{
    char a[32], b[32], c[32], d[32], e[32];
    double sum = 0, sq = 0, lo = 1e9, hi = 0;
    int m = 0, late = 0;
    for (int i = 1; i < n; i++) {
        double g = frame_at[i] - frame_at[i - 1];
        sum += g; m++;
        if (g < lo) lo = g;
        if (g > hi) hi = g;
    }
    double mean = m ? sum / m : 0;
    for (int i = 1; i < n; i++) {
        double g = frame_at[i] - frame_at[i - 1];
        sq += (g - mean) * (g - mean);
        if (g > mean * 1.5) late++;
    }
    say("INFO %s presenting at vsync: %s frames/s, frame time %s ms +- %s (%s..%s), %d of %d frames over 1.5x",
        api, fmt2(n / secs, a), fmt2(mean, b), fmt2(m ? sqrt_d(sq / m) : 0, c), fmt2(lo, d), fmt2(hi, e), late, m);
}

#define TEX 256
#define CS_N (1u << 20)

static int check_gradient(const unsigned char *rows, UINT pitch)
{
    int bad = 0;
    for (int y = 0; y < TEX; y++)
        for (int x = 0; x < TEX; x++) {
            const unsigned char *p = rows + y * pitch + x * 4;
            int r = (int)(((x + 0.5) / 256.0) * 255.0 + 0.5);
            int g = (int)(((y + 0.5) / 256.0) * 255.0 + 0.5);
            if (p[0] - r > 1 || r - p[0] > 1 || p[1] - g > 1 || g - p[1] > 1 ||
                p[2] < 127 || p[2] > 128 || p[3] != 255) {
                if (bad < 3) say("INFO pixel %d,%d is %d %d %d %d, not %d %d 128 255", x, y, p[0], p[1], p[2], p[3], r, g);
                bad++;
            }
        }
    return bad;
}

static int check_squares(const UINT *v)
{
    int bad = 0;
    for (UINT i = 0; i < CS_N; i++)
        if (v[i] != i * i + 7u) {
            if (bad < 3) say("INFO element %u is %u, not %u", i, v[i], i * i + 7u);
            bad++;
        }
    return bad;
}

/* The scene's corner after the throughput run: quads over the background,
 * so the frames were drawn, not skipped. */
static int scene_drawn(const unsigned char *rows, UINT pitch, int bgra)
{
    int coloured = 0;
    for (int y = 0; y < TEX; y++)
        for (int x = 0; x < TEX; x++) {
            const unsigned char *p = rows + y * pitch + x * 4;
            int r = bgra ? p[2] : p[0], b = bgra ? p[0] : p[2];
            /* the background is 0.05, 0.05, 0.1 */
            if (r > 40 || b > 60) coloured++;
        }
    return coloured;
}

/* ---- the window ---------------------------------------------------- */

static LRESULT CALLBACK wndproc(HWND h, UINT m, WPARAM w, LPARAM l)
{
    return DefWindowProcA(h, m, w, l);
}

static HWND make_window(const char *title)
{
    static int registered;
    if (!registered) {
        WNDCLASSA wc;
        ZERO(wc);
        wc.lpfnWndProc = wndproc;
        wc.hInstance = GetModuleHandleA(NULL);
        wc.hCursor = LoadCursorA(NULL, (LPCSTR)IDC_ARROW);
        wc.lpszClassName = "lyon-test";
        RegisterClassA(&wc);
        registered = 1;
    }
    RECT r = { 0, 0, 1280, 720 };
    AdjustWindowRect(&r, WS_OVERLAPPEDWINDOW, FALSE);
    HWND h = CreateWindowExA(0, "lyon-test", title, WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100,
                             r.right - r.left, r.bottom - r.top, NULL, NULL, GetModuleHandleA(NULL), NULL);
    SetForegroundWindow(h);
    return h;
}

static void pump(void)
{
    MSG m;
    while (PeekMessageA(&m, NULL, 0, 0, PM_REMOVE)) {
        TranslateMessage(&m);
        DispatchMessageA(&m);
    }
}

/* Opens the results file: the program's first argument, or def. Exits with
 * 100 if it can't. */
static void open_results(const char *def)
{
    char path[MAX_PATH];
    lstrcpynA(path, def, MAX_PATH);
    const char *cmd = GetCommandLineA();
    /* skip the program's name, quoted or not */
    if (*cmd == '"') { cmd++; while (*cmd && *cmd != '"') cmd++; if (*cmd) cmd++; }
    else while (*cmd && *cmd != ' ') cmd++;
    while (*cmd == ' ') cmd++;
    if (*cmd) lstrcpynA(path, cmd, MAX_PATH);
    out_file = CreateFileA(path, GENERIC_WRITE, FILE_SHARE_READ, NULL, CREATE_ALWAYS, 0, NULL);
    if (out_file == INVALID_HANDLE_VALUE) ExitProcess(100);
}

static void finish(void)
{
    say("DONE %d failed", failures);
    CloseHandle(out_file);
    ExitProcess(failures);
}

#endif
