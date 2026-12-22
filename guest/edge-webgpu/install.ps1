# Adds "Microsoft Edge (WebGPU)" to every user's Start menu: Edge with
# WebGPU turned on for this VM's GPU. Run as an administrator or SYSTEM, from
# first logon (lyon-ctl's setup) or by `lyon-ctl guest-tools`.
#
# Edge leaves WebGPU off here, for two reasons:
# - Chromium offers WebGPU on Windows only for the vendor IDs of NVIDIA,
#   AMD, Intel, Microsoft and Qualcomm, and the guest GPU has Red Hat's
#   0x1af4. --disable-dawn-features=adapter_blocklist skips only that check.
# - On Dawn's D3D12 backend a canvas loses the device: Chromium opens its
#   D3D11 compositor's textures in D3D12, and UTM's driver doesn't implement
#   that (OpenHeapAndResource). Dawn's D3D11 backend shares within D3D11, so
#   --use-webgpu-adapter=d3d11 (no subgroups: SM5 shaders).
#
# Edge reads command-line switches only when a new browser process starts.
# If Edge is already running (Startup Boost keeps it running in the
# background), a window opened with them joins that process and drops them.
# So the shortcut has a profile folder of its own, in each user's AppData;
# Windows expands %LOCALAPPDATA% when the shortcut is opened.
$ErrorActionPreference = 'Stop'

$edge = @(
  (Join-Path ${env:ProgramFiles(x86)} 'Microsoft\Edge\Application\msedge.exe'),
  (Join-Path $env:ProgramFiles 'Microsoft\Edge\Application\msedge.exe')
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $edge) {
  Write-Output 'Microsoft Edge is not installed: no WebGPU shortcut'
  exit 0
}

$programs = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs'
$path = Join-Path $programs 'Microsoft Edge (WebGPU).lnk'
$link = (New-Object -ComObject WScript.Shell).CreateShortcut($path)
$link.TargetPath = $edge
$link.Arguments = '--user-data-dir="%LOCALAPPDATA%\lyon\edge-webgpu" --no-first-run ' +
                  '--disable-dawn-features=adapter_blocklist --use-webgpu-adapter=d3d11'
$link.WorkingDirectory = Split-Path $edge
$link.IconLocation = "$edge,0"
$link.Description = 'Microsoft Edge with WebGPU, in a profile of its own'
$link.Save()
Write-Output "Edge WebGPU shortcut: $path"
