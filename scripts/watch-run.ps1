# Watches unattended runs (scripts\autotest.ps1, scripts\ab.ps1) and says when one looks stuck, one line per event:
#   scripts\watch-run.ps1 [-Root <folder>] [-StallSeconds 180]
# It follows the newest run.log under -Root (default: ab.ps1's runs and %TEMP%\victory-autotest) and every
# victory.exe, and prints a line when:
# - STALL: the title runs but its log has not grown for -StallSeconds (a hang, or a wait that does not end);
# - SPIN:  as STALL, while the title keeps one core or more busy (a tight loop rather than a wait);
# - QUIET: no title has run and no log has changed for -IdleSeconds (a step of ab.ps1 that does not end:
#          a build, a cache copy, a warm-up);
# - GONE:  the title ended while its run's summary is not written yet (a crash the script will report);
# - OK:    a heartbeat every -HeartbeatMinutes with the newest log and what the title is doing.
# Lines are only printed on a change, so it can run beside a long A/B (for example under an agent's monitor) without
# noise. It only reads; it never stops anything.
param(
    [string[]]$Root = @((Join-Path $env:LOCALAPPDATA 'victory\ab\runs'), (Join-Path $env:TEMP 'victory-autotest')),
    [ValidateRange(30, 3600)][int]$StallSeconds = 180,
    [ValidateRange(60, 7200)][int]$IdleSeconds = 900,
    [ValidateRange(1, 120)][int]$HeartbeatMinutes = 10,
    [ValidateRange(2, 60)][int]$IntervalSeconds = 10
)
$ErrorActionPreference = 'Continue'
function Say([string]$what) {
    [Console]::Out.WriteLine(('[{0}] {1}' -f (Get-Date -Format 'HH:mm:ss'), $what))
    [Console]::Out.Flush()
}
function Get-NewestLog {
    $Root | Where-Object { Test-Path -LiteralPath $_ } | ForEach-Object {
        # A run's log, or ab.ps1's offline warm-up (its workers are victory.exe too).
        # (By name: -Include is ignored with -LiteralPath.)
        Get-ChildItem -LiteralPath $_ -Recurse -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -eq 'run.log' -or $_.Name -like 'warm-*.log' }
    } | Sort-Object LastWriteTime | Select-Object -Last 1
}
# The size as the file has it now. A directory listing's length lags while another process holds the file open for
# writing (NTFS updates the entry lazily): a title's growing run.log read as unchanged for ten minutes.
function Get-LiveSize([string]$path) {
    try {
        $s = [IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete)
        try { $s.Length } finally { $s.Dispose() }
    } catch { -1 }
}
$cores = [Environment]::ProcessorCount
$last = @{ Log = $null; Size = -1; Grew = Get-Date; Cpu = @{}; At = Get-Date; State = 'start'; Beat = Get-Date; Any = Get-Date }
Say "watching $($Root -join ', ') (stall after $StallSeconds s, quiet after $IdleSeconds s)"
while ($true) {
    Start-Sleep -Seconds $IntervalSeconds
    $now = Get-Date
    $log = Get-NewestLog
    $size = if ($log) { Get-LiveSize $log.FullName } else { -1 }
    if ($log -and $log.FullName -ne $last.Log) {
        $last.Log = $log.FullName; $last.Size = $size; $last.Grew = $now; $last.Any = $now
        $last.State = 'running'
        Say "following $($log.FullName)"
    } elseif ($size -ne $last.Size) {
        $last.Size = $size; $last.Grew = $now; $last.Any = $now
    }
    # The title's processes and how busy they keep the CPU (in cores) since the last look.
    $procs = @(Get-Process -Name victory -ErrorAction SilentlyContinue)
    $busy = 0.0
    $seconds = ($now - $last.At).TotalSeconds
    $cpu = @{}
    foreach ($p in $procs) {
        try { $t = $p.TotalProcessorTime.TotalSeconds } catch { continue }
        $cpu[$p.Id] = $t
        if ($last.Cpu.ContainsKey($p.Id) -and $seconds -gt 0) { $busy += ($t - $last.Cpu[$p.Id]) / $seconds }
    }
    $last.Cpu = $cpu; $last.At = $now
    if ($procs.Count) { $last.Any = $now }
    $silent = ($now - $last.Grew).TotalSeconds
    $state = if ($procs.Count -and $silent -ge $StallSeconds) {
        if ($busy -ge 0.9) { 'spin' } else { 'stall' }
    } elseif (-not $procs.Count -and ($now - $last.Any).TotalSeconds -ge $IdleSeconds) {
        'quiet'
    } elseif ($procs.Count) { 'running' } else { 'between' }
    if ($state -ne $last.State) {
        switch ($state) {
            'stall' { Say ("STALL: the title runs (pid {0}) but {1} has not grown for {2:0} s; {3:0.0} cores busy" -f ($procs.Id -join ','), $last.Log, $silent, $busy) }
            'spin' { Say ("SPIN: the title (pid {0}) keeps {1:0.0} cores busy while {2} has not grown for {3:0} s" -f ($procs.Id -join ','), $busy, $last.Log, $silent) }
            'quiet' { Say ("QUIET: no title and no log change for {0:0} s (a build, a cache copy or a warm-up that does not end?)" -f ($now - $last.Any).TotalSeconds) }
            'between' {
                if ($last.State -in 'running', 'stall', 'spin' -and $last.Log) {
                    # autotest writes the summary a few seconds after the title ends: look again a little later.
                    $summary = Join-Path (Split-Path $last.Log) 'summary.txt'
                    Start-Sleep -Seconds 20
                    if ((Split-Path -Leaf $last.Log) -eq 'run.log' -and -not (Test-Path -LiteralPath $summary)) {
                        Say "GONE: the title ended and $summary is not written yet"
                    }
                }
            }
            'running' { if ($last.State -in 'stall', 'spin', 'quiet') { Say 'recovered: the title runs and its log grows again' } }
        }
        $last.State = $state
    }
    if (($now - $last.Beat).TotalMinutes -ge $HeartbeatMinutes) {
        $last.Beat = $now
        Say ("OK: {0}; {1} title process(es), {2:0.0} cores busy; log grew {3:0} s ago" -f $state, $procs.Count, $busy, $silent)
    }
}
