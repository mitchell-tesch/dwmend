<#
.SYNOPSIS
    Prints one version's section of CHANGELOG.md, for a release's notes.

.DESCRIPTION
    Finds the `## [<version>]` heading and returns everything up to the
    next `## [` heading or link definition, without the heading itself.
    Fails if the changelog has no section for the version, so a release
    can't go out without notes. The release workflow uses it as the
    GitHub release's body.

.EXAMPLE
    .\scripts\release-notes.ps1 -Version 0.3.0
.EXAMPLE
    .\scripts\release-notes.ps1 -Version 0.3.0 -OutFile notes.md
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Version,
    [string]$Changelog = (Join-Path $PSScriptRoot '../CHANGELOG.md'),
    [string]$OutFile
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Version = $Version -replace '^v', ''
$lines = Get-Content $Changelog
$heading = "## [$Version]"
$start = [Array]::FindIndex($lines, [Predicate[string]] { param($l) $l.StartsWith($heading) })
if ($start -lt 0) {
    throw "CHANGELOG.md has no '$heading' section"
}
$end = $lines.Count
for ($i = $start + 1; $i -lt $lines.Count; $i++) {
    if ($lines[$i] -match '^## \[' -or $lines[$i] -match '^\[[^\]]+\]:\s') {
        $end = $i
        break
    }
}
$notes = ($lines[($start + 1)..($end - 1)] -join "`n").Trim()
if (-not $notes) {
    throw "CHANGELOG.md's '$heading' section is empty"
}
if ($OutFile) {
    [IO.File]::WriteAllText([IO.Path]::GetFullPath($OutFile), $notes + "`n")
    Write-Host "Wrote the $Version notes to $OutFile"
}
else {
    $notes
}
