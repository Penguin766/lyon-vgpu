# Installs or updates lyon-agent: builds it with the .NET Framework's own
# C# compiler (part of Windows) and runs it in every user's session at logon.
# Run as an administrator or SYSTEM, from first logon (lyon-ctl's setup) or
# by `lyon-ctl guest-tools` through the guest agent.
param([string]$Source = (Join-Path $PSScriptRoot 'lyon-agent.cs'))
$ErrorActionPreference = 'Stop'

$dir = Join-Path $env:ProgramFiles 'lyon'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$exe = Join-Path $dir 'lyon-agent.exe'

# lyon-pointer was lyon-agent's first form: take it away.
foreach ($old in 'lyon-pointer', 'lyon-agent') {
  Stop-ScheduledTask -TaskName $old -ErrorAction SilentlyContinue
  Get-Process -Name $old -ErrorAction SilentlyContinue | Stop-Process -Force
}
Unregister-ScheduledTask -TaskName 'lyon-pointer' -Confirm:$false -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 500
Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $dir 'lyon-pointer.exe')

$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$out = & $csc /nologo /optimize+ /target:winexe /r:System.Windows.Forms.dll /r:System.Drawing.dll "/out:$exe" $Source 2>&1
if ($LASTEXITCODE -ne 0) { throw "csc: $out" }

# Every member of Users (S-1-5-32-545), in their own session, at logon,
# elevated: virtio-serial ports open only for administrators and SYSTEM, so
# for a standard user it starts but cannot reach the host.
$users = (New-Object System.Security.Principal.SecurityIdentifier 'S-1-5-32-545').Translate([System.Security.Principal.NTAccount]).Value
$task = New-ScheduledTask `
  -Action (New-ScheduledTaskAction -Execute $exe) `
  -Trigger (New-ScheduledTaskTrigger -AtLogOn) `
  -Principal (New-ScheduledTaskPrincipal -GroupId $users -RunLevel Highest) `
  -Settings (New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
              -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew -Priority 4)
Register-ScheduledTask -TaskName 'lyon-agent' -InputObject $task -Force | Out-Null

# lyon-agent holds the timer at 1 ms; let that count for every program, as
# before Windows 10 2004. Windows reads it at boot. Set it to 0 to keep the
# 15.6 ms default for the others.
$kernel = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\kernel'
$global = (Get-ItemProperty $kernel -ErrorAction SilentlyContinue).GlobalTimerResolutionRequests
if ($null -eq $global) {
  New-ItemProperty -Path $kernel -Name GlobalTimerResolutionRequests -PropertyType DWord -Value 1 | Out-Null
  $restart = $true
}

# The users logged on now get it at once.
Start-ScheduledTask -TaskName 'lyon-agent'
Write-Output "lyon-agent installed: $exe"
if ($restart) { Write-Output "The 1 ms timer reaches every program from Windows' next start." }
elseif ($global -eq 0) { Write-Output "The 1 ms timer stays lyon-agent's own (GlobalTimerResolutionRequests is 0)." }
