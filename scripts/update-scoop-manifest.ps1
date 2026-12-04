<#
.SYNOPSIS
    Writes bucket\dwmend.json, the Scoop manifest, for a GitHub release.

.DESCRIPTION
    Downloads the release's dwmend.exe and dwmendc.exe, hashes them, and
    writes the manifest that `scoop bucket add dwmend <this repo>` serves.
    The release workflow runs it after publishing each non-prerelease and
    pushes the result to main. dwmendc.exe is left out if the release
    doesn't have it (releases before v0.3.0).

.EXAMPLE
    .\scripts\update-scoop-manifest.ps1 -Tag v0.3.0
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Tag,
    [string]$Repository = 'mitchell-tesch/dwmend',
    [string]$Path = (Join-Path $PSScriptRoot '../bucket/dwmend.json')
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$headers = @{ 'User-Agent' = 'dwmend-scoop-manifest' }
if ($env:GITHUB_TOKEN) { $headers.Authorization = "Bearer $env:GITHUB_TOKEN" }
$release = Invoke-RestMethod -Headers $headers "https://api.github.com/repos/$Repository/releases/tags/$Tag"
$version = $Tag -replace '^v', ''

$urls = @()
$hashes = @()
$temp = New-Item -ItemType Directory -Force -Path (Join-Path ([IO.Path]::GetTempPath()) "dwmend-scoop-$version")
try {
    foreach ($exe in 'dwmend.exe', 'dwmendc.exe') {
        $asset = $release.assets | Where-Object name -EQ $exe
        if (-not $asset) {
            if ($exe -eq 'dwmend.exe') { throw "Release $Tag has no dwmend.exe" }
            continue
        }
        $file = Join-Path $temp $exe
        Invoke-WebRequest -Headers $headers $asset.browser_download_url -OutFile $file
        $urls += $asset.browser_download_url
        $hashes += (Get-FileHash -Algorithm SHA256 $file).Hash.ToLower()
    }
}
finally {
    Remove-Item -Recurse -Force $temp
}

$download = "https://github.com/$Repository/releases/download"
$manifest = [ordered]@{
    version      = $version
    description  = 'Tiling window manager for Windows 11'
    homepage     = "https://github.com/$Repository"
    license      = 'MIT'
    notes        = @(
        'Start DWMend from the Start Menu. To start it at sign-in, tick "Start with Windows" in its tray menu.'
        'Quit DWMend (tray > Quit) before `scoop update` or `scoop uninstall`.'
        'The config in %APPDATA%\dwmend is kept on uninstall.'
    )
    architecture = [ordered]@{
        '64bit' = [ordered]@{ url = $urls; hash = $hashes }
    }
    # Remove the autostart entry on uninstall (not update), but only if it
    # starts this copy, as the MSI does.
    pre_uninstall = @(
        "if (`$cmd -eq 'uninstall') {"
        "    Start-Process `"`$dir\dwmend.exe`" -ArgumentList 'autostart', 'disable', '--if-this' -Wait"
        '}'
    )
    shortcuts    = @(, @('dwmend.exe', 'DWMend'))
    checkver     = 'github'
    autoupdate   = [ordered]@{
        architecture = [ordered]@{
            '64bit' = [ordered]@{
                url  = @("$download/v`$version/dwmend.exe", "$download/v`$version/dwmendc.exe")
                hash = [ordered]@{ url = '$url.sha256' }
            }
        }
    }
}
if ($urls.Count -gt 1) {
    # Just before `shortcuts`, where Scoop manifests usually have it.
    $manifest.Insert(7, 'bin', 'dwmendc.exe')
}

$json = $manifest | ConvertTo-Json -Depth 10
[IO.File]::WriteAllText([IO.Path]::GetFullPath($Path), $json + "`n")
Write-Host "Wrote $Path for $Tag ($($urls.Count) files)"
