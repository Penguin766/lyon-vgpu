// filestest: checks lyon-agent's file sets (class Files). Built with lyon-agent.cs:
//   csc /main:FilesTest /r:System.Windows.Forms.dll /r:System.Drawing.dll /out:filestest.exe lyon-agent.cs filestest.cs
//   filestest.exe LINES MANIFEST OUT
// LINES and MANIFEST come from lyon-view's sender (crates/lyon-view: LYON_FILES_EXPORT=DIR
// cargo test export_lines -- --ignored). Its staging folder is the running user's %TEMP%,
// so run it as another user (SYSTEM, through the guest agent) than the one lyon-agent runs as.
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Text;

static class FilesTest
{
    static int failed;
    static readonly StringBuilder log = new StringBuilder();
    static void Check(bool ok, string what) { log.AppendLine((ok ? "ok   " : "FAIL ") + what); if (!ok) failed++; }

    static ulong Fnv(byte[] b) { ulong h = 0xcbf29ce484222325; foreach (byte x in b) { h ^= x; h *= 0x100000001b3; } return h; }
    static string B64(string s) { return Convert.ToBase64String(Encoding.UTF8.GetBytes(s)); }
    static string Root { get { return Path.Combine(Path.GetTempPath(), "lyon-clipboard"); } }

    static List<string> Drain()
    {
        var q = (ConcurrentQueue<string>)typeof(Agent).GetField("outbox", BindingFlags.NonPublic | BindingFlags.Static).GetValue(null);
        var l = new List<string>(); string s;
        while (q.TryDequeue(out s)) l.Add(s);
        return l;
    }

    static Files.Set SetOf(string clipLine)
    {
        foreach (var w in clipLine.Split(' '))
            if (w.StartsWith("files=")) return Files.Set.Decode(Convert.FromBase64String(w.Substring(6)));
        return null;
    }

    static bool? Feed(IEnumerable<string> lines)
    {
        bool? end = null;
        foreach (var l in lines)
        {
            string[] w = l.Split(' ');
            if (w[0] == "clip") continue;
            var r = Files.Handle(w);
            if (r.HasValue) end = r;
        }
        return end;
    }

    // relative path -> FNV of the file, or "d" for a folder
    static SortedDictionary<string, string> Tree(string dir)
    {
        var t = new SortedDictionary<string, string>(StringComparer.Ordinal);
        foreach (var e in Directory.GetFileSystemEntries(dir, "*", SearchOption.AllDirectories))
            t[e.Substring(dir.Length + 1)] = Directory.Exists(e) ? "d" : Fnv(File.ReadAllBytes(e)).ToString("x16");
        return t;
    }

    static int Main(string[] args)
    {
        // 1. Names Windows takes.
        var names = new[] { new[] { "a:b?.txt", "a_b_.txt" }, new[] { "CON", "_CON" }, new[] { "con.txt", "_con.txt" },
            new[] { "x. ", "x" }, new[] { "...", "_" }, new[] { "COM1.log", "_COM1.log" }, new[] { "ok näme.txt", "ok näme.txt" },
            new[] { "..", null }, new[] { "", null }, new[] { "tab\there", "tab_here" } };
        foreach (var n in names) Check(Files.SafeName(n[0]) == n[1], "SafeName(" + n[0] + ") = " + (n[1] ?? "null"));
        Check(Files.SafePath("a/../b") == null && Files.SafePath("/abs") == null && Files.SafePath("a/b") == "a\\b", "SafePath refuses climbing and roots");

        // 2. lyon-view's sender's lines.
        string[] lines = File.ReadAllLines(args[0], Encoding.UTF8);
        Files.Set set = SetOf(lines[0]);
        Check(set != null && set.Id == 777 && set.Names.Count == 2, "the host's clip line names the set");
        Files.Start(set.Id);
        bool? end = Feed(lines);
        Check(end == true, "the host's set arrives complete");
        string setDir = Path.Combine(Root, set.Id.ToString());
        foreach (var m in File.ReadAllLines(args[1], Encoding.UTF8))
        {
            if (m.Length < 3) continue;
            string[] f = m.Substring(2).Split('\t');
            string p = Path.Combine(setDir, Files.SafePath(f[0]));
            if (m[0] == 'd') Check(Directory.Exists(p), "folder " + f[0]);
            else Check(File.Exists(p) && new FileInfo(p).Length == long.Parse(f[1]) && Fnv(File.ReadAllBytes(p)).ToString("x16") == f[2], "file " + f[0] + " (" + f[1] + " bytes)");
        }
        string[] paths = Files.Paths(set);
        Check(paths.Length == 2 && paths[0].EndsWith("\\777\\dïr") && paths[1].EndsWith("\\777\\_CON.txt"), "Paths: " + string.Join(", ", paths));
        Check(!Directory.Exists(Path.Combine(Root, "777.part")), "no .part left");

        // 3. Our own sender to our own receiver.
        string src = Path.Combine(Path.GetTempPath(), "filestest-src");
        if (Directory.Exists(src)) Directory.Delete(src, true);
        Directory.CreateDirectory(Path.Combine(src, "fold\\empty"));
        Directory.CreateDirectory(Path.Combine(src, "fold\\deep\\er"));
        var big = new byte[700000]; new Random(5).NextBytes(big);
        File.WriteAllBytes(Path.Combine(src, "fold\\deep\\er\\big.bin"), big);
        File.WriteAllBytes(Path.Combine(src, "fold\\zero"), new byte[0]);
        File.WriteAllText(Path.Combine(src, "ünï.txt"), "unicode");
        Drain();
        Files.SendSet("clip text=aGk=", new[] { Path.Combine(src, "fold"), Path.Combine(src, "ünï.txt") }, System.Threading.Interlocked.Read(ref Files.OutGeneration));
        var sent = Drain();
        Check(sent.Count > 0 && sent[0].StartsWith("clip text=aGk= files="), "SendSet's first line is the clip with files");
        Check(sent[sent.Count - 1].EndsWith(" ok=1"), "SendSet ends ok");
        Files.Set own = SetOf(sent[0]);
        Check(own != null && own.Total == big.Length + 7 && string.Join("|", own.Names.ToArray()) == "fold|ünï.txt", "set header: " + (own == null ? "none" : own.Total + " bytes"));
        Files.Start(own.Id);
        Check(Feed(sent) == true, "own set arrives complete");
        var a = Tree(src); var b = Tree(Path.Combine(Root, own.Id.ToString()));
        Check(a.Count == b.Count && string.Join(";", new List<string>(a.Keys).ToArray()) == string.Join(";", new List<string>(b.Keys).ToArray())
              && string.Join(";", new List<string>(a.Values).ToArray()) == string.Join(";", new List<string>(b.Values).ToArray()), "received tree equals the source (" + a.Count + " entries)");
        Check(!Directory.Exists(Path.Combine(Root, "777")), "the earlier set went");

        // 4. A stale send sends nothing.
        long gen = System.Threading.Interlocked.Increment(ref Files.OutGeneration);
        Files.SendSet("clip text=aGk=", new[] { Path.Combine(src, "ünï.txt") }, gen - 1);
        Check(Drain().Count == 0, "a stale SendSet sends nothing");

        // 5. Hostile or short sets fail and leave nothing.
        Files.Start(5);
        Feed(new[] { "fput id=5 path=" + B64("../evil.txt") + " size=0" });
        Check(Feed(new[] { "fend id=5 ok=1" }) == false && !File.Exists(Path.Combine(Root, "evil.txt")) && !Directory.Exists(Path.Combine(Root, "5")), "a climbing path fails the set");
        Files.Start(6);
        Feed(new[] { "fput id=6 path=" + B64("x") + " size=10", "fdata id=6 b=" + Convert.ToBase64String(new byte[4]), "fput id=99 path=" + B64("y") + " size=0" });
        Check(Feed(new[] { "fend id=6 ok=1" }) == false && !Directory.Exists(Path.Combine(Root, "6")) && !Directory.Exists(Path.Combine(Root, "6.part")), "a short file fails the set");
        Files.Start(7);
        Feed(new[] { "fput id=7 path=" + B64("x") + " size=1", "fdata id=7 b=AA==" });
        Files.Cancel();
        Check(!Directory.Exists(Path.Combine(Root, "7.part")) && Feed(new[] { "fend id=7 ok=1" }) == null, "a cancelled set is dropped");

        Directory.Delete(src, true);
        Files.Clean();
        log.AppendLine(failed == 0 ? "DONE 0 failed" : "DONE " + failed + " failed");
        File.WriteAllText(args[2], log.ToString(), Encoding.UTF8);
        return failed;
    }
}
