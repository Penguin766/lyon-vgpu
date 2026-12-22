#!/usr/bin/env python3
"""Measures the camera jump as a recentring game takes the mouse, and checks
lyon-agent's `pulled` against false alarms on the desktop. Runs on the host
against a running VM; stands in for lyon-view on QMP.

    tests/guest/pointer/jump.py [VM] [RUNS]

Builds recentre.exe and watch.exe (with guest/lyon-agent/lyon-agent.cs, the
detector as in the repo) in C:\\lyon-tests\\pointer. Each run parks the
cursor away from the centre, starts both programs in the user's session,
then sends a one-second drag (3 px every 8 ms, from 200 px right of the
centre): absolute tablet positions until watch.exe's state says `pulled`
(mode new) or `recentre` (both modes), relative steps after. It prints the
yaw and pitch recentre.exe counted. The drag alone gives ~420 px of yaw
(Windows' pointer acceleration included) and no pitch.

Then on the desktop: free tablet motion must never set `pulled`; a one-off
SetCursorPos must set it; relative motion carrying the cursor off that
point must clear it.

The host pointer is not touched: all input goes through QMP. The test
programs take the foreground for a few seconds each run.
"""
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, '../../..'))
sys.path.insert(0, os.path.join(ROOT, 'tests/host'))
from vmctl import Vm  # noqa: E402

DIR = r'C:\lyon-tests\pointer'
CSC = r'%WINDIR%\Microsoft.NET\Framework64\v4.0.30319\csc.exe /nologo /r:System.Windows.Forms.dll /r:System.Drawing.dll'
OFFSET, STEP, STEPS = 200, 3, 125

SCREEN_PS1 = r'''Add-Type -Name D -Namespace W -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(System.IntPtr v); [DllImport("user32.dll")] public static extern int GetSystemMetrics(int i);'
[W.D]::SetProcessDpiAwarenessContext([IntPtr]-4) | Out-Null
"$([W.D]::GetSystemMetrics(0)) $([W.D]::GetSystemMetrics(1))"
'''
# The console stays open (and in front) for 4 s: a change of foreground
# window resets the detector.
SETPOS_PS1 = r'''Add-Type -Name C -Namespace W -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);'
Start-Sleep -Milliseconds 300
[W.C]::SetCursorPos(700, 500) | Out-Null
"set" | Out-File C:\lyon-tests\pointer\setpos.done
Start-Sleep -Seconds 4
'''


def stop_leftovers(vm):
    """Ends this test's own programs from an earlier run (by their path)."""
    vm.put("Get-Process | Where-Object { $_.Path -like 'C:\\lyon-tests\\pointer\\*' } | Stop-Process -Force",
           rf'{DIR}\stop.ps1')
    vm.exec(rf'powershell -NoProfile -ExecutionPolicy Bypass -File {DIR}\stop.ps1', 60)


def build(vm):
    vm.exec(rf'mkdir {DIR} 2>nul')
    stop_leftovers(vm)
    for local, name in [(os.path.join(HERE, 'recentre.cs'), 'recentre.cs'),
                        (os.path.join(HERE, 'watch.cs'), 'watch.cs'),
                        (os.path.join(ROOT, 'guest/lyon-agent/lyon-agent.cs'), 'lyon-agent.cs')]:
        vm.put(open(local, 'rb').read(), rf'{DIR}\{name}')
    vm.put(SCREEN_PS1, rf'{DIR}\screen.ps1')
    vm.put(SETPOS_PS1, rf'{DIR}\setpos.ps1')
    code, out = vm.exec(rf'cd /d {DIR} && {CSC} /target:winexe /out:recentre.exe recentre.cs && '
                        rf'{CSC} /target:winexe /main:RecentreWatch /out:watch.exe lyon-agent.cs watch.cs')
    if code != 0:
        sys.exit(f'building the test programs failed:\n{out}')


def state(vm, path):
    raw = vm.read(path)
    if raw is None:
        return None
    return {k: int(v) for k, v in re.findall(r'(\w+)=(\d)', raw.decode('latin-1'))}


def measure(vm, w, h, mode):
    vm.tablet(300, 300, w, h)  # park the cursor off the centre, as a real one would be
    time.sleep(0.5)
    vm.exec(rf'del /q {DIR}\jump-watch.log.state {DIR}\jump-rec.log 2>nul')
    vm.run_in_session('jump', rf'cd /d {DIR} && start "" watch.exe 10 {DIR}\jump-watch.log && '
                              rf'start "" recentre.exe visible 6 {DIR}\jump-rec.log', wait=30)
    time.sleep(1.5)
    st = {'recentre': 0, 'pulled': 0}
    x, cy = w // 2 + OFFSET, h // 2
    absolute = 0
    t0 = time.monotonic()
    for i in range(STEPS):
        st = state(vm, rf'{DIR}\jump-watch.log.state') or st
        x += STEP
        if st.get('recentre') or (mode == 'new' and st.get('pulled')):
            vm.mouse(STEP)
        else:
            vm.tablet(x, cy, w, h)
            absolute += 1
        time.sleep(max(0.0, t0 + (i + 1) * 0.008 - time.monotonic()))
    for _ in range(40):
        log = vm.read(rf'{DIR}\jump-rec.log')
        m = log and re.search(rb'done yaw=(-?\d+) pitch=(-?\d+)', log)
        if m:
            return int(m.group(1)), int(m.group(2)), absolute
        time.sleep(0.5)
    sys.exit('recentre.exe did not finish (is a user logged on, with the screen unlocked?)')


def watch_lines(vm, log):
    raw = vm.type(log)
    if raw is None:
        sys.exit(f'cannot read {log}')
    return [l for l in raw.splitlines() if 'pulled=' in l]


def desktop(vm, w, h):
    log = rf'{DIR}\desk-watch.log'
    vm.exec(rf'del /q {log} {DIR}\setpos.done 2>nul')
    vm.run_in_session('deskwatch', rf'cd /d {DIR} && start "" watch.exe 40 {log}', wait=30)
    time.sleep(1)
    for i in range(1500):  # 12 s of tablet motion over the desktop
        vm.tablet(400 + int(600 * abs((i % 100) - 50) / 50), 300 + (i % 50) * 4, w, h)
        time.sleep(0.008)
    time.sleep(0.5)
    free = len(watch_lines(vm, log))
    vm.tablet(200, 200, w, h)
    vm.run_in_session('setpos', rf'start "" powershell -NoProfile -ExecutionPolicy Bypass -File {DIR}\setpos.ps1', wait=30)
    for _ in range(60):
        if vm.read(rf'{DIR}\setpos.done'):
            break
        time.sleep(0.2)
    time.sleep(0.3)
    after_set = watch_lines(vm, log)
    for _ in range(60):  # relative steps, as lyon-view sends while pulled
        vm.mouse(3, 2)
        time.sleep(0.008)
    time.sleep(0.5)
    after_rel = watch_lines(vm, log)
    stop_leftovers(vm)
    return free, after_set, after_rel


def main():
    vm = Vm(sys.argv[1] if len(sys.argv) > 1 else 'win11')
    runs = int(sys.argv[2]) if len(sys.argv) > 2 else 3
    build(vm)
    _, out = vm.run_in_session('screen', rf'powershell -NoProfile -ExecutionPolicy Bypass -File {DIR}\screen.ps1', wait=60)
    w, h = map(int, out.split()[:2])
    print(f'desktop {w}x{h}; {runs} runs per mode')
    res = {'old': [], 'new': []}
    for r in range(runs):
        for mode in ('old', 'new'):
            yaw, pitch, absolute = measure(vm, w, h, mode)
            res[mode].append((yaw, pitch))
            print(f'  {mode}: yaw {yaw:5d}  pitch {pitch:4d}  ({absolute} absolute reports before relative)')
            time.sleep(4)  # watch.exe's 10 s run ends
    free, after_set, after_rel = desktop(vm, w, h)
    print(f'desktop: {free} pulled lines from 12 s of tablet motion')
    print(f'desktop: after SetCursorPos: {after_set[-1] if after_set else "nothing"}')
    print(f'desktop: after relative motion: {after_rel[-1] if after_rel else "nothing"}')

    ok = True
    worst_new = max(y for y, _ in res['new'])
    best_old = min(y for y, _ in res['old'])
    if not all(abs(p) <= 5 for _, p in res['new']) or worst_new * 2 > best_old:
        print(f'FAIL: the jump is back (new yaw up to {worst_new}, old from {best_old})'); ok = False
    if free:
        print('FAIL: free tablet motion set pulled'); ok = False
    if not after_set or 'pulled=1' not in after_set[-1]:
        print('FAIL: a SetCursorPos did not set pulled'); ok = False
    if not after_rel or 'pulled=0' not in after_rel[-1]:
        print('FAIL: relative motion off the point did not clear pulled'); ok = False
    print('PASS' if ok else 'FAILED')
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
