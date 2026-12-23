#Requires -Version 7.4
# Installs the .msi from package.ps1, runs the program, and uninstalls it again.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location "$PSScriptRoot/../.."

function Invoke-Installer([string] $action) {
    $log = "$PWD/target/windows/install.log"
    $process = Start-Process msiexec -Wait -PassThru -ArgumentList $action, "`"$msi`"", '/qn', '/l*v', "`"$log`""
    if ($process.ExitCode -ne 0) {
        Get-Content $log
        throw "msiexec $action failed: $($process.ExitCode)"
    }
}

$msi = (Get-Item target/windows/*.msi).FullName
$dir = "$env:LOCALAPPDATA\Programs\null-term"
$shortcut = "$([Environment]::GetFolderPath('Programs'))\null-term.lnk"

Invoke-Installer '/i'
if (-not (Test-Path $shortcut)) { throw 'no shortcut in the Start menu' }
if ([Environment]::GetEnvironmentVariable('PATH', 'User') -notlike "*$dir*") { throw 'not in PATH' }
# Also checks that a program without a console of its own can still print.
$schema = & "$dir\null-term.exe" config schema | Out-String
$null = $schema | ConvertFrom-Json -AsHashtable
if (-not $schema.Trim()) { throw 'printed nothing' }

Invoke-Installer '/x'
if (Test-Path $dir) { throw 'left files behind' }
if (Test-Path $shortcut) { throw 'left the shortcut behind' }
'Installed, ran and uninstalled.'
