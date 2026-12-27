# Checks an installer without running it. -Release also checks who signed it.
param([Parameter(Mandatory)][string]$Installer, [switch]$Release)
$ErrorActionPreference = 'Stop'

if (-not (Test-Path $Installer)) { throw 'The installer is missing.' }
$name = Split-Path $Installer -Leaf
if ($name -notmatch '^Frameport-(.+)-windows-x64-setup\.exe$') { throw "$name is not a valid file name." }
$version = $Matches[1]
$shown = (Get-Item $Installer).VersionInfo.ProductVersion.Trim()
if ($shown -ne $version) { throw "The installer says version $shown." }

if ($Release) {
    $publisher = $env:FRAMEPORT_WINDOWS_PUBLISHER
    if (-not $publisher) { throw 'FRAMEPORT_WINDOWS_PUBLISHER is missing.' }
    $signature = Get-AuthenticodeSignature $Installer
    if ($signature.Status -ne 'Valid') { throw "The signature of $name is not valid: $($signature.Status)" }
    if (-not $signature.TimeStamperCertificate) { throw "The signature of $name has no timestamp." }
    $signer = $signature.SignerCertificate.GetNameInfo('SimpleName', $false)
    if ($signer -cne $publisher) { throw "$name is signed by another publisher." }
}
"$name is complete."
