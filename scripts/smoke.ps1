<#
.SYNOPSIS
    Live smoke test of a DWMend build: starts it, drives it over IPC and
    checks its log, then quits it.

.DESCRIPTION
    Runs target\release\dwmend.exe and dwmendc.exe with DWMEND_HOME set to a
    temporary folder, so your own config, logs and crash snapshot are never
    touched. Each check prints PASS or FAIL; the script exits 1 if any
    failed, and keeps the temporary folder then so you can read its log.

    What it checks: --version and `config check`; startup; a second launch;
    `cmd` results and `notify`; pause (hotkeys released, commands refused,
    hotkeys back); a half-written config save reloading once; a config
    problem being toasted; turning the bar off and on; crash recovery after
    a hard kill; a broken config at startup; autostart; and a clean quit.

    Side effects to expect:
      * DWMend tiles your windows while it runs, and shows them all again
        when it quits.
      * A throwaway window titled "DWMend smoke test" is pinned to workspace
        9 by a rule, so none of your windows are hidden. It's closed at the
        end.
      * The autostart check writes your HKCU Run value `Dwmend`. Whatever
        was there before (and its StartupApproved value) is put back.

    Only one DWMend can run at a time. If yours is running, pass
    -StopRunning: the script quits it first and starts it again at the end.

.EXAMPLE
    cargo build --workspace --release
    .\scripts\smoke.ps1 -StopRunning
#>
[CmdletBinding()]
param(
    [string]$BinDir = 'target\release',
    [switch]$StopRunning,
    [switch]$KeepHome
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$bin = (Resolve-Path (Join-Path $repo $BinDir)).Path
$dwmend = Join-Path $bin 'dwmend.exe'
$dwmendc = Join-Path $bin 'dwmendc.exe'
foreach ($exe in $dwmend, $dwmendc) {
    if (-not (Test-Path $exe)) { throw "$exe is missing; run 'cargo build --workspace --release' first" }
}

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class SmokeWin {
    delegate bool EnumProc(IntPtr hwnd, IntPtr lParam);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc cb, IntPtr lParam);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder name, int max);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);

    // Top-level windows of process `pid` with window class `cls`.
    public static IntPtr[] Find(uint pid, string cls) {
        var found = new List<IntPtr>();
        EnumWindows((h, l) => {
            uint owner;
            GetWindowThreadProcessId(h, out owner);
            if (owner == pid) {
                var name = new StringBuilder(256);
                GetClassName(h, name, name.Capacity);
                if (name.ToString() == cls) found.Add(h);
            }
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }
}
'@

# ---- reporting ---------------------------------------------------------------

$script:failures = 0
function Report([string]$Name, [bool]$Ok, [string]$Detail = '') {
    if ($Ok) {
        Write-Host "PASS  $Name" -ForegroundColor Green
    }
    else {
        $script:failures++
        Write-Host "FAIL  $Name" -ForegroundColor Red
    }
    if ($Detail) { Write-Host "      $Detail" -ForegroundColor DarkGray }
}

# ---- the daemon, its pipe and its log ------------------------------------------

function Invoke-Dwmendc([string[]]$Arguments) {
    $out = & $dwmendc @Arguments 2>&1 | Out-String
    [pscustomobject]@{ Exit = $LASTEXITCODE; Output = $out.Trim() }
}

function Wait-Until([scriptblock]$Condition, [double]$Seconds = 10) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    do {
        $value = & $Condition
        if ($value) { return $value }
        Start-Sleep -Milliseconds 100
    } while ((Get-Date) -lt $deadline)
    return $null
}

function Test-Ping {
    (Invoke-Dwmendc @('query', 'ping')).Exit -eq 0
}

# Every line of every log in DWMEND_HOME, oldest first. The file is open for
# writing, so read it with sharing allowed.
function Get-LogLines {
    $dir = Join-Path $env:DWMEND_HOME 'logs'
    if (-not (Test-Path $dir)) { return @() }
    $lines = foreach ($file in Get-ChildItem $dir -Filter 'dwmend.*.log' | Sort-Object Name) {
        $stream = [IO.File]::Open($file.FullName, 'Open', 'Read', 'ReadWrite')
        try { (New-Object IO.StreamReader $stream).ReadToEnd() -split "`r?`n" }
        finally { $stream.Dispose() }
    }
    @($lines | Where-Object { $_ })
}

function Get-LogMark { (Get-LogLines).Count }

# Log lines after `$Mark` matching `$Pattern`, waiting up to `$Seconds` for at
# least one.
function Wait-Log([int]$Mark, [string]$Pattern, [double]$Seconds = 10) {
    $found = Wait-Until -Seconds $Seconds {
        $new = @(Get-LogLines | Select-Object -Skip $Mark | Where-Object { $_ -match $Pattern })
        if ($new.Count) { , $new }
    }
    if ($found) { , @($found) } else { , @() }
}

function Get-Hotkeys([string]$Line) {
    if ($Line -match 'registered=(\d+) failed=(\d+)') {
        [pscustomobject]@{ Registered = [int]$Matches[1]; Failed = [int]$Matches[2] }
    }
    else {
        [pscustomobject]@{ Registered = -1; Failed = -1 }
    }
}

# A registry value, or $null if it isn't there.
function Get-RegValue([string]$Key, [string]$Name) {
    try { Get-ItemPropertyValue $Key -Name $Name } catch { $null }
}

function Start-Daemon {
    $proc = Start-Process -FilePath $dwmend -PassThru
    if (-not (Wait-Until -Seconds 20 { Test-Ping })) { throw 'DWMend did not answer on its pipe within 20 s' }
    $proc
}

function Stop-Daemon([System.Diagnostics.Process]$Proc) {
    Invoke-Dwmendc @('cmd', 'quit') | Out-Null
    $Proc.WaitForExit(10000) | Out-Null
    $Proc.HasExited
}

function Set-Config([string]$Text) {
    [IO.File]::WriteAllText($configPath, $Text)
}

# ---- setup -----------------------------------------------------------------------

$running = @(Get-Process dwmend, dwmendc -ErrorAction SilentlyContinue)
$restartPath = $null
if ($running) {
    if (-not $StopRunning) {
        throw "DWMend is running (pid $($running.Id -join ', ')). Quit it, or pass -StopRunning to have the script quit it and start it again afterwards."
    }
    $restartPath = ($running | Where-Object Name -EQ 'dwmend' | Select-Object -First 1).Path
    Write-Host "Quitting the running DWMend ($($running.Id -join ', '))"
    & $dwmendc cmd quit | Out-Null
    foreach ($p in $running) { $p.WaitForExit(10000) | Out-Null }
    if (@(Get-Process dwmend, dwmendc -ErrorAction SilentlyContinue).Count) {
        throw 'The running DWMend did not quit'
    }
}

$smokeHome = Join-Path ([IO.Path]::GetTempPath()) "dwmend-smoke-$(Get-Date -Format yyyyMMdd-HHmmss)"
New-Item -ItemType Directory -Force $smokeHome | Out-Null
$savedEnv = @{ DWMEND_HOME = $env:DWMEND_HOME; RUST_LOG = $env:RUST_LOG }
$env:DWMEND_HOME = $smokeHome
$env:RUST_LOG = 'info'
$configPath = Join-Path $smokeHome 'config.toml'
$snapshotPath = Join-Path $smokeHome 'logs\hwnds.json'
Write-Host "DWMEND_HOME = $smokeHome"

$testTitle = 'DWMend smoke test'
$baseConfig = Get-Content (Join-Path $repo 'assets\config.toml') -Raw
$goodConfig = $baseConfig + @"

[[rules]]
match.title = "^$testTitle`$"
action      = "workspace"
workspace   = 9
"@

$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$approvedKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run'
$savedRun = Get-RegValue $runKey Dwmend
$savedApproved = Get-RegValue $approvedKey Dwmend

$daemon = $null
$testWindow = $null
try {
    # ---- without a daemon ----------------------------------------------------

    $r = Invoke-Dwmendc @('--version')
    Report '--version' ($r.Exit -eq 0 -and $r.Output -match '\d+\.\d+\.\d+') $r.Output

    Set-Config $goodConfig
    $r = Invoke-Dwmendc @('config', 'check')
    Report 'config check on a good config exits 0' ($r.Exit -eq 0) "exit $($r.Exit)"

    $bad = Join-Path $smokeHome 'bad.toml'
    [IO.File]::WriteAllText($bad, "[general]`ngapp = 3`n")
    $r = Invoke-Dwmendc @('config', 'check', $bad)
    Report 'config check on an unknown key exits 1' ($r.Exit -eq 1 -and $r.Output -match 'gapp') "exit $($r.Exit)"

    [IO.File]::WriteAllText($bad, "[general`n")
    $r = Invoke-Dwmendc @('config', 'check', $bad)
    Report 'config check on a syntax error fails' ($r.Exit -ne 0) "exit $($r.Exit)"

    # ---- startup -------------------------------------------------------------

    $daemon = Start-Daemon
    $runningLine = Wait-Log 0 'DWMend running'
    Report 'startup' ($runningLine.Count -gt 0) ($runningLine | Select-Object -First 1)
    $startHotkeys = Get-Hotkeys (Get-LogLines | Where-Object { $_ -match 'hotkey listener started' } | Select-Object -First 1)
    Report 'hotkeys registered at startup' ($startHotkeys.Registered -gt 0) `
        "registered=$($startHotkeys.Registered) failed=$($startHotkeys.Failed)"

    # ---- second launch -------------------------------------------------------

    $mark = Get-LogMark
    $second = Start-Process -FilePath $dwmend -Wait -PassThru
    $toast = Wait-Log $mark 'toast .*DWMend is already running'
    Report 'second dwmend.exe exits 0 and the running copy toasts' ($second.ExitCode -eq 0 -and $toast.Count -gt 0) `
        "exit $($second.ExitCode)"
    $r = Invoke-Dwmendc @()
    Report 'second dwmendc.exe exits 1' ($r.Exit -eq 1 -and $r.Output -match 'already running') $r.Output

    # ---- cmd results -----------------------------------------------------------

    $r = Invoke-Dwmendc @('cmd', 'workspace 42')
    Report 'cmd "workspace 42" fails with exit 1' ($r.Exit -eq 1 -and $r.Output -match '"ok": false') ($r.Output -replace '\s+', ' ')

    $mark = Get-LogMark
    $r = Invoke-Dwmendc @('cmd', 'notify info smoke test toast')
    $toast = Wait-Log $mark 'toast level="info" text="smoke test toast"'
    Report 'cmd notify succeeds and logs its toast' ($r.Exit -eq 0 -and $toast.Count -gt 0)

    # ---- pause -------------------------------------------------------------------

    $mark = Get-LogMark
    $r = Invoke-Dwmendc @('cmd', 'toggle_pause')
    $paused = Get-Hotkeys (Wait-Log $mark 'hotkey listener started' | Select-Object -Last 1)
    Report 'pause keeps only pause, reload and quit' ($r.Exit -eq 0 -and $paused.Registered + $paused.Failed -eq 3) `
        "registered=$($paused.Registered) failed=$($paused.Failed)"

    $r = Invoke-Dwmendc @('cmd', 'workspace 2')
    Report 'commands are refused while paused' ($r.Exit -eq 1 -and $r.Output -match 'paused') ($r.Output -replace '\s+', ' ')

    $mark = Get-LogMark
    Invoke-Dwmendc @('cmd', 'toggle_pause') | Out-Null
    $resumed = Get-Hotkeys (Wait-Log $mark 'hotkey listener started' | Select-Object -Last 1)
    Report 'resume restores every hotkey' ($resumed.Registered -eq $startHotkeys.Registered) `
        "registered=$($resumed.Registered) failed=$($resumed.Failed)"

    # ---- config reloads ------------------------------------------------------------

    # A save written in two parts 50 ms apart, as some editors do.
    $mark = Get-LogMark
    $half = [Math]::Floor($goodConfig.Length / 2)
    Set-Config $goodConfig.Substring(0, $half)
    Start-Sleep -Milliseconds 50
    Set-Config $goodConfig
    Wait-Log $mark 'daemon: config reloaded' | Out-Null
    Start-Sleep -Seconds 1.5
    $reloads = @(Get-LogLines | Select-Object -Skip $mark | Where-Object { $_ -match 'daemon: config reloaded' })
    Report 'a half-written save reloads exactly once' ($reloads.Count -eq 1) "$($reloads.Count) reloads"

    $mark = Get-LogMark
    Set-Config ($goodConfig -replace '(?m)^workspace_count', "gapp = 3`nworkspace_count")
    $problem = Wait-Log $mark 'config problem.*gapp'
    $toast = Wait-Log $mark 'toast level="warn".*problem'
    Report 'a config problem is logged and toasted' ($problem.Count -gt 0 -and $toast.Count -gt 0)

    $bars = { @([SmokeWin]::Find([uint32]$daemon.Id, 'DwmendStatusBar') | Where-Object { [SmokeWin]::IsWindowVisible($_) }).Count }
    Report 'the bar is shown' ((& $bars) -gt 0) "$(& $bars) visible"
    Set-Config ($goodConfig -replace '(?m)^bar_enabled\s*=\s*true', 'bar_enabled = false')
    Report 'bar_enabled = false hides it' ([bool](Wait-Until { (& $bars) -eq 0 }))
    Set-Config $goodConfig
    Report 'bar_enabled = true shows it again' ([bool](Wait-Until { (& $bars) -gt 0 }))

    # ---- crash recovery ------------------------------------------------------------

    $psi = New-Object Diagnostics.ProcessStartInfo 'powershell.exe'
    # Application.Run, not ShowDialog: WinForms ends a modal dialog as soon as
    # it's hidden, which DWMend does to it.
    $psi.Arguments = "-NoProfile -Command `"Add-Type -AssemblyName System.Windows.Forms; `$f = New-Object Windows.Forms.Form; `$f.Text = '$testTitle'; [Windows.Forms.Application]::Run(`$f)`""
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $testWindow = [Diagnostics.Process]::Start($psi)

    $hwnd = Wait-Until -Seconds 15 {
        $state = (Invoke-Dwmendc @('query', 'state')).Output | ConvertFrom-Json
        $ws = $state.data.workspaces | Where-Object id -EQ 9
        if ($ws) { @($ws.windows | Where-Object title -EQ $testTitle | ForEach-Object hwnd) | Select-Object -First 1 }
    }
    Report 'a rule pins the test window to workspace 9' ($null -ne $hwnd) "hwnd $hwnd"

    if ($hwnd) {
        $hidden = Wait-Until { -not [SmokeWin]::IsWindowVisible([IntPtr][long]$hwnd) }
        $recorded = Wait-Until {
            if (Test-Path $snapshotPath) {
                @(Get-Content $snapshotPath -Raw | ConvertFrom-Json | Where-Object { $_.hwnd -eq $hwnd }).Count
            }
        }
        Report 'the test window is hidden and in the snapshot' ([bool]$hidden -and [bool]$recorded)

        Stop-Process -Id $daemon.Id -Force
        $daemon.WaitForExit(5000) | Out-Null
        Report 'after a hard kill the window stays hidden' (-not [SmokeWin]::IsWindowVisible([IntPtr][long]$hwnd))

        $mark = Get-LogMark
        $daemon = Start-Daemon
        $recovered = Wait-Log $mark 'previous session ended uncleanly.*shown=[1-9]'
        Report 'the next start shows the windows it had hidden' ($recovered.Count -gt 0) ($recovered | Select-Object -First 1)
    }

    # ---- broken config at startup -----------------------------------------------

    Report 'clean quit before the broken-config start' (Stop-Daemon $daemon)
    Set-Config "[general`n"
    $mark = Get-LogMark
    $daemon = Start-Daemon
    $invalid = Wait-Log $mark 'config is invalid; running on the built-in defaults'
    $toast = Wait-Log $mark 'toast level="error"'
    Report 'a broken config at startup falls back to the defaults' ($invalid.Count -gt 0 -and $toast.Count -gt 0)

    $mark = Get-LogMark
    Set-Config $goodConfig
    $reload = Wait-Log $mark 'daemon: config reloaded'
    Report 'saving a fixed config applies it' ($reload.Count -gt 0)

    # ---- autostart -----------------------------------------------------------------

    $r = Invoke-Dwmendc @('autostart', 'enable')
    $value = Get-RegValue $runKey Dwmend
    Report 'autostart enable writes the Run value' ($r.Exit -eq 0 -and $value -eq "`"$dwmend`"") $value
    $r = Invoke-Dwmendc @('autostart', 'status')
    Report 'autostart status reports it' ($r.Output -match '^autostart enabled') $r.Output
    $r = Invoke-Dwmendc @('autostart', 'disable', '--if-this')
    $value = Get-RegValue $runKey Dwmend
    Report 'autostart disable --if-this removes it' ($r.Exit -eq 0 -and $null -eq $value) $r.Output

    # ---- clean quit ------------------------------------------------------------------

    $mark = Get-LogMark
    $quit = Stop-Daemon $daemon
    $clean = Wait-Log $mark 'DWMend exited cleanly'
    Report 'a clean quit exits, logs it and removes the snapshot' ($quit -and $clean.Count -gt 0 -and -not (Test-Path $snapshotPath))
    if ($hwnd) {
        Report 'the clean quit shows the test window' ([SmokeWin]::IsWindowVisible([IntPtr][long]$hwnd))
    }
    $daemon = $null
}
catch {
    Report "unexpected error: $($_.Exception.Message)" $false $_.ScriptStackTrace
}
finally {
    if ($daemon -and -not $daemon.HasExited) {
        Invoke-Dwmendc @('cmd', 'quit') | Out-Null
        if (-not $daemon.WaitForExit(10000)) { Stop-Process -Id $daemon.Id -Force }
    }
    if ($testWindow -and -not $testWindow.HasExited) { Stop-Process -Id $testWindow.Id -Force }

    if ($null -ne $savedRun) { Set-ItemProperty $runKey -Name Dwmend -Value $savedRun }
    else { Remove-ItemProperty $runKey -Name Dwmend -ErrorAction SilentlyContinue }
    if ($null -ne $savedApproved) { Set-ItemProperty $approvedKey -Name Dwmend -Value $savedApproved -Type Binary }
    else { Remove-ItemProperty $approvedKey -Name Dwmend -ErrorAction SilentlyContinue }

    foreach ($name in $savedEnv.Keys) {
        if ($null -eq $savedEnv[$name]) { Remove-Item "env:$name" -ErrorAction SilentlyContinue }
        else { Set-Item "env:$name" -Value $savedEnv[$name] }
    }

    if ($restartPath) {
        Write-Host "Starting your DWMend again: $restartPath"
        Start-Process -FilePath $restartPath
    }

    if ($script:failures -eq 0 -and -not $KeepHome) {
        Remove-Item -Recurse -Force $smokeHome -ErrorAction SilentlyContinue
    }
    else {
        Write-Host "Logs kept in $smokeHome\logs"
    }
}

Write-Host ''
if ($script:failures) {
    Write-Host "$($script:failures) check(s) failed" -ForegroundColor Red
    exit 1
}
Write-Host 'All checks passed' -ForegroundColor Green
