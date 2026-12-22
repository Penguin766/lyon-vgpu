// A stand-in for a game that turns the mouse into a camera by recentring
// the cursor: at each frame it reads where the cursor went, counts the
// motion from the window's centre, and puts the cursor back there
// (GetCursorPos / SetCursorPos, as many older and some newer games do).
// The cursor stays visible, or has a blank image, or is hidden, so it shows
// what lyon-agent sees in each case.
//
//   recentre.exe [visible|blank|hidden] [SECONDS] [LOG]
//
// Logs a line every 100 ms ("t=<ms> yaw=<px> pitch=<px> frames=<n>") and,
// at the end, "done yaw=... pitch=... frames=... moves=...". Esc ends it.
// Built in the guest with the .NET Framework's csc (tests/guest/pointer).
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows.Forms;

static class N
{
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern int ShowCursor(bool show);
    [DllImport("user32.dll")] public static extern IntPtr CreateCursor(IntPtr inst, int hx, int hy, int w, int h, byte[] and, byte[] xor);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
}

class Recentre : Form
{
    readonly string mode;
    readonly DateTime end;
    readonly Stopwatch clock = Stopwatch.StartNew();
    readonly TextWriter log;
    readonly Label label = new Label { Dock = DockStyle.Fill, Font = new Font("Segoe UI", 18), ForeColor = Color.White, TextAlign = ContentAlignment.MiddleCenter };
    long yaw, pitch, frames, moves, lastLog;
    bool started;

    Recentre(string mode, int seconds, TextWriter log)
    {
        this.mode = mode; this.log = log;
        end = DateTime.Now.AddSeconds(seconds);
        Text = "lyon recentre test (" + mode + ")";
        BackColor = Color.FromArgb(70, 30, 20);
        StartPosition = FormStartPosition.CenterScreen;
        ClientSize = new Size(1280, 720);
        TopMost = true; KeyPreview = true;
        Controls.Add(label);
        KeyDown += (s, e) => { if (e.KeyCode == Keys.Escape) Close(); };
        if (mode == "blank")
        {
            // A 32x32 cursor that draws nothing: AND mask all ones, XOR all zeros.
            var and = new byte[128]; var xor = new byte[128];
            for (int i = 0; i < and.Length; i++) and[i] = 0xFF;
            Cursor = new Cursor(N.CreateCursor(IntPtr.Zero, 0, 0, 32, 32, and, xor));
            label.Cursor = Cursor;
        }
        Shown += (s, e) =>
        {
            N.SetForegroundWindow(Handle); Activate();
            if (mode == "hidden") N.ShowCursor(false);
            var c = Centre(); N.SetCursorPos(c.X, c.Y);
            started = true;
        };
        // 10 ms: SetTimer's floor, a 100 fps game.
        var t = new Timer { Interval = 10 };
        t.Tick += (s, e) => Frame();
        t.Start();
    }

    Point Centre() { return PointToScreen(new Point(ClientSize.Width / 2, ClientSize.Height / 2)); }

    void Frame()
    {
        if (!started) return;
        if (DateTime.Now > end) { Close(); return; }
        frames++;
        if (Form.ActiveForm == this)
        {
            N.POINT p; N.GetCursorPos(out p);
            var c = Centre();
            int dx = p.X - c.X, dy = p.Y - c.Y;
            if (dx != 0 || dy != 0)
            {
                yaw += dx; pitch += dy; moves++;
                N.SetCursorPos(c.X, c.Y);
            }
        }
        long ms = clock.ElapsedMilliseconds;
        if (ms - lastLog >= 100)
        {
            lastLog = ms;
            label.Text = string.Format("{0}: yaw {1}  pitch {2}", mode, yaw, pitch);
            if (log != null) { log.WriteLine("t={0} yaw={1} pitch={2} frames={3}", ms, yaw, pitch, frames); log.Flush(); }
        }
    }

    protected override void OnFormClosed(FormClosedEventArgs e)
    {
        if (log != null) { log.WriteLine("done yaw={0} pitch={1} frames={2} moves={3}", yaw, pitch, frames, moves); log.Flush(); }
        base.OnFormClosed(e);
    }

    [STAThread]
    static void Main(string[] args)
    {
        try { N.SetProcessDpiAwarenessContext(new IntPtr(-4)); } catch (EntryPointNotFoundException) { }
        string mode = args.Length > 0 ? args[0] : "visible";
        int seconds = args.Length > 1 ? int.Parse(args[1]) : 60;
        TextWriter log = args.Length > 2 ? new StreamWriter(args[2], false) : null;
        Application.EnableVisualStyles();
        Application.Run(new Recentre(mode, seconds, log));
        if (log != null) log.Close();
    }
}
