# Runs the title with nobody at the keyboard and reports how it went: from a copy of your saves, through the start
# screen and the intro video, then a set time in the world.
#   scripts\autotest.ps1 -Exe <path of your own copy's executable>
# Enter (the A button) is pressed every 3 s until the world is shown (every frame 500 draws or more for -WorldSeconds),
# then no more keys. That takes a save that has been through the first start: its legal terms were accepted there, by
# you, and are never clicked through here. Your saves are copied and the copy is used; your own are not written.
# Once the world is shown, the measuring waits until no host pipeline is left to make (the queue the frame lines report
# is empty), so that a build still filling its pipeline library is not measured while its compiler threads run. A run
# that does not get there within -ReadyTimeout is measured anyway and reported as "warming".
# -Seconds       seconds measured (default 60)
# -Timeout       seconds from the start to wait for the world (default 300)
# -WorldSeconds  seconds of world frames before the keys stop (default 10)
# -ReadyTimeout  seconds after the world to wait for an empty pipeline queue (default 300; 0: measure at once)
# -Out           folder for the log, the captures and the summary, outside the clone
#                (default: %TEMP%\victory-autotest\<date and time>)
# -Captures      also save frames shown as PNG (VICTORY_CAPTURE): powers of two up to 1024 (the start screen and loading),
#                then six at 2, 5, 8, 11, 14 and 17 s after the world is shown and one after the measuring, all outside
#                the measured seconds (a capture costs about 0.2 s of a frame). Measuring then starts 19 s after the
#                world at the earliest. The same seconds in every run, so two builds' frames can be compared.
# -FreshCache    an empty cache in -Out instead of your usual one (slow: every shader is translated again)
# -KeepSaves     keep the copy of the saves in -Out
# -WatchIntro    play the title's intro video (VICTORY_SKIP_BINK=1 is set otherwise: movies that play once end at
#                once, about 15-20 s less to the world; a build without that switch plays them anyway)
# -NoBook        do not write down the title's pipelines (VICTORY_PIPELINE_BOOK=1 is set otherwise, so that
#                `victory warm --used` can make them ahead of the next run of a new build)
# -Root          another clone (a worktree of an older commit, say) whose target\diag\victory.exe and
#                scripts\play-nvidia.ps1 are run instead of this one's: scripts\ab.ps1 measures two builds so
# -Build         diag (the default) or release: target\<build>\victory.exe. A release build to measure is built with
#                `cargo build --release -p victory --features harness` (scripted keys and the world mark without the
#                rest of diagnostics); it writes no captures, CPU or memory lines, so those parts of the summary are empty.
# -Quality, -SeriesX, -Resolution, -Adapter, -More: as play-nvidia.ps1. Smooth Motion is always off here.
# -RayTracing     keep the title's ray-tracing passes, as play-nvidia.ps1 -RayTracing (the rest as -More)
# -NoOverlay      no overlay of the run's numbers at the top left of the picture. Tests show it by default (VICTORY_OVERLAY=1,
#                 set here so that an older build's launcher takes it too; a build without it ignores it); play does
#                 not unless asked (play-nvidia.ps1 -Overlay). The captured PNGs never show it. (-Overlay: kept, the same.)
# Writes summary.txt (for people), summary.json (for scripts\ab.ps1) and warnings.txt (each kind of warning and error
# the log has, with its count) to -Out.
# Exit code 0: the world was shown and the measured time passed with no crash, device loss or panic. 1 otherwise.
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateRange(10, 3600)][int]$Seconds = 60,
    [ValidateRange(30, 3600)][int]$Timeout = 300,
    [ValidateRange(1, 120)][int]$WorldSeconds = 10,
    [ValidateRange(0, 3600)][int]$ReadyTimeout = 300,
    [string]$Out,
    [switch]$Captures,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [switch]$FreshCache,
    [switch]$KeepSaves,
    [switch]$NoBook,
    [switch]$WatchIntro,
    [switch]$Quality,
    [switch]$RayTracing,
    [switch]$Overlay,
    [switch]$NoOverlay,
    [switch]$SeriesX,
    [ValidateSet('2160', '1440', '1080', '720', '540', '480')][string]$Resolution,
    [string]$Adapter,
    [string]$Root,
    [hashtable]$More = @{}
)
$ErrorActionPreference = 'Stop'
$own = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$clone = if ($Root) { (Resolve-Path -LiteralPath $Root).Path } else { $own }
$launcher = Join-Path $clone 'scripts\play-nvidia.ps1'
$victory = Join-Path $clone "target\$Build\victory.exe"
if (-not (Test-Path -LiteralPath $victory -PathType Leaf)) {
    $how = if ($Build -eq 'release') { '`cargo build --release -p victory --features harness`' } else { 'the diagnostics build (README.md)' }
    Write-Host "No $victory. Build it first: $how."
    exit 1
}
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Write-Host "No $Exe."; exit 1 }
$Exe = (Resolve-Path -LiteralPath $Exe).Path

# Where the runtime keeps saves and caches now (victory.toml and the VICTORY_*_DIR settings).
Push-Location -LiteralPath $clone
try { $config = & $victory config 2>&1 | ForEach-Object { "$_" } } finally { Pop-Location }
function Get-ConfigPath([string]$name) {
    $line = $config | Where-Object { $_ -match "^$name\s*:\s*(.+)$" } | Select-Object -First 1
    if ($line -match "^$name\s*:\s*(.+)$") { return $Matches[1].Trim() }
    return $null
}
$dataDir = Get-ConfigPath 'data_dir'
if (-not $dataDir -or -not (Test-Path -LiteralPath $dataDir -PathType Container)) {
    Write-Host "No saves at '$dataDir'. Start the title once yourself and accept its first-start screens, then run this again."
    exit 1
}

if (-not $Out) { $Out = Join-Path $env:TEMP ('victory-autotest\' + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
$Out = [IO.Path]::GetFullPath($Out)
foreach ($c0 in $own, $clone) {
    if ($Out.StartsWith($c0, [StringComparison]::OrdinalIgnoreCase)) { Write-Host "-Out must be outside the clone ($c0)."; exit 1 }
}
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$saves = Join-Path $Out 'data'
if (Test-Path -LiteralPath $saves) { Write-Host "$saves already exists; pick another -Out."; exit 1 }
Write-Host "Copying your saves to $saves"
Copy-Item -LiteralPath $dataDir -Destination $saves -Recurse

$settings = @{}
if (-not $NoBook) { $settings.VICTORY_PIPELINE_BOOK = '1' }
if (-not $WatchIntro) { $settings.VICTORY_SKIP_BINK = '1' }
if (-not $NoOverlay) { $settings.VICTORY_OVERLAY = '1' }
# The launcher turns on mouse aiming (VICTORY_MNK=1), so a mouse moved during a test would turn the camera and
# change the scene being measured. Tests leave the mouse out of the camera; -More can turn it back on.
$settings.VICTORY_NATIVE_MOUSE = '0'
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }
$keys = @((0..[int](($Timeout - 8) / 3)) | ForEach-Object { '{0}:Enter' -f (8 + 3 * $_) })
$settings.VICTORY_KEYS = $keys -join ','
$settings.VICTORY_KEYS_UNTIL_WORLD = "$WorldSeconds"
if ($Captures) {
    $frameDir = Join-Path $Out 'frames'
    New-Item -ItemType Directory -Force -Path $frameDir | Out-Null
    $settings.VICTORY_CAPTURE = $frameDir
    $settings.VICTORY_CAPTURE_POWERS_UNTIL = '1024'
    $trigger = Join-Path $Out 'capture.now'
    $settings.VICTORY_CAPTURE_TRIGGER = $trigger
}
# Seconds after the world at which a frame is captured (-Captures).
$captureAt = @(2, 5, 8, 11, 14, 17)
$captureNext = 0
$launch = @{ Exe = $Exe; NoSmoothMotion = $true; More = $settings; Build = $Build }
if ($Quality) { $launch.Quality = $true }
if ($RayTracing) { $launch.RayTracing = $true }
if ($SeriesX) { $launch.SeriesX = $true }
if ($Resolution) { $launch.Resolution = $Resolution }
if ($Adapter) { $launch.Adapter = $Adapter }

$esc = [char]27
$queueRe = '\((\d+) being made\)'
$log = Join-Path $Out 'run.log'
$kept = @{ VICTORY_DATA_DIR = $env:VICTORY_DATA_DIR; VICTORY_CACHE_DIR = $env:VICTORY_CACHE_DIR }
$env:VICTORY_DATA_DIR = $saves
if ($FreshCache) { $env:VICTORY_CACHE_DIR = Join-Path $Out 'cache' }
$started = Get-Date
$job = $null
$worldAt = $null
$readyAt = $null
$warming = $false
$measureLine = $null
$measureEndLine = $null
$ended = $null
$reason = $null
$reader = $null
$lineNo = 0
$lastQueues = New-Object System.Collections.Generic.List[int]
try {
    # The launcher runs in a job (a process of its own) so that this script can watch the log as it is written.
    $job = Start-Job -ArgumentList $launcher, $launch, $log -ScriptBlock {
        param($launcher, $launch, $log)
        $writer = New-Object IO.StreamWriter($log, $false, (New-Object Text.UTF8Encoding($false)))
        $writer.AutoFlush = $true
        try { & $launcher @launch *>&1 | ForEach-Object { $writer.WriteLine("$_") } } finally { $writer.Dispose() }
        $LASTEXITCODE
    }
    Write-Host "Started; log at $log"
    while ($true) {
        Start-Sleep -Seconds 1
        $elapsed = ((Get-Date) - $started).TotalSeconds
        if ($job.State -ne 'Running') { $reason = 'the title ended on its own'; break }
        # New lines of the log since the last look (it is only ever appended to).
        if (-not $reader -and (Test-Path -LiteralPath $log)) {
            $reader = New-Object IO.StreamReader((New-Object IO.FileStream($log, 'Open', 'Read', 'ReadWrite')))
        }
        if ($reader) {
            while ($null -ne ($line = $reader.ReadLine())) {
                $lineNo++
                if (-not $worldAt -and $line -match 'the world is shown: scripted keys') {
                    $worldAt = $elapsed
                    Write-Host ("The world is shown after {0:0} s" -f $worldAt)
                }
                if ($worldAt -and $line -match $queueRe) { $lastQueues.Add([int]$Matches[1]) }
            }
        }
        if (-not $worldAt -and $elapsed -gt $Timeout) { $reason = "no world within $Timeout s"; break }
        # Frames at set seconds after the world (the runtime removes the file when it takes one).
        while ($Captures -and $worldAt -and $captureNext -lt $captureAt.Count -and $elapsed -ge $worldAt + $captureAt[$captureNext]) {
            New-Item -ItemType File -Force -Path $trigger | Out-Null
            $captureNext++
        }
        if ($worldAt -and -not $readyAt) {
            $n = $lastQueues.Count
            $empty = $n -ge 2 -and $lastQueues[$n - 1] -eq 0 -and $lastQueues[$n - 2] -eq 0
            $late = $elapsed -ge $worldAt + $ReadyTimeout
            $captured = -not $Captures -or $elapsed -ge $worldAt + $captureAt[-1] + 2
            if (($empty -or $late -or $ReadyTimeout -eq 0) -and $captured) {
                $readyAt = $elapsed
                $measureLine = $lineNo
                $warming = -not $empty -and $ReadyTimeout -gt 0
                $q = if ($n) { $lastQueues[$n - 1] } else { 0 }
                if ($warming) { Write-Host ("Still {0} pipelines to make after {1} s: measuring anyway (warming)" -f $q, $ReadyTimeout) }
                else { Write-Host ("Ready {0:0} s after the world (no pipeline left to make); measuring for {1} s" -f ($readyAt - $worldAt), $Seconds) }
            }
        }
        # Where the run is, as a progress bar (id 2: scripts\ab.ps1's own is id 1).
        $q = if ($lastQueues.Count) { $lastQueues[$lastQueues.Count - 1] } else { 0 }
        if (-not $worldAt) {
            Write-Progress -Id 2 -Activity 'autotest' -Status ("waiting for the world: {0:0} s of {1}" -f $elapsed, $Timeout) -PercentComplete ([math]::Min(99, 100 * $elapsed / $Timeout))
        } elseif (-not $readyAt) {
            Write-Progress -Id 2 -Activity 'autotest' -Status ("the world is shown; {0} pipelines still being made" -f $q) -PercentComplete -1
        } else {
            Write-Progress -Id 2 -Activity 'autotest' -Status ("measuring: {0:0} s of {1}" -f ($elapsed - $readyAt), $Seconds) -PercentComplete ([math]::Min(99, 100 * ($elapsed - $readyAt) / $Seconds))
        }
        if ($readyAt -and $elapsed -ge $readyAt + $Seconds) {
            $measureEndLine = $lineNo
            # One more frame after the measuring (the late picture), then done.
            if ($Captures) { New-Item -ItemType File -Force -Path $trigger | Out-Null; Start-Sleep -Seconds 3 }
            break
        }
    }
} finally {
    Write-Progress -Id 2 -Activity 'autotest' -Completed
    if ($reader) { $reader.Dispose() }
    # Ends the title (it does not end by itself) as its close button does (WM_SYSCOMMAND SC_CLOSE: the runtime
    # suspends the title as the console would and saves its pipeline library on the way out; a plain WM_CLOSE is
    # one the title never handles). It is ended by force only if it is still there after 30 s.
    $full = [IO.Path]::GetFullPath($victory)
    $closed = $null
    if (-not ('VictoryAutotest.Window' -as [type])) {
        Add-Type -Namespace VictoryAutotest -Name Window -MemberDefinition '[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);'
    }
    foreach ($p in @(Get-Process -Name victory -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $full })) {
        $asked = $p.MainWindowHandle -ne [IntPtr]::Zero -and
            [VictoryAutotest.Window]::PostMessageW($p.MainWindowHandle, 0x0112, [IntPtr]0xF060, [IntPtr]::Zero)
        $closed = $asked -and $p.WaitForExit(30000)
        if (-not $closed) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    }
    if ($job) { $null = Wait-Job $job -Timeout 60; $ended = Receive-Job $job -ErrorAction SilentlyContinue | Select-Object -Last 1; Remove-Job $job -Force }
    foreach ($k in $kept.Keys) { if ($null -eq $kept[$k]) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue } else { Set-Item "Env:$k" $kept[$k] } }
}

# The log, without the terminal colour codes.
$lines = @(Get-Content -LiteralPath $log | ForEach-Object { $_ -replace "$esc\[[0-9;]*m", '' })
$c = [Globalization.CultureInfo]::InvariantCulture
function Get-Time([string]$l) {
    # The log's times are UTC: kept as UTC, so that 'o' writes them with their Z.
    if ($l -match '^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z') { return [datetime]::Parse($Matches[1], $c, [Globalization.DateTimeStyles]'AssumeUniversal, AdjustToUniversal') }
    return $null
}
function Get-First([string]$pattern) { $lines | Where-Object { $_ -match $pattern } | Select-Object -First 1 }
# Only samples read during measurement. A run that ends on its own can have unread final lines.
if ($null -eq $measureEndLine) { $measureEndLine = $lines.Count }
$measured = if ($null -ne $measureLine -and $measureLine -lt $measureEndLine) {
    $lines[$measureLine..($measureEndLine - 1)]
} else { @() }
$frameLine = 'victory_gpu::host: ([\d.]+) fps, ([\d.]+) ms/frame \(([\d.]+) preparing.*?; ([\d.]+) on the GPU.*?\), (\d+) draws/frame'
$frames = foreach ($l in $measured) {
    if ($l -match $frameLine) {
        [pscustomobject]@{ Fps = [double]::Parse($Matches[1], $c); Ms = [double]::Parse($Matches[2], $c)
            Preparing = [double]::Parse($Matches[3], $c); Gpu = [double]::Parse($Matches[4], $c); Draws = [int]$Matches[5] }
    }
}
# The process's CPU time per frame (all threads), and its private memory over the measured time.
$cpu = foreach ($l in $measured) { if ($l -match 'process ran (\d+) ms user \+ (\d+) ms kernel') { [int]$Matches[1] + [int]$Matches[2] } }
$memory = foreach ($l in $measured) { if ($l -match 'memory: (\d+) MB private') { [pscustomobject]@{ At = Get-Time $l; Mb = [int]$Matches[1] } } }
$queues = foreach ($l in $measured) { if ($l -match $queueRe) { [int]$Matches[1] } }
function Get-Quantile($values, [double]$q) {
    $sorted = @($values | Sort-Object)
    if ($sorted.Count -eq 0) { return $null }
    $sorted[[math]::Max(0, [math]::Ceiling($q * $sorted.Count) - 1)]
}
function Get-Count([string]$pattern, [switch]$CaseSensitive) {
    if ($CaseSensitive) { @($lines | Where-Object { $_ -cmatch $pattern }).Count }
    else { @($lines | Where-Object { $_ -match $pattern }).Count }
}
$counts = [ordered]@{
    # (the log's level only: "(os error 32)" in an INFO line is not one)
    'errors' = Get-Count ' ERROR ' -CaseSensitive
    'unhandled exceptions' = Get-Count 'unhandled exception'
    'panics' = Get-Count 'panicked'
    'device losses' = Get-Count 'DEVICE_REMOVED|DEVICE_HUNG|device (removed|lost)'
    'DirectStorage failures' = Get-Count 'dstorage: request failed'
    'pipeline library saves' = Get-Count 'host pipeline library saved'
}
# Where the time to the world went: making the host device, then the start screen, the intro video and the loading.
$deviceFrom = Get-Time (Get-First 'host device on the card|host D3D12 device on')
$deviceTo = Get-Time (Get-First 'host D3D12 device ready')
$firstLine = Get-Time (Get-First '^\d{4}-')
$firstWorld = Get-Time ($lines | Where-Object { $_ -match $frameLine -and [int]$Matches[5] -ge 500 } | Select-Object -First 1)
$deviceS = if ($deviceFrom -and $deviceTo) { ($deviceTo - $deviceFrom).TotalSeconds } else { $null }
$worldLine = Get-First 'the world is shown: scripted keys'
$afterInput = if ($worldLine -match 'after_s=([\d.]+)') { [double]::Parse($Matches[1], $c) } else { $null }

$fpsMed = Get-Quantile $frames.Fps 0.5
$cpuMed = Get-Quantile $cpu 0.5
$memFirst = if (@($memory).Count) { @($memory)[0] } else { $null }
$memLast = if (@($memory).Count) { @($memory)[-1] } else { $null }
$memSlope = if ($memFirst -and $memLast -and ($memLast.At - $memFirst.At).TotalMinutes -gt 0.5) {
    ($memLast.Mb - $memFirst.Mb) / ($memLast.At - $memFirst.At).TotalMinutes } else { $null }
# The same over the last third of that time, from its first sample there to the last: private memory rises in the
# first minutes and then levels off, which the straight line over the whole run does not show.
$memThird = $null
if ($null -ne $memSlope) {
    $thirdFrom = $memFirst.At.AddTicks([long](($memLast.At - $memFirst.At).Ticks * 2 / 3))
    $thirdFirst = @($memory | Where-Object { $_.At -ge $thirdFrom }) | Select-Object -First 1
    if ($thirdFirst -and ($memLast.At - $thirdFirst.At).TotalMinutes -gt 0.2) {
        $memThird = ($memLast.Mb - $thirdFirst.Mb) / ($memLast.At - $thirdFirst.At).TotalMinutes
    }
}
$failed = -not $worldAt -or $reason -or $counts['unhandled exceptions'] -gt 0 -or $counts['panics'] -gt 0 -or $counts['device losses'] -gt 0

$result = [ordered]@{
    date = (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')
    settings = [ordered]@{ Quality = [bool]$Quality; SeriesX = [bool]$SeriesX; Resolution = $Resolution; Adapter = $Adapter
        More = (($More.Keys | Sort-Object | ForEach-Object { "$_=$($More[$_])" }) -join ' ') }
    result = if ($failed) { 'FAIL' } elseif ($warming) { 'warming' } else { 'pass' }
    reason = $reason
    device_s = $deviceS
    world_mark_utc = if ($worldLine) { (Get-Time $worldLine).ToString('o', $c) } else { $null }
    closed_cleanly = $closed
    first_world_frame_utc = if ($firstWorld) { $firstWorld.ToString('o', $c) } else { $null }
    first_world_frame_s = if ($firstLine -and $firstWorld) { ($firstWorld - $firstLine).TotalSeconds } else { $null }
    world_s = $worldAt
    world_after_input_s = $afterInput
    ready_after_world_s = if ($readyAt -and $worldAt) { $readyAt - $worldAt } else { $null }
    warming = $warming
    measured_s = $Seconds
    frame_lines = @($frames).Count
    fps_median = $fpsMed
    fps_low5 = Get-Quantile $frames.Fps 0.05
    ms_median = Get-Quantile $frames.Ms 0.5
    ms_p95 = Get-Quantile $frames.Ms 0.95
    preparing_ms_median = Get-Quantile $frames.Preparing 0.5
    gpu_ms_median = Get-Quantile $frames.Gpu 0.5
    draws_median = Get-Quantile $frames.Draws 0.5
    cpu_ms_per_frame = $cpuMed
    cores_busy = if ($fpsMed -and $cpuMed) { $fpsMed * $cpuMed / 1000 } else { $null }
    private_mb_first = if ($memFirst) { $memFirst.Mb } else { $null }
    private_mb_last = if ($memLast) { $memLast.Mb } else { $null }
    private_mb_per_min = $memSlope
    private_mb_per_min_last_third = $memThird
    pipelines_queued_end = if (@($queues).Count) { @($queues)[-1] } else { $null }
    pipelines_queued_max = if (@($queues).Count) { ($queues | Measure-Object -Maximum).Maximum } else { $null }
    counts = $counts
    exit_code = $ended
    log = $log
}
$result | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $Out 'summary.json') -Encoding utf8

# Each kind of warning and error, numbers and addresses taken out, with how often it came: to compare two runs.
$lines | Where-Object { $_ -match ' (WARN|ERROR) ' } |
    ForEach-Object { ($_ -replace '^\S+\s+', '' -replace '0x[0-9a-fA-F]+', 'X' -replace '\b[0-9a-f]{12,}\b', 'H' -replace '\d+(\.\d+)?', 'N' -replace '=\S+', '=') } |
    ForEach-Object { if ($_.Length -gt 140) { $_.Substring(0, 140) } else { $_ } } |
    Group-Object | Sort-Object Count -Descending | ForEach-Object { '{0,7} {1}' -f $_.Count, $_.Name } |
    Set-Content -LiteralPath (Join-Path $Out 'warnings.txt') -Encoding utf8

$f = '{0:0.0}'
function Format-Value($v, [string]$unit = '') { if ($null -eq $v) { '-' } else { ($f -f $v) + $unit } }
$summary = @(
    "autotest $($result.date)"
    "settings: Quality=$([bool]$Quality) SeriesX=$([bool]$SeriesX) Resolution=$Resolution Adapter=$Adapter More=$($result.settings.More)"
    "host device made in: $(Format-Value $deviceS ' s'); first world frame $(Format-Value $result.first_world_frame_s ' s') after the start"
    "world shown: $(if ($worldAt) { ('{0:0} s after the start ({1} s after input began, {2} s of world frames)' -f $worldAt, (Format-Value $afterInput), $WorldSeconds) } else { 'no' })"
    "ready: $(if (-not $readyAt) { '-' } elseif ($warming) { "no: $($result.pipelines_queued_end) pipelines still to make after $ReadyTimeout s (warming; measured anyway)" } else { (Format-Value $result.ready_after_world_s ' s') + ' after the world (no pipeline left to make)' })"
    "measured: $(@($frames).Count) frame lines (one per about 5 s) over $Seconds s"
)
if (@($frames).Count -gt 0) {
    $summary += "fps: median $(Format-Value $fpsMed), lowest 5% $(Format-Value $result.fps_low5)"
    $summary += "ms/frame: median $(Format-Value $result.ms_median), p95 $(Format-Value $result.ms_p95) (of 5-second averages)"
    # The default (speed) settings do not time the card's work: their frame lines say 0.0 on the GPU. -Quality does.
    $gpuText = if ($result.gpu_ms_median -gt 0) { Format-Value $result.gpu_ms_median } else { 'not timed with these settings (try -Quality)' }
    $summary += "preparing ms: median $(Format-Value $result.preparing_ms_median); GPU ms: median $gpuText; draws/frame: median $($result.draws_median)"
    $summary += "CPU: $(Format-Value $cpuMed ' ms') a frame on all threads, $(Format-Value $result.cores_busy) cores busy"
    $summary += "private memory: $($result.private_mb_first) -> $($result.private_mb_last) MB ($(Format-Value $memSlope ' MB/min'); last third: $(Format-Value $memThird ' MB/min'))"
    $summary += "pipelines left to make: $($result.pipelines_queued_end) at the end, $($result.pipelines_queued_max) at most"
}
foreach ($k in $counts.Keys) { $summary += "${k}: $($counts[$k])" }
$summary += "result: $(if ($failed) { 'FAIL' + $(if ($reason) { " ($reason)" } else { '' }) } elseif ($warming) { 'pass (warming: see ready)' } else { 'pass' })"
$summary += "closed: $(if ($closed) { 'its window closed it' } elseif ($null -eq $closed) { 'it had ended' } else { 'ended by force after 30 s' })"
$summary += "runtime exit code: $ended; log: $log"
$summary | Set-Content -LiteralPath (Join-Path $Out 'summary.txt') -Encoding utf8
$summary | ForEach-Object { Write-Host $_ }

if (-not $KeepSaves) { Remove-Item -LiteralPath $saves -Recurse -Force -ErrorAction SilentlyContinue }
if ($failed) { exit 1 }
exit 0
