# Keeps Venus the first Vulkan GPU: hides Dozen (Mesa's Vulkan on D3D12)
# from the Vulkan loader for every program, with the machine-wide variable
# VK_LOADER_DRIVERS_DISABLE=*dzn*. Run as an administrator or SYSTEM, from
# first logon (lyon-ctl's setup) or by `lyon-ctl guest-tools`.
#
# Windows installs Microsoft's "OpenCL, OpenGL, and Vulkan Compatibility
# Pack" by itself the first time a program asks for OpenGL, which the guest
# driver doesn't have. Its OpenGL (on D3D12) is good to have, but it also
# brings Dozen, and Windows' Vulkan loader lists Dozen first: programs that
# take the first GPU get Vulkan 1.2 on D3D12 instead of the host's GPU
# through Venus (see docs/architecture.md, OpenGL). The pack's OpenGL does not
# use Dozen.
#
# Programs read the variable when they start: Explorer picks it up at once
# (Windows announces the change), programs already running need a restart.
# -Remove takes it away again (other entries in the variable stay).
param([switch]$Remove)
$ErrorActionPreference = 'Stop'
$name = 'VK_LOADER_DRIVERS_DISABLE'
$entry = '*dzn*'
$old = [Environment]::GetEnvironmentVariable($name, 'Machine')
$entries = @(if ($old) { $old -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ } })

if ($Remove) {
  $rest = @($entries | Where-Object { $_ -ne $entry })
  $value = if ($rest.Count) { $rest -join ',' } else { $null }
  [Environment]::SetEnvironmentVariable($name, $value, 'Machine')
  "Dozen is visible to Vulkan again ($name " + $(if ($value) { "= $value" } else { 'removed' }) + ')'
  exit 0
}

if ($entries -contains $entry) {
  "Dozen is already hidden from Vulkan ($name = $old)"
  exit 0
}
$value = (@($entries) + $entry) -join ','
[Environment]::SetEnvironmentVariable($name, $value, 'Machine')
"Dozen hidden from Vulkan: $name = $value (for programs started from now on)"
