# Measures two builds against each other with scripts\autotest.ps1 and writes a report: is the new one faster, does it
# use less CPU or memory, does it warn about anything the old one does not, do its frames look the same.
#   scripts\ab.ps1 -Exe <path of your own copy's executable> [-Old origin/main] [-New .]
# -Old, -New     a commit (anything git rev-parse takes), or . for this clone as it is built now (target\diag).
#                A commit gets a worktree and a diag build of its own under -Root, made once and kept.
# -MinPairs      pairs of runs before the stopping rule is looked at (default 2)
# -MaxPairs      pairs of runs at most (default 5). The runs alternate (old new, new old, ...); it stops early once the
#                95% interval of the paired fps difference leaves 0 out.
# -Seconds       seconds measured in each run (default 60), once no pipeline is left to make (autotest.ps1)
# -Root          where worktrees, builds and caches are kept (default %LOCALAPPDATA%\victory\ab, outside the clone;
#                beside the runtime's own folder: a packaged app's file redirection does not hide it there)
# -Out           folder for this comparison's runs and report (default <Root>\runs\<date and time>)
# -NoWarm        no warm-up run of each build before the pairs (its first run then waits for its pipelines instead)
# -NoCaptures    no PNG frames (they cost about 0.2 s each, every 150th frame)
# -Quality, -SeriesX, -Resolution, -Adapter, -RayTracing, -NoOverlay, -More: passed to autotest.ps1 for every run
#                 (the overlay is on in tests unless -NoOverlay; it is the same on both sides and captures never show it).
# -OldMore, -NewMore  settings for one side only, on top of -More. With the same build on both sides they compare two
#                settings: scripts\ab.ps1 -Exe <title> -Old . -New . -NewMore @{VICTORY_BVH_MISS='0'}
# Each build has its own copy of your cache (pipeline library, translated shaders), made from yours the first time:
# a build that changes the shaders does not overwrite what yours has, and each keeps what it made for the next time.
# Your saves are copied for every run, as autotest.ps1 does.
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Old = 'origin/main',
    [string]$New = '.',
    [ValidateRange(1, 20)][int]$MinPairs = 2,
    [ValidateRange(1, 20)][int]$MaxPairs = 5,
    [ValidateRange(10, 3600)][int]$Seconds = 60,
    [string]$Root = (Join-Path $env:LOCALAPPDATA 'victory\ab'),
    [string]$Out,
    [switch]$NoWarm,
    [switch]$NoCaptures,
    [switch]$Quality,
    [switch]$RayTracing,
    [switch]$Overlay,
    [switch]$NoOverlay,
    [switch]$SeriesX,
    [ValidateSet('2160', '1440', '1080', '720', '540', '480')][string]$Resolution,
    [string]$Adapter,
    [hashtable]$More = @{},
    [hashtable]$OldMore = @{},
    [hashtable]$NewMore = @{}
)
$ErrorActionPreference = 'Stop'
$clone = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$autotest = Join-Path $PSScriptRoot 'autotest.ps1'
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Write-Host "No $Exe."; exit 1 }
$Root = [IO.Path]::GetFullPath($Root)
if ($Root.StartsWith($clone, [StringComparison]::OrdinalIgnoreCase)) { Write-Host "-Root must be outside the clone ($clone)."; exit 1 }
if (-not $Out) { $Out = Join-Path $Root ('runs\' + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
$Out = [IO.Path]::GetFullPath($Out)
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$c = [Globalization.CultureInfo]::InvariantCulture

# Judged by git's exit code alone: git writes progress ("Preparing worktree") to stderr, which Windows PowerShell 5.1
# turns into an error that stops the script under 'Stop' once this script's output is redirected (*> file).
function Invoke-Git {
    $ErrorActionPreference = 'Continue'
    # stderr lines go to the console, standard output stays the function's value.
    & git -C $clone @args 2>&1 | ForEach-Object {
        if ($_ -is [System.Management.Automation.ErrorRecord]) { Write-Host "$_" } else { "$_" }
    }
    if ($LASTEXITCODE) { throw "git $args failed" }
}

# The user's cache, which each build's copy starts from.
Push-Location -LiteralPath $clone
try { $config = & (Join-Path $clone 'target\diag\victory.exe') config 2>&1 | ForEach-Object { "$_" } } finally { Pop-Location }
$userCache = ($config | Where-Object { $_ -match '^cache_dir\s*:\s*(.+)$' } | Select-Object -First 1) -replace '^cache_dir\s*:\s*', ''

# A build: its clone (this one, or a worktree of a commit) with target\diag\victory.exe, and its own cache.
function Get-Build([string]$ref, [string]$label) {
    if ($ref -eq '.') {
        $victoryExe = Join-Path $clone 'target\diag\victory.exe'
        if (-not (Test-Path -LiteralPath $victoryExe)) { throw "No ${victoryExe}: build it first (cargo build --locked --profile diag -p victory --features diagnostics)." }
        $head = (Invoke-Git rev-parse --short=12 HEAD)
        $dirty = [bool](Invoke-Git status --porcelain --untracked-files=no)
        return [pscustomobject]@{ Label = $label; Ref = '.'; Sha = $head; Name = "local-$head$(if ($dirty) { '-dirty' })"
            Dir = $clone; Subject = (Invoke-Git log -1 --format=%s HEAD) + $(if ($dirty) { ' (with uncommitted changes)' } else { '' })
            Cache = Join-Path $Root 'cache\local' }
    }
    $sha = (Invoke-Git rev-parse --verify "$ref^{commit}")
    $short = $sha.Substring(0, 12)
    $dir = Join-Path $Root "builds\$short"
    if (-not (Test-Path -LiteralPath $dir)) {
        Write-Host "Worktree of $ref ($short) at $dir"
        Invoke-Git worktree add --detach $dir $sha | Out-Null
    }
    $victoryExe = Join-Path $dir 'target\diag\victory.exe'
    if (-not (Test-Path -LiteralPath $victoryExe)) {
        # Built in a target folder under %TEMP% (kept for the next build of this commit): in
        # %LOCALAPPDATA%\victory\ab, files rustc had just written were held open by something else (os error 32,
        # every time), and the build failed. Only victory.exe is copied into the worktree.
        $targetDir = Join-Path $env:TEMP "victory-ab-target\$short"
        # The Agility SDK runtime first, in both places: the build exports its version only when the DLLs are in
        # its target folder, and the runtime loads them from beside victory.exe.
        $sdk = Join-Path $clone 'target\diag\D3D12'
        foreach ($t in (Join-Path $targetDir 'diag'), (Join-Path $dir 'target\diag')) {
            New-Item -ItemType Directory -Force -Path $t | Out-Null
            if (Test-Path -LiteralPath $sdk) { Copy-Item -LiteralPath $sdk -Destination $t -Recurse -Force }
        }
        Write-Host "Building $ref ($short) in $targetDir..."
        Write-Progress -Id 1 -Activity 'A/B' -Status "building $short (a minute or two, once)" -PercentComplete -1
        Push-Location -LiteralPath $dir
        $keptTarget = $env:CARGO_TARGET_DIR; $env:CARGO_TARGET_DIR = $targetDir
        # (cargo's progress is on stderr: with this script's output redirected, Windows PowerShell 5.1 would take
        # its first line for an error under 'Stop'.)
        $ErrorActionPreference = 'Continue'
        try {
            & cargo build --locked --profile diag -p victory --features diagnostics 2>&1 | ForEach-Object { Write-Host "$_" }
            if ($LASTEXITCODE) { throw "the build of $short failed" }
        }
        finally { $ErrorActionPreference = 'Stop'; Pop-Location; if ($null -eq $keptTarget) { Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue } else { $env:CARGO_TARGET_DIR = $keptTarget } }
        Copy-Item -LiteralPath (Join-Path $targetDir 'diag\victory.exe') -Destination $victoryExe
    }
    foreach ($f in 'victory.toml') {
        $src = Join-Path $clone $f
        if ((Test-Path -LiteralPath $src) -and -not (Test-Path -LiteralPath (Join-Path $dir $f))) { Copy-Item -LiteralPath $src -Destination $dir }
    }
    [pscustomobject]@{ Label = $label; Ref = $ref; Sha = $short; Name = $short; Dir = $dir
        Subject = (Invoke-Git log -1 --format=%s $sha); Cache = Join-Path $Root "cache\$short" }
}
function Format-Settings([hashtable]$h) { ($h.Keys | Sort-Object | ForEach-Object { "$_=$($h[$_])" }) -join ' ' }
$builds = @((Get-Build $Old 'old'), (Get-Build $New 'new'))
$builds[0] | Add-Member -NotePropertyName Settings -NotePropertyValue $OldMore
$builds[1] | Add-Member -NotePropertyName Settings -NotePropertyValue $NewMore
if ($builds[0].Sha -eq $builds[1].Sha -and $builds[0].Dir -eq $builds[1].Dir -and (Format-Settings $OldMore) -eq (Format-Settings $NewMore)) {
    Write-Host 'Old and new are the same build with the same settings (-OldMore, -NewMore compare settings).'; exit 1
}
foreach ($b in $builds) { if ($b.Settings.Count) { $b.Name += " [$(Format-Settings $b.Settings)]" } }
# The cache a new build's copy starts from: the build cache here a run used last, else yours.
# Translations are kept per translator (its fingerprint is in each entry's name) and pipelines by their code, so
# whatever the new build shares with that one is warm at once: an A/B of a change that leaves the shaders alone
# warms neither side. (Started from yours, every commit warmed from cold: about 10 minutes a side.)
function Get-Seed([string]$except) {
    $fresh = Get-ChildItem -LiteralPath (Join-Path $Root 'cache') -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -ne $except -and (Test-Path -LiteralPath (Join-Path $_.FullName 'pipelines')) } |
        # (A run's end saves the pipeline library there, by a rename, which changes the folder's time.)
        ForEach-Object { [pscustomobject]@{ Path = $_.FullName; Last = (Get-Item -LiteralPath (Join-Path $_.FullName 'pipelines')).LastWriteTime } } |
        Sort-Object Last -Descending | Select-Object -First 1
    if ($fresh) { $fresh.Path } else { $userCache }
}
foreach ($b in $builds) {
    if (-not (Test-Path -LiteralPath $b.Cache)) {
        $seed = Get-Seed $b.Cache
        Write-Host "A copy of $seed for $($b.Name) at $($b.Cache) (once)"
        Write-Progress -Id 1 -Activity 'A/B' -Status "copying a cache for $($b.Name) (once)" -PercentComplete -1
        if (Test-Path -LiteralPath $seed) {
            & robocopy $seed $b.Cache /E /MT:8 /NFL /NDL /NJH /NJS /NP | Out-Null
            if ($LASTEXITCODE -ge 8) { throw "copying the cache failed ($LASTEXITCODE)" }
        } else {
            # (No cache anywhere yet, after a clean-up: the build starts with an empty one.)
            Write-Host "No cache to start from ($seed): $($b.Name) starts with an empty one"
            New-Item -ItemType Directory -Force -Path $b.Cache | Out-Null
        }
    }
}

function Invoke-Run([pscustomobject]$b, [string]$name, [int]$secs, [int]$readyTimeout, [switch]$KeepLibrary) {
    $runEnv = @{ VICTORY_NO_WATCHDOG = '1' }
    foreach ($k in $More.Keys) { $runEnv[$k] = $More[$k] }
    foreach ($k in $b.Settings.Keys) { $runEnv[$k] = $b.Settings[$k] }
    # (The warm-up run: its end never rebuilds the pipeline library with only what it used.)
    if ($KeepLibrary) { $runEnv.VICTORY_LIBRARY_KEEP_MB = '0' }
    $runEnv.VICTORY_CACHE_DIR = $b.Cache
    $a = @{ Exe = $Exe; Out = (Join-Path $Out $name); Seconds = $secs; ReadyTimeout = $readyTimeout; Root = $b.Dir; More = $runEnv }
    if (-not $NoCaptures) { $a.Captures = $true }
    if ($Quality) { $a.Quality = $true }; if ($RayTracing) { $a.RayTracing = $true }; if ($NoOverlay) { $a.NoOverlay = $true }
    if ($SeriesX) { $a.SeriesX = $true }
    if ($Resolution) { $a.Resolution = $Resolution }
    if ($Adapter) { $a.Adapter = $Adapter }
    Write-Host ("[{0}] {1} ({2})" -f (Get-Date -Format HH:mm:ss), $name, $b.Name)
    & $autotest @a | Out-Null
    $json = Join-Path $a.Out 'summary.json'
    $s = if (Test-Path -LiteralPath $json) { Get-Content -LiteralPath $json -Raw | ConvertFrom-Json } else { $null }
    $row = [pscustomobject]@{ Run = $name; Build = $b.Label; Summary = $s; Dir = $a.Out }
    if ($s) { Write-Host ("  {0}: {1:0.0} fps, p95 {2:0.0} ms, {3:0.0} cores, ready {4:0} s after the world, world at {5:0} s" -f $s.result, $s.fps_median, $s.ms_p95, $s.cores_busy, $s.ready_after_world_s, $s.world_s) }
    Start-Sleep -Seconds 5
    $row
}

# Warm-up: the pipelines earlier runs drew with, made ahead (when the cache has a pipeline book), then one run that
# waits for whatever is still left to make.
if (-not $NoWarm) {
    foreach ($b in $builds) {
        if (Test-Path -LiteralPath (Join-Path $b.Cache 'pipelines\known-pipelines.bin')) {
            Write-Host "Making $($b.Name)'s known pipelines ahead (victory warm --used)"
            Write-Progress -Id 1 -Activity 'A/B' -Status "making $($b.Name)'s known pipelines ahead (a few minutes after a shader change)" -PercentComplete -1
            $launcher = Join-Path $b.Dir 'scripts\play-nvidia.ps1'
            $kept = $env:VICTORY_CACHE_DIR; $env:VICTORY_CACHE_DIR = $b.Cache
            try {
                $wMore = @{}; foreach ($k in $More.Keys) { $wMore[$k] = $More[$k] }; foreach ($k in $b.Settings.Keys) { $wMore[$k] = $b.Settings[$k] }
                $w = @{ Exe = $Exe; NoSmoothMotion = $true; Warm = $true; More = $wMore }
                if ($Quality) { $w.Quality = $true }; if ($RayTracing) { $w.RayTracing = $true }; if ($SeriesX) { $w.SeriesX = $true }
                if ($Resolution) { $w.Resolution = $Resolution }; if ($Adapter) { $w.Adapter = $Adapter }
                # The runtime logs to stderr: under 'Stop', Windows PowerShell would take its first line for an error.
                $ErrorActionPreference = 'Continue'
                if ((Get-Command $launcher).Parameters.ContainsKey('Warm')) { & $launcher @w *> (Join-Path $Out "warm-$($b.Label).log") }
            } finally { $ErrorActionPreference = 'Stop'; if ($null -eq $kept) { Remove-Item Env:VICTORY_CACHE_DIR -ErrorAction SilentlyContinue } else { $env:VICTORY_CACHE_DIR = $kept } }
        }
        Write-Progress -Id 1 -Activity 'A/B' -Status "warm-up run of $($b.Name)" -PercentComplete -1
        $null = Invoke-Run $b "warm-$($b.Label)" 10 1800 -KeepLibrary
    }
}

# Pairs, alternating which build goes first; a paired t interval on the fps difference decides when to stop.
$t95 = @{ 1 = 12.706; 2 = 4.303; 3 = 3.182; 4 = 2.776; 5 = 2.571; 6 = 2.447; 7 = 2.365; 8 = 2.306; 9 = 2.262; 10 = 2.228 }
function Get-Interval([double[]]$d) {
    $n = $d.Count
    if ($n -lt 2) { return $null }
    $mean = ($d | Measure-Object -Average).Average
    $sd = [math]::Sqrt((($d | ForEach-Object { ($_ - $mean) * ($_ - $mean) }) | Measure-Object -Sum).Sum / ($n - 1))
    $t = if ($t95.ContainsKey($n - 1)) { $t95[$n - 1] } else { 2.0 }
    [pscustomobject]@{ Mean = $mean; Low = $mean - $t * $sd / [math]::Sqrt($n); High = $mean + $t * $sd / [math]::Sqrt($n); N = $n }
}
function Test-Good($r) { $r.Summary -and $r.Summary.result -eq 'pass' }
$runs = New-Object System.Collections.Generic.List[object]
$pairs = New-Object System.Collections.Generic.List[object]
$decided = $null
for ($p = 1; $p -le $MaxPairs; $p++) {
    $order = if ($p % 2) { 0, 1 } else { 1, 0 }
    $got = @{}
    Write-Progress -Id 1 -Activity 'A/B' -Status ("pair {0} of at most {1}" -f $p, $MaxPairs) -PercentComplete ([math]::Min(99, 100 * ($p - 1) / $MaxPairs))
    foreach ($i in $order) { $r = Invoke-Run $builds[$i] ("p{0}-{1}" -f $p, $builds[$i].Label) $Seconds 300; $runs.Add($r); $got[$builds[$i].Label] = $r }
    if ((Test-Good $got.old) -and (Test-Good $got.new)) { $pairs.Add([pscustomobject]@{ Old = $got.old.Summary; New = $got.new.Summary }) }
    if ($pairs.Count -ge $MinPairs) {
        $iv = Get-Interval @($pairs | ForEach-Object { $_.New.fps_median - $_.Old.fps_median })
        if ($iv -and ($iv.Low -gt 0 -or $iv.High -lt 0)) { $decided = $iv; break }
    }
}

Write-Progress -Id 1 -Activity 'A/B' -Completed
# The report.
function Get-Med($xs) { $s = @($xs | Where-Object { $null -ne $_ } | Sort-Object); if (-not $s.Count) { return $null }; $s[[int][math]::Floor(($s.Count - 1) / 2)] }
function F($v, [string]$fmt = '0.0') { if ($null -eq $v) { '-' } else { ([double]$v).ToString($fmt, $c) } }
$metrics = [ordered]@{
    'fps (median)' = 'fps_median'; 'fps (lowest 5%)' = 'fps_low5'; 'ms/frame p95' = 'ms_p95'; 'preparing ms' = 'preparing_ms_median'
    'CPU ms a frame' = 'cpu_ms_per_frame'; 'cores busy' = 'cores_busy'; 'private MB at start' = 'private_mb_first'
    'private MB/min' = 'private_mb_per_min'; 'private MB/min, last third' = 'private_mb_per_min_last_third'; 'world after start, s' = 'world_s'; 'host device, s' = 'device_s'
    'ready after world, s' = 'ready_after_world_s'
}
$md = New-Object System.Collections.Generic.List[string]
$md.Add("# A/B: $($builds[0].Name) against $($builds[1].Name)")
$md.Add('')
$md.Add("- old: ``$($builds[0].Name)`` $($builds[0].Subject)")
$md.Add("- new: ``$($builds[1].Name)`` $($builds[1].Subject)")
$md.Add("- runs: $Seconds s measured each; settings: Quality=$([bool]$Quality) SeriesX=$([bool]$SeriesX) Resolution=$Resolution Adapter=$Adapter More=$(($More.Keys | ForEach-Object { "$_=$($More[$_])" }) -join ' ')")
$md.Add("- $(Get-Date -Format 'yyyy-MM-dd HH:mm'), $((Get-CimInstance Win32_VideoController | Where-Object { $_.Name -match 'NVIDIA|AMD|Radeon|Intel Arc' } | Select-Object -ExpandProperty Name) -join ', '), $([math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)) GB RAM, Windows $([Environment]::OSVersion.Version)")
$md.Add('')
$verdict = if ($decided) {
    if ($decided.Low -gt 0) { "**New is faster**: +$(F $decided.Mean) fps (95% interval $(F $decided.Low) to $(F $decided.High)) over $($decided.N) pairs." }
    else { "**New is slower**: $(F $decided.Mean) fps (95% interval $(F $decided.Low) to $(F $decided.High)) over $($decided.N) pairs." }
} else {
    $iv = Get-Interval @($pairs | ForEach-Object { $_.New.fps_median - $_.Old.fps_median })
    if ($iv) { "**No clear fps difference** after $($iv.N) good pairs: $(F $iv.Mean) fps (95% interval $(F $iv.Low) to $(F $iv.High))." }
    else { "**Not enough good pairs** ($($pairs.Count)) to compare: see the runs below." }
}
$md.Add($verdict)
$md.Add('')
$md.Add('| | old (median) | new (median) | new - old, paired mean (95% interval) |')
$md.Add('|---|---|---|---|')
foreach ($name in $metrics.Keys) {
    $k = $metrics[$name]
    $o = Get-Med @($runs | Where-Object { $_.Build -eq 'old' -and (Test-Good $_) } | ForEach-Object { $_.Summary.$k })
    $n = Get-Med @($runs | Where-Object { $_.Build -eq 'new' -and (Test-Good $_) } | ForEach-Object { $_.Summary.$k })
    $d = @($pairs | Where-Object { $null -ne $_.New.$k -and $null -ne $_.Old.$k } | ForEach-Object { [double]$_.New.$k - [double]$_.Old.$k })
    $iv = if ($d.Count -ge 2) { Get-Interval $d } else { $null }
    $md.Add("| $name | $(F $o) | $(F $n) | $(if ($iv) { '{0} ({1} to {2})' -f (F $iv.Mean), (F $iv.Low), (F $iv.High) } else { '-' }) |")
}
$md.Add('')
$md.Add('## Runs')
$md.Add('')
$md.Add('| run | build | result | fps | low 5% | p95 ms | cores | private MB | MB/min | world s | device s | ready s | errors |')
$md.Add('|---|---|---|---|---|---|---|---|---|---|---|---|---|')
foreach ($r in $runs) {
    $s = $r.Summary
    if (-not $s) { $md.Add("| $($r.Run) | $($r.Build) | no summary | | | | | | | | | | |"); continue }
    $md.Add("| $($r.Run) | $($r.Build) | $($s.result) | $(F $s.fps_median) | $(F $s.fps_low5) | $(F $s.ms_p95) | $(F $s.cores_busy) | $($s.private_mb_first) | $(F $s.private_mb_per_min) | $(F $s.world_s '0') | $(F $s.device_s '0') | $(F $s.ready_after_world_s '0') | $($s.counts.errors) |")
}

# Kinds of warnings one build logs in every good run and the other in none.
function Get-Kinds($r) { $f = Join-Path $r.Dir 'warnings.txt'; if (Test-Path -LiteralPath $f) { Get-Content -LiteralPath $f | ForEach-Object { $_.Substring([math]::Min(8, $_.Length)) } } else { @() } }
$byBuild = @{}
foreach ($label in 'old', 'new') {
    $sets = @($runs | Where-Object { $_.Build -eq $label -and (Test-Good $_) } | ForEach-Object { , @(Get-Kinds $_) })
    $all = if ($sets.Count) { $sets[0] } else { @() }
    foreach ($s in $sets) { $all = @($all | Where-Object { $s -contains $_ }) }
    $any = @($sets | ForEach-Object { $_ } | Sort-Object -Unique)
    $byBuild[$label] = @{ All = $all; Any = $any }
}
$md.Add('')
$md.Add('## Warnings only one build has')
$md.Add('')
$onlyNew = @($byBuild.new.All | Where-Object { $byBuild.old.Any -notcontains $_ })
$onlyOld = @($byBuild.old.All | Where-Object { $byBuild.new.Any -notcontains $_ })
if (-not $onlyNew.Count -and -not $onlyOld.Count) { $md.Add('None.') }
foreach ($w in $onlyNew) { $md.Add("- new only: ``$w``") }
foreach ($w in $onlyOld) { $md.Add("- old only: ``$w``") }

# Frames shown at the same time after the first world frame, old against new: how far apart they are.
if (-not $NoCaptures) {
    Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System; using System.Drawing; using System.Drawing.Imaging; using System.Runtime.InteropServices;
public static class FrameDiff {
  // Mean absolute difference of the colour channels (0-255) of two images of the same size; -1 if the sizes differ.
  public static double Mean(string a, string b) {
    using (var x = new Bitmap(a)) using (var y = new Bitmap(b)) {
      if (x.Width != y.Width || x.Height != y.Height) return -1;
      var r = new Rectangle(0, 0, x.Width, x.Height);
      var dx = x.LockBits(r, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
      var dy = y.LockBits(r, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
      try {
        int n = dx.Stride * x.Height; var bx = new byte[n]; var by = new byte[n];
        Marshal.Copy(dx.Scan0, bx, 0, n); Marshal.Copy(dy.Scan0, by, 0, n);
        long sum = 0; long count = 0;
        for (int i = 0; i < n; i += 4) { sum += Math.Abs(bx[i] - by[i]) + Math.Abs(bx[i+1] - by[i+1]) + Math.Abs(bx[i+2] - by[i+2]); count += 3; }
        return (double)sum / count;
      } finally { x.UnlockBits(dx); y.UnlockBits(dy); }
    }
  }
}
'@
    function Get-Frames($r) {
        $dir = Join-Path $r.Dir 'frames'
        # From the world mark (autotest takes its frames at set seconds after it), else the first world frame.
        $mark = if ($r.Summary.world_mark_utc) { $r.Summary.world_mark_utc } else { $r.Summary.first_world_frame_utc }
        if (-not $mark -or -not (Test-Path -LiteralPath $dir)) { return @() }
        $t0 = [datetime]::Parse($mark, $c, [Globalization.DateTimeStyles]'AssumeUniversal, AdjustToUniversal')
        Get-ChildItem -LiteralPath $dir -Filter 'frame-*.png' | ForEach-Object {
            [pscustomobject]@{ Path = $_.FullName; At = ($_.LastWriteTimeUtc - $t0).TotalSeconds } } | Where-Object { $_.At -ge 0 }
    }
    $close = New-Object System.Collections.Generic.List[object]
    foreach ($pr in @($runs | Where-Object { $_.Run -like 'p*' } | Group-Object { ($_.Run -split '-')[0] })) {
        $o = $pr.Group | Where-Object { $_.Build -eq 'old' } | Select-Object -First 1
        $n = $pr.Group | Where-Object { $_.Build -eq 'new' } | Select-Object -First 1
        if (-not $o -or -not $n) { continue }
        $of = @(Get-Frames $o)
        foreach ($nf in @(Get-Frames $n)) {
            $best = $of | Sort-Object { [math]::Abs($_.At - $nf.At) } | Select-Object -First 1
            if ($best -and [math]::Abs($best.At - $nf.At) -le 4) {
                $close.Add([pscustomobject]@{ At = $nf.At; Gap = $nf.At - $best.At; Old = $best.Path; New = $nf.Path; Diff = [FrameDiff]::Mean($best.Path, $nf.Path) })
            }
        }
    }
    $md.Add('')
    $md.Add('## Frames at the same time after the world mark')
    $md.Add('')
    $md.Add('Mean colour difference (0-255) of the frames closest in time (at most 4 s apart). The scene moves, so pairs seconds apart differ anyway: look at the largest, then at the frames.')
    $md.Add('')
    if (-not $close.Count) { $md.Add('No pairs within 4 s.') }
    else {
        $md.Add('| s after world | new - old, s | difference | old | new |')
        $md.Add('|---|---|---|---|---|')
        foreach ($x in @($close | Sort-Object Diff -Descending | Select-Object -First 12)) {
            $md.Add("| $(F $x.At) | $(F $x.Gap) | $(F $x.Diff) | $($x.Old) | $($x.New) |")
        }
    }
}
$report = Join-Path $Out 'report.md'
$md | Set-Content -LiteralPath $report -Encoding utf8
@($runs | ForEach-Object { $s = $_.Summary; [pscustomobject]@{ run = $_.Run; build = $_.Build; result = $s.result; fps = $s.fps_median
    low5 = $s.fps_low5; p95 = $s.ms_p95; cores = $s.cores_busy; private_mb = $s.private_mb_first; mb_per_min = $s.private_mb_per_min
    mb_per_min_last_third = $s.private_mb_per_min_last_third
    world_s = $s.world_s; device_s = $s.device_s; ready_s = $s.ready_after_world_s; dir = $_.Dir } }) |
    Export-Csv -LiteralPath (Join-Path $Out 'runs.csv') -NoTypeInformation
Write-Host $verdict
Write-Host "Report: $report"
