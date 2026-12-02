# Starts the title on an NVIDIA card with the Series S settings measured on an RTX 5070 (1080p, about 18 fps, no device loss).
#   scripts\play-nvidia.ps1 -Exe <path of your own copy's executable>
# -NoSmoothMotion  run target\<build>\victory.exe itself. By default a copy named victory_sm.exe is started instead,
#                  so a Smooth Motion profile set for that exe in the NVIDIA App applies every time.
# -SeriesX         the Series X profile instead (slower: about 7 fps at half scale)
# -Quality         fewer stretched/jumping bodies, at about 13 fps instead of about 20
# -RayTracing      keep the title's ray-tracing passes (off by default: see below)
# -RayTracingNative the title's own ray tracing, Broadside-RT's native mode: the structure builder runs
#                  (VICTORY_BVH_BUILDER=1 with VICTORY_FIRSTLANE_OWN=1) with the title's builder calls through ours
#                  (VICTORY_RT_NATIVE=1), its ray-tracing passes kept (as -RayTracing) and rays walking the structures
#                  (VICTORY_BVH_MISS=0). -More overrides any of them. Opt-in, not measured on this PC yet.
# -Overlay         the run's numbers at the top left of the picture (VICTORY_OVERLAY=1; victory-gpu host/overlay.rs):
#                  card and sizes, fps and 1 % low, ms a frame, draws and those dropped, host pipelines still being
#                  made, CPU, GPU load, video memory and RAM, in two columns of anti-aliased letters (Consolas,
#                  drawn by Windows) laid over the scene without a box. Saved frames (-Captures) never show it.
# -Resolution      the height the game renders at before the title's own upscaler: 2160, 1440, 1080, 720, 540 or 480.
#                  Series S outputs 1080p (so up to 1080 there), Series X 2160p. Default: 1080 on both (on Series S
#                  the full output, drawn 1079 lines high: see below; on Series X half the output). The play-S-*.ps1
#                  and play-X-*.ps1 scripts next to this one call it with each.
# -Adapter         on a PC with more than one card, the one to use: part of its name (-Adapter 5060) or its index
#                  (-Adapter '#1'). Default: Windows' default card (the one the main display is on).
# -Build           target\diag (the default, the build all measurements are of) or target\release
#                  (the release build ignores the ray-tracing skip list: VICTORY_SKIP_PIPELINES is a diagnostics switch)
# -WindowsBarMB    maximum MiB of title memory windows in CPU-mapped VRAM (by default 3072 on PCs with under
#                  24 GB of RAM, else 0; -WindowsBarMB 0 turns it off).
# -More            other settings: -More @{VICTORY_PANEL='1'}
#                  Button prompts: -More @{VICTORY_PROMPTS='playstation'} forces PlayStation prompts, and 'xbox' the
#                  game's own (default 'auto': PlayStation when a DualShock 4 or DualSense is connected at the start).
# -Warm            do not start the title: make the host pipelines earlier runs drew with (`victory warm --used`)
#                  with these same settings, so the driver's cache has them before the next run of a new build
# Run it from a normal window, not as administrator: the driver then keeps its shader cache elsewhere.
param(
    [Parameter(Mandatory)][string]$Exe,
    [switch]$NoSmoothMotion,
    [switch]$SeriesX,
    [switch]$Quality,
    [switch]$RayTracing,
    [switch]$RayTracingNative,
    [switch]$Overlay,
    [ValidateSet('2160', '1440', '1080', '720', '540', '480')][string]$Resolution,
    [string]$Adapter,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [hashtable]$More = @{},
    [uint32]$WindowsBarMB,
    [switch]$Warm
)
$settings = @{
    # This fork's play set (scripts\play.ps1, not -Safe): the speed set.
    # Rainbow, pixelated skin: texture refreshes wait for the runtime's remapping (TEXTURE_NO_WAIT=0). Measured with
    # no frame-rate cost on an RTX 5070 (CHANGES.md), so it is on in every set, not only -Quality.
    VICTORY_TEXTURE_NO_WAIT = '0'; VICTORY_RELAY = '2'; VICTORY_CARD_STEPS = '2'
    VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'
    VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'
    VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_CARD_AWAKE = '1'
    # Device-removed data: only the faulting address (cheapest; breadcrumbs cost time on every submission).
    VICTORY_SHOW_AFTER = '1'; VICTORY_AMBIENT = '0.8'; VICTORY_D3D12_DRED = 'faults'; VICTORY_SKIP_PIPELINES = 'none'
    # Thin lists: the title's list calls are written down and translated by 8 threads of ours, so the title's own
    # threads go on (list/thin.rs). They once washed out the 3D scene (7900XTX fork issues #112 and #62) and here
    # refused 600-1,100 tables a frame; with VICTORY_CBV_IN_PLACE none is refused. With them on, idle host lists are
    # kept and their allocators not made again at 30 s (both cycles grew memory 0.5-1 GB a minute). Launches of 2 Dec
    # at the test spot, 300 s, 2 rounds: 29.6 / 29.4 fps against 27.4 / 27.5, lowest 5 % 28.1 / 28.3 against
    # 26.1 / 26.6, memory flat, the same draws dropped, the captured frames the same. -More @{VICTORY_THIN='0'}: off.
    # Six threads translate (the runtime's own default is 8): with thin lists the frame waits on the title's own
    # threads, and more of ours take their cores (a trace of 2 Dec: up to 3 ms a frame of threads woken with no core
    # free). Launches of 200 s on 8 cores / 16 threads, 2 rounds: 6 threads 29.9 / 30.0 fps, lowest 5 % 27.9 / 28.4;
    # 8: 28.7 / 30.0 and 26.3 / 26.7; 4: 28.7 / 28.7; 12: 27.8 / 27.2 with a stall to 8.9.
    VICTORY_THIN = '1'; VICTORY_THIN_THREADS = '6'; VICTORY_JOIN_PARTS = '8'; VICTORY_UPLOAD_AHEAD = '1'
    # Cheap picture fixes, on in both sets:
    # - Overbright views: without rays the light probes keep the sky's light indoors. The fog is bounded by 1.5 times
    #   the light around, and what the title left by 2 times the estimate (was 4; ambient.rs).
    VICTORY_AMBIENT_AIR = '1.5'; VICTORY_AMBIENT_MOST = '2'
    # - Eyes, skin, floors, glass and the phone mirroring the bright sky indoors: reflection rays that find nothing
    #   take the estimate along the reflected direction instead of the sky's light (ambient.rs, Role::Miss; upstream
    #   2db59d48). The transparent layer too (VICTORY_AMBIENT_SPECULAR_ALPHA, on). -More @{VICTORY_AMBIENT_SPECULAR='0'}
    #   gives the title's sky back.
    VICTORY_AMBIENT_SPECULAR = '1'
    # - White specks indoors on glass and particles: the light the transparent layer takes from around it held to
    #   4 times the light around (ambient.rs Role::Alpha; KyleS98/VIctory-Neo a6e85c6, another fork: nothing else changed in the picture, turned on and off every 3 s).
    VICTORY_AMBIENT_ALPHA = '4'
    # - Indoor floors, glass, phone screens and table tops white and grainy: reflections held after their temporal
    #   resolves to the light around them (AMBIENT_REFLECT, ambient/hold.rs), and their history held to the room's mean
    #   (REFLECT_MOST). The player's session of 1 Dec, flipped with F5/F6 in place: AMBIENT_REFLECT fixed floors, glass,
    #   the phone and the table indoors; REFLECT_MOST the floors only, a little more on top; outdoors a small gain each.
    VICTORY_AMBIENT_REFLECT = '1'; VICTORY_REFLECT_MOST = '0.5'
    # - Black blobs: a NaN a shader writes is made 0 before blur and the temporal upscaler spread it (emit/lower.rs).
    #   Mode 3: as 1, but an infinity becomes the largest value every float target holds instead of 0. With 1 the
    #   sun's disc and its glint on the water drew black, with a white haze about the player (30 Nov, every run since
    #   the caches were rebuilt); 3 draws them as the title does, and the blobs stay away (A/B with captures).
    VICTORY_NAN_SCRUB = '3'
    # A console wave64 compute program this card would refuse (64-lane waves kept) is tried once more with two console
    # lanes to a host lane (emit/mod.rs wave64_paired; kelvaroq patch 0052). 30 Nov, three pairs: refused pipelines
    # 7 -> 1 (the water's tiled light and particle programs among those now made), fps +1.1 (-1.1 to 3.3), no device
    # loss; the water near the shore turns its turquoise.
    VICTORY_WAVE64_PAIRED = '1'
    # An atomic addition of a negated value on group-shared memory is made a compare-exchange loop, as NVIDIA's compiler
    # refuses it (E_OUTOFMEMORY): the last pipeline refused in the session of 1 Dec, a weather particles' update
    # (7f61193d2c0e5f22), dropped all session. Exact (the loop returns what the atomic did); only programs with that
    # pattern change. Ported from foxhound 10d0d7c (b6f0073e); its card test runs here. Shader cache key.
    VICTORY_LDS_ATOMIC_SUB_LOOP = '1'
    # A colour packed into one integer word (R9G9B9E5) and written to all four channels of an image store is stored as
    # the integer it is (71b026c2, ported from Saul5662): through a float store, and the NaN scrub above, a word whose
    # bits read as a NaN came out 0. The clouds' reconstruct packs its light so: bright cloud texels with blue just under
    # 1 went black (the player's holes in the storm clouds, 1 Dec), and 160 programs store such words (the sky, the
    # temporal resolves, reflections: white spots on glass). Launches of 2 Dec at the test spot, 2 rounds: 28.1 against
    # 27.7 fps, the captured frames the same. Shader cache key.
    VICTORY_PACKED_WORD_STORE = '1'
    # Wait for new shaders rather than skip their draws (a hitch the first time a place is seen). Each pipeline is
    # waited for at most once (VICTORY_PIPELINE_WAIT_ONCE, on by default): one that takes longer no longer stops the
    # picture in every frame it is in view (pipeline/make.rs).
    VICTORY_PIPELINE_WAIT_MS = '10000'
    # NVIDIA caps the shader-visible view heap at 1,000,000: without more dynamic slots thousands of draws a frame
    # are dropped (descriptor/host.rs dynamic_slots).
    VICTORY_DYNAMIC_SLOTS = '524288'
    # Half render scale with the title's own upscaler (Series S needs it with a scale below 1; victory-loader hooks.rs).
    VICTORY_RENDER_SCALE = '0.5'; VICTORY_OWN_UPSCALER = '1'
    # Ray walks end at the root while the structure builder is off (emit/intersect.rs).
    VICTORY_BVH_MISS = '1'
    # Memory compares on the card instead of the CPU: 11 -> about 22 fps on Series S. Every title buffer of 64 KiB
    # or more (was 1 MiB), up to 2 GB: about 15-20 % more frames on an RTX 5070 with the same picture and VRAM.
    VICTORY_CARD_BUFFERS_MIN_KB = '64'; VICTORY_CARD_BUFFERS_MB = '2048'
    # Series S presents the interface as a second plane: laid over the game (compose.rs), else black before gameplay.
    VICTORY_COMPOSE = '1'
    # Loading: the title's read-only opens of its archives go through Windows' file cache and read-ahead instead of
    # some 80,000 small unbuffered reads (victory-hle files.rs, upstream #941). Same bytes. On an RTX 5070 / Ryzen 7
    # 7700 the world came up at 43-45 s instead of 51-67 s, fps unchanged (2026-11-30, three pairs, twice).
    VICTORY_FILE_BUFFERED = '1'
    # The title's processor masks spread over this PC's cores (victory-gpu cores.rs title_mask_spread): its five
    # list-recording threads, pinned by the console's layout to 2.5 cores, get five, and the helpers the two threads
    # no mask names. On an RTX 5070 / Ryzen 7 7700: +0.5 fps (-0.2 to 1.1), lowest 5 % +0.8, p95 -1.3 ms; every pair
    # faster (2026-11-30, three pairs).
    VICTORY_TITLE_AFFINITY = 'spread'
    # The runtime's heap: mimalloc, not the process heap (victory-gpu heap.rs). A played session (30 Nov, 65 min
    # from a new game) had 4.0 % of the title's submitting thread, the frame's wall, in RtlAllocateHeap; measured
    # here before, mimalloc gave about +0.5 fps and -2.5 ms on that thread for about 1 GB more private memory.
    # Taken on the user's word (31 GB here). VICTORY_ALLOCATOR=system: the process heap, as before.
    VICTORY_ALLOCATOR = 'mimalloc'
    # The submitting thread's work, measured in-run on an RTX 5070 / Ryzen 7 7700 (chain 15, ms of frame): the send
    # thread's part of a late submission done before its calls (SUBMIT_SPLIT -2.07, with SEND_THREAD), what lists'
    # steps refresh found at their close (LIST_FRONTS -1.10), the write watch asked highest-first and first
    # (ASK_HIGHEST -0.71, ASK_FIRST -0.54), shapes' numbers kept (SHAPE_NUMBERS -0.59), refused placements kept
    # (REFUSED_KEEP -0.35). Together, 5 launch pairs (1 Dec): +0.6 fps (-0.9 to 2.1), preparing -1.8 ms (-2.6 to
    # -1.0), lowest 5 % +1.3 fps, p95 -4.6 ms, with the next two.
    VICTORY_SUBMIT_SPLIT = '1'; VICTORY_SEND_THREAD = '1'; VICTORY_LIST_FRONTS = '1'
    VICTORY_ASK_HIGHEST = '1'; VICTORY_ASK_FIRST = '1'; VICTORY_SHAPE_NUMBERS = '1'; VICTORY_REFUSED_KEEP = '1'
    # Plain buffers made resident without a wait, textures still waited for (upstream 275044b; +0.5 fps, -0.2 to 1.3),
    # and new textures not started hot (upstream PR #4509 removed it; +0.83 +- 0.57 ms when on).
    VICTORY_WAIT_RESIDENT = 'textures'; VICTORY_TEXTURE_START_HOT = '0'
    # A card copy that held a page sends only the 4 KiB blocks the title changed (another fork): in-run
    # -0.39 +- 0.67 and -0.67 +- 0.69 ms of frame, preparing -2.0 ms (1 Dec).
    VICTORY_TAKE_BLOCKS = '1'
    # The title's recording threads (the frame's wall): a list's table view found by its place, not hashed again
    # (LISTED_PLACE), and one list call in 16 timed instead of every one (RECORD_SAMPLED). Same draws either way. In-run
    # (1 Dec): frame -0.82 +- 0.74 and -0.09 +- 0.69 ms, recording threads' time -5.6 and -6.3 ms, CPU -11 and -13 ms.
    VICTORY_LISTED_PLACE = '1'; VICTORY_RECORD_SAMPLED = '1'
    # An indirect execution's own work cut where it changes nothing: a batched call skips the window bookkeeping, a mesh
    # call looks for a launch stage only with MESH_LAUNCH on (INDIRECT_LEAN, 79f620aa). In-run (1 Dec, 33 phases): frame
    # -0.22 +- 0.14 ms, CPU -6.4 ms.
    VICTORY_INDIRECT_LEAN = '1'
    # The frame's chain runs through both the recording threads and the submission on the title's thread (the wait
    # chain of 1 Dec, VICTORY_TIMELINE: about 10 ms of each a frame), so a cut of either alone moved nothing (each
    # measured at 0.0 to +0.7 fps before). Both together: the submission's preparing off the title's thread
    # (ASYNC_SUBMIT) and the constant-buffer tables kept in place on the recording threads (CBV_IN_PLACE; a shader
    # cache key of its own). Launches at the test spot, 2 Dec, 3 rounds: 24.7 -> 26.6 fps (+1.9, every round ahead;
    # +1.2 in 3 rounds the night before), p95 41.5-44.4 -> 38.9-41.2 ms, preparing 27 -> 22.5 ms, draws the same.
    VICTORY_ASYNC_SUBMIT = '1'; VICTORY_CBV_IN_PLACE = '1'
    # Five exact cuts of the night of 2 Dec, in-run at the test spot (33 phases; frame ms): the copy refreshes'
    # askings take only their 4 MiB stripes of the guards' notes (GUARD_SHARDS, -0.45; CPU -12 ms), the heap pass looks
    # again by the write journal instead of a fingerprint (HEAP_RECHECK_JOURNAL, -0.50), textures shaders wrote are
    # copied back only while the title's CPU reads them (TEXTURE_BACK_READ, -0.53: 9 kept, 7 never read and skipped,
    # each probed every 2 s), write-combined pieces of declared ranges over several classes of memory left on the card
    # (WC_PIECES, -0.47), copies remember every range they took whole (RANGE_MEMO, -0.10). Together against the
    # launcher in launches with captures (2 rounds): +0.25 fps (n.s.), preparing -0.5 and -1.4 ms, the picture the same.
    # Not GUARD_PAGES (+1.73 ms: the card waited on us longer).
    VICTORY_GUARD_SHARDS = '1'; VICTORY_HEAP_RECHECK_JOURNAL = '1'; VICTORY_TEXTURE_BACK_READ = '1'
    VICTORY_WC_PIECES = '1'; VICTORY_RANGE_MEMO = '1'
    # A console wave64's host halves exchange with one meeting, their answers once a block (LEAN_EXCHANGES=3; exact:
    # every lane reads what it read before; card tests pass). Launches of 2 Dec, 2 rounds against the launcher: 26.75 ->
    # 27.15 fps (n.s.), p95 lower; the best of the four card-side shader switches, none of which moved the frame
    # clearly (WAVE_MEETINGS_LEAN, DISJOINT_BARRIERS, WATERFALL_SHAPE +0.15 to +0.3, all four +0.15: off). Shader key.
    VICTORY_LEAN_EXCHANGES = '3'
    # 1 GB of the title's memory windows (its own allocator's vertices, indices and constants, read by the card over
    # the bus every frame: 704 windows, 2.9 GB) kept on the card. On the old base it took 2.4 ms off the card and
    # nothing off the frame; with the night's cuts the card sets the frame more often. Launches of 2 Dec, 2 rounds each
    # against the launcher (4): 27.3 -> 28.15 fps with 1 GB (+0.9; lowest 5 % 27.0-27.5, p95 36.4-37.1 ms; +0.9 GB of
    # video memory), 27.85 with 2 GB (+1.8 GB). A window goes to the card only while a fifth of its budget is free:
    # textures keep their room, and near the budget later windows stay in the PC's memory as before.
    VICTORY_CARD_WINDOWS_MB = '1024'
    # Not VICTORY_JOIN_HELD (plan item M3, -0.4 ms of frame in-run): with it, draws were dropped for want of
    # dynamic descriptor slots, thousands at loading and 17-28 a frame in play (1 Dec, counted on the tables line),
    # also with its wait while slots are short. Off until that is fixed.
    # Button prompts (victory-hle prompts.rs): PlayStation ones (cross, circle, square, triangle, L1/L2/R1/R2, the
    # touchpad) when a DualShock 4, DualSense or DualSense Edge is connected as the game first reads its prompts, a few
    # seconds after the start, else the game's own Xbox ones. Handed over at the read; the game's files stay as they
    # are, and no frame does any more work. 'playstation' or 'xbox' fixes the choice.
    VICTORY_PROMPTS = 'auto'
    # Mouse and keyboard, ported from trustno1-coder/VIctory-NVIDIA (victory-hle mousehook.rs, modules/mnk.rs): native
    # 1:1 mouse aiming (VICTORY_NATIVE_MOUSE=0 turns it off) and the keys and mouse buttons from the repository's
    # bindings.ini, whose [Driving] section switches them while you drive. -More @{VICTORY_MNK='0'} gives the plain
    # stand-in pad back.
    VICTORY_MNK = '1'; VICTORY_MNK_BINDINGS = (Join-Path $PSScriptRoot '..\bindings.ini')
}
# Ray tracing mostly off. The structure builder cannot run on NVIDIA (its 64-lane programs are refused; upstream
# Marvisak/VIctory pull request 2311), so every ray misses, and the passes that turn misses into light made rooms go
# white depending on the view angle. rt_off_hashes.txt lists the 1,000 CS_RaytracingResolve and 34 traced-shadow
# shaders, which are skipped. The screen-probe and visibility traces keep running: skipping those too left their
# outputs as garbage (rainbow glitter everywhere).
$rtList = Join-Path $PSScriptRoot 'rt_off_hashes.txt'
if ($RayTracingNative) {
    # The title's structures built in place and walked: the builder (which translates only with the first-lane
    # shortcut here), its calls interposed so the layer knows each structure's length (victory-hle bvh_builder.rs,
    # victory-gpu extents.rs; Kemerd/Broadside-RT), and no ray made to miss.
    $RayTracing = $true
    $settings.VICTORY_BVH_BUILDER = '1'; $settings.VICTORY_FIRSTLANE_OWN = '1'
    $settings.VICTORY_RT_NATIVE = '1'; $settings.VICTORY_BVH_MISS = '0'
}
if (-not $RayTracing -and (Test-Path -LiteralPath $rtList -PathType Leaf)) {
    $settings.VICTORY_SKIP_PIPELINES = (Get-Content -LiteralPath $rtList -Raw).Trim()
}
if ($Quality) {
    # Stretched/jumping bodies: relay stage 1 and no card steps (avatarmanz/VIctory-7900XTX issue 13,
    # fxceless/victory-fork issue 89). Costs about 7 fps (the submitting thread waits about 30 ms a frame for the card).
    # (The texture wait for rainbow skin is now on in every set.)
    $settings.VICTORY_RELAY = '1'; $settings.VICTORY_CARD_STEPS = '0'
}
# The render scale is the rendered height over the output height (Series S 1080, Series X 2160).
$outHeight = if ($SeriesX) { 2160 } else { 1080 }
$console = if ($SeriesX) { 'X' } else { 'S' }
if (-not $Resolution -and -not $SeriesX) { $Resolution = '1080' }
if ($Resolution) {
    if ([int]$Resolution -gt $outHeight) {
        Write-Host "Series $console outputs ${outHeight}p: ${Resolution}p is above it."
        exit 1
    }
    $settings.VICTORY_RENDER_SCALE = ([int]$Resolution / $outHeight).ToString('0.####', [Globalization.CultureInfo]::InvariantCulture)
    # Series S at its full output: drawn 1079 lines high (render scale 0.999), upscaled by the title's own upscaler.
    # Drawn exactly 1080 high, the title takes a path that leaves infinities in a colour target, which the NaN scrub
    # (below) makes black: thin railings turned black. One line short, the picture is right.
    if (-not $SeriesX -and $Resolution -eq '1080') { $settings.VICTORY_RENDER_SCALE = '0.999' }
}
if ($Adapter) { $settings.VICTORY_ADAPTER = $Adapter }
if ($Overlay) { $settings.VICTORY_OVERLAY = '1' }
if ($PSBoundParameters.ContainsKey('WindowsBarMB')) {
    $settings.VICTORY_WINDOWS_BAR_MB = $WindowsBarMB.ToString([Globalization.CultureInfo]::InvariantCulture)
} else {
    # Without -WindowsBarMB, PCs with under 24 GB of RAM get 3072 (PR #6). Windows lets a card share at most half
    # the RAM, and the windows filled that on a 16 GB PC (RTX 3060) about a minute into the world (0x8007000E, then
    # a driver fault). 32 GB and more never got there, so they keep the runtime default (0, off).
    $ram = try { (Get-CimInstance Win32_ComputerSystem -ErrorAction Stop).TotalPhysicalMemory } catch { 0 }
    if ($ram -gt 0 -and $ram -lt 24GB) {
        $settings.VICTORY_WINDOWS_BAR_MB = '3072'
        Write-Host "$([math]::Round($ram / 1GB)) GB of RAM: title memory windows in the card's memory the CPU maps, up to 3 GB (-WindowsBarMB 0 turns this off)"
    }
}
foreach ($k in $More.Keys) {
    # Numbers as the runtime reads them: -More @{VICTORY_RENDER_SCALE=0.6} is 0.6, not 0,6 on a German system.
    $v = $More[$k]
    $settings[$k] = if ($null -eq $v) { $null } else { [Convert]::ToString($v, [Globalization.CultureInfo]::InvariantCulture) }
}
$scale = [double]::Parse($settings.VICTORY_RENDER_SCALE, [Globalization.CultureInfo]::InvariantCulture)
# Series S above its own render scales (the title's own go up to 0.667): its render-target pool and a second budget
# at Series X's sizes, else the title runs out of the pool and stops at its breakpoint at the start (the old 1080p
# crash; victory-loader hooks.rs). -More @{VICTORY_SERIES_S_POOLS=$null} turns that off.
if (-not $SeriesX -and $scale -gt 0.6667 -and -not $settings.ContainsKey('VICTORY_SERIES_S_POOLS')) {
    $settings.VICTORY_SERIES_S_POOLS = 'targets'
}
Write-Host "Series $console, rendering at $([int][math]::Round($outHeight * $scale))p (render scale $($settings.VICTORY_RENDER_SCALE))"

$victory = Join-Path $PSScriptRoot "..\target\$Build\victory.exe"
if (-not (Test-Path -LiteralPath $victory -PathType Leaf)) { Write-Host "No $victory. Build it first (README.md)."; exit 1 }
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Write-Host "No $Exe."; exit 1 }
if (-not $NoSmoothMotion) {
    # A copy under the name the NVIDIA App's Smooth Motion profile is set for, refreshed when the build changes.
    $sm = Join-Path (Split-Path $victory) 'victory_sm.exe'
    if (-not (Test-Path -LiteralPath $sm -PathType Leaf) -or (Get-Item -LiteralPath $sm).LastWriteTime -lt (Get-Item -LiteralPath $victory).LastWriteTime) {
        Copy-Item -LiteralPath $victory -Destination $sm -Force -ErrorAction Stop
    }
    $victory = $sm
}
# (Other settings left over in this window go; where your files are stays.)
$paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR'
Get-ChildItem Env:VICTORY_* | Where-Object { $_.Name -notin $paths } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
$Exe = (Resolve-Path -LiteralPath $Exe).Path
$runArgs = @('run', $Exe, '--execute')
if (-not $SeriesX) { $runArgs += @('--console', 'series-s') }
# (Every logical core: no title runs beside it. The default, two thirds, left 6 of 16 idle.)
if ($Warm) { $runArgs = @('warm', '--used', '--jobs', "$([Environment]::ProcessorCount)") }
# The runtime falls back to RUST_LOG when VICTORY_LOG is unset: one left in this window (say RUST_LOG=debug for
# another tool) would log every file and request of the title and slow the run. Set the level with
# -More @{VICTORY_LOG='...'}; RUST_LOG is given back to this window afterwards.
$rustLog = $env:RUST_LOG
if ($null -ne $rustLog) {
    Write-Host "RUST_LOG is not used for this run (-More @{VICTORY_LOG='...'} sets the log level)"
    Remove-Item Env:RUST_LOG
}
Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')   # victory.toml is looked for here
try {
    & $victory @runArgs
    $exitCode = $LASTEXITCODE
} finally {
    Pop-Location
    if ($null -ne $rustLog) { $env:RUST_LOG = $rustLog }
}
exit $exitCode
