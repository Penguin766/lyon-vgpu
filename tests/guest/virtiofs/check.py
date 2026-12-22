#!/usr/bin/env python3
"""Checks a VM's shared folder (`lyon-ctl set VM --share PATH[:ro]`) from the
host, after `lyon-ctl guest-tools VM` has set Windows up for it.

    tests/guest/virtiofs/check.py [VM] [READS]

Tests the share the VM runs with now (virtiofsd's own arguments), which
can differ from the settings until the next start. Works only inside a
folder of its own, PATH/lyon-share-test, which it fills from the host (a
1 GiB random file, a subfolder, a non-ASCII name) and deletes at the end.

Read-write share, from the user's session in Windows: listing, reading,
case-insensitive and non-ASCII names, 1 GiB read READS times (SHA-256
against the host's), copies both ways with their speed, a file and folder
written and renamed, 500 small files; then, as SYSTEM, the service
restarted and the file read at once, three times (virtio-win 0.1.302's
driver failed such reads now and then); then a file name over 256 UTF-8
bytes, which stops 0.1.285's service: the share must be back within 5 s.
The host then checks what Windows wrote.

Read-only share: reading works; writing, changing and renaming are
refused; the host's files are unchanged.
"""
import hashlib
import os
import re
import shutil
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.normpath(os.path.join(HERE, '../../host')))
from vmctl import Vm  # noqa: E402

GDIR = r'C:\lyon-tests\virtiofs'
T = r'Z:\lyon-share-test'

# PowerShell 5 reads a script without a BOM as ANSI: the BOM keeps the
# non-ASCII names right.
COMMON = r'''$ErrorActionPreference = 'Continue'
$T = 'Z:\lyon-share-test'
function Try-It($what, [scriptblock]$body) {
  try { & $body; "ok   $what" } catch { "FAIL $what : $($_.Exception.Message)" }
}
'''

# param() has to come first in a script.
# PowerShell names ignore case: $T is the folder, so a timing goes in $span.
RW_PS1 = 'param([int]$Reads = 3)\n' + COMMON + r'''
Try-It 'list' { $n = (Get-ChildItem -Recurse $T).Count; if ($n -lt 4) { throw "$n entries" } }
Try-It 'read' { if ((Get-Content "$T\Hello.txt") -ne 'hello from the host') { throw 'wrong text' } }
Try-It 'case-insensitive' { if ((Get-Content "$T\HELLO.TXT") -ne 'hello from the host') { throw 'wrong text' } }
Try-It 'non-ASCII name' { if ((Get-Content -LiteralPath "$T\Sub Folder\Ünïcödé ✓.txt") -ne 'unicode') { throw 'wrong text' } }
$want = (Get-Content "$T\big.sha256").Trim().ToUpper()
for ($i = 1; $i -le $Reads; $i++) {
  Try-It "1 GiB read $i" { $h = (Get-FileHash "$T\big.bin" -ErrorAction Stop).Hash; if ($h -ne $want) { throw "hash $h" } }
}
Remove-Item C:\lyon-tests\virtiofs\big-copy.bin -ErrorAction SilentlyContinue
$span = Measure-Command { Copy-Item "$T\big.bin" C:\lyon-tests\virtiofs\big-copy.bin -ErrorAction Stop }
"info copy from Z: $([math]::Round(1024 / $span.TotalSeconds)) MB/s"
$span = Measure-Command { Copy-Item C:\lyon-tests\virtiofs\big-copy.bin "$T\from-windows.bin" -ErrorAction Stop }
"info copy to Z: $([math]::Round(1024 / $span.TotalSeconds)) MB/s"
Remove-Item C:\lyon-tests\virtiofs\big-copy.bin -ErrorAction SilentlyContinue
Try-It 'write' { 'written from Windows ✓' | Out-File -Encoding utf8 -LiteralPath "$T\Sub Folder\Wrïtten.txt" -ErrorAction Stop }
Try-It 'folder and rename' { New-Item -ItemType Directory "$T\NewDir" -ErrorAction Stop | Out-Null; Rename-Item "$T\NewDir" "$T\RenamedDir" -ErrorAction Stop }
$span = Measure-Command { 1..500 | ForEach-Object { Set-Content "$T\RenamedDir\f$_.txt" $_ -ErrorAction Stop } }
"info 500 small files written in $([math]::Round($span.TotalSeconds, 1)) s"
Try-It 'list 500' { $n = (Get-ChildItem "$T\RenamedDir").Count; if ($n -ne 500) { throw "$n files" } }
'''

RO_PS1 = COMMON + r'''
Try-It 'read' { if ((Get-Content "$T\Hello.txt") -ne 'hello from the host') { throw 'wrong text' } }
foreach ($c in @(
    @('write refused', { Set-Content "$T\ro-test.txt" 'x' -ErrorAction Stop }),
    @('change refused', { Add-Content "$T\Hello.txt" 'x' -ErrorAction Stop }),
    @('rename refused', { Rename-Item "$T\Sub Folder" "$T\Other" -ErrorAction Stop }))) {
  try { & $c[1]; "FAIL $($c[0]) : allowed" } catch { "ok   $($c[0])" }
}
# Windows deletes on close and the refusal comes too late to report: only
# the file still being there counts.
Remove-Item "$T\Hello.txt" -ErrorAction SilentlyContinue
Try-It 'delete has no effect' { if (-not (Test-Path "$T\Hello.txt")) { throw 'gone' } }
'''

# As SYSTEM: restart the service and read at once.
FRESH_PS1 = r'''param([string]$Want)
Restart-Service VirtioFsSvc -Force
for ($i = 0; $i -lt 50 -and -not (Test-Path Z:\); $i++) { Start-Sleep -Milliseconds 100 }
try { $h = (Get-FileHash Z:\lyon-share-test\big.bin -ErrorAction Stop).Hash; if ($h -eq $Want) { 'ok   read after a service restart' } else { "FAIL read after a service restart : hash $h" } }
catch { "FAIL read after a service restart : $($_.Exception.Message)" }
'''

LONG_PS1 = r'''$n = 'é' * 200
try { Set-Content -LiteralPath "Z:\lyon-share-test\$n.txt" 'x' -ErrorAction Stop } catch { }
for ($i = 0; $i -lt 50 -and -not (Test-Path Z:\lyon-share-test\Hello.txt); $i++) { Start-Sleep -Milliseconds 100 }
if (Test-Path Z:\lyon-share-test\Hello.txt) { "ok   share back after a long name ($([math]::Round($i / 10, 1)) s)" } else { 'FAIL share not back 5 s after a long name' }
'''


def bom(s):
    return b'\xef\xbb\xbf' + s.replace('\n', '\r\n').encode('utf-8')


def running_share(name):
    """(path, readonly) of the share the VM runs with, from virtiofsd's
    arguments; None without one."""
    run = os.path.join(os.environ.get('XDG_RUNTIME_DIR', f'/tmp/lyon-ctl-{os.getuid()}'), 'lyon-ctl', name)
    try:
        pid = int(open(os.path.join(run, 'virtiofsd.pid')).read())
        args = open(f'/proc/{pid}/cmdline', 'rb').read().decode().split('\0')
    except (OSError, ValueError):
        return None
    if 'virtiofsd' not in os.path.basename(args[0]) or '--shared-dir' not in args:
        return None
    return args[args.index('--shared-dir') + 1], '--readonly' in args


def main():
    name = sys.argv[1] if len(sys.argv) > 1 else 'win11'
    reads = int(sys.argv[2]) if len(sys.argv) > 2 else 3
    share = running_share(name)
    if not share:
        sys.exit(f'{name} runs without a shared folder: lyon-ctl set {name} --share PATH, start it, guest-tools')
    path, ro = share
    host = os.path.join(path, 'lyon-share-test')
    vm = Vm(name)
    print(f'{name}: {path} as Z:{" (read-only)" if ro else ""}; testing in {host}')

    code, out = vm.exec(r'sc query VirtioFsSvc')
    if 'RUNNING' not in out:
        sys.exit('the VirtioFsSvc service does not run in Windows: lyon-ctl guest-tools ' + name)

    # The host writes even to a share Windows sees read-only.
    shutil.rmtree(host, ignore_errors=True)
    os.makedirs(os.path.join(host, 'Sub Folder'))
    open(os.path.join(host, 'Hello.txt'), 'w').write('hello from the host\n')
    open(os.path.join(host, 'Sub Folder', 'Ünïcödé ✓.txt'), 'w').write('unicode\n')
    h = hashlib.sha256()
    with open(os.path.join(host, 'big.bin'), 'wb') as f:
        for _ in range(16 if ro else 1024):
            chunk = os.urandom(1 << 20)
            h.update(chunk)
            f.write(chunk)
    open(os.path.join(host, 'big.sha256'), 'w').write(h.hexdigest() + '\n')
    want = open(os.path.join(host, 'big.sha256')).read().strip()
    before = {p: os.path.getmtime(os.path.join(host, p)) for p in ('Hello.txt', 'big.bin')}

    vm.exec(rf'mkdir {GDIR} 2>nul')
    lines = []
    if ro:
        vm.put(bom(RO_PS1), rf'{GDIR}\ro.ps1')
        _, out = vm.run_in_session('virtiofs-ro', rf'powershell -NoProfile -ExecutionPolicy Bypass -File {GDIR}\ro.ps1', wait=300)
        lines += out.splitlines()
        if {p: os.path.getmtime(os.path.join(host, p)) for p in before} != before or \
                os.path.exists(os.path.join(host, 'ro-test.txt')) or not os.path.isdir(os.path.join(host, 'Sub Folder')):
            lines.append('FAIL the host\'s files changed')
        else:
            lines.append('ok   the host\'s files unchanged')
    else:
        vm.put(bom(RW_PS1), rf'{GDIR}\rw.ps1')
        _, out = vm.run_in_session('virtiofs-rw', rf'powershell -NoProfile -ExecutionPolicy Bypass -File {GDIR}\rw.ps1 -Reads {reads}',
                                   wait=600 + 30 * reads)
        lines += out.splitlines()
        if not any('list 500' in l for l in lines):  # the script stopped: show why
            lines.append('FAIL the Windows script stopped early:')
            lines += ['info   ' + l for l in out.splitlines()[-8:] if l.strip()]
        vm.put(FRESH_PS1, rf'{GDIR}\fresh.ps1')
        for _ in range(3):
            _, out = vm.exec(rf'powershell -NoProfile -ExecutionPolicy Bypass -File {GDIR}\fresh.ps1 -Want {want}', 300)
            lines += out.splitlines()
        vm.put(bom(LONG_PS1), rf'{GDIR}\long.ps1')
        _, out = vm.exec(rf'powershell -NoProfile -ExecutionPolicy Bypass -File {GDIR}\long.ps1', 120)
        lines += out.splitlines()
        # What Windows wrote, seen from the host.
        got = hashlib.sha256(open(os.path.join(host, 'from-windows.bin'), 'rb').read()).hexdigest() \
            if os.path.exists(os.path.join(host, 'from-windows.bin')) else 'missing'
        lines.append(('ok   ' if got == want else 'FAIL ') + 'host: the 1 GiB file Windows wrote' + ('' if got == want else f' : {got}'))
        w = os.path.join(host, 'Sub Folder', 'Wrïtten.txt')
        text = open(w, encoding='utf-8-sig').read().strip() if os.path.exists(w) else 'missing'
        lines.append(('ok   ' if text == 'written from Windows ✓' else 'FAIL ') + 'host: the text file Windows wrote')
        n = len(os.listdir(os.path.join(host, 'RenamedDir'))) if os.path.isdir(os.path.join(host, 'RenamedDir')) else 0
        lines.append(('ok   ' if n == 500 else 'FAIL ') + f'host: {n} small files')
        st = os.stat(os.path.join(host, 'from-windows.bin')) if got != 'missing' else None
        if st:
            lines.append(('ok   ' if st.st_uid == os.getuid() else 'FAIL ') + 'host: files Windows wrote are yours')

    for l in lines:
        if re.match(r'(ok|FAIL|info)', l.strip()):
            print('  ' + l.strip())
    failed = [l for l in lines if l.strip().startswith('FAIL')]
    if not failed:
        shutil.rmtree(host, ignore_errors=True)
    print('PASS' if not failed else f'FAILED ({len(failed)}); left {host} to look at')
    sys.exit(1 if failed else 0)


if __name__ == '__main__':
    main()
