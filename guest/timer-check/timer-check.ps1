# Reports the guest's timer: the resolution Windows runs at now, and how
# long Sleep(1) lasts in a process that asks for nothing (this one).
# lyon-agent asks for 1 ms for the whole guest; see docs/architecture.md.
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class LyonTimer {
    [DllImport("ntdll.dll")] public static extern int NtQueryTimerResolution(out uint coarsest, out uint finest, out uint current);
    [DllImport("kernel32.dll")] public static extern void Sleep(uint ms);
}
"@
$coarsest = 0; $finest = 0; $current = 0
[LyonTimer]::NtQueryTimerResolution([ref]$coarsest, [ref]$finest, [ref]$current) | Out-Null
"timer: {0:N3} ms now (coarsest {1:N3}, finest {2:N3})" -f ($current / 1e4), ($coarsest / 1e4), ($finest / 1e4)
$sw = [Diagnostics.Stopwatch]::StartNew()
for ($i = 0; $i -lt 50; $i++) { [LyonTimer]::Sleep(1) }
"Sleep(1) here: {0:N2} ms" -f ($sw.Elapsed.TotalMilliseconds / 50)
$v = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\kernel' -ErrorAction SilentlyContinue).GlobalTimerResolutionRequests
"GlobalTimerResolutionRequests: $(if ($null -eq $v) { 'not set' } else { $v })"
