<#
.SYNOPSIS
    Builds the per-user DWMend MSI with WiX Toolset v7.

.DESCRIPTION
    Restores the `wix` tool pinned in .config\dotnet-tools.json, adds the
    Util and UI extensions at the same version (cached in .wix\), and
    builds crates\dwmend\wix\main.wxs into an MSI. The version comes from
    the workspace Cargo.toml; a pre-release suffix such as `-rc.1` is
    dropped, because MSI versions must be numeric.

    Build the binaries first: cargo build --workspace --release

.PARAMETER AcceptEula
    Accept the WiX Toolset v7 Open Source Maintenance Fee EULA for this
    build (passes `-acceptEula wix7`). Without it, wix fails unless you
    have accepted the EULA before with `dotnet wix eula accept wix7`.
    See https://wixtoolset.org/osmf/

.PARAMETER Version
    The MSI version to build, in place of the one in Cargo.toml. Useful for
    testing an upgrade with two builds of the same code.

.EXAMPLE
    cargo build --workspace --release
    .\scripts\build-msi.ps1 -AcceptEula
#>
[CmdletBinding()]
param(
    [string]$BinDir = 'target\release',
    [string]$Output = 'target\wix\dwmend.msi',
    [string]$Version,
    [switch]$AcceptEula
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Invoke-Native {
    param([string]$Exe, [string[]]$Arguments)
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Exe $($Arguments -join ' ') failed with exit code $LASTEXITCODE"
    }
}

Push-Location (Join-Path $PSScriptRoot '..')
try {
    $line = Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $line) { throw 'Could not find a version line in Cargo.toml' }
    $cargoVersion = $line.Matches[0].Groups[1].Value
    $msiVersion = if ($Version) { $Version } else { ($cargoVersion -split '[-+]')[0] }

    $manifest = Get-Content .config\dotnet-tools.json -Raw | ConvertFrom-Json
    $wixVersion = $manifest.tools.wix.version

    foreach ($exe in 'dwmend.exe', 'dwmendc.exe') {
        if (-not (Test-Path (Join-Path $BinDir $exe))) {
            throw "$BinDir\$exe is missing; run 'cargo build --workspace --release' first"
        }
    }

    $eula = if ($AcceptEula) { @('-acceptEula', 'wix7') } else { @() }

    Invoke-Native dotnet @('tool', 'restore')
    foreach ($ext in 'WixToolset.Util.wixext', 'WixToolset.UI.wixext') {
        Invoke-Native dotnet (@('wix', 'extension', 'add', "$ext/$wixVersion") + $eula)
    }

    New-Item -ItemType Directory -Force -Path (Split-Path $Output) | Out-Null
    Write-Host "Building $Output (DWMend $cargoVersion, MSI version $msiVersion, WiX $wixVersion)"
    Invoke-Native dotnet (@(
            'wix', 'build', 'crates\dwmend\wix\main.wxs',
            '-arch', 'x64',
            '-ext', 'WixToolset.Util.wixext',
            '-ext', 'WixToolset.UI.wixext',
            '-d', "Version=$msiVersion",
            '-d', "BinDir=$((Resolve-Path $BinDir).Path)",
            '-o', $Output
        ) + $eula)
}
finally {
    Pop-Location
}
