# Runs the title with nobody at the keyboard and reports how it went: from a copy of your saves, through the start
# screen and the intro video, then a set time in the world.
#   scripts\autotest.ps1 -Exe <path of your own copy's executable>
# Enter (the A button) is pressed every 3 s until the world is shown (every frame 500 draws or more for -WorldSeconds),
# then no more keys. That takes a save that has been through the first start: its legal terms were accepted there, by
# you, and are never clicked through here. Your saves are copied and the copy is used; your own are not written.
# -Seconds       seconds measured once the world is shown (default 120)
# -Timeout       seconds from the start to wait for the world (default 300)
# -WorldSeconds  seconds of world frames before the keys stop and the measuring starts (default 20)
# -Out           folder for the log, the captures and the summary, outside the clone
#                (default: %TEMP%\victory-autotest\<date and time>)
# -Captures      also save the frames shown as PNG: powers of two and every 300th (VICTORY_CAPTURE)
# -FreshCache    an empty cache in -Out instead of your usual one (slow: every shader is translated again)
# -KeepSaves     keep the copy of the saves in -Out
# -Quality, -SeriesX, -Resolution, -Adapter, -More: as play-nvidia.ps1. Smooth Motion is always off here.
# Exit code 0: the world was shown and the measured time passed with no crash, device loss or panic. 1 otherwise.
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateRange(10, 3600)][int]$Seconds = 120,
    [ValidateRange(30, 3600)][int]$Timeout = 300,
    [ValidateRange(1, 120)][int]$WorldSeconds = 20,
    [string]$Out,
    [switch]$Captures,
    [switch]$FreshCache,
    [switch]$KeepSaves,
    [switch]$Quality,
    [switch]$SeriesX,
    [ValidateSet('2160', '1440', '1080', '720', '540', '480')][string]$Resolution,
    [string]$Adapter,
    [hashtable]$More = @{}
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$launcher = Join-Path $PSScriptRoot 'play-nvidia.ps1'
$victory = Join-Path $root 'target\diag\victory.exe'
if (-not (Test-Path -LiteralPath $victory -PathType Leaf)) { Write-Host "No $victory. Build the diagnostics build first (README.md)."; exit 1 }
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Write-Host "No $Exe."; exit 1 }
$Exe = (Resolve-Path -LiteralPath $Exe).Path

# Where the runtime keeps saves and caches now (victory.toml and the VICTORY_*_DIR settings).
Push-Location -LiteralPath $root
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
if ($Out.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) { Write-Host "-Out must be outside the clone ($root)."; exit 1 }
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$saves = Join-Path $Out 'data'
if (Test-Path -LiteralPath $saves) { Write-Host "$saves already exists; pick another -Out."; exit 1 }
Write-Host "Copying your saves to $saves"
Copy-Item -LiteralPath $dataDir -Destination $saves -Recurse

$settings = @{}
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }
$settings.VICTORY_KEYS = ((0..[int](($Timeout - 8) / 3)) | ForEach-Object { '{0}:Enter' -f (8 + 3 * $_) }) -join ','
$settings.VICTORY_KEYS_UNTIL_WORLD = "$WorldSeconds"
if ($Captures) {
    $frameDir = Join-Path $Out 'frames'
    New-Item -ItemType Directory -Force -Path $frameDir | Out-Null
    $settings.VICTORY_CAPTURE = $frameDir
    $settings.VICTORY_CAPTURE_FRAMES = ((1..400) | ForEach-Object { 300 * $_ }) -join ','
}
$launch = @{ Exe = $Exe; NoSmoothMotion = $true; More = $settings }
if ($Quality) { $launch.Quality = $true }
if ($SeriesX) { $launch.SeriesX = $true }
if ($Resolution) { $launch.Resolution = $Resolution }
if ($Adapter) { $launch.Adapter = $Adapter }

$log = Join-Path $Out 'run.log'
$kept = @{ VICTORY_DATA_DIR = $env:VICTORY_DATA_DIR; VICTORY_CACHE_DIR = $env:VICTORY_CACHE_DIR }
$env:VICTORY_DATA_DIR = $saves
if ($FreshCache) { $env:VICTORY_CACHE_DIR = Join-Path $Out 'cache' }
$started = Get-Date
$job = $null
$worldAt = $null
$ended = $null
$reason = $null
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
        Start-Sleep -Seconds 2
        $elapsed = ((Get-Date) - $started).TotalSeconds
        if ($job.State -ne 'Running') { $reason = 'the title ended on its own'; break }
        if (-not $worldAt -and (Test-Path -LiteralPath $log) -and
            (Select-String -LiteralPath $log -Pattern 'the world is shown: scripted keys' -Quiet)) {
            $worldAt = $elapsed
            Write-Host ("The world is shown after {0:0} s; measuring for {1} s" -f $worldAt, $Seconds)
        }
        if (-not $worldAt -and $elapsed -gt $Timeout) { $reason = "no world within $Timeout s"; break }
        if ($worldAt -and $elapsed -ge $worldAt + $Seconds) { break }
    }
} finally {
    # Ends the title (it does not end by itself), then the job.
    $full = [IO.Path]::GetFullPath($victory)
    Get-Process -Name victory -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $full } | Stop-Process -Force
    if ($job) { $null = Wait-Job $job -Timeout 60; $ended = Receive-Job $job -ErrorAction SilentlyContinue | Select-Object -Last 1; Remove-Job $job -Force }
    foreach ($k in $kept.Keys) { if ($null -eq $kept[$k]) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue } else { Set-Item "Env:$k" $kept[$k] } }
}

# The log, without the terminal colour codes.
$esc = [char]27
$lines = Get-Content -LiteralPath $log | ForEach-Object { $_ -replace "$esc\[[0-9;]*m", '' }
$mark = 0
for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -match 'the world is shown: scripted keys') { $mark = $i; break } }
$afterWorld = if ($worldAt) { $lines[$mark..($lines.Count - 1)] } else { @() }
$frameLine = 'victory_gpu::host: ([\d.]+) fps, ([\d.]+) ms/frame \(([\d.]+) preparing.*?; ([\d.]+) on the GPU.*?\), (\d+) draws/frame'
$frames = foreach ($l in $afterWorld) {
    if ($l -match $frameLine) {
        $c = [Globalization.CultureInfo]::InvariantCulture
        [pscustomobject]@{ Fps = [double]::Parse($Matches[1], $c); Ms = [double]::Parse($Matches[2], $c)
            Preparing = [double]::Parse($Matches[3], $c); Gpu = [double]::Parse($Matches[4], $c); Draws = [int]$Matches[5] }
    }
}
function Get-Quantile($values, [double]$q) {
    $sorted = @($values | Sort-Object)
    if ($sorted.Count -eq 0) { return $null }
    $sorted[[math]::Max(0, [math]::Ceiling($q * $sorted.Count) - 1)]
}
function Get-Count([string]$pattern) { @($lines | Where-Object { $_ -match $pattern }).Count }
$counts = [ordered]@{
    'errors' = Get-Count ' ERROR '
    'unhandled exceptions' = Get-Count 'unhandled exception'
    'panics' = Get-Count 'panicked'
    'device losses' = Get-Count 'DEVICE_REMOVED|DEVICE_HUNG|device (removed|lost)'
    'DirectStorage failures' = Get-Count 'dstorage: request failed'
    'pipeline library saves' = Get-Count 'host pipeline library saved'
}
$worldLine = $lines | Where-Object { $_ -match 'the world is shown: scripted keys' } | Select-Object -First 1
$afterInput = if ($worldLine -match 'after_s=([\d.]+)') { $Matches[1] } else { '-' }
$f = '{0:0.0}'
$summary = @(
    "autotest $(Get-Date -Format 'yyyy-MM-dd HH:mm')"
    "settings: Quality=$([bool]$Quality) SeriesX=$([bool]$SeriesX) Resolution=$Resolution Adapter=$Adapter More=$(($More.Keys | ForEach-Object { "$_=$($More[$_])" }) -join ' ')"
    "world shown: $(if ($worldAt) { ('{0:0} s after the start ({1} s after input began, {2} s of world frames)' -f $worldAt, $afterInput, $WorldSeconds) } else { 'no' })"
    "measured: $(@($frames).Count) frame lines (one per about 5 s) over $Seconds s"
)
if (@($frames).Count -gt 0) {
    $summary += "fps: median $($f -f (Get-Quantile $frames.Fps 0.5)), lowest 5% $($f -f (Get-Quantile $frames.Fps 0.05))"
    $summary += "ms/frame: median $($f -f (Get-Quantile $frames.Ms 0.5)), p95 $($f -f (Get-Quantile $frames.Ms 0.95)) (of 5-second averages)"
    $gpu = Get-Quantile $frames.Gpu 0.5
    # The default (speed) settings do not time the card's work: their frame lines say 0.0 on the GPU. -Quality does.
    $gpuText = if ($gpu -gt 0) { $f -f $gpu } else { 'not timed with these settings (try -Quality)' }
    $summary += "preparing ms: median $($f -f (Get-Quantile $frames.Preparing 0.5)); GPU ms: median $gpuText; draws/frame: median $(Get-Quantile $frames.Draws 0.5)"
}
foreach ($k in $counts.Keys) { $summary += "${k}: $($counts[$k])" }
$failed = -not $worldAt -or $reason -or $counts['unhandled exceptions'] -gt 0 -or $counts['panics'] -gt 0 -or $counts['device losses'] -gt 0
$summary += "result: $(if ($failed) { 'FAIL' + $(if ($reason) { " ($reason)" } else { '' }) } else { 'pass' })"
$summary += "runtime exit code: $ended; log: $log"
$summary | Set-Content -LiteralPath (Join-Path $Out 'summary.txt') -Encoding utf8
$summary | ForEach-Object { Write-Host $_ }

if (-not $KeepSaves) { Remove-Item -LiteralPath $saves -Recurse -Force -ErrorAction SilentlyContinue }
if ($failed) { exit 1 }
exit 0
