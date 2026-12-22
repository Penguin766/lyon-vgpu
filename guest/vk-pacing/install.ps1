# Installs VK_LAYER_LYON_fifo_pacing (lyon_vk_pacing.dll and its manifest,
# next to this script) as an implicit Vulkan layer for every program:
#   C:\Program Files\lyon\vk-pacing\, registered under
#   HKLM\SOFTWARE\Khronos\Vulkan\ImplicitLayers.
# Only administrators can write there: every Vulkan program loads the DLL.
# -Remove takes it away again.
param([switch]$Remove)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:ProgramFiles 'lyon\vk-pacing'
$manifest = Join-Path $dir 'VK_LAYER_LYON_fifo_pacing.json'
$key = 'HKLM:\SOFTWARE\Khronos\Vulkan\ImplicitLayers'

if ($Remove) {
  if (Test-Path $key) { Remove-ItemProperty -Path $key -Name $manifest -ErrorAction SilentlyContinue }
  # A program still running keeps the DLL open; it goes at the next boot then.
  Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
  "VK_LAYER_LYON_fifo_pacing removed"
  exit 0
}

New-Item -ItemType Directory -Force $dir | Out-Null
foreach ($f in 'lyon_vk_pacing.dll', 'VK_LAYER_LYON_fifo_pacing.json') {
  $dst = Join-Path $dir $f
  try {
    Copy-Item -Force (Join-Path $PSScriptRoot $f) $dst
  } catch {
    # The DLL is in use by a running Vulkan program: put the new one beside
    # it; it takes the old one's place at the next boot.
    Copy-Item -Force (Join-Path $PSScriptRoot $f) "$dst.new"
    $move = Add-Type -PassThru -Name Move -Namespace Lyon -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern bool MoveFileEx(string from, string to, int flags);
'@
    if (-not $move::MoveFileEx("$dst.new", $dst, 5)) { throw "replacing $dst at the next boot failed" }
    "$f is in use; the new one takes its place at the next boot"
  }
}
if (-not (Test-Path $key)) { New-Item -Force $key | Out-Null }
New-ItemProperty -Path $key -Name $manifest -PropertyType DWord -Value 0 -Force | Out-Null
"VK_LAYER_LYON_fifo_pacing installed: $manifest"
