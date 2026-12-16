param([switch]$Release)

$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne 'Win32NT') {
    throw 'Run this script on Windows with Visual Studio 2022 Build Tools.'
}

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (Test-Path -LiteralPath $vswhere) {
    $vsPath = & $vswhere -latest -products '*' -version '[17.0,18.0)' `
        -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
}
if (!$vsPath) {
    throw 'Install Visual Studio 2022 Build Tools with the repository .vsconfig.'
}

Import-Module (Join-Path $vsPath 'Common7\Tools\Microsoft.VisualStudio.DevShell.dll')
Enter-VsDevShell -VsInstallPath $vsPath -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64'
Get-Command rc.exe -CommandType Application -ErrorAction Stop | Out-Null

$profileArgs = @()
if ($Release) {
    Get-Command fxc.exe -CommandType Application -ErrorAction Stop | Out-Null
    $profileArgs = @('--release', '--config', 'apps/desktop-gpui/release.toml')
}

Push-Location (Join-Path $PSScriptRoot '..')
try {
    $messages = rustup run --install stable-x86_64-pc-windows-msvc cargo build --locked -p desktop-gpui --message-format=json-render-diagnostics @profileArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $executable = $messages | ConvertFrom-Json | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'desktop-gpui' -and $_.executable
    } | Select-Object -ExpandProperty executable
    if (-not $executable) { throw 'Cargo did not report the desktop-gpui executable.' }

    Copy-Item -LiteralPath 'apps/desktop-gpui/locales' -Destination (Split-Path -Parent $executable) -Recurse -Force
} finally {
    Pop-Location
}
