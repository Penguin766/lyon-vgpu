/* lyon-dinputtest: a stand-in for a game that reads the mouse through
 * DirectInput 8, as many older games do, and turns its motion into a
 * camera. It shows what such a game gets from the VM's pointer devices and
 * what lyon-agent sees of it.
 *
 *   lyon-dinputtest.exe MODE SECONDS RESULTS
 *     MODE  excl         exclusive, foreground (DISCL_EXCLUSIVE): the
 *                        classic game setting
 *           nonexcl      non-exclusive, foreground, the cursor showing
 *           nonexcl-hide non-exclusive, foreground, the cursor hidden
 *                        (ShowCursor), as most such games do
 *
 * Every 100 ms it writes "t=<ms> yaw=<n> pitch=<n> shown=<0|1>
 * clipped=<0|1> acquired=<0|1>": the sums of DirectInput's relative X and Y
 * (GetDeviceState, DIMOUSESTATE2) and the cursor's state as lyon-agent reads
 * it. At the end, "done yaw=… pitch=…". The window's title shows the sums.
 * Esc ends it early. Built by
 * scripts/build-guest-tests.sh. */

#define WIN32_LEAN_AND_MEAN
#define COBJMACROS
#define DIRECTINPUT_VERSION 0x0800
#include <windows.h>
#include <dinput.h>
#include "../common/lyon-test.h"

static const GUID iid_di8 = { 0xBF798030, 0x483A, 0x4DA2, { 0xAA, 0x99, 0x5D, 0x64, 0xED, 0x36, 0x97, 0x00 } };
static const GUID guid_mouse = { 0x6F1D2B60, 0xD5A0, 0x11CF, { 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00 } };
static const GUID guid_x = { 0xA36D02E0, 0xC9F3, 0x11CF, { 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00 } };
static const GUID guid_y = { 0xA36D02E1, 0xC9F3, 0x11CF, { 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00 } };
static const GUID guid_z = { 0xA36D02E2, 0xC9F3, 0x11CF, { 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00 } };

/* c_dfDIMouse2, which lives in the SDK's static dinput8.lib. */
#define OPT 0x80000000u /* DIDFT_OPTIONAL */
static DIOBJECTDATAFORMAT mouse_objects[] = {
    { &guid_x, 0, DIDFT_ANYINSTANCE | DIDFT_AXIS, 0 },
    { &guid_y, 4, DIDFT_ANYINSTANCE | DIDFT_AXIS, 0 },
    { &guid_z, 8, OPT | DIDFT_ANYINSTANCE | DIDFT_AXIS, 0 },
    { NULL, 12, DIDFT_ANYINSTANCE | DIDFT_BUTTON, 0 },
    { NULL, 13, DIDFT_ANYINSTANCE | DIDFT_BUTTON, 0 },
    { NULL, 14, OPT | DIDFT_ANYINSTANCE | DIDFT_BUTTON, 0 },
    { NULL, 15, OPT | DIDFT_ANYINSTANCE | DIDFT_BUTTON, 0 },
    { NULL, 16, OPT | DIDFT_ANYINSTANCE | DIDFT_BUTTON, 0 },
    { NULL, 17, OPT | DIDFT_ANYINSTANCE | DIDFT_BUTTON, 0 },
    { NULL, 18, OPT | DIDFT_ANYINSTANCE | DIDFT_BUTTON, 0 },
    { NULL, 19, OPT | DIDFT_ANYINSTANCE | DIDFT_BUTTON, 0 },
};
static DIDATAFORMAT mouse_format = {
    sizeof(DIDATAFORMAT), sizeof(DIOBJECTDATAFORMAT), DIDF_RELAXIS, sizeof(DIMOUSESTATE2),
    sizeof(mouse_objects) / sizeof(mouse_objects[0]), mouse_objects
};

/* The next word of the command line, into buf. */
static const char *word(const char *s, char *buf, int n)
{
    while (*s == ' ') s++;
    int i = 0;
    while (*s && *s != ' ' && i < n - 1) buf[i++] = *s++;
    buf[i] = 0;
    return s;
}

static int to_int(const char *s)
{
    int v = 0;
    while (*s >= '0' && *s <= '9') v = v * 10 + (*s++ - '0');
    return v;
}

static int same(const char *a, const char *b)
{
    while (*a && *a == *b) a++, b++;
    return *a == *b;
}

static void cursor_state(int *shown, int *clipped)
{
    CURSORINFO ci;
    ZERO(ci);
    ci.cbSize = sizeof(ci);
    *shown = GetCursorInfo(&ci) && (ci.flags & CURSOR_SHOWING) && ci.hCursor;
    RECT r;
    *clipped = 0;
    if (GetClipCursor(&r)) {
        int vx = GetSystemMetrics(SM_XVIRTUALSCREEN), vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        int vw = GetSystemMetrics(SM_CXVIRTUALSCREEN), vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        *clipped = r.left > vx || r.top > vy || r.right < vx + vw || r.bottom < vy + vh;
    }
}

void start(void)
{
    SetProcessDPIAware();
    char mode[32], secs[16], path[MAX_PATH];
    const char *cmd = GetCommandLineA();
    if (*cmd == '"') { cmd++; while (*cmd && *cmd != '"') cmd++; if (*cmd) cmd++; }
    else while (*cmd && *cmd != ' ') cmd++;
    cmd = word(cmd, mode, sizeof(mode));
    cmd = word(cmd, secs, sizeof(secs));
    word(cmd, path, sizeof(path));
    out_file = CreateFileA(path[0] ? path : "C:\\games\\dinput.log", GENERIC_WRITE, FILE_SHARE_READ, NULL,
                           CREATE_ALWAYS, 0, NULL);
    if (out_file == INVALID_HANDLE_VALUE) ExitProcess(100);
    int seconds = secs[0] ? to_int(secs) : 30;
    DWORD level = DISCL_FOREGROUND | (same(mode, "excl") ? DISCL_EXCLUSIVE : DISCL_NONEXCLUSIVE);
    say("INFO mode %s, %d s", mode, seconds);

    HWND w = make_window("lyon DirectInput test");
    if (same(mode, "nonexcl-hide")) ShowCursor(FALSE);

    IDirectInput8A *di = NULL;
    IDirectInputDevice8A *dev = NULL;
    HRESULT hr = DirectInput8Create(GetModuleHandleA(NULL), DIRECTINPUT_VERSION, &iid_di8, (void **)&di, NULL);
    check(SUCCEEDED(hr), "DirectInput8Create");
    if (FAILED(hr)) finish();
    hr = IDirectInput8_CreateDevice(di, &guid_mouse, &dev, NULL);
    check(SUCCEEDED(hr), "CreateDevice(GUID_SysMouse)");
    if (FAILED(hr)) finish();
    check(SUCCEEDED(IDirectInputDevice8_SetDataFormat(dev, &mouse_format)), "SetDataFormat(mouse2)");
    check(SUCCEEDED(IDirectInputDevice8_SetCooperativeLevel(dev, w, level)), "SetCooperativeLevel");

    long long yaw = 0, pitch = 0;
    int acquired = 0, logged_acquire = 0;
    double t0 = now_ms(), last_log = -1000;
    for (;;) {
        pump();
        if (GetAsyncKeyState(VK_ESCAPE) & 0x8000) break;
        double t = now_ms() - t0;
        if (t > seconds * 1000.0) break;
        if (!acquired) {
            acquired = SUCCEEDED(IDirectInputDevice8_Acquire(dev));
            if (acquired && !logged_acquire) { say("INFO acquired at %d ms", (int)t); logged_acquire = 1; }
        }
        if (acquired) {
            DIMOUSESTATE2 s;
            ZERO(s);
            hr = IDirectInputDevice8_GetDeviceState(dev, sizeof(s), &s);
            if (hr == DIERR_INPUTLOST || hr == DIERR_NOTACQUIRED) acquired = 0;
            else if (SUCCEEDED(hr)) { yaw += s.lX; pitch += s.lY; }
        }
        if (t - last_log >= 100) {
            last_log = t;
            int shown, clipped;
            cursor_state(&shown, &clipped);
            say("t=%d yaw=%d pitch=%d shown=%d clipped=%d acquired=%d", (int)t, (int)yaw, (int)pitch, shown,
                clipped, acquired);
            char title[128];
            wsprintfA(title, "lyon DirectInput test (%s): yaw %d, pitch %d", mode, (int)yaw, (int)pitch);
            SetWindowTextA(w, title);
        }
        Sleep(10);
    }
    IDirectInputDevice8_Unacquire(dev);
    say("done yaw=%d pitch=%d", (int)yaw, (int)pitch);
    DestroyWindow(w);
    finish();
}
