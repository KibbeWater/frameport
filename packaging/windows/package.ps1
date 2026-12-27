# Packs dist\bin and dist\share as an installer.
#
#   packaging\windows\package.ps1 [-Release]
#
# Without -Release the result is not signed. -Release signs with Azure Artifact
# Signing and stops if anything is missing:
#   ARTIFACT_SIGNING_ENDPOINT, ARTIFACT_SIGNING_ACCOUNT, ARTIFACT_SIGNING_PROFILE
#   FRAMEPORT_WINDOWS_PUBLISHER   the publisher that the updater expects
# and a signed-in Azure CLI.
param([switch]$Release)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location (Join-Path $PSScriptRoot '..\..')
$root = (Get-Location).Path

if ($Release) {
    foreach ($name in 'ARTIFACT_SIGNING_ENDPOINT', 'ARTIFACT_SIGNING_ACCOUNT', 'ARTIFACT_SIGNING_PROFILE',
        'FRAMEPORT_WINDOWS_PUBLISHER') {
        if (-not [Environment]::GetEnvironmentVariable($name)) { throw "$name is missing. Nothing was signed." }
    }
}

$tools = Join-Path $root 'dist\tools'
New-Item -ItemType Directory -Force $tools, 'dist\packages' | Out-Null

# Downloads a tool, or stops if it is not the reviewed file.
function Get-Tool($Url, $Sha256, $Name) {
    $file = Join-Path $tools $Name
    if (-not (Test-Path $file)) { Invoke-WebRequest $Url -OutFile $file }
    if ((Get-FileHash $file -Algorithm SHA256).Hash -ne $Sha256) {
        Remove-Item $file
        throw "$Name has an unexpected digest."
    }
    $file
}

$inno = Join-Path $tools 'inno'
if (-not (Test-Path "$inno\ISCC.exe")) {
    $setup = Get-Tool 'https://github.com/jrsoftware/issrc/releases/download/is-7_1_1/innosetup-7.1.1-x64.exe' `
        '8A5A6711C3766A6E5FB74F280BA0E3551E719CE94538D901FDBD1F8F9920B3F0' 'innosetup.exe'
    $install = Start-Process $setup -Wait -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES',
        '/NORESTART', '/CURRENTUSER', '/NOICONS', "/DIR=`"$inno`""
    if ($install.ExitCode -ne 0) { throw "Inno Setup could not be installed: $($install.ExitCode)" }
}

$version = ((& dist\bin\frameport.exe --version) -split ' ')[1]
$installer = "dist\packages\Frameport-$version-windows-x64-setup.exe"
if (Test-Path $installer) { Remove-Item $installer }
$arguments = @("/DVersion=$version")

if ($Release) {
    $client = Get-Tool ('https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/1.0.151/' +
        'microsoft.artifactsigning.client.1.0.151.nupkg') `
        '35375A4BC4E1102DA729FC3D8D9925F774C3BAAE6B8B7FF6398D948CA9AB0D8A' 'signing-client.zip'
    Expand-Archive $client (Join-Path $tools 'signing-client') -Force
    $dlib = Join-Path $tools 'signing-client\bin\x64\Azure.CodeSigning.Dlib.dll'
    $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" |
        Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
    if (-not $signtool) { throw 'signtool from the Windows SDK is missing.' }

    # Only the Azure CLI, so that no other identity on this computer is used.
    $settings = Join-Path $tools 'signing.json'
    @{
        Endpoint               = $env:ARTIFACT_SIGNING_ENDPOINT
        CodeSigningAccountName = $env:ARTIFACT_SIGNING_ACCOUNT
        CertificateProfileName = $env:ARTIFACT_SIGNING_PROFILE
        ExcludeCredentials     = @('EnvironmentCredential', 'WorkloadIdentityCredential',
            'ManagedIdentityCredential', 'SharedTokenCacheCredential', 'VisualStudioCredential',
            'VisualStudioCodeCredential', 'AzurePowerShellCredential', 'AzureDeveloperCliCredential',
            'InteractiveBrowserCredential')
    } | ConvertTo-Json | Set-Content $settings
    # The certificates live for three days. The timestamp keeps signatures valid.
    $sign = @('sign', '/fd', 'SHA256', '/tr', 'http://timestamp.acs.microsoft.com', '/td', 'SHA256',
        '/dlib', $dlib, '/dmdf', $settings)
    & $signtool @sign 'dist\bin\frameport.exe' 'dist\bin\frameport-desktop.exe'

    # Inno Setup writes $q for a quotation mark and $f for the quoted file.
    $command = (@($signtool) + $sign | ForEach-Object { if ($_ -match '[ :\\]') { "`$q$_`$q" } else { $_ } }) -join ' '
    $arguments += '/DSigned', "/Sfrsign=$command `$f"
}

& "$inno\ISCC.exe" /Qp @arguments packaging\windows\frameport.iss
& "$PSScriptRoot\verify.ps1" $installer -Release:$Release
