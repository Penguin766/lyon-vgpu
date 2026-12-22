# Sets Windows up for lyon's shared folder (`lyon-ctl set NAME --share PATH`),
# from the files next to this script:
#   WinFsp (winfsp-*.msi), the file system layer the share mounts through;
#   Red Hat's viofs driver (viofs.inf/.sys/.cat, Microsoft-signed), for
#   QEMU's vhost-user-fs device, from virtio-win 0.1.285: later releases'
#   reads of large files fail now and then (see crates/lyon-ctl/src/
#   assets.rs), so a viofs package of another version is taken out first
#   (Windows would otherwise keep the newest);
#   virtiofs.exe, virtio-win's service that mounts the share, copied to
#   C:\Program Files\lyon\virtiofs\ and run as the VirtioFsSvc service.
# The share appears as Z:, case-insensitive as Windows programs expect.
# The service is made only when the VM has the device (a share was set and
# the VM started since): without it, the service would fail at every boot.
# -Remove takes the service away (WinFsp and the driver stay; both are
# inert without the device).
param([switch]$Remove)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:ProgramFiles 'lyon\virtiofs'
$exe = Join-Path $dir 'virtiofs.exe'
$svc = 'VirtioFsSvc'

function Remove-Service {
  if (Get-Service $svc -ErrorAction SilentlyContinue) {
    Stop-Service $svc -Force -ErrorAction SilentlyContinue
    sc.exe delete $svc | Out-Null
  }
}

if ($Remove) {
  Remove-Service
  "Shared folder service removed"
  exit 0
}

# WinFsp: the launcher service is there once it is installed.
if (-not (Get-Service 'WinFsp.Launcher' -ErrorAction SilentlyContinue)) {
  $msi = Get-ChildItem (Join-Path $PSScriptRoot 'winfsp-*.msi') | Select-Object -First 1
  if (-not $msi) { throw "no winfsp-*.msi next to this script" }
  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @(
    '/i', "`"$($msi.FullName)`"", '/qn', '/norestart')
  if ($p.ExitCode -ne 0 -and $p.ExitCode -ne 3010) { throw "installing WinFsp failed (msiexec $($p.ExitCode))" }
  "WinFsp installed"
} else {
  "WinFsp: already installed"
}

# DriverVer = date,version: the version this package brings.
$inf = Join-Path $PSScriptRoot 'viofs.inf'
$want = ([regex]::Match((Get-Content $inf -Raw), 'DriverVer\s*=\s*[^,]+,\s*([0-9.]+)')).Groups[1].Value
foreach ($p in ((pnputil.exe /enum-drivers | Out-String) -split "\r?\n\s*\r?\n")) {
  if ($p -notmatch 'Original Name:\s+viofs\.inf') { continue }
  $oem = ([regex]::Match($p, 'Published Name:\s+(oem\d+\.inf)')).Groups[1].Value
  $ver = ([regex]::Match($p, 'Driver Version:\s+\S+\s+([0-9.]+)')).Groups[1].Value
  if ($oem -and $ver -and $ver -ne $want) {
    $s = Get-Service $svc -ErrorAction SilentlyContinue
    if ($s -and $s.Status -eq 'Running') { Stop-Service $svc -Force }
    pnputil.exe /delete-driver $oem /uninstall /force | Out-Null
    "viofs $ver ($oem) taken out for $want"
  }
}

$out = pnputil.exe /add-driver $inf /install 2>&1 | Out-String
if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 259 -and $LASTEXITCODE -ne 3010) { throw "installing the viofs driver failed: $out" }
"viofs driver $want installed"

# The service's program, where guest-tools' folder rewrites can't reach it
# while it runs; replaced only when it differs.
New-Item -ItemType Directory -Force $dir | Out-Null
$src = Join-Path $PSScriptRoot 'virtiofs.exe'
if (-not (Test-Path $exe) -or (Get-FileHash $src).Hash -ne (Get-FileHash $exe).Hash) {
  $was = Get-Service $svc -ErrorAction SilentlyContinue
  if ($was -and $was.Status -eq 'Running') { Stop-Service $svc -Force }
  Copy-Item -Force $src $exe
}

$key = 'HKLM:\SOFTWARE\VirtIO-FS'
if (-not (Test-Path $key)) { New-Item -Force $key | Out-Null }
New-ItemProperty -Path $key -Name MountPoint -PropertyType String -Value 'Z:' -Force | Out-Null
New-ItemProperty -Path $key -Name CaseInsensitive -PropertyType DWord -Value 1 -Force | Out-Null

$device = Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue |
  Where-Object { $_.InstanceId -like 'PCI\VEN_1AF4&DEV_105A*' }
if (-not $device) {
  "No shared folder device in this VM: set one with lyon-ctl set NAME --share PATH, start the VM, and run guest-tools again"
  exit 0
}
if (-not (Get-Service $svc -ErrorAction SilentlyContinue)) {
  $r = sc.exe create $svc binPath= "`"$exe`"" start= auto depend= 'WinFsp.Launcher/VirtioFsDrv' DisplayName= 'VirtIO-FS (lyon shared folder)' 2>&1 | Out-String
  if ($LASTEXITCODE -ne 0) { throw "creating the $svc service failed: $r" }
  sc.exe description $svc 'Mounts the host folder lyon-ctl shares as Z:.' | Out-Null
}
# Started again when it stops (0.1.285's service quits on a file name of
# more than about 256 UTF-8 bytes; only that operation should fail).
sc.exe failure $svc reset= 60 actions= restart/1000/restart/1000/restart/5000 | Out-Null
if ((Get-Service $svc).Status -ne 'Running') { Start-Service $svc }
for ($i = 0; $i -lt 50 -and -not (Test-Path 'Z:\'); $i++) { Start-Sleep -Milliseconds 100 }
if (Test-Path 'Z:\') { "Shared folder mounted as Z:" } else { throw "the $svc service runs but Z: did not appear" }
