# Installs, uses and removes Frameport on a clean computer. For CI only: it
# changes PATH and installed programs of the current user.
param([Parameter(Mandatory)][string]$Installer, [switch]$Release)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (-not $env:CI) { throw 'This test installs software. Run it in CI.' }
Set-Location (Join-Path $PSScriptRoot '..\..')

$app = Join-Path $env:LOCALAPPDATA 'Programs\Frameport'
$log = Join-Path $env:RUNNER_TEMP 'frameport-setup.log'
function Get-UserPath {
    (Get-Item 'HKCU:\Environment').GetValue('Path', '', 'DoNotExpandEnvironmentNames').Split(';') |
        Where-Object { $_ }
}
function Invoke-Installer($File, $Arguments) {
    # Not -Wait, which also waits for the app that an update starts.
    $process = Start-Process $File -ArgumentList $Arguments -PassThru
    $null = $process.Handle # Without this there is no exit code.
    if (-not $process.WaitForExit(300000)) {
        if (Test-Path $log) { Get-Content $log -Tail 50 }
        throw "$(Split-Path $File -Leaf) did not end within five minutes."
    }
    if ($process.ExitCode -ne 0) {
        if (Test-Path $log) { Get-Content $log -Tail 50 }
        throw "$(Split-Path $File -Leaf) ended with $($process.ExitCode)."
    }
}
function Assert($Condition, $Message) { if (-not $Condition) { throw $Message } }

& "$PSScriptRoot\verify.ps1" $Installer -Release:$Release
$before = Get-UserPath
$quiet = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'

Invoke-Installer $Installer ($quiet + '/TASKS=path,login' + "/LOG=`"$log`"")
Assert ((Get-UserPath) -contains $app) 'The folder is not on PATH.'
foreach ($file in 'frameport.exe', 'frameport-desktop.exe', 'unins000.exe', 'LICENSE.txt',
    'THIRD-PARTY-NOTICES.txt', 'docs\command-reference.md', 'skill\frameport\SKILL.md') {
    Assert (Test-Path (Join-Path $app $file)) "$file was not installed."
}
$shell = Add-Type -Name Shell -Namespace Frameport -PassThru -MemberDefinition @'
[DllImport("shell32.dll", CharSet = CharSet.Unicode)]
public static extern uint ExtractIconEx(string file, int index, IntPtr[] large, IntPtr[] small, uint count);
'@
foreach ($file in 'frameport.exe', 'frameport-desktop.exe') {
    # -1 asks for the number of icons.
    Assert ($shell::ExtractIconEx((Join-Path $app $file), -1, $null, $null, 0) -ge 1) "$file has no icon."
}
Assert (-not (Get-Process frameport-desktop -ErrorAction Ignore)) 'A silent installation started the app.'
if ($Release) {
    Assert (Test-Path (Join-Path $app 'frameport-bridge.jar')) 'The bridge mod was not installed.'
    foreach ($file in 'frameport.exe', 'frameport-desktop.exe', 'unins000.exe') {
        $signature = Get-AuthenticodeSignature (Join-Path $app $file)
        Assert ($signature.Status -eq 'Valid') "$file is not signed."
    }
}
$setting = & "$app\frameport.exe" settings get launch_at_login --json
Assert ($setting -eq 'true') 'The sign-in option was not kept.'
& "$app\frameport.exe" service stop --now | Out-Null
# Not just `bash`, which can be the one of WSL.
& "$env:ProgramFiles\Git\bin\bash.exe" packaging/smoke.sh (Join-Path $app 'frameport.exe').Replace('\', '/')

# Over the same version, like a repair.
Invoke-Installer $Installer ($quiet + '/MERGETASKS=path' + "/LOG=`"$log`"")
Assert (@(@(Get-UserPath) -eq $app).Count -eq 1) 'The folder is on PATH more than once.'
# The update starts the app, which has to find and start its service.
foreach ($wait in 1..30) {
    $status = & "$app\frameport.exe" service status --json | ConvertFrom-Json
    if ($status.running) { break }
    Start-Sleep -Seconds 1
}
Assert (Get-Process frameport-desktop -ErrorAction Ignore) 'The app did not start again after an update.'
Assert $status.running 'The app did not start its service.'

Invoke-Installer (Join-Path $app 'unins000.exe') $quiet
# The uninstaller continues in a copy of itself.
foreach ($wait in 1..60) {
    if (-not (Test-Path $app)) { break }
    Start-Sleep -Milliseconds 500
}
Assert (-not (Test-Path $app)) 'Files were left behind.'
Assert (((Get-UserPath) -join ';') -eq ($before -join ';')) 'PATH was not restored.'
'Installation, use and removal work.'
