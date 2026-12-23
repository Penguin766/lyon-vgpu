// Runs lyon-agent's recentring detection on its own and logs each change:
//   watch.exe SECONDS LOG [v]     (v: each tablet report and foreground change too)
// The current state also goes to LOG.state, rewritten at each change.
// Built with lyon-agent.cs (/main:RecentreWatch); run in the user's session
// beside recentre.exe (tests/guest/pointer).
using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

static class RecentreWatch
{
    static System.Reflection.FieldInfo F(string name)
    {
        return typeof(Agent.Recentring).GetField(name, System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Static);
    }

    static void Main(string[] args)
    {
        try { Native.SetProcessDpiAwarenessContext(new IntPtr(-4)); } catch (EntryPointNotFoundException) { }
        int seconds = int.Parse(args[0]);
        using (var log = new StreamWriter(new FileStream(args[1], FileMode.Create, FileAccess.Write, FileShare.ReadWrite)))
        {
            Agent.Recentring.Start();
            var r = new Agent.Recentring();
            var clock = Stopwatch.StartNew();
            bool last = false, lastPulled = false, stateDirty = true, verbose = args.Length > 2;
            long lastSeq = -1; IntPtr lastFg = IntPtr.Zero;
            log.WriteLine("t=0 recentre=0"); log.Flush();
            while (clock.ElapsedMilliseconds < seconds * 1000L)
            {
                var ci = new Native.CURSORINFO();
                ci.cbSize = Marshal.SizeOf(ci);
                Native.GetCursorInfo(ref ci);
                bool on = r.Poll(ci.pt);
                if (verbose)
                {
                    long seq = (long)F("absSeq").GetValue(null);
                    IntPtr fg = Native.GetForegroundWindow();
                    if (seq != lastSeq || fg != lastFg)
                    {
                        log.WriteLine("t={0} seq={1} target={2},{3} cursor={4},{5} fg={6:X}{7}",
                                      clock.ElapsedMilliseconds, seq, F("absX").GetValue(null), F("absY").GetValue(null),
                                      ci.pt.X, ci.pt.Y, fg.ToInt64(), r.Blind ? " blind" : "");
                        log.Flush(); // a reader may stop it any time
                        lastSeq = seq; lastFg = fg;
                    }
                }
                bool pulled = r.Pulled;
                if (on != last || pulled != lastPulled)
                {
                    log.WriteLine("t={0} recentre={1} pulled={2} at {3},{4}", clock.ElapsedMilliseconds, on ? 1 : 0, pulled ? 1 : 0, ci.pt.X, ci.pt.Y);
                    log.Flush();
                    last = on; lastPulled = pulled; stateDirty = true;
                }
                // The state alone, in a file closed after each write, for a
                // reader that can't share a file being written (QEMU's guest
                // agent): LOG.state.
                if (stateDirty)
                {
                    try { File.WriteAllText(args[1] + ".state", string.Format("recentre={0} pulled={1}\n", on ? 1 : 0, pulled ? 1 : 0)); stateDirty = false; }
                    catch (IOException) { }
                }
                Thread.Sleep(r.Holding ? 1 : 8); // as lyon-agent polls
            }
            log.WriteLine("done"); 
        }
    }
}
