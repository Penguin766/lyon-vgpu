// lazytest: checks lyon-agent's image on request (class LazyImage): offered at once, fetched
// only when another process pastes. Built with lyon-agent.cs:
//   csc /target:winexe /main:LazyTest /r:System.Windows.Forms.dll /r:System.Drawing.dll /out:lazytest.exe lyon-agent.cs lazytest.cs
//   lazytest.exe OUT          (in the user's session, with lyon-agent stopped: it would paste it too)
using System;
using System.Collections.Concurrent;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;

static class LazyTest
{
    [DllImport("user32.dll")] static extern bool OpenClipboard(IntPtr h);
    [DllImport("user32.dll")] static extern bool CloseClipboard();
    [DllImport("user32.dll")] static extern IntPtr GetClipboardData(uint f);
    [DllImport("user32.dll")] static extern bool IsClipboardFormatAvailable(uint f);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterClipboardFormat(string n);

    static readonly StringBuilder log = new StringBuilder();
    static int failed;
    static void Check(bool ok, string what) { lock (log) log.AppendLine((ok ? "ok   " : "FAIL ") + what); if (!ok) failed++; }

    // The pasting side: another process, reading as apps do.
    static int Read(string outFile)
    {
        var sb = new StringBuilder();
        var sw = Stopwatch.StartNew();
        uint pngFormat = RegisterClipboardFormat("PNG");
        sb.AppendLine("formats PNG=" + IsClipboardFormatAvailable(pngFormat) + " CF_BITMAP=" + IsClipboardFormatAvailable(2) + " CF_DIB=" + IsClipboardFormatAvailable(8) + " CF_UNICODETEXT=" + IsClipboardFormatAvailable(13));
        long pngLen = -1; bool dib = false;
        for (int i = 0; i < 20 && !OpenClipboard(IntPtr.Zero); i++) Thread.Sleep(50);
        try
        {
            IntPtr h = GetClipboardData(pngFormat);
            if (h != IntPtr.Zero) pngLen = (long)Native.GlobalSize(h).ToUInt64();
            dib = GetClipboardData(8) != IntPtr.Zero;
        }
        finally { CloseClipboard(); }
        sb.AppendLine("png " + pngLen + " dib " + dib + " after " + sw.ElapsedMilliseconds + " ms");
        Image img = Clipboard.GetImage();
        sb.AppendLine("image " + (img == null ? "none" : img.Width + "x" + img.Height));
        sb.AppendLine("text " + Clipboard.GetText());
        File.WriteAllText(outFile, sb.ToString());
        return 0;
    }

    [STAThread]
    static int Main(string[] args)
    {
        if (args.Length == 2 && args[0] == "read") return Read(args[1]);
        string outFile = args[0], readFile = outFile + ".read";
        File.Delete(readFile);

        var bmp = new Bitmap(1920, 1080);
        using (var g = Graphics.FromImage(bmp)) { g.Clear(Color.SteelBlue); g.FillEllipse(Brushes.Orange, 400, 200, 900, 600); }
        byte[] png; using (var ms = new MemoryStream()) { bmp.Save(ms, ImageFormat.Png); png = ms.ToArray(); }

        var outbox = (ConcurrentQueue<string>)typeof(Agent).GetField("outbox", BindingFlags.NonPublic | BindingFlags.Static).GetValue(null);
        Type cw = typeof(Agent).GetNestedType("ClipWindow", BindingFlags.NonPublic);
        object w = Activator.CreateInstance(cw);
        cw.GetMethod("FromHost").Invoke(w, new object[] { "lazy test", null, null, null, null, 42L });
        var sw = Stopwatch.StartNew();
        long asked = -1, readerStarted = -1;
        Process reader = null;

        // The host and the agent's reader thread: answer getimg, a little later. Not on
        // the UI thread, which waits in the fetch while another process pastes.
        new Thread(() =>
        {
            while (true)
            {
                string line;
                while (outbox.TryDequeue(out line))
                    if (line == "getimg id=42" && Interlocked.Read(ref asked) < 0)
                    {
                        Interlocked.Exchange(ref asked, sw.ElapsedMilliseconds);
                        Thread.Sleep(100);
                        LazyImage.Reply(42, png);
                    }
                Thread.Sleep(5);
            }
        }) { IsBackground = true }.Start();

        var timer = new System.Windows.Forms.Timer { Interval = 10 };
        timer.Tick += (s, e) =>
        {
            if (reader == null && sw.ElapsedMilliseconds > 1000)
            {
                Check(Interlocked.Read(ref asked) < 0, "nothing asked for the image in its first second");
                readerStarted = sw.ElapsedMilliseconds;
                reader = Process.Start(Assembly.GetExecutingAssembly().Location, "read \"" + readFile + "\"");
            }
            if (reader != null && reader.HasExited)
            {
                timer.Stop();
                string r = File.Exists(readFile) ? File.ReadAllText(readFile) : "";
                log.Append(r);
                Check(asked >= readerStarted, "asked once another process pasted (" + (asked - readerStarted) + " ms after it started)");
                Check(r.Contains("PNG=True") && r.Contains("CF_DIB=True"), "PNG and CF_DIB listed before the fetch");
                Check(r.Contains("png " + png.Length + " "), "the pasted PNG is the host's " + png.Length + " bytes");
                Check(r.Contains("dib True"), "CF_DIB renders");
                Check(r.Contains("image 1920x1080"), "Clipboard.GetImage gives the image");
                Check(r.Contains("text lazy test"), "the text came along");
                log.AppendLine(failed == 0 ? "DONE 0 failed" : "DONE " + failed + " failed");
                File.WriteAllText(outFile, log.ToString());
                Application.Exit();
            }
            if (sw.ElapsedMilliseconds > 30000) { log.AppendLine("TIMEOUT"); File.WriteAllText(outFile, log.ToString()); Application.Exit(); }
        };
        timer.Start();
        Application.Run();
        Clipboard.Clear();
        return failed;
    }
}
