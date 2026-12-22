// cftest: checks lyon-agent's HTML Format conversion and its clipboard paths in the
// user's session. Built with lyon-agent.cs: csc /main:CfTest ... lyon-agent.cs cftest.cs
using System;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Windows.Forms;

static class CfTest
{
    [DllImport("user32.dll")] static extern bool OpenClipboard(IntPtr h);
    [DllImport("user32.dll")] static extern bool CloseClipboard();
    [DllImport("user32.dll")] static extern IntPtr GetClipboardData(uint f);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterClipboardFormat(string n);
    static int failed;
    static StringBuilder log = new StringBuilder();
    static void Check(bool ok, string what) { log.AppendLine((ok ? "ok   " : "FAIL ") + what); if (!ok) failed++; }

    static byte[] Raw(string format)
    {
        for (int i = 0; i < 20 && !OpenClipboard(IntPtr.Zero); i++) System.Threading.Thread.Sleep(50);
        try
        {
            IntPtr h = GetClipboardData(RegisterClipboardFormat(format));
            if (h == IntPtr.Zero) return null;
            int n = (int)Native.GlobalSize(h).ToUInt64();
            IntPtr p = Native.GlobalLock(h);
            var b = new byte[n]; Marshal.Copy(p, b, 0, n); Native.GlobalUnlock(h);
            return b;
        }
        finally { CloseClipboard(); }
    }

    static long Off(string s, string key) { var m = Regex.Match(s, "(?m)^" + key + ":([0-9]+)\r?$"); return m.Success ? long.Parse(m.Groups[1].Value) : -1; }

    static string Fragment(byte[] cf)
    {
        string head = Encoding.ASCII.GetString(cf, 0, Math.Min(cf.Length, 200));
        long sf = Off(head, "StartFragment"), ef = Off(head, "EndFragment");
        return Encoding.UTF8.GetString(cf, (int)sf, (int)(ef - sf));
    }

    [STAThread]
    static int Main(string[] args)
    {
        const string Meta = "<meta http-equiv=\"content-type\" content=\"text/html; charset=utf-8\">";
        // 1. HTML Format from the host's HTML.
        var cases = new[] {
            new[] { "<b>héllo ✓ 日本</b>", "<b>héllo ✓ 日本</b>" },
            new[] { "<html><head><style>p{color:red}</style></head><body class=\"x\"><p>wörld</p></body></html>", "<p>wörld</p>" },
            new[] { "<meta charset=\"utf-8\"><html><body>\r\n<!--StartFragment--><i>frag ü</i><!--EndFragment-->\r\n</body></html>", "<i>frag ü</i>" },
        };
        foreach (var c in cases)
        {
            byte[] cf = Cf.FromHtml(c[0]);
            string head = Encoding.ASCII.GetString(cf, 0, 120);
            long sh = Off(head, "StartHTML"), eh = Off(head, "EndHTML");
            Check(cf[cf.Length - 1] == 0 && eh == cf.Length - 1, "EndHTML is the end, NUL after: " + c[0].Substring(0, Math.Min(20, c[0].Length)));
            Check(Fragment(cf) == c[1], "fragment offsets select " + c[1]);
            string doc = Encoding.UTF8.GetString(cf, (int)sh, (int)(eh - sh));
            Check(Regex.IsMatch(doc, "<!--StartFragment-->") && Regex.IsMatch(doc, "<!--EndFragment-->"), "markers present");
            // back: the whole document, with the charset meta in front
            byte[] trimmed = new byte[cf.Length - 1]; Array.Copy(cf, trimmed, trimmed.Length);
            Check(Cf.ToHtml(trimmed) == Meta + doc, "ToHtml gives the document back");
        }
        // An app's HTML Format with StartHTML -1 (fragment only).
        string frag = "<u>only ç</u>";
        string hdr = "Version:1.0\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:{0:D10}\r\nEndFragment:{1:D10}\r\n";
        int hl = string.Format(hdr, 0, 0).Length;
        byte[] fo = Encoding.UTF8.GetBytes(string.Format(hdr, hl, hl + Encoding.UTF8.GetByteCount(frag)) + frag);
        Check(Cf.ToHtml(fo) == Meta + frag, "fragment-only HTML Format");
        Check(Cf.ToHtml(Encoding.ASCII.GetBytes("garbage")) == null, "garbage gives nothing");

        // 2. The clipboard: FromHost puts it on, RawData and Win32 read it back.
        Type cw = typeof(Agent).GetNestedType("ClipWindow", BindingFlags.NonPublic);
        object w = Activator.CreateInstance(cw);
        string html = "<p>lyon clipboard test: <b>bold</b> ünïcode ✓</p>";
        byte[] rtf = Encoding.ASCII.GetBytes("{\\rtf1\\ansi lyon clipboard test: {\\b bold} \\u252?}");
        cw.GetMethod("FromHost").Invoke(w, new object[] { "lyon clipboard test", null, html, rtf, null, 0L });
        byte[] cfRaw = Raw("HTML Format");
        Check(cfRaw != null && Fragment(cfRaw) == html, "HTML Format on the clipboard, fragment intact");
        byte[] rtfRaw = Raw("Rich Text Format");
        Check(rtfRaw != null && rtfRaw.Length >= rtf.Length && Encoding.ASCII.GetString(rtfRaw, 0, rtf.Length) == Encoding.ASCII.GetString(rtf), "RTF on the clipboard as given");
        Check(Clipboard.GetText() == "lyon clipboard test", "text on the clipboard");
        MethodInfo rd = cw.GetMethod("RawData", BindingFlags.NonPublic | BindingFlags.Static);
        IDataObject d = Clipboard.GetDataObject();
        byte[] h2 = (byte[])rd.Invoke(null, new object[] { d, DataFormats.Html });
        string back = h2 != null ? Cf.ToHtml(h2) : null;
        Check(back != null && back.StartsWith(Meta) && back.Contains(html), "RawData + ToHtml read it back");
        byte[] r2 = (byte[])rd.Invoke(null, new object[] { d, DataFormats.Rtf });
        Check(r2 != null && Encoding.ASCII.GetString(r2) == Encoding.ASCII.GetString(rtf), "RawData reads the RTF back, NUL dropped");
        // .NET's own string reading agrees on the non-ASCII text
        string net = Clipboard.GetText(TextDataFormat.Html);
        log.AppendLine("info .NET's GetText(Html) " + (net.Contains("ünïcode ✓") ? "reads it as UTF-8" : "does not decode it as UTF-8: " + Regex.Match(net, "test: .{0,40}").Value));

        log.AppendLine(failed == 0 ? "DONE 0 failed" : "DONE " + failed + " failed");
        File.WriteAllText(args.Length > 0 ? args[0] : "cftest.txt", log.ToString(), Encoding.UTF8);
        return failed;
    }
}
