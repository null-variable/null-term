#Requires -Version 7.4
# Builds an .msi in target/windows, for this computer's architecture. It is not signed.
# Needs WiX Toolset 3.14.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location "$PSScriptRoot/../.."

cargo build --release --locked -p null-term
$version = (cargo pkgid --locked -p null-term) -replace '.*[#@]'
$arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }

$out = 'target/windows'
if (Test-Path $out) { Remove-Item -Recurse $out }
New-Item -ItemType Directory $out | Out-Null
$wix = Join-Path $env:WIX 'bin'
& "$wix/candle.exe" -nologo -arch $arch "-dVersion=$version" '-dBinary=target\release\null-term.exe' `
    -out "$out/null-term.wixobj" packaging/windows/null-term.wxs
# ICE91 warns that files in a profile are for one user, which is the point.
& "$wix/light.exe" -nologo -sice:ICE91 -spdb -out "$out/null-term-$version-$arch.msi" "$out/null-term.wixobj"
Remove-Item "$out/null-term.wixobj"
# Updates replace only the program.
Copy-Item target/release/null-term.exe "$out/null-term-$version-$arch.exe"
Get-ChildItem $out
