// stacksample: where a process's busiest threads spend their wall time.
//
// Suspends each of the process's busiest threads every 2 ms, walks its
// stack with dbghelp (Windows' own, no symbol server: names come from
// export tables, otherwise module+offset), and counts frames. Waiting shows
// as much as running, which is the point: a thread blocked on the host
// stands in a wait under the call that blocked.
//
// Usage: stacksample.exe PROCESSNAME SECONDS OUTFILE [THREADS]
// Built in the guest with the .NET Framework's csc (no SDK):
//   csc /nologo /optimize /platform:x64 /out:stacksample.exe stacksample.cs

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

static class StackSample
{
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenThread(uint access, bool inherit, int tid);
    [DllImport("kernel32.dll")] static extern uint SuspendThread(IntPtr h);
    [DllImport("kernel32.dll")] static extern uint ResumeThread(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetThreadContext(IntPtr h, IntPtr ctx);
    [DllImport("kernel32.dll")] static extern IntPtr GetModuleHandle(string name);
    [DllImport("kernel32.dll")] static extern IntPtr LoadLibrary(string name);
    [DllImport("kernel32.dll")] static extern IntPtr GetProcAddress(IntPtr m, string name);
    [DllImport("kernel32.dll")] static extern bool GetThreadTimes(IntPtr h, out long c, out long e, out long k, out long u);
    [DllImport("winmm.dll")] static extern uint timeBeginPeriod(uint ms);

    [DllImport("dbghelp.dll", SetLastError = true)] static extern bool SymInitialize(IntPtr p, string path, bool invade);
    [DllImport("dbghelp.dll")] static extern uint SymSetOptions(uint o);
    [DllImport("dbghelp.dll")] static extern bool SymRefreshModuleList(IntPtr p);
    [DllImport("dbghelp.dll")] static extern bool SymFromAddr(IntPtr p, ulong addr, out ulong disp, IntPtr info);
    [DllImport("dbghelp.dll")] static extern ulong SymGetModuleBase64(IntPtr p, ulong addr);
    [DllImport("dbghelp.dll")] static extern bool StackWalk64(uint machine, IntPtr p, IntPtr t, IntPtr frame, IntPtr ctx,
        IntPtr readMem, IntPtr funcTable, IntPtr moduleBase, IntPtr translate);
    [DllImport("psapi.dll", CharSet = CharSet.Unicode)] static extern uint GetModuleBaseName(IntPtr p, IntPtr m, StringBuilder s, uint n);

    const int CtxSize = 1232, FrameSize = 264, MaxDepth = 48;

    static IntPtr proc;
    static readonly Dictionary<ulong, string> names = new Dictionary<ulong, string>();
    static readonly Dictionary<ulong, string> modules = new Dictionary<ulong, string>();

    static string Module(ulong addr)
    {
        ulong b = SymGetModuleBase64(proc, addr);
        if (b == 0) return null;
        string n;
        if (!modules.TryGetValue(b, out n)) {
            var sb = new StringBuilder(260);
            GetModuleBaseName(proc, (IntPtr)(long)b, sb, 260);
            n = sb.Length > 0 ? sb.ToString() : "?";
            modules[b] = n;
        }
        return n;
    }

    static string Name(ulong addr)
    {
        string s;
        if (names.TryGetValue(addr, out s)) return s;
        ulong b = SymGetModuleBase64(proc, addr);
        string m = Module(addr) ?? "?";
        IntPtr info = Marshal.AllocHGlobal(88 + 512);
        for (int i = 0; i < 88 + 512; i += 8) Marshal.WriteInt64(info, i, 0);
        Marshal.WriteInt32(info, 0, 88);       // SizeOfStruct
        Marshal.WriteInt32(info, 80, 500);     // MaxNameLen
        ulong disp;
        if (b != 0 && SymFromAddr(proc, addr, out disp, info) && disp < 0x4000) {
            string sym = Marshal.PtrToStringAnsi(info + 84);
            s = m + "!" + sym + "+0x" + disp.ToString("x");
        } else {
            s = b != 0 ? m + "+0x" + (addr - b).ToString("x") : "0x" + addr.ToString("x");
        }
        Marshal.FreeHGlobal(info);
        names[addr] = s;
        return s;
    }

    static bool IsWait(string leaf)
    {
        string[] w = { "NtWait", "ZwWait", "NtDelayExecution", "ZwDelayExecution", "NtRemoveIoCompletion",
                       "NtUserMsgWaitForMultipleObjectsEx", "NtUserGetMessage", "NtUserWaitMessage",
                       "NtAlertThreadByThreadId", "NtWaitForAlertByThreadId", "ZwWaitForAlertByThreadId",
                       "NtSignalAndWaitForSingleObject", "NtYieldExecution", "ZwYieldExecution",
                       "NtGdiDdDDIWaitFor", "NtGdiDdDDIPresent", "D3DKMTWaitFor" };
        return w.Any(x => leaf.Contains(x));
    }

    static int Main(string[] args)
    {
        if (args.Length < 3) { Console.WriteLine("usage: stacksample PROCESSNAME SECONDS OUTFILE [THREADS]"); return 2; }
        var p = Process.GetProcessesByName(args[0]).FirstOrDefault();
        if (p == null) { File.WriteAllText(args[2], "no process " + args[0] + "\r\n"); return 1; }
        double secs = double.Parse(args[1]);
        int nthreads = args.Length > 3 ? int.Parse(args[3]) : 4;
        timeBeginPeriod(1);

        proc = OpenProcess(0x0410 | 0x0010, false, p.Id); // QUERY_INFORMATION | VM_READ
        SymSetOptions(0x2 | 0x4 | 0x10 | 0x200);           // UNDNAME | DEFERRED_LOADS | LOAD_LINES | FAIL_CRITICAL_ERRORS
        SymInitialize(proc, null, true);

        // the busiest threads over the first second
        var before = new Dictionary<int, long>();
        var handles = new Dictionary<int, IntPtr>();
        foreach (ProcessThread t in p.Threads) {
            IntPtr h = OpenThread(0x0002 | 0x0008 | 0x0040 | 0x0800, false, t.Id); // SUSPEND | GET_CONTEXT | QUERY_INFORMATION | QUERY_LIMITED
            if (h == IntPtr.Zero) continue;
            long c, e, k, u; GetThreadTimes(h, out c, out e, out k, out u);
            before[t.Id] = k + u; handles[t.Id] = h;
        }
        Thread.Sleep(1000);
        var busy = new List<KeyValuePair<int, double>>();
        foreach (var kv in handles) {
            long c, e, k, u; GetThreadTimes(kv.Value, out c, out e, out k, out u);
            busy.Add(new KeyValuePair<int, double>(kv.Key, (k + u - before[kv.Key]) / 1e5)); // percent of one core over 1 s
        }
        var chosen = busy.OrderByDescending(x => x.Value).Take(nthreads).ToList();
        SymRefreshModuleList(proc);

        IntPtr dbg = GetModuleHandle("dbghelp.dll");
        IntPtr fta = GetProcAddress(dbg, "SymFunctionTableAccess64"), gmb = GetProcAddress(dbg, "SymGetModuleBase64");
        IntPtr raw = Marshal.AllocHGlobal(CtxSize + 16);
        IntPtr ctx = (IntPtr)(((long)raw + 15) & ~15L);
        IntPtr frame = Marshal.AllocHGlobal(FrameSize);

        var perThread = chosen.ToDictionary(x => x.Key, x => new {
            Samples = new int[1], Waits = new int[1],
            Inclusive = new Dictionary<ulong, int>(), Stacks = new Dictionary<string, int>(), Leaves = new Dictionary<ulong, int>() });

        var sw = Stopwatch.StartNew();
        int rounds = 0;
        while (sw.Elapsed.TotalSeconds < secs) {
            foreach (var c in chosen) {
                IntPtr h = handles[c.Key];
                if (SuspendThread(h) == 0xFFFFFFFF) continue;
                var addrs = new List<ulong>();
                for (int i = 0; i < CtxSize; i += 8) Marshal.WriteInt64(ctx, i, 0);
                Marshal.WriteInt32(ctx, 0x30, 0x10000B); // CONTEXT_FULL (AMD64)
                if (GetThreadContext(h, ctx)) {
                    for (int i = 0; i < FrameSize; i += 8) Marshal.WriteInt64(frame, i, 0);
                    Marshal.WriteInt64(frame, 0, Marshal.ReadInt64(ctx, 0xF8));   // AddrPC = Rip
                    Marshal.WriteInt32(frame, 12, 3);
                    Marshal.WriteInt64(frame, 32, Marshal.ReadInt64(ctx, 0xA0));  // AddrFrame = Rbp
                    Marshal.WriteInt32(frame, 44, 3);
                    Marshal.WriteInt64(frame, 48, Marshal.ReadInt64(ctx, 0x98));  // AddrStack = Rsp
                    Marshal.WriteInt32(frame, 60, 3);
                    while (addrs.Count < MaxDepth &&
                           StackWalk64(0x8664, proc, h, frame, ctx, IntPtr.Zero, fta, gmb, IntPtr.Zero)) {
                        ulong pc = (ulong)Marshal.ReadInt64(frame, 0);
                        if (pc == 0) break;
                        addrs.Add(pc);
                    }
                }
                ResumeThread(h);
                if (addrs.Count == 0) continue;
                var r = perThread[c.Key];
                r.Samples[0]++;
                string leaf = Name(addrs[0]);
                if (IsWait(leaf)) r.Waits[0]++;
                // inclusive by function: the frame's address, rounded to its symbol when there is one
                var seen = new HashSet<string>();
                foreach (var a in addrs) {
                    string n = Name(a);
                    int plus = n.LastIndexOf('+');
                    string fn = n.Contains("!") && plus > 0 ? n.Substring(0, plus) : n;
                    if (seen.Add(fn)) {
                        ulong key = (ulong)fn.GetHashCode() & 0xffffffffUL;
                        int v; r.Inclusive.TryGetValue(key, out v); r.Inclusive[key] = v + 1;
                        names[0xF000000000000000UL | key] = fn;
                    }
                }
                string stack = string.Join(" < ", addrs.Take(10).Select(Name));
                int sv; r.Stacks.TryGetValue(stack, out sv); r.Stacks[stack] = sv + 1;
            }
            rounds++;
            Thread.Sleep(2);
            if (rounds % 500 == 0) SymRefreshModuleList(proc);
        }

        using (var o = new StreamWriter(args[2])) {
            o.WriteLine("process {0} (pid {1}), {2:F1} s, {3} rounds", args[0], p.Id, sw.Elapsed.TotalSeconds, rounds);
            foreach (var c in chosen) {
                var r = perThread[c.Key];
                int n = Math.Max(1, r.Samples[0]);
                o.WriteLine();
                o.WriteLine("=== thread {0}: {1:F0}% of a core in the first second; {2} samples, {3:F0}% in a wait",
                    c.Key, c.Value, r.Samples[0], 100.0 * r.Waits[0] / n);
                o.WriteLine("--- inclusive (% of samples with the function on the stack)");
                foreach (var kv in r.Inclusive.OrderByDescending(x => x.Value).Take(45))
                    o.WriteLine("{0,6:F1}%  {1}", 100.0 * kv.Value / n, names[0xF000000000000000UL | kv.Key]);
                o.WriteLine("--- top stacks (innermost first, 10 frames)");
                foreach (var kv in r.Stacks.OrderByDescending(x => x.Value).Take(14))
                    o.WriteLine("{0,6:F1}%  {1}", 100.0 * kv.Value / n, kv.Key);
            }
        }
        return 0;
    }
}
