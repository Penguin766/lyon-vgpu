// lyon-agent: lyon-view's helper inside Windows.
//
// It runs in the user's session (a logon task, elevated: virtio-serial
// ports open only for administrators) and talks to lyon-view over the port
// org.lyonvgpu.agent.0, which QEMU hands lyon-view over its D-Bus display.
// One message per line, words separated by spaces:
//
// guest -> host
//   pointer hidden=<0|1> clipped=<0|1> recentre=<0|1> pulled=<0|1> x=<px> y=<px>
//       The cursor's state, read every 8 ms; sent at each change of hidden,
//       clipped, recentre or pulled, and every second. hidden: a game took
//       the mouse (viogpu3d has no hardware cursor, so the host cannot see
//       it hide). recentre: a program keeps putting the cursor back on one
//       point, as games that turn the mouse into a camera by recentring it
//       do, with the cursor showing (class Recentring). pulled: a program
//       moved the cursor and it stays there, which may be such a game
//       starting: lyon-view then sends the mouse's motion as relative
//       steps, without locking the pointer, until recentre or until the
//       cursor leaves that point.
//   clip [text=<base64>] [png=<base64>] [html=<base64>] [rtf=<base64>]
//       The user copied something: UTF-8 text (LF line ends), a PNG, HTML
//       (UTF-8; from Windows' "HTML Format", its whole document), RTF.
// host -> guest
//   clip [text=<base64>] [png=<base64>] [html=<base64>] [rtf=<base64>]
//       The host's clipboard, to put on Windows'. HTML is a whole document
//       or a fragment; it becomes "HTML Format" with its offsets header.
//   clip … img=<id>
//       The host's clipboard holds an image, sent only when a Windows app
//       pastes it: the agent offers PNG and Bitmap with delayed rendering
//       (class LazyImage) and asks for it then:
// guest -> host
//   getimg id=<id>
// host -> guest
//   img id=<id> [png=<base64>]            (no png: the host has none now)
// both ways, for copied files (class Files):
//   clip … files=<base64 of "id\ttotal-bytes\nname\nname…">
//       The clipboard holds a set of files; its entries follow:
//   fdir id=<id> path=<base64>            a folder, path '/'-separated
//   fput id=<id> path=<base64> size=<n>   a file; its bytes follow
//   fdata id=<id> b=<base64>              the next bytes of the file
//   fend id=<id> ok=<0|1>                 the set is complete (or not)
//   Files are sent whole when copied and land in a staging folder (here
//   %TEMP%\lyon-clipboard); Windows' clipboard lists them once complete.
// Unknown messages and words are skipped. Payloads are capped at 32 MiB.
//
// It also holds Windows' timer at 1 ms while it runs. Mesa's Venus (the
// Vulkan driver) waits for the GPU by sleeping, and a sleep lasts a timer
// tick: 15.6 ms unless a program asks for less. Since Windows 10 2004 a
// request counts for the asking process only, unless
// HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\kernel
// GlobalTimerResolutionRequests is 1 (install.ps1 sets it; read at boot).
//
// Built in the guest with the .NET Framework's own compiler:
//   csc /target:winexe /r:System.Windows.Forms.dll /r:System.Drawing.dll lyon-agent.cs

using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Windows.Forms;

static class Native
{
    [StructLayout(LayoutKind.Sequential)]
    public struct POINT { public int X, Y; }

    [StructLayout(LayoutKind.Sequential)]
    public struct CURSORINFO { public int cbSize; public int flags; public IntPtr hCursor; public POINT pt; }

    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }

    [DllImport("user32.dll")] public static extern bool GetCursorInfo(ref CURSORINFO ci);
    [DllImport("user32.dll")] public static extern bool GetClipCursor(out RECT r);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("kernel32.dll", SetLastError = true)] public static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("advapi32.dll", SetLastError = true)] public static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError = true)]
    public static extern bool GetTokenInformation(IntPtr token, int cls, IntPtr info, int size, out int needed);
    [DllImport("advapi32.dll")] public static extern IntPtr GetSidSubAuthorityCount(IntPtr sid);
    [DllImport("advapi32.dll")] public static extern IntPtr GetSidSubAuthority(IntPtr sid, uint index);

    [StructLayout(LayoutKind.Sequential)]
    public struct RAWINPUTDEVICE { public ushort Page, Usage; public uint Flags; public IntPtr Target; }
    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool RegisterRawInputDevices(RAWINPUTDEVICE[] devices, uint n, uint size);
    [DllImport("user32.dll")]
    public static extern uint GetRawInputData(IntPtr h, uint command, byte[] data, ref uint size, uint headerSize);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [DllImport("user32.dll")] public static extern bool AddClipboardFormatListener(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern uint GetClipboardSequenceNumber();
    [DllImport("kernel32.dll")] public static extern IntPtr GlobalLock(IntPtr h);
    [DllImport("kernel32.dll")] public static extern bool GlobalUnlock(IntPtr h);
    [DllImport("kernel32.dll")] public static extern UIntPtr GlobalSize(IntPtr h);
    [DllImport("ole32.dll")] public static extern void ReleaseStgMedium(ref System.Runtime.InteropServices.ComTypes.STGMEDIUM m);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    public static extern IntPtr CreateFile(string name, uint access, uint share, IntPtr security,
                                           uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool ReadFile(IntPtr h, IntPtr buf, int n, IntPtr read, IntPtr ov);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool WriteFile(IntPtr h, IntPtr buf, int n, IntPtr written, IntPtr ov);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool GetOverlappedResult(IntPtr h, IntPtr ov, out int n, bool wait);
    [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr h);
    [DllImport("winmm.dll")] public static extern uint timeBeginPeriod(uint ms);
    [DllImport("kernel32.dll")] public static extern IntPtr GetCurrentProcess();

    [StructLayout(LayoutKind.Sequential)]
    public struct PowerThrottlingState { public uint Version, ControlMask, StateMask; }
    public const int ProcessPowerThrottling = 4;
    public const uint IgnoreTimerResolution = 4; // PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
    [DllImport("kernel32.dll")]
    public static extern bool SetProcessInformation(IntPtr process, int infoClass, ref PowerThrottlingState info, int size);
    [DllImport("kernel32.dll")] public static extern bool CancelIoEx(IntPtr h, IntPtr ov);
    [DllImport("kernel32.dll")] public static extern IntPtr CreateEvent(IntPtr sec, bool manual, bool initial, IntPtr name);
}

// The port, opened once for reading and writing. Overlapped, so a read
// waiting for the host does not hold writes up (synchronous I/O on one
// handle is serialised).
class Port
{
    const string Name = @"\\.\Global\org.lyonvgpu.agent.0";
    static readonly IntPtr Invalid = new IntPtr(-1);
    readonly object gate = new object();
    IntPtr handle = Invalid;

    public IntPtr Open()
    {
        lock (gate)
        {
            if (handle == Invalid)
                handle = Native.CreateFile(Name, 0xC0000000 /* read, write */, 0, IntPtr.Zero,
                                           3 /* existing */, 0x40000000 /* overlapped */, IntPtr.Zero);
            return handle;
        }
    }

    public void Broken(IntPtr h)
    {
        lock (gate)
        {
            if (handle == h && h != Invalid)
            {
                Native.CancelIoEx(h, IntPtr.Zero);
                Native.CloseHandle(h);
                handle = Invalid;
            }
        }
    }

    // One I/O at a time per direction, each with its own OVERLAPPED and
    // buffer in unmanaged memory (they must not move while it runs).
    public class Direction
    {
        readonly IntPtr ov = Marshal.AllocHGlobal(32);
        readonly IntPtr ev = Native.CreateEvent(IntPtr.Zero, true, false, IntPtr.Zero);
        public readonly IntPtr Buffer = Marshal.AllocHGlobal(64 * 1024);
        public const int Size = 64 * 1024;

        public int Run(IntPtr h, bool write, int n)
        {
            for (int i = 0; i < 24; i += 8) Marshal.WriteInt64(ov, i, 0);
            Marshal.WriteIntPtr(ov, 24, ev);
            bool ok = write ? Native.WriteFile(h, Buffer, n, IntPtr.Zero, ov)
                            : Native.ReadFile(h, Buffer, n, IntPtr.Zero, ov);
            if (!ok && Marshal.GetLastWin32Error() != 997 /* pending */)
                return -1;
            int done;
            return Native.GetOverlappedResult(h, ov, out done, true) ? done : -1;
        }
    }
}

static class Agent
{
    const int MaxPayload = 32 << 20;
    static readonly Port port = new Port();
    static readonly ConcurrentQueue<string> outbox = new ConcurrentQueue<string>();
    static readonly AutoResetEvent wake = new AutoResetEvent(false);
    static volatile string pointerLine;
    static volatile bool pointerChanged;
    static ClipWindow clip;

    [STAThread]
    static void Main()
    {
        // Per-monitor v2: positions in the desktop's pixels, the scanout's.
        try { Native.SetProcessDpiAwarenessContext(new IntPtr(-4)); } catch (EntryPointNotFoundException) { }
        HoldTimer();
        Files.Clean();
        clip = new ClipWindow();
        new Thread(Writer) { IsBackground = true }.Start();
        new Thread(Reader) { IsBackground = true }.Start();
        new Thread(Pointer) { IsBackground = true }.Start();
        Recentring.Start();
        Application.Run();
    }

    // 1 ms, for the whole guest with GlobalTimerResolutionRequests set; held
    // until the process ends. Windows 11 ignores the requests of a process
    // with no visible window, as this one, unless it opts out of that.
    static void HoldTimer()
    {
        var state = new Native.PowerThrottlingState { Version = 1, ControlMask = Native.IgnoreTimerResolution, StateMask = 0 };
        try { Native.SetProcessInformation(Native.GetCurrentProcess(), Native.ProcessPowerThrottling, ref state, Marshal.SizeOf(state)); }
        catch (EntryPointNotFoundException) { }
        Native.timeBeginPeriod(1);
    }

    // Characters waiting in the outbox: a sender of files waits while it is
    // large.
    public static long Queued;

    public static void Send(string line)
    {
        Interlocked.Add(ref Queued, line.Length);
        outbox.Enqueue(line);
        wake.Set();
    }

    static void Writer()
    {
        var dir = new Port.Direction();
        DateTime lastPointer = DateTime.MinValue;
        while (true)
        {
            wake.WaitOne(1000);
            IntPtr h = port.Open();
            if (h == new IntPtr(-1)) { Thread.Sleep(2000); continue; }
            var lines = new List<string>();
            string p = pointerLine;
            if (p != null && (pointerChanged || DateTime.UtcNow - lastPointer > TimeSpan.FromSeconds(1)))
            {
                pointerChanged = false;
                lastPointer = DateTime.UtcNow;
                lines.Add(p);
            }
            // The outbox in batches, so the pointer's state goes on between
            // the lines of a large transfer.
            int fromOutbox = lines.Count;
            string line;
            while (lines.Count < fromOutbox + 64 && outbox.TryDequeue(out line)) lines.Add(line);
            if (!outbox.IsEmpty) wake.Set();
            bool broken = false;
            for (int i = 0; i < lines.Count; i++)
            {
                string l = lines[i];
                if (i >= fromOutbox) Interlocked.Add(ref Queued, -l.Length);
                if (broken) continue;
                byte[] bytes = Encoding.ASCII.GetBytes(l + "\n");
                for (int off = 0; off < bytes.Length && !broken; )
                {
                    int n = Math.Min(Port.Direction.Size, bytes.Length - off);
                    Marshal.Copy(bytes, off, dir.Buffer, n);
                    int done = dir.Run(h, true, n);
                    if (done <= 0) broken = true;
                    else off += done;
                }
                if (broken) port.Broken(h);
            }
        }
    }

    static void Reader()
    {
        var dir = new Port.Direction();
        var chunk = new byte[Port.Direction.Size];
        var line = new MemoryStream();
        bool overlong = false;
        while (true)
        {
            IntPtr h = port.Open();
            if (h == new IntPtr(-1)) { Thread.Sleep(2000); continue; }
            int n = dir.Run(h, false, Port.Direction.Size);
            if (n < 0) { port.Broken(h); Thread.Sleep(500); continue; }
            if (n == 0) { Thread.Sleep(50); continue; }
            Marshal.Copy(dir.Buffer, chunk, 0, n);
            int start = 0;
            for (int i = 0; i < n; i++)
            {
                if (chunk[i] != (byte)'\n') continue;
                if (!overlong)
                {
                    line.Write(chunk, start, i - start);
                    Handle(Encoding.ASCII.GetString(line.GetBuffer(), 0, (int)line.Length));
                }
                // A large clipboard's line leaves a large buffer: give it back.
                if (line.Capacity > (1 << 20)) line = new MemoryStream(); else line.SetLength(0);
                overlong = false;
                start = i + 1;
            }
            if (!overlong) line.Write(chunk, start, n - start);
            if (line.Length > MaxPayload * 2) { line.SetLength(0); overlong = true; }
        }
    }

    // A host clipboard with files, put on Windows' once they have arrived.
    class PendingClip { public string Text, Html; public byte[] Png, Rtf; public Files.Set Set; public long ImageId; }
    static PendingClip pending;

    static void Handle(string line)
    {
        string[] words = line.Split(' ');
        if (words[0] == "fdir" || words[0] == "fput" || words[0] == "fdata" || words[0] == "fend")
        {
            bool? done = Files.Handle(words);
            var pc = pending;
            if (done.HasValue && pc != null)
            {
                pending = null;
                string[] paths = done.Value ? Files.Paths(pc.Set) : null;
                if (!done.Value) Console.Error.WriteLine("lyon-agent: the host's files did not all arrive");
                if (pc.Text != null || pc.Png != null || pc.Html != null || pc.Rtf != null || pc.ImageId > 0 || (paths != null && paths.Length > 0))
                    clip.BeginInvoke((Action)(() => clip.FromHost(pc.Text, pc.Png, pc.Html, pc.Rtf, paths, pc.ImageId)));
            }
            return;
        }
        if (words[0] == "img")
        {
            long id = -1;
            byte[] png = null;
            foreach (var w in words)
            {
                try
                {
                    if (w.StartsWith("id=")) long.TryParse(w.Substring(3), out id);
                    else if (w.StartsWith("png=")) png = Convert.FromBase64String(w.Substring(4));
                }
                catch (FormatException) { }
            }
            LazyImage.Reply(id, png);
            return;
        }
        if (words[0] == "clip")
        {
            string text = null, html = null;
            byte[] png = null, rtf = null;
            Files.Set set = null;
            long imageId = 0;
            foreach (var w in words)
            {
                int eq = w.IndexOf('=');
                if (eq < 0) continue;
                if (w.StartsWith("img=")) { long.TryParse(w.Substring(4), out imageId); continue; }
                try
                {
                    byte[] data = Convert.FromBase64String(w.Substring(eq + 1));
                    if (data.Length > MaxPayload) continue;
                    if (w.StartsWith("text=")) text = Encoding.UTF8.GetString(data);
                    else if (w.StartsWith("png=")) png = data;
                    else if (w.StartsWith("html=")) html = Encoding.UTF8.GetString(data);
                    else if (w.StartsWith("rtf=")) rtf = data;
                    else if (w.StartsWith("files=")) set = Files.Set.Decode(data);
                }
                catch (FormatException) { }
            }
            if (set != null)
            {
                Files.Start(set.Id);
                pending = new PendingClip { Text = text, Html = html, Png = png, Rtf = rtf, Set = set, ImageId = imageId };
                return;
            }
            Files.Cancel();
            pending = null;
            if (text != null || png != null || html != null || rtf != null || imageId > 0)
                clip.BeginInvoke((Action)(() => clip.FromHost(text, png, html, rtf, null, imageId)));
        }
    }

    static void Pointer()
    {
        string lastState = null;
        var recentring = new Recentring();
        while (true)
        {
            var ci = new Native.CURSORINFO();
            ci.cbSize = Marshal.SizeOf(ci);
            bool known = Native.GetCursorInfo(ref ci);
            bool hidden = known && ((ci.flags & 1) == 0 || ci.hCursor == IntPtr.Zero);

            Native.RECT r;
            bool clipped = false;
            if (Native.GetClipCursor(out r))
            {
                int vx = Native.GetSystemMetrics(76), vy = Native.GetSystemMetrics(77);
                int vw = Native.GetSystemMetrics(78), vh = Native.GetSystemMetrics(79);
                clipped = r.Left > vx || r.Top > vy || r.Right < vx + vw || r.Bottom < vy + vh;
            }

            bool recentre = known && recentring.Poll(ci.pt);
            bool pulled = known && recentring.Pulled;
            string state = (hidden ? "1" : "0") + (clipped ? "1" : "0") + (recentre ? "1" : "0") + (pulled ? "1" : "0");
            pointerLine = string.Format("pointer hidden={0} clipped={1} recentre={2} pulled={3} x={4} y={5}",
                                        hidden ? 1 : 0, clipped ? 1 : 0, recentre ? 1 : 0, pulled ? 1 : 0, ci.pt.X, ci.pt.Y);
            if (state != lastState)
            {
                lastState = state;
                pointerChanged = true;
                wake.Set();
            }
            // While a program holds the cursor, every millisecond: the
            // relative steps come once a frame too, and polls at the same
            // rate can keep missing the moments it is back on its point.
            Thread.Sleep(recentring.Holding ? 1 : 8);
        }
    }

    // Games that turn the mouse into a camera by recentring a cursor that
    // stays visible (or has a blank image), with GetCursorPos/SetCursorPos at
    // each frame: nothing hides, so `hidden` misses them, and an absolute
    // pointer makes them spin (each tablet position counts whole from the
    // centre, tests/guest/pointer/recentre.cs). The tablet's raw input says
    // where each report put the cursor; when the cursor is found elsewhere,
    // something pulled it. Pulls to one point, again and again, are a
    // program recentring. It ends when the cursor stays off that point (the
    // program stopped), or another window comes to the front.
    //
    // Until then the game counts each tablet position whole from the
    // centre, so the camera spun once as capture started. So the first
    // pull already says `pulled`, and so does the cursor moving with no
    // input at all (a game putting it in the middle as it starts): lyon-view
    // then sends relative steps, which the game counts right, and those
    // count as pulls too when the cursor is found back on the point after
    // them. `pulled` ends as `on` does, or when `on` begins.
    internal class Recentring
    {
        const int Near = 2;          // px: the same point
        const int Away = 4;          // px: a report this far from the point pulls
        const int Pulls = 4;         // to the same point, within
        const long Window = 400;     // ms
        const long Free = 150;       // ms off the point: the program stopped

        const long Recent = 150;     // ms of tablet reports the cursor may still be on

        // From the raw-input thread: the last absolute report's target, and
        // how many relative reports have come.
        static long absSeq, absX, absY, absAt, relSeq;
        // The targets of the last reports: the cursor can trail the raw
        // input by several reports when they come every millisecond.
        static readonly object recentLock = new object();
        static readonly int[] recentX = new int[64], recentY = new int[64];
        static readonly long[] recentAt = new long[64];
        static int recentNext;

        static void Remember(int x, int y)
        {
            lock (recentLock)
            {
                recentX[recentNext] = x; recentY[recentNext] = y; recentAt[recentNext] = Environment.TickCount;
                recentNext = (recentNext + 1) % recentX.Length;
            }
        }

        /// Whether a tablet report of the last Recent ms put the cursor there.
        static bool FromTablet(int x, int y)
        {
            long now = Environment.TickCount;
            lock (recentLock)
            {
                for (int i = 0; i < recentX.Length; i++)
                    if (recentAt[i] != 0 && now - recentAt[i] <= Recent
                        && Math.Abs(recentX[i] - x) <= Away && Math.Abs(recentY[i] - y) <= Away)
                        return true;
            }
            return false;
        }

        readonly System.Collections.Generic.List<long> pulls = new System.Collections.Generic.List<long>();
        readonly System.Diagnostics.Stopwatch clock = System.Diagnostics.Stopwatch.StartNew();
        long seenSeq, offSince = -1;
        int px, py;                  // the point pulled to
        bool on, pinned;
        IntPtr front;
        // At the last poll: where the cursor was and how many reports had come.
        long lastAbs = -1, lastRel = -1;
        int lastX = int.MinValue, lastY;
        // The cursor moved with no report to say why: a pull if it is still
        // there at the next poll and no tablet report put it there (the raw
        // input of a report can come after the cursor has moved for it).
        bool cand;
        int candX, candY;

        /// A program pulled the cursor and it stays on that point, without
        /// recentre yet: maybe a recentring game starting.
        public bool Pulled { get { return pinned && !on; } }

        public static void Start()
        {
            var t = new Thread(() =>
            {
                try { new Sink(); Application.Run(); }
                catch (Exception e) { Console.Error.WriteLine("raw input: " + e.Message); }
            });
            t.IsBackground = true;
            t.Start();
        }

        // A message-only window that gets the mouse's raw input in the
        // background (RIDEV_INPUTSINK): it reads, Windows does not wait for it.
        class Sink : NativeWindow
        {
            public Sink()
            {
                CreateHandle(new CreateParams { Parent = new IntPtr(-3) /* HWND_MESSAGE */ });
                var d = new[] { new Native.RAWINPUTDEVICE { Page = 1, Usage = 2, Flags = 0x100, Target = Handle } };
                if (!Native.RegisterRawInputDevices(d, 1, (uint)Marshal.SizeOf(typeof(Native.RAWINPUTDEVICE))))
                    throw new Exception("RegisterRawInputDevices: " + Marshal.GetLastWin32Error());
            }

            readonly byte[] buf = new byte[64];

            protected override void WndProc(ref Message m)
            {
                if (m.Msg == 0x00FF) // WM_INPUT
                {
                    int header = 8 + 2 * IntPtr.Size;
                    uint size = (uint)buf.Length;
                    if (Native.GetRawInputData(m.LParam, 0x10000003, buf, ref size, (uint)header) != uint.MaxValue
                        && BitConverter.ToInt32(buf, 0) == 0 /* RIM_TYPEMOUSE */)
                    {
                        int flags = BitConverter.ToUInt16(buf, header);
                        if ((flags & 1) == 0) // relative
                        {
                            if (BitConverter.ToInt32(buf, header + 12) != 0 || BitConverter.ToInt32(buf, header + 16) != 0)
                                Interlocked.Increment(ref relSeq);
                        }
                        else // MOUSE_MOVE_ABSOLUTE
                        {
                            long lx = BitConverter.ToInt32(buf, header + 12), ly = BitConverter.ToInt32(buf, header + 16);
                            bool virt = (flags & 2) != 0;
                            int vx = virt ? Native.GetSystemMetrics(76) : 0, vy = virt ? Native.GetSystemMetrics(77) : 0;
                            int vw = Native.GetSystemMetrics(virt ? 78 : 0), vh = Native.GetSystemMetrics(virt ? 79 : 1);
                            long x = vx + lx * (vw - 1) / 65535, y = vy + ly * (vh - 1) / 65535;
                            Remember((int)x, (int)y);
                            Interlocked.Exchange(ref absX, x);
                            Interlocked.Exchange(ref absY, y);
                            Interlocked.Exchange(ref absAt, Environment.TickCount);
                            Interlocked.Increment(ref absSeq);
                        }
                    }
                }
                base.WndProc(ref m);
            }
        }

        // Windows gives a background listener no raw input while the window
        // in front belongs to a program above it (one run as administrator:
        // Device Manager, Task Manager, an admin terminal). With no reports,
        // the user's own motion looks like a program moving the cursor, so
        // there the detector says nothing.
        bool blind;
        static readonly int ownLevel = IntegrityLevel(Native.GetCurrentProcess());

        public bool Blind { get { return blind; } }

        /// A program pulls the cursor back (pulled or recentre).
        public bool Holding { get { return on || pinned; } }

        /// The process's mandatory integrity level (e.g. 0x2000 medium,
        /// 0x3000 high), or -1 if its token can't be read.
        static int IntegrityLevel(IntPtr process)
        {
            IntPtr token;
            if (!Native.OpenProcessToken(process, 0x0008 /* TOKEN_QUERY */, out token))
                return -1;
            IntPtr info = Marshal.AllocHGlobal(256);
            try
            {
                int needed;
                if (!Native.GetTokenInformation(token, 25 /* TokenIntegrityLevel */, info, 256, out needed))
                    return -1;
                IntPtr sid = Marshal.ReadIntPtr(info); // TOKEN_MANDATORY_LABEL.Label.Sid
                int n = Marshal.ReadByte(Native.GetSidSubAuthorityCount(sid));
                return n == 0 ? -1 : Marshal.ReadInt32(Native.GetSidSubAuthority(sid, (uint)(n - 1)));
            }
            finally { Marshal.FreeHGlobal(info); Native.CloseHandle(token); }
        }

        static bool CanHearInputFor(IntPtr hwnd)
        {
            uint pid;
            if (hwnd == IntPtr.Zero || Native.GetWindowThreadProcessId(hwnd, out pid) == 0)
                return false; // nothing in front: a secure desktop (UAC) or a switch
            IntPtr h = Native.OpenProcess(0x1000 /* PROCESS_QUERY_LIMITED_INFORMATION */, false, pid);
            if (h == IntPtr.Zero)
                return false;
            try
            {
                int level = IntegrityLevel(h);
                return level >= 0 && ownLevel >= 0 && level <= ownLevel;
            }
            finally { Native.CloseHandle(h); }
        }

        // Every poll: whether a program recentres the cursor now.
        public bool Poll(Native.POINT cur)
        {
            long now = clock.ElapsedMilliseconds;
            IntPtr fg = Native.GetForegroundWindow();
            if (fg != front)
            {
                front = fg; on = false; pinned = false; cand = false; pulls.Clear();
                blind = !CanHearInputFor(fg);
            }
            if (blind)
            {
                lastX = int.MinValue; // start afresh when another window comes in front
                return false;
            }

            long abs = Interlocked.Read(ref absSeq), rel = Interlocked.Read(ref relSeq);
            bool quiet = abs == lastAbs && rel == lastRel;        // no input since the last poll
            bool moved = lastX != int.MinValue && (Math.Abs(cur.X - lastX) > Away || Math.Abs(cur.Y - lastY) > Away);
            bool newRel = lastRel >= 0 && rel != lastRel;
            lastAbs = abs; lastRel = rel; lastX = cur.X; lastY = cur.Y;
            bool atPoint = Math.Abs(cur.X - px) <= Near && Math.Abs(cur.Y - py) <= Near;

            if (on || pinned)
            {
                if (atPoint) offSince = -1;
                else if (offSince < 0) offSince = now;
                else if (now - offSince >= Free) { on = false; pinned = false; pulls.Clear(); }
                if (on) return true;
            }

            if (cand)
            {
                cand = false;
                bool still = Math.Abs(cur.X - candX) <= Near && Math.Abs(cur.Y - candY) <= Near;
                if (still && !FromTablet(candX, candY))
                {
                    Pull(cur, now, true);       // nothing the user did moved it
                    return on;
                }
            }
            if (quiet && moved)
            {
                // The cursor catching up with reports already counted is no pull.
                if (!FromTablet(cur.X, cur.Y)) { cand = true; candX = cur.X; candY = cur.Y; }
            }
            else if (newRel && pinned && cur.X == px && cur.Y == py)
                Pull(cur, now, true);           // relative steps, and it is back on the point, exactly
            else
            {
                long seq = abs;
                if (seq == seenSeq || Environment.TickCount - Interlocked.Read(ref absAt) > 100)
                    return on;
                // Where a recent report put it: the raw input of reports can
                // come before the cursor has moved for them.
                if (FromTablet(cur.X, cur.Y))
                    return on;
                seenSeq = seq;
                Pull(cur, now, false);
            }
            return on;
        }

        // sure: nothing but a program can have put the cursor there. A cursor
        // only away from the tablet's reports pins it at the second pull to
        // the same point (a game recentring does that within a frame or two).
        void Pull(Native.POINT cur, long now, bool sure)
        {
            if (pulls.Count == 0 || Math.Abs(cur.X - px) > Near || Math.Abs(cur.Y - py) > Near)
            {
                pulls.Clear();
                px = cur.X; py = cur.Y;
            }
            offSince = -1;
            pulls.Add(now);
            pulls.RemoveAll(t => now - t > Window);
            if (sure || pulls.Count >= 2) pinned = true;
            if (pulls.Count >= Pulls) on = true;
        }
    }

    // Windows' clipboard: what the user copies goes to the host; what the
    // host sends goes on it.
    class ClipWindow : Form
    {
        uint ourSequence;
        readonly System.Windows.Forms.Timer settle = new System.Windows.Forms.Timer { Interval = 150 };

        public ClipWindow()
        {
            ShowInTaskbar = false;
            CreateHandle();
            Native.AddClipboardFormatListener(Handle);
            // Apps often write the clipboard in several steps: read it once
            // they are done.
            settle.Tick += (s, e) => { settle.Stop(); ToHost(); };
        }

        protected override void WndProc(ref Message m)
        {
            if (m.Msg == 0x031D /* WM_CLIPBOARDUPDATE */ && Native.GetClipboardSequenceNumber() != ourSequence)
            {
                settle.Stop();
                settle.Start();
            }
            base.WndProc(ref m);
        }

        static T Retry<T>(Func<T> f)
        {
            for (int i = 0; ; i++)
            {
                try { return f(); }
                catch (ExternalException) { if (i >= 5) throw; Thread.Sleep(50); }
            }
        }

        void ToHost()
        {
            try
            {
                IDataObject d = Retry(() => Clipboard.GetDataObject());
                if (d == null) return;
                var sb = new StringBuilder("clip");
                if (d.GetDataPresent(DataFormats.UnicodeText))
                {
                    var text = d.GetData(DataFormats.UnicodeText) as string;
                    if (text != null)
                    {
                        byte[] utf8 = Encoding.UTF8.GetBytes(text.Replace("\r\n", "\n"));
                        if (utf8.Length <= MaxPayload) sb.Append(" text=").Append(Convert.ToBase64String(utf8));
                    }
                }
                byte[] png = null;
                if (d.GetDataPresent("PNG"))
                {
                    var s = d.GetData("PNG") as MemoryStream;
                    if (s != null) png = s.ToArray();
                }
                if (png == null && d.GetDataPresent(DataFormats.Bitmap))
                {
                    var img = d.GetData(DataFormats.Bitmap) as Image;
                    if (img != null)
                        using (var ms = new MemoryStream()) { img.Save(ms, ImageFormat.Png); png = ms.ToArray(); }
                }
                if (png != null && png.Length <= MaxPayload) sb.Append(" png=").Append(Convert.ToBase64String(png));
                byte[] cf = RawData(d, DataFormats.Html);
                string html = cf != null ? Cf.ToHtml(cf) : null;
                if (html != null)
                {
                    byte[] utf8 = Encoding.UTF8.GetBytes(html);
                    if (utf8.Length <= MaxPayload) sb.Append(" html=").Append(Convert.ToBase64String(utf8));
                }
                byte[] rtf = RawData(d, DataFormats.Rtf);
                if (rtf != null && rtf.Length > 0 && rtf.Length <= MaxPayload) sb.Append(" rtf=").Append(Convert.ToBase64String(rtf));
                string[] drop = d.GetDataPresent(DataFormats.FileDrop, false) ? d.GetData(DataFormats.FileDrop) as string[] : null;
                long generation = Interlocked.Increment(ref Files.OutGeneration);
                if (drop != null && drop.Length > 0)
                {
                    // Walking and reading the files may take a while: not here.
                    string head = sb.ToString();
                    new Thread(() => Files.SendSet(head, drop, generation)) { IsBackground = true }.Start();
                }
                else if (sb.Length > 4) Send(sb.ToString());
            }
            catch (Exception) { }
            Trim();
        }

        // A format's bytes as the app wrote them, trailing NULs dropped: .NET's
        // own reading decodes "HTML Format" and RTF as strings, with
        // encodings that changed between its versions.
        static byte[] RawData(IDataObject d, string format)
        {
            var cd = d as System.Runtime.InteropServices.ComTypes.IDataObject;
            if (cd == null || !d.GetDataPresent(format, false)) return null;
            var fe = new System.Runtime.InteropServices.ComTypes.FORMATETC
            {
                cfFormat = unchecked((short)DataFormats.GetFormat(format).Id),
                dwAspect = System.Runtime.InteropServices.ComTypes.DVASPECT.DVASPECT_CONTENT,
                lindex = -1,
                tymed = System.Runtime.InteropServices.ComTypes.TYMED.TYMED_HGLOBAL,
            };
            System.Runtime.InteropServices.ComTypes.STGMEDIUM m;
            try { cd.GetData(ref fe, out m); }
            catch (Exception) { return null; }
            try
            {
                if (m.tymed != System.Runtime.InteropServices.ComTypes.TYMED.TYMED_HGLOBAL || m.unionmember == IntPtr.Zero) return null;
                ulong size = Native.GlobalSize(m.unionmember).ToUInt64();
                if (size == 0 || size > (ulong)MaxPayload + 4096) return null;
                IntPtr p = Native.GlobalLock(m.unionmember);
                if (p == IntPtr.Zero) return null;
                try
                {
                    var b = new byte[size];
                    Marshal.Copy(p, b, 0, b.Length);
                    int n = b.Length;
                    while (n > 0 && b[n - 1] == 0) n--;
                    Array.Resize(ref b, n);
                    return b;
                }
                finally { Native.GlobalUnlock(m.unionmember); }
            }
            finally { Native.ReleaseStgMedium(ref m); }
        }

        // Copies of a large clipboard are garbage once passed on: the
        // agent idles at a few MiB, not at its largest transfer.
        static void Trim()
        {
            GC.Collect();
            GC.WaitForPendingFinalizers();
            GC.Collect();
        }

        public void FromHost(string text, byte[] png, string html, byte[] rtf, string[] files, long imageId)
        {
            Bitmap bmp = null;
            try
            {
                var d = imageId > 0 ? new LazyImage(imageId) : new DataObject();
                if (text != null) d.SetData(DataFormats.UnicodeText, Regex.Replace(text, "\r?\n", "\r\n"));
                // A stream goes on the clipboard as its bytes, untouched.
                if (html != null) d.SetData(DataFormats.Html, false, new MemoryStream(Cf.FromHtml(html)));
                if (files != null && files.Length > 0)
                {
                    d.SetData(DataFormats.FileDrop, true, files);
                    // DROPEFFECT_COPY: a paste copies, and the staging copy stays.
                    d.SetData("Preferred DropEffect", false, new MemoryStream(BitConverter.GetBytes(1)));
                }
                if (rtf != null)
                {
                    var b = new byte[rtf.Length + 1];
                    Buffer.BlockCopy(rtf, 0, b, 0, rtf.Length);
                    d.SetData(DataFormats.Rtf, false, new MemoryStream(b));
                }
                if (png != null)
                {
                    d.SetData("PNG", false, new MemoryStream(png));
                    using (var s = new MemoryStream(png))
                    using (var img = Image.FromStream(s))
                        bmp = new Bitmap(img);
                    d.SetData(DataFormats.Bitmap, true, bmp);
                }
                // copy: Windows takes the data now (OleFlushClipboard), so
                // nothing here has to outlive this call. Not for an image on
                // request: Windows calls back into it (on this thread) when
                // an app pastes.
                Clipboard.SetDataObject(d, imageId <= 0, 5, 100);
                ourSequence = Native.GetClipboardSequenceNumber();
            }
            catch (Exception) { }
            finally { if (bmp != null) bmp.Dispose(); }
            Trim();
        }
    }
}

// Windows' "HTML Format" (CF_HTML): UTF-8 HTML after a header of byte
// offsets, the copied part marked with <!--StartFragment--> and
// <!--EndFragment--> comments.
static class Cf
{
    const string Meta = "<meta http-equiv=\"content-type\" content=\"text/html; charset=utf-8\">";
    const string Begin = "<!--StartFragment-->", End = "<!--EndFragment-->";

    static long Offset(string head, string key)
    {
        var m = Regex.Match(head, "(?m)^" + key + ":(-?[0-9]{1,10})\r?$");
        long v;
        return m.Success && long.TryParse(m.Groups[1].Value, out v) ? v : -1;
    }

    // The whole document (its head has the styles Office's copies use),
    // or the fragment when there is no document, with a charset Linux
    // apps need: their text/html has no other.
    public static string ToHtml(byte[] cf)
    {
        string head = Encoding.ASCII.GetString(cf, 0, Math.Min(cf.Length, 1024));
        long sh = Offset(head, "StartHTML"), eh = Offset(head, "EndHTML");
        long sf = Offset(head, "StartFragment"), ef = Offset(head, "EndFragment");
        long s, e;
        if (sh >= 0 && eh > sh && sh < cf.Length) { s = sh; e = eh; }
        else if (sf >= 0 && ef > sf && sf < cf.Length) { s = sf; e = ef; }
        else return null;
        e = Math.Min(e, cf.Length);
        string html = Encoding.UTF8.GetString(cf, (int)s, (int)(e - s));
        return html.Trim().Length == 0 ? null : Meta + html;
    }

    // HTML Format for a document or a fragment from the host: the copied
    // part is what the markers say, else the body, else all of it.
    public static byte[] FromHtml(string html)
    {
        string pre, frag, post;
        int b = html.IndexOf(Begin, StringComparison.OrdinalIgnoreCase);
        int e = b >= 0 ? html.IndexOf(End, b, StringComparison.OrdinalIgnoreCase) : -1;
        Match body = Regex.Match(html, "<body[^>]*>", RegexOptions.IgnoreCase);
        int close = body.Success ? html.LastIndexOf("</body", StringComparison.OrdinalIgnoreCase) : -1;
        if (b >= 0 && e > b)
        {
            pre = html.Substring(0, b + Begin.Length);
            frag = html.Substring(b + Begin.Length, e - b - Begin.Length);
            post = html.Substring(e);
        }
        else if (body.Success && close >= body.Index + body.Length)
        {
            int start = body.Index + body.Length;
            pre = html.Substring(0, start) + Begin;
            frag = html.Substring(start, close - start);
            post = End + html.Substring(close);
        }
        else
        {
            pre = "<html><body>\r\n" + Begin;
            frag = html;
            post = End + "\r\n</body>\r\n</html>";
        }
        const string Header = "Version:0.9\r\nStartHTML:{0:D10}\r\nEndHTML:{1:D10}\r\nStartFragment:{2:D10}\r\nEndFragment:{3:D10}\r\n";
        int h = string.Format(Header, 0, 0, 0, 0).Length;
        int p = Encoding.UTF8.GetByteCount(pre), f = Encoding.UTF8.GetByteCount(frag), q = Encoding.UTF8.GetByteCount(post);
        string all = string.Format(Header, h, h + p + f + q, h + p, h + p + f) + pre + frag + post;
        byte[] bytes = Encoding.UTF8.GetBytes(all);
        Array.Resize(ref bytes, bytes.Length + 1);
        return bytes;
    }
}

// Files on the clipboard (the messages are in the header). A received set is
// written to <id>.part in the staging folder and renamed to <id> once
// complete; only the latest set is kept.
static class Files
{
    public const long MaxSetBytes = 4L << 30;
    const int Chunk = 256 << 10;
    const long QueueLimit = 8 << 20;
    // Moves on with each clipboard sent to the host: a set still being sent
    // stops.
    public static long OutGeneration;
    static readonly string Root = Path.Combine(Path.GetTempPath(), "lyon-clipboard");

    public class Set
    {
        public long Id, Total;
        public List<string> Names = new List<string>();

        public string Encode()
        {
            var sb = new StringBuilder(Id + "\t" + Total);
            foreach (var n in Names) sb.Append('\n').Append(n);
            return Convert.ToBase64String(Encoding.UTF8.GetBytes(sb.ToString()));
        }

        public static Set Decode(byte[] data)
        {
            string[] lines = Encoding.UTF8.GetString(data).Split('\n');
            string[] head = lines[0].Split('\t');
            var s = new Set();
            if (head.Length != 2 || !long.TryParse(head[0], out s.Id) || !long.TryParse(head[1], out s.Total)) return null;
            for (int i = 1; i < lines.Length; i++) if (lines[i].Length > 0) s.Names.Add(lines[i]);
            return s.Names.Count > 0 ? s : null;
        }
    }

    static readonly string[] Reserved = { "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6",
        "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9" };

    // A name Windows takes, made from a host name: null for one that climbs
    // out of the set. Characters Windows refuses become '_'; it drops
    // trailing dots and spaces, so they go; device names get a '_' in front.
    public static string SafeName(string p)
    {
        if (p.Length == 0 || p == "." || p == "..") return null;
        var sb = new StringBuilder(p.Length);
        foreach (char ch in p) sb.Append(ch < 32 || "<>:\"/\\|?*".IndexOf(ch) >= 0 ? '_' : ch);
        string s = sb.ToString().TrimEnd(' ', '.');
        if (s.Length == 0) s = "_";
        if (Array.IndexOf(Reserved, s.Split('.')[0].TrimEnd(' ').ToUpperInvariant()) >= 0) s = "_" + s;
        return s;
    }

    public static string SafePath(string rel)
    {
        string[] parts = rel.Split('/');
        for (int i = 0; i < parts.Length; i++)
        {
            parts[i] = SafeName(parts[i]);
            if (parts[i] == null) return null;
        }
        return string.Join("\\", parts);
    }

    // Receiving, on the reader thread.
    static long curId = -1;
    static string curPart;
    static FileStream curFile;
    static long curLeft;
    static bool curFailed;

    public static void Clean()
    {
        try { if (Directory.Exists(Root)) Directory.Delete(Root, true); } catch (Exception) { }
    }

    static string SetDir(long id) { return Path.Combine(Root, id.ToString()); }

    static void CloseFile()
    {
        if (curFile == null) return;
        try { curFile.Dispose(); } catch (Exception) { }
        curFile = null;
    }

    // A new set: earlier ones go.
    public static void Start(long id)
    {
        Cancel();
        curFailed = false;
        try
        {
            if (Directory.Exists(Root))
                foreach (var d in Directory.GetDirectories(Root))
                    try { Directory.Delete(d, true); } catch (Exception) { }
            curPart = Path.Combine(Root, id + ".part");
            Directory.CreateDirectory(curPart);
        }
        catch (Exception) { curFailed = true; }
        curId = id;
    }

    // The clipboard moved on: a set still arriving is dropped.
    public static void Cancel()
    {
        CloseFile();
        if (curId >= 0 && curPart != null) try { Directory.Delete(curPart, true); } catch (Exception) { }
        curId = -1;
    }

    // One fdir, fput, fdata or fend: true or false when it ended the set.
    public static bool? Handle(string[] words)
    {
        long id = -1, size = -1;
        string path = null;
        byte[] b = null;
        bool ok = false;
        for (int i = 1; i < words.Length; i++)
        {
            string w = words[i];
            int eq = w.IndexOf('=');
            if (eq < 0) continue;
            string k = w.Substring(0, eq), v = w.Substring(eq + 1);
            try
            {
                if (k == "id") long.TryParse(v, out id);
                else if (k == "size") long.TryParse(v, out size);
                else if (k == "path") path = Encoding.UTF8.GetString(Convert.FromBase64String(v));
                else if (k == "b") b = Convert.FromBase64String(v);
                else if (k == "ok") ok = v == "1";
            }
            catch (FormatException) { }
        }
        if (curId < 0 || id != curId) return null;
        string safe = path != null ? SafePath(path) : null;
        switch (words[0])
        {
            case "fdir":
                if (curFailed) break;
                if (safe == null) { curFailed = true; break; }
                try { Directory.CreateDirectory(Path.Combine(curPart, safe)); } catch (Exception) { curFailed = true; }
                break;
            case "fput":
                if (curFile != null && curLeft > 0) curFailed = true;
                CloseFile();
                if (curFailed) break;
                if (safe == null || size < 0) { curFailed = true; break; }
                try
                {
                    string target = Path.Combine(curPart, safe);
                    Directory.CreateDirectory(Path.GetDirectoryName(target));
                    var f = new FileStream(target, FileMode.Create, FileAccess.Write, FileShare.None);
                    if (size > 0) { curFile = f; curLeft = size; } else f.Dispose();
                }
                catch (Exception) { curFailed = true; }
                break;
            case "fdata":
                if (curFailed) break;
                if (curFile == null || b == null || b.Length > curLeft) { curFailed = true; break; }
                try
                {
                    curFile.Write(b, 0, b.Length);
                    curLeft -= b.Length;
                    if (curLeft == 0) CloseFile();
                }
                catch (Exception) { curFailed = true; }
                break;
            case "fend":
                bool done = ok && !curFailed && curFile == null;
                CloseFile();
                if (done) try { Directory.Move(curPart, SetDir(curId)); } catch (Exception) { done = false; }
                if (!done) try { Directory.Delete(curPart, true); } catch (Exception) { }
                curId = -1;
                return done;
        }
        return null;
    }

    // A complete set's items, as the clipboard lists them.
    public static string[] Paths(Set s)
    {
        var list = new List<string>();
        foreach (var n in s.Names)
        {
            string safe = SafeName(n);
            if (safe == null) continue;
            string p = Path.Combine(SetDir(s.Id), safe);
            if (File.Exists(p) || Directory.Exists(p)) list.Add(p);
        }
        return list.ToArray();
    }

    // Sending, on a thread of its own: the clip line, then the entries.
    class Entry { public string Rel, Path; public long Size; public bool Dir; }

    static void Walk(List<Entry> entries, Set set, string rel, string path, bool top)
    {
        var attr = File.GetAttributes(path);
        if ((attr & FileAttributes.Directory) != 0)
        {
            // A junction or link inside a folder could loop.
            if ((attr & FileAttributes.ReparsePoint) != 0 && !top) return;
            entries.Add(new Entry { Rel = rel, Dir = true });
            string[] children = Directory.GetFileSystemEntries(path);
            Array.Sort(children, StringComparer.OrdinalIgnoreCase);
            foreach (var c in children) Walk(entries, set, rel + "/" + Path.GetFileName(c), c, false);
        }
        else
        {
            long size = new FileInfo(path).Length;
            set.Total += size;
            entries.Add(new Entry { Rel = rel, Path = path, Size = size });
        }
    }

    static string B64(string s) { return Convert.ToBase64String(Encoding.UTF8.GetBytes(s)); }

    public static void SendSet(string head, string[] paths, long generation)
    {
        var set = new Set { Id = DateTime.UtcNow.Ticks / 10000 };
        var entries = new List<Entry>();
        try
        {
            foreach (var p in paths)
            {
                string full = p.TrimEnd('\\');
                string name = Path.GetFileName(full);
                if (string.IsNullOrEmpty(name)) continue;
                string unique = name;
                for (int n = 2; set.Names.Contains(unique); n++) unique = name + " (" + n + ")";
                Walk(entries, set, unique, full, true);
                set.Names.Add(unique);
            }
        }
        catch (Exception) { set.Names.Clear(); }
        if (Interlocked.Read(ref OutGeneration) != generation) return;
        bool withFiles = set.Names.Count > 0 && set.Total <= MaxSetBytes;
        if (!withFiles)
        {
            if (head.Length > 4) Agent.Send(head);
            return;
        }
        Agent.Send(head + " files=" + set.Encode());
        bool ok = true;
        try
        {
            var buf = new byte[Chunk];
            foreach (var e in entries)
            {
                if (e.Dir) { Agent.Send("fdir id=" + set.Id + " path=" + B64(e.Rel)); continue; }
                using (var f = new FileStream(e.Path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
                {
                    Agent.Send("fput id=" + set.Id + " path=" + B64(e.Rel) + " size=" + e.Size);
                    long left = e.Size;
                    while (left > 0)
                    {
                        if (Interlocked.Read(ref OutGeneration) != generation) throw new OperationCanceledException();
                        while (Interlocked.Read(ref Agent.Queued) > QueueLimit) Thread.Sleep(2);
                        int n = (int)Math.Min(left, Chunk), got = 0;
                        while (got < n)
                        {
                            int r = f.Read(buf, got, n - got);
                            if (r <= 0) throw new EndOfStreamException();
                            got += r;
                        }
                        left -= n;
                        Agent.Send("fdata id=" + set.Id + " b=" + Convert.ToBase64String(buf, 0, n));
                    }
                }
            }
        }
        catch (Exception) { ok = false; }
        Agent.Send("fend id=" + set.Id + " ok=" + (ok ? "1" : "0"));
    }
}

// The host's image, offered with delayed rendering: listed as PNG and Bitmap
// at once, fetched from the host (getimg) when an app pastes. Windows asks on
// the agent's UI thread, which waits here for the reader thread's reply.
class LazyImage : DataObject
{
    static readonly object gate = new object();
    static readonly ManualResetEvent got = new ManualResetEvent(false);
    static long waiting = -1;
    static byte[] reply;

    readonly long id;
    bool loaded;
    Bitmap bmp;

    public LazyImage(long id) { this.id = id; }

    // The reader thread: the host's answer to getimg.
    public static void Reply(long id, byte[] png)
    {
        lock (gate)
        {
            if (id != waiting) return;
            reply = png;
            got.Set();
        }
    }

    static byte[] Fetch(long id)
    {
        lock (gate) { waiting = id; reply = null; got.Reset(); }
        Agent.Send("getimg id=" + id);
        bool answered = got.WaitOne(10000);
        lock (gate) { waiting = -1; return answered ? reply : null; }
    }

    static bool IsImage(string f)
    {
        return f == "PNG" || f == DataFormats.Bitmap || f == DataFormats.Dib || f == typeof(Bitmap).FullName;
    }

    void Load()
    {
        if (loaded) return;
        loaded = true;
        byte[] png = Fetch(id);
        if (png == null) return;
        try
        {
            base.SetData("PNG", false, new MemoryStream(png));
            using (var s = new MemoryStream(png))
            using (var img = Image.FromStream(s))
                bmp = new Bitmap(img);
            base.SetData(DataFormats.Bitmap, true, bmp);
        }
        catch (Exception) { }
    }

    public override object GetData(string format, bool autoConvert)
    {
        if (IsImage(format)) Load();
        return base.GetData(format, autoConvert);
    }

    public override bool GetDataPresent(string format, bool autoConvert)
    {
        if (!loaded && (format == "PNG" || format == DataFormats.Bitmap || (autoConvert && IsImage(format)))) return true;
        return base.GetDataPresent(format, autoConvert);
    }

    public override string[] GetFormats(bool autoConvert)
    {
        var formats = new List<string>(base.GetFormats(autoConvert));
        if (!loaded)
            foreach (var f in new[] { "PNG", DataFormats.Bitmap })
                if (!formats.Contains(f)) formats.Add(f);
        return formats.ToArray();
    }
}

