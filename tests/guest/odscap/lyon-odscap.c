/*
 * lyon-odscap: catches OutputDebugString output in its own session, the
 * way DebugView does (the DBWIN buffer protocol), and writes each message
 * to a file as it comes, with milliseconds and the sender's process id.
 * Programs here send their diagnostics that way: the Neptune UMD's D3D12
 * layer ("Triton: 12. ..."), lyon's FIFO pacing layer.
 *
 *   lyon-odscap.exe LOGFILE SECONDS
 *
 * Exit codes: 0 done, 2 usage, 1000 + the Windows error for the events,
 * 4 buffer mapping, 5 buffer view, 6 log file.
 *
 * Only one catcher can hold the buffer at a time: close DebugView first.
 */
#include <windows.h>

static char *next_arg(char **p)
{
    char *s = *p;
    while (*s == ' ' || *s == '\t') s++;
    char *start = s;
    if (*s == '"') { start = ++s; while (*s && *s != '"') s++; }
    else while (*s && *s != ' ' && *s != '\t') s++;
    if (*s) *s++ = 0;
    *p = s;
    return *start ? start : NULL;
}

void __stdcall start(void)
{
    char *cmd = GetCommandLineA();
    next_arg(&cmd);
    char *path = next_arg(&cmd), *secs = next_arg(&cmd);
    if (!path || !secs) ExitProcess(2);
    DWORD seconds = 0;
    for (char *c = secs; *c >= '0' && *c <= '9'; c++) seconds = seconds * 10 + (DWORD)(*c - '0');

    HANDLE ready = CreateEventA(NULL, FALSE, FALSE, "DBWIN_BUFFER_READY");
    HANDLE data = CreateEventA(NULL, FALSE, FALSE, "DBWIN_DATA_READY");
    HANDLE map = CreateFileMappingA(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, 4096, "DBWIN_BUFFER");
    struct { DWORD pid; char text[4092]; } *buf = map ? MapViewOfFile(map, FILE_MAP_READ, 0, 0, 4096) : NULL;
    HANDLE out = CreateFileA(path, GENERIC_WRITE, FILE_SHARE_READ, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    /* exit codes say which step failed */
    if (!ready || !data) ExitProcess(1000 + GetLastError());
    if (!map) ExitProcess(4);
    if (!buf) ExitProcess(5);
    if (out == INVALID_HANDLE_VALUE) ExitProcess(6);

    DWORD t0 = GetTickCount(), n = 0;
    char line[4200];
    for (;;) {
        DWORD now = GetTickCount() - t0;
        if (now >= seconds * 1000) break;
        SetEvent(ready);
        if (WaitForSingleObject(data, seconds * 1000 - now) != WAIT_OBJECT_0) break;
        now = GetTickCount() - t0;
        int len = wsprintfA(line, "%6lu.%03lu %5lu ", now / 1000, now % 1000, buf->pid);
        for (int i = 0; i < (int)sizeof(buf->text) && buf->text[i] && len < (int)sizeof(line) - 2; i++)
            if (buf->text[i] != '\r') line[len++] = buf->text[i];
        if (line[len - 1] != '\n') line[len++] = '\n';
        DWORD w;
        WriteFile(out, line, (DWORD)len, &w, NULL);
        n++;
    }
    CloseHandle(out);
    ExitProcess(0);
}
