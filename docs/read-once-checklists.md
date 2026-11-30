# Read-once switches: measurement checklists

`VICTORY_AB=<seconds>,<switch>,...` flips a switch while the title runs, so that one run measures both sides in the
same scene. The switches below cannot be flipped that way. Each is read once, into a `OnceLock`, without
`crate::ab::pick` or `crate::asked!`, because what it sets is fixed early: a translation and its cache key, the
helper threads, the device, the title's page pool, or a copy's placement. Each needs two launches. This page gives
one checklist per switch. They were found by listing every `VICTORY_*` name in `crates/` that has no
`asked!`/`toggled!`/`ab::pick`/`ab::bit` read, and keeping those that CPU-WORK added (the names not in the tree
at 4d19562, the commit before its first switch). The older read-once switches (paths, debug layers, the launcher's
own settings) are not here.
`VICTORY_HEAP_WARM` and `VICTORY_CARD_MERGE=2` are here too. The first can be flipped, but it acts once a run. The
second is a level that `VICTORY_AB` cannot pick.

None of this has run in the title. The line texts below are quoted from the code of `CPU-WORK-2` (504d059 and
f4dd4c3). The user's merge into `main` rewrote texture staging and the allocator trim, so check the
`VICTORY_STAGING_CLASSES_MB` and `VICTORY_ALLOCATOR_TRIM_S` lines against the branch you measure.

## How every checklist is run

**Launches.** Use the same build on both sides, with the switch only on the new side, three alternated pairs of
300 s:

```powershell
$gameExe = 'D:\My Games\My Title\game.exe'
.\scripts\ab.ps1 -Exe $gameExe -Old . -New . -MinPairs 3 -MaxPairs 3 -Seconds 300 `
    -More @{VICTORY_PIPELINE_BOOK='0'} -NewMore @{VICTORY_X='1'}
```

- `-More` goes to both sides, so put a switch the checked one needs there. `-NewMore` holds the switch itself.
  `$null` in either takes away a setting that `play-nvidia.ps1` makes, for example
  `@{VICTORY_CARD_BUFFERS_MB=$null}`.
- **Leave the off side unset; do not set it to `'0'`.** The shader cache's key holds the raw value of every
  translation switch, and `'0'` is a third key with a cold cache of its own.
- Keep the warm-up (no `-NoWarm`). Each side gets `victory warm --used` and a warm-up run, so a side whose
  translations or pipelines differ starts warm. A run marked `warming` in `report.md` cannot be compared: run the
  comparison again.
- Two plain launches work too. Run `.\scripts\autotest.ps1 -Exe $gameExe -Seconds 300 -Captures -More @{...}` once
  per side, from the same save and the same cache state.
- The player stands where the save left them. Measure the opening cutscene from a save that starts it, and a
  gameplay spot from another, as two comparisons.

**What to read.** The verdict and the paired table are in `<run folder>\report.md`. Each run's
`p<n>-old\summary.json` and `p<n>-new\summary.json` give `ms_median`, `ms_p95`, `draws_median`,
`preparing_ms_median`, `cpu_ms_per_frame`, `cores_busy`, `first_world_frame_s` and `counts`. The run's own lines
are in `p<n>-<side>\run.log`. The log has colour codes, and field names (`n=6`) are coloured, so strip the codes
before matching:

```powershell
$esc = [char]27; $inv = [Globalization.CultureInfo]::InvariantCulture
function Get-Log($run) { Get-Content -LiteralPath (Join-Path $run 'run.log') | ForEach-Object { $_ -replace "$esc\[[0-9;]*m", '' } }
function Get-Med($xs) { $s = @($xs | Sort-Object); if ($s.Count) { $s[[int][math]::Floor(($s.Count - 1) / 2)] } }
# Median of group 1 over the last $last matching lines (about the measured 300 s: one frame-rate line a second).
function Get-Num($lines, $pattern, $last = 280) {
    Get-Med ($lines | Select-String -Pattern $pattern | Select-Object -Last $last | ForEach-Object { [double]::Parse($_.Matches[0].Groups[1].Value, $inv) })
}
$out = '<the run folder ab.ps1 printed>'
foreach ($r in Get-ChildItem -LiteralPath $out -Directory -Filter 'p*') {
    $l = Get-Log $r.FullName
    '{0}: {1} ms/frame, card {2}% busy' -f $r.Name, (Get-Num $l '([\d.]+) ms/frame \('), (Get-Num $l 'the card about (\d+)% busy')
}
```

The lines most checklists use:
- Frame: `([\d.]+) fps, ([\d.]+) ms/frame \(([\d.]+) preparing: copies ([\d.]+) ms ([\d.]+) MB, textures ([\d.]+) ms ([\d.]+) MB`,
  and `(\d+) draws/frame` in the same line.
- Card: `the card's clock per frame: nothing of ours queued ([\d.]+) ms \(the card about (\d+)% busy`. The card's
  busy time a frame is ms/frame x busy% / 100.
- Submitting thread: `preparing per frame, the submitting thread: ([\d.]+) ms asking the write watch`, and in the
  same line `refreshes ([\d.]+) in`.
- CPU: `the process ran (\d+) ms user \+ (\d+) ms kernel` (`cpu_ms_per_frame`, `cores_busy` in the summary).
- Memory: `memory: (\d+) MB private`, `the PC has (\d+) MB free and (\d+) MB left to commit`, and the card's
  `the card: (\d+) MB in use of a budget of (\d+) MB`. Peak VRAM is the largest first number over the run.

**Signs that something broke (every checklist).**
- `counts` in `summary.json`: `unhandled exceptions`, `panics` or `device losses` above 0 (pattern
  `DEVICE_REMOVED|DEVICE_HUNG|device (removed|lost)`). Also `errors` above the old side's, or an exit code that is
  not 0.
- The "kinds of warnings one build logs" table in `report.md`, and `warnings.txt` of each run.
- `dropped ([\d.]+)/frame without a host pipeline`, `no host pipeline:` and `host pipeline refused` more often than
  on the old side.
- The captured frames in `report.md`: look at the largest colour difference, then at the PNGs themselves. A
  missing body, a black face, a blank cutscene or a texture that does not stream in is a failure, whatever the
  frame time.
- For memory and copy switches, one extra run with `-More @{VICTORY_REFRESH_CHECK='1'}`: no
  `a host copy of title memory is stale after its refresh` on the new side that the old side does not have.

**Verdict.** Judge each pair i by its frame time against its scene's load:
- A pair whose `draws_median` differs by more than 5% between the sides measured two different scenes. Run it
  again; it does not count.
- **FAIL**: any sign above, or the checklist's own break sign. A faster new side with fewer draws a frame also
  fails, as do missing draws.
- **NOT ACTED**: the checklist's "acted" line is missing or zero on the new side. Then the comparison measured
  nothing. Say so; do not report "no gain".
- **GAIN**: new `ms_median` below old in all 3 pairs, and ms per 1,000 draws (`ms_median / draws_median * 1000`)
  below old in all 3. Report the paired mean and the 95% interval `report.md` gives.
- **LOSS**: new above old in all 3. **NO CLEAR CHANGE**: anything else. Still report a CPU saving (prep ms, CPU ms a
  frame) with an unchanged frame. On this PC (RTX 5070, Ryzen 7 7700) about 30% of a saving on the submitting thread
  reached the frame, and about 8.7 of 8 cores were busy, so less CPU counts even with an unchanged frame.
- For card-side switches (the shader ones, `MESH_LAUNCH`, `REBAR_COPIES_MB`, `CARD_ROOM_AUTO`), use the card's
  busy time a frame in place of `ms_median`. The frame must not get slower.

## Contents

- Memory and copies: [`CARD_MERGE`](#victory_card_merge12--_keep), [`UMA_POOL`](#victory_uma_pool--_commit_mb-_open_mb),
  [`UMA`](#victory_uma), [`REBAR_COPIES_MB`](#victory_rebar_copies_mbmib--_windows-_queued),
  [`CARD_ROOM_AUTO`](#victory_card_room_auto), [`SIZE_FROM_PC`](#victory_size_from_pc),
  [`SOFT_VIEWS`](#victory_soft_viewscopies), [`STAGING_CLASSES_MB`](#victory_staging_classes_mb)
- Threads and device: [`WIDE_THREADS`](#victory_wide_threadsnauto38), [`ADAPTER_PREFER_HIGH`](#victory_adapter_prefer_high),
  [`HEAP_WARM`](#victory_heap_warm)
- Textures: [`TEXTURE_XXH`](#victory_texture_xxh)
- Shaders: [the four without a line of their own](#the-shader-switches-read-at-translation),
  [`EARLY_DEPTH`](#victory_early_depth), [`MESH_LAUNCH`](#victory_mesh_launch), [`WAVE64_PAIRED`](#victory_wave64_paired)
- [Numbers beside an A/B switch](#numbers-beside-an-ab-switch)

## Memory and copies

### `VICTORY_CARD_MERGE=1|2` (+ `_KEEP`)

Read once because a copy's title memory is opened, or not, when the copy is made. With `VICTORY_AB` naming the
switch, memory is opened as for 1 and the merge goes on and off by phase. Level 2 (private memory committed whole)
can only be launched. Saves the submitting thread's refreshes and sends of the 174 MB heap and its kin; the card
does the work.
1. **Set**: first one run with `-More @{VICTORY_INPLACE_PROBE='2'}`. Then `-NewMore @{VICTORY_CARD_MERGE='1'}`, and
   a second comparison with `'2'`. `VICTORY_CARD_MERGE_KEEP='1'` changes which word wins; it can be flipped by
   `VICTORY_AB` within the new side's runs. Not with `VICTORY_REFRESH_CHECK=1` or `VICTORY_UPCOPY_CHECK`: the merge
   stays off with them, so run the refresh check without it. `VICTORY_SEND_DMA` gives way for merged copies. The
   cache needs no special state.
2. **Read**:
   - `in place probe: ` (the probe), and `in place probe: the title's memory, ` and
     `the GPU read 64 KiB of the title's own bytes: (\d+) of 65536 equal`.
   - `VICTORY_CARD_MERGE: a copy in the card's memory is refreshed by the card from title memory in place`, and
     `VICTORY_CARD_MERGE: a copy in the card's memory stays refreshed on the CPU` (with `why=`).
   - The frame line `copies in the card's memory merged by the card per frame \(VICTORY_CARD_MERGE=(\d)`, and in it
     `([\d.]+) MB handed to it`, `waits for its passes: ([\d.]+) by our title writes \(([\d.]+) ms\)` and
     `(\d+) copies opened \((\d+) MB in place\), (\d+) turned down, (\d+) let go`.
   - Against them: `host copies in the card's memory: .* per frame: ([\d.]+) MB sent up`, the frame line's
     `copies ([\d.]+) ms`, and the preparing line's `refreshes ([\d.]+) in`.
3. **Acted**: copies opened above 0, the heap's 174 MB among them (MB in place), and MB handed to the card a frame
   above 0. On the new side, MB sent up and refresh ms go down.
4. **Broke**: `VICTORY_CARD_MERGE: the pass could not be made; copies are refreshed on the CPU` (the pass has never
   been compiled by FXC). `REFUSED` in a probe line. Fewer than 65,536 equal bytes. Waits for its passes that take
   ms a frame. `copies given back to the CPU` every frame. A device loss. Captures that differ in decals,
   skin or anything the heap feeds.
5. **Verdict**: FAIL on a probe refusal or a picture difference. Otherwise the general rule, with prep ms and CPU ms
   a frame also reported. A gain on the card's busy time is not expected; the frame must not get slower.

### `VICTORY_UMA_POOL` (+ `_COMMIT_MB`, `_OPEN_MB`)

Read once by the runtime, at the title's first allocation of physical pages: each section is committed or reserved
for good. Alone it saves nothing; it only makes slabs that the card, `VICTORY_UMA` and `VICTORY_CARD_MERGE` can open.
It costs system commit.
1. **Set**: `-NewMore @{VICTORY_UMA_POOL='1'}`, with `-More @{VICTORY_INPLACE_PROBE='2'}` on both sides. On a PC with
   16 GB or less, also `VICTORY_UMA_POOL_OPEN_MB='256'; VICTORY_UMA_POOL_COMMIT_MB='<MB>'`, or it is refused. Measure it alone
   first (no `CARD_MERGE`). The cache needs no special state.
2. **Read**:
   - `VICTORY_UMA_POOL: the page pool in committed 64 MiB slabs the card can open` (`open_mb=`, `commit_mb=`,
     `ram_mb=`), and `VICTORY_UMA_POOL: physical pages in slabs` (`committed_mb=`, `slabs=`).
   - `VICTORY_UMA_POOL refused: `.
   - The frame line `title memory in committed slabs \(VICTORY_UMA_POOL; VICTORY_UMA (true|false)\): (\d+) slabs committed, (\d+) MB charged`,
     with `(\d+) slabs made reserved` and `opened (\d+) times \(([\d.]+) ms each\)` in it.
   - `in place probe: the title's slab of 64 MiB: (ok|REFUSED[^;]*); opened in ([\d.]+) ms`, and
     `the card read 64 KiB the title shows at 0x[0-9a-f]+ through the slab: (\d+) of 65536 equal`.
   - `the PC has (\d+) MB free and (\d+) MB left to commit`.
3. **Acted**: slabs committed above 0, and the probe's slab `ok`, with 65,536 equal.
4. **Broke**: `Windows commit limit reached`, `committing .* failed`, `VICTORY_UMA_POOL: a committed slab could not be opened as a heap`,
   or slabs made reserved above 0 (the commit budget ran out). MB left to commit near 0. Private memory or its growth
   a minute well above the old side. Any crash.
5. **Verdict**: PASS when it acted and broke nothing, and the frame and CPU are no worse (no gain is expected alone).
   Only then try `VICTORY_UMA` or `CARD_MERGE` on top.

### `VICTORY_UMA`

Read once. It acts only with `VICTORY_UMA_POOL`. A constant-buffer fill whose bytes lie in one committed slab is not
copied at submission: its slot points at the slab. This saves the submitting thread's fills (some 7,500 a frame in
the opening). The card then reads the constants when it runs.
1. **Set**: `-More @{VICTORY_UMA_POOL='1'}` (and its caps on a 16 GB PC) and `-NewMore @{VICTORY_UMA='1'}`. Leave
   `VICTORY_DIRECT_CONSTANTS` off: a fill shown on its host copy is skipped before UMA could bind it. The cache needs
   no special state.
2. **Read**: the pool's frame line, which now says `VICTORY_UMA true`:
   `constant buffers bound over slabs ([\d.]+) a frame, ([\d.]+) KB a frame no longer copied, ([\d.]+) copied after all; ([\d.]+) writes of ours waited for the card's reads \(([\d.]+) ms\)`.
   In it, `turned down ([\d.]+) outside views` and the other refusals. Against it, the preparing line's
   `copies and fills ([\d.]+)`.
3. **Acted**: constant buffers bound over slabs above 0 a frame, with KB no longer copied, and copies-and-fills ms
   lower than the old side.
4. **Broke**: captures differ. This is the switch where they matter most: the opening cutscene and a route, every
   frame pair. Waits for the card's reads that take ms a frame. Most bound fills "copied after all". A device loss.
5. **Verdict**: FAIL on any picture difference, however faint (wrong constants show as wrong colours, positions or
   flicker). Otherwise the general rule.

### `VICTORY_REBAR_COPIES_MB=<MiB>` (+ `_WINDOWS`, `_QUEUED`)

Read once because a copy is placed when it is made and keeps its place. Card-side: shaders read such copies in card
memory instead of over the bus. The CPU writes each run twice.
1. **Set**: `-NewMore @{VICTORY_REBAR_COPIES_MB='256'}`; `VICTORY_REBAR_WINDOWS='1'` and `VICTORY_REBAR_QUEUED='1'`
   are separate comparisons on top. It needs GPU upload heaps (Windows 11). Only buffers below the card copies'
   least size go there, and the launcher sets that to 64 KiB (`VICTORY_CARD_BUFFERS_MIN_KB=64`). If few are placed,
   compare again with `-More @{VICTORY_CARD_BUFFERS_MIN_KB='1024'}` on both sides. Windows that
   `VICTORY_WINDOWS_BAR_MB` takes (PCs under 24 GB) are not placed again. The cache needs no special state.
2. **Read**:
   - `card memory the CPU maps supported=true` (and `gpu_upload_heaps=yes` in `host capabilities`).
   - The start line `have their card side in card memory the CPU maps \(VICTORY_REBAR_COPIES_MB`.
   - The frame line `copies with their card side in card memory the CPU maps \(VICTORY_REBAR_COPIES_MB=(\d+)\): (\d+) placed since the start, (\d+) MB alive, (\d+) turned down for room, (\d+) not made`,
     and in it `per frame ([\d.]+) MB in ([\d.]+) runs written straight in`.
   - The card's busy %, and VRAM (`the card: (\d+) MB in use`).
3. **Acted**: placed above 0 and MB alive above 0. With `_QUEUED` off, runs written straight in.
4. **Broke**: `not made` above 0 (no upload heap: it falls back, so NOT ACTED). Captures differ. VRAM over budget. A
   device loss. `VICTORY_D3D12_DEBUG=1` once, for errors about upload-heap buffers.
5. **Verdict**: judged by the card's busy time; prep ms may rise a little (the second write). GAIN only if card busy
   ms falls in all 3 pairs and the frame is no slower.

### `VICTORY_CARD_ROOM_AUTO`

Read once because the card room is sized once, before the first copy goes to the card. Card-side: more title
buffers and windows read in card memory.
1. **Set**: `-NewMore @{VICTORY_CARD_ROOM_AUTO='1'}`. Under the launcher only the windows half applies (it sets
   `VICTORY_CARD_BUFFERS_MB=2048`; `VICTORY_CARD_WINDOWS_MB`, if set, also wins). For the buffers half, put
   `VICTORY_CARD_BUFFERS_MB=$null` in `-More` (both sides). The buffers half applies only to budgets of 12 GiB or
   less, the windows half from 8 GiB. The cache needs no special state.
2. **Read**:
   - `card room from the budget \(VICTORY_CARD_ROOM_AUTO\): title buffers (\d+) MB \(([^)]+)\) of the card's budget of`. The parenthesis names what decided: `VICTORY_CARD_BUFFERS_MB` under the launcher.
   - `card room from the budget \(VICTORY_CARD_ROOM_AUTO\): windows (\d+) MB \(9%\)`.
   - `card buffer limits` (`card_buffers_max_mb=`).
   - VRAM, and `host copies in the card's memory: (\d+) copies (\d+) MB`.
   - Once, with `VICTORY_GPU_TIMING='1'` on both sides (it times lists one by one, so not for the timing), the heavy
     compute passes.
3. **Acted**: the windows line says more than 0 MB, and VRAM in use rises by about that.
4. **Broke**: VRAM in use near or over the budget, textures that stream in late or blurry (captures), a device loss,
   private memory growth.
5. **Verdict**: card busy ms and the frame, per the general rule; also report peak VRAM.

### `VICTORY_SIZE_FROM_PC`

Read once because it picks what is still unset before the first card copy and before the helpers are made.
1. **Set**: `-NewMore @{VICTORY_SIZE_FROM_PC='1'}`. Its card-room half acts only without `VICTORY_CARD_BUFFERS_MB`
   (the launcher sets it) and without `VICTORY_CARD_ROOM_AUTO`. Its helper half acts only without
   `VICTORY_WIDE_THREADS`. Under the launcher, only the helper count changes, unless you add
   `VICTORY_CARD_BUFFERS_MB=$null` to `-More`. On a 12 GB card with 32 GB of RAM that picks 512 MB, not 2,048. The
   cache needs no special state.
2. **Read**:
   - `settings from the PC \(VICTORY_SIZE_FROM_PC\): (\d+) helpers for refreshes on several threads \(half of (\d+) physical cores`.
   - `settings from the PC \(VICTORY_SIZE_FROM_PC\): title buffers' card room (\d+ MB|left to the default) \(a (small|medium|large|not sized) PC`.
   - `helpers per frame: (\d+) kept \(VICTORY_WIDE_THREADS\)`.
3. **Acted**: the lines are there and the helper count differs from the old side's (on a Ryzen 7 7700: 4 against
   the default 4, so nothing changes there; say so).
4. **Broke**: as `VICTORY_WIDE_THREADS`, and for the card room as `VICTORY_CARD_ROOM_AUTO` (compute passes
   slower with less room).
5. **Verdict**: NOT ACTED when the picked values equal the defaults. Otherwise the general rule.

### `VICTORY_SOFT_VIEWS=copies`

Read once because a view kept only in the books cannot be told from a hole without hooks given at the start.
Against freezes at scene cuts: it removes the title's map and unmap calls (on its own threads).
1. **Set**: `-NewMore @{VICTORY_SOFT_VIEWS='copies'}`; only `copies` is known. The comparison needs scene cuts,
   so use a save before a cutscene and runs long enough to reach several. The cache needs no special state.
2. **Read**:
   - `views of the GPU's page-mapping copies are kept in the books alone until something touches them \(VICTORY_SOFT_VIEWS=copies\)`.
   - Every 10 s:
     `page-mapping copies' views kept in the books alone \(VICTORY_SOFT_VIEWS=copies\), last 10 s: (\d+) noted with no view of the host's, (\d+) let go untouched`,
     with `(\d+) made views of the host's: (\d+) by a fault of the title's code`, `(\d+) refused by the host` and
     `(\d+) reads of the GPU side served from the pages` in it.
   - `ms_p95` and `fps_low5` in the summary.
3. **Acted**: noted and let go untouched above 0. Made real by the title's faults well below noted: if the title
   touches most of them, nothing is gained.
4. **Broke**: ``VICTORY_SOFT_VIEWS: only `copies` is known here``, refused by the host above 0, an unhandled exception
   or access violation, a hang (`scripts\watch-run.ps1` says STALL or SPIN), stale-copy warnings in a
   `VICTORY_REFRESH_CHECK='1'` run, textures missing after a cut.
5. **Verdict**: judged by `ms_p95` and `fps_low5` (freezes), not by the median: GAIN if p95 is lower in all 3 pairs
   and the median is no worse.

### `VICTORY_STAGING_CLASSES_MB`

The budget of `VICTORY_STAGING_CLASSES` (which `VICTORY_AB` can flip), read once: 64 MiB under 24 GB of RAM, 128
above.
1. **Set**: `-More @{VICTORY_STAGING_CLASSES='1'}` and `-NewMore @{VICTORY_STAGING_CLASSES_MB='256'}` (or a smaller
   value). Not with `VICTORY_TEXTURE_WB_STAGING`. The cache needs no special state.
2. **Read**: `staging buffers of a class ([\d.]+) taken again, ([\d.]+) made, ([\d.]+) let go of, ([\d.]+) MB kept`,
   and `memory in blocks .*: (\d+) MB of textures, (\d+) MB of their staging buffers`.
3. **Acted**: MB kept differs from the old side's and reaches the new budget; more taken again, fewer made.
4. **Broke**: private memory higher by much more than the budget; textures that show old content (captures).
5. **Verdict**: the general rule on the frame's `textures ([\d.]+) ms`, and private memory.

## Threads and device

### `VICTORY_WIDE_THREADS=<n>|auto38`

Read once because the helper threads are made once. The default is a quarter of the logical processors, 2 to 6;
`auto38` is 3/8, 2 to 8 (6 on a 7700).
1. **Set**: `-NewMore @{VICTORY_WIDE_THREADS='auto38'}`, or a number (1 to 32). The cache needs no special state.
2. **Read**:
   - `threads kept for refreshes on several threads \(VICTORY_WIDE_THREADS\)` (`n=`).
   - `helpers per frame: (\d+) kept \(VICTORY_WIDE_THREADS\)`.
   - `the submitting thread's work spread over helpers per frame: ([\d.]+) calls, ([\d.]+) ms waiting for helpers after its own part`.
   - `cores_busy` and `cpu_ms_per_frame`.
3. **Acted**: the kept count is the one asked for, and the wait for helpers changes.
4. **Broke**: `cores_busy` up with the frame no faster. The title's own threads lose cores (helper priority made the
   frame 0.68 ms slower for this reason).
5. **Verdict**: the general rule. A shorter helper wait with a slower frame is a LOSS.

### `VICTORY_ADAPTER_PREFER_HIGH`

Read once because the device is made once. Only matters on a PC with two cards (a laptop). `VICTORY_ADAPTER`
(`-Adapter`) wins.
1. **Set**: one run, `autotest.ps1 -Exe $gameExe -Seconds 60 -More @{VICTORY_ADAPTER_PREFER_HIGH='1'}`, without
   `-Adapter`. No A/B unless the card changes.
2. **Read**: `host device on the high-performance card \(VICTORY_ADAPTER_PREFER_HIGH\)` (`adapter=`,
   `windows_default=`).
3. **Acted**: the line names the discrete card; if `adapter` and `windows_default` are the same card, it changed
   nothing.
4. **Broke**: `VICTORY_ADAPTER_PREFER_HIGH: no DXGI 1.6 factory`, `VICTORY_ADAPTER_PREFER_HIGH: DXGI ranks no hardware card`,
   or `no host D3D12 device`.
5. **Verdict**: PASS when the line names the expected card. Run the A/B only if it moved the device to another card.

### `VICTORY_HEAP_WARM`

`VICTORY_AB` can flip it, but it acts only on the loading screen, before the first world frame, so a flip within a
run measures nothing. Compare cold process starts. The cache stays warm.
1. **Set**: `-NewMore @{VICTORY_HEAP_WARM='1'}` and nothing else new. Its gain is the first world frame of each
   launch.
2. **Read**:
   - `the view heap's buffer copies brought in before the heap's first pass \(VICTORY_HEAP_WARM\)` (`passes=`,
     `views=`, `copies=`, `mb=`, `ms=`, `cut=`).
   - The first frame-rate line with 500 draws or more (the summary's `first_world_frame_utc`): its ms/frame and
     `copies ([\d.]+) ms ([\d.]+) MB`.
   - That line's `the pass over the heap's views per frame: ([\d.]+) ms looking at slots, ([\d.]+) their copies' spans and refreshes`.
3. **Acted**: at least one warm line with views and copies above 0.
4. **Broke**: `no thread to bring the view heap's buffer copies in early`, a loading screen that stalls (time to the
   world `world_s` much longer), stale-copy warnings in a `VICTORY_REFRESH_CHECK='1'` run.
5. **Verdict**: GAIN if the first world frame's ms/frame is lower in all 3 pairs and `world_s` is no longer. Frames
   in the world should not change.

## Textures

### `VICTORY_TEXTURE_XXH`

Read once because a digest is only compared with an earlier one of the same run. A change of kind would make every
texture look changed once. Saves texture hashing on the submitting thread and its helpers.
1. **Set**: `-NewMore @{VICTORY_TEXTURE_XXH='1'}`. The cache needs no special state.
2. **Read**:
   - `texture digests: the XXH3-style one \(VICTORY_TEXTURE_XXH\) if on, else the old one` (`on=`; added for this
     page, f4dd4c3).
   - The frame line's `textures ([\d.]+) ms ([\d.]+) MB` (MB hashed).
   - `VICTORY_TEXTURE_XXH is (on|off)` in `texture checks per frame:` when another texture switch is on.
3. **Acted**: `on=true` on the new side, and texture ms lower at about the same MB.
4. **Broke**: a texture that keeps old content, a video or loading animation that stops changing (captures), or many
   more MB a frame (every texture taken as changed).
5. **Verdict**: the general rule, with the texture ms a frame reported beside it.

## Shaders

All six are part of the translation and keyed in the shader cache, so each setting has its own translations, and
the first run with a new setting translates and makes pipelines again. Keep the warm-up. Check that no measured run
is `warming`. Translations the cache serves are not counted in the lines below, so the "acted" check is its own
cold run, with an empty cache of its own:

```powershell
.\scripts\autotest.ps1 -Exe $gameExe -FreshCache -Seconds 60 -More @{VICTORY_WATERFALL_SHAPE='1'}
```

Read that run's `run.log` for the line. The run is slow, compiles everything and is reported `warming`; it is not a
measurement. The timing comparison is then the usual `ab.ps1` one, with warm caches. The A/B is judged by the
card's busy time a frame.

### The shader switches read at translation

`VICTORY_WATERFALL_SHAPE`, `VICTORY_DISJOINT_BARRIERS` and `VICTORY_WAVE_MEETINGS_LEAN` are card-side only.
`VICTORY_WAVE64_PAIRED` is below.
1. **Set**: `-NewMore @{VICTORY_WATERFALL_SHAPE='1'}`, `@{VICTORY_DISJOINT_BARRIERS='1'}` or
   `@{VICTORY_WAVE_MEETINGS_LEAN='1'}`, one at a time. `MEETINGS_LEAN` and `DISJOINT_BARRIERS` together leave out a
   meeting where either says so; measure each alone first. The cache must be warm for the timing, and cold (its own)
   for the acted check.
2. **Read** (added for this page, f4dd4c3):
   `card-side switches of the translation, in programs translated so far: (\d+) waterfall loops proven by their shape \(VICTORY_WATERFALL_SHAPE\), (\d+) meetings of host waves before LDS accesses left out as the writes cannot meet \(VICTORY_DISJOINT_BARRIERS\), (\d+) as their order does not count \(VICTORY_WAVE_MEETINGS_LEAN\), (\d+) wave64 programs`.
   It is said when the counts change. A program emitted in several forms counts in each. Then read the card's busy
   %. Without a run: `victory translate <title folder> --list` with `VICTORY_SHADER_CENSUS=<file>`, once per side.
   The `barrier=` columns summed, and the `emitted <hash>` lines that differ, show which programs changed.
3. **Acted**: the switch's count is above 0 in the cold run.
4. **Broke**: captures differ. For `WATERFALL_SHAPE`, a dark patch on a wall (once suspected, not confirmed); for
   the barrier ones, decals and programs with LDS in groups over 32 or 64 threads. More dropped draws, a device loss
   or a hang.
5. **Verdict**: NOT ACTED if the count is 0. Otherwise GAIN if card busy ms is lower in all 3 pairs, the frame is no
   slower and the captures are the same.

### `VICTORY_EARLY_DEPTH`

A picture fix first (glass behind a character's head took the head's place; objects showed through hair) and a
possible card-side gain. On by default, with its two guards (`VICTORY_EARLY_DEPTH_COVERAGE_LATE`,
`VICTORY_EARLY_DEPTH_KILL_LATE`, each on; `=0` turns one off).
1. **Set**: the old side `-OldMore @{VICTORY_EARLY_DEPTH='0'}` (or the new side `-NewMore` with a guard at `'0'`).
   Use a save with glass in front of and behind characters. The cache must be warm for the timing, and cold for
   the acted check.
2. **Read**:
   `pixel programs translated so far whose console code tests depth before them: given the host's early test \(VICTORY_EARLY_DEPTH`
   (`given=`, `off=`, `exports=`, `coverage=`, `discards=`; translations the cache serves are not counted).
3. **Acted**: `given=` above 0 in the cold run; on the old side the same programs count under `off=`. `coverage=`
   and `discards=` count the programs each guard left with the late test.
4. **Broke**: depth or stencil wrong (objects through walls, missing shadows), more dropped draws, a device loss;
   models flashing black as they fade in (`discards=` 0 with the switch on), holes in hair or foliage edges.
5. **Verdict**: the picture decides. PASS if glass, hair edges and heat haze look right and nothing else changed,
   then the timing by the card's busy time.

### `VICTORY_MESH_LAUNCH`

Read once because mesh shaders are translated with the launch stage's payload and their pipelines are made with
it. Card-side, plus fewer clamp passes recorded on the submitting thread.
1. **Set**: `-NewMore @{VICTORY_MESH_LAUNCH='1'}`. The warm-up makes the mesh pipelines again. The cache must be
   warm for the timing.
2. **Read**:
   - Per pipeline, `host mesh pipeline with the launch stage` against `host mesh pipeline` (`shaders=`).
   - `mesh draws launched by the card per frame \(VICTORY_MESH_LAUNCH\): ([\d.]+) records read where the title wrote them`,
     and `([\d.]+) records dropped for want of a budget` in it.
   - `([\d.]+) indirect records a frame ran empty for want of their list's budget`.
3. **Acted**: pipelines made with the launch stage, and records read a frame above 0.
4. **Broke**:
   - `host mesh pipeline refused with the launch stage: made without, its records clamped`.
   - `host root signature refused with the launch stage's parameters: made without`.
   - `host mesh pipeline without the launch stage refused`.
   - `indirect mesh dispatches dropped`.
   - Records dropped or ran empty above the old side's. Captures of mesh draws that differ.
   - Run `VICTORY_D3D12_DEBUG='1'` once.
5. **Verdict**: FAIL on any refusal that drops draws or on a picture difference. Otherwise GAIN if card busy ms
   (and prep ms) is lower in all 3 pairs.

### `VICTORY_WAVE64_PAIRED`

Only for wave64 compute programs refused on 32-lane hosts, retried with two console lanes a host lane. Upstream
it cleared black and red blocks, but was slower and crashed once.
1. **Set**: `-NewMore @{VICTORY_WAVE64_PAIRED='1'}`, on a save with black or red blocks. The cache must be warm for
   the timing, and cold for the acted check. Add `VICTORY_WAVE_WHY='1'` to the cold run.
2. **Read**:
   - The translation line's `(\d+) wave64 programs taken with two console lanes a host lane \(VICTORY_WAVE64_PAIRED\)`.
   - With `VICTORY_WAVE_WHY`, `WAVE64-PAIRED: wave Some\(32\)` and `WAVE64-PAIRED not taken: ` (printed to the
     console, so in `run.log`).
   - `dropped ([\d.]+)/frame without a host pipeline`.
3. **Acted**: the count is above 0, and fewer drops without a host pipeline.
4. **Broke**: a crash, hang or device loss over a long run (one of two crashed upstream). Wrong blocks in place of
   black ones. The card's busy time up by more than the picture is worth.
5. **Verdict**: a picture fix, not a speed one: PASS if the blocks are gone, nothing else changed and long runs
   do not crash. Report the frame-time cost beside it.

## Numbers beside an A/B switch

These numbers are read once, beside a switch that `VICTORY_AB` can flip. Turn the switch on in both sides'
`-More`, or with `VICTORY_AB` in both. Put the number only in `-NewMore`. The acted check is the line that echoes the
number, or the count it moves.

| Number (default) | Its switch | Line that shows it | What should move | Broke |
|---|---|---|---|---|
| `VICTORY_LAZY_HOT` (64), `VICTORY_LAZY_SWEEP` (128) | `VICTORY_LAZY_COMPARE_MB` | `compared only where written lately, before a send, and in a sweep \(VICTORY_LAZY_COMPARE_MB\)` (`hot=`, `sweep=`) | `lazy compares of copies in the card's memory per frame: ([\d.]+) pieces compared as written lately`, `([\d.]+) in the sweep`, `([\d.]+) left out` | a first write shown late (captures) |
| `VICTORY_WATCH_HOT_AFTER` (8) | `VICTORY_WATCH_HOT` | `hot pages of the write watch per frame \(VICTORY_WATCH_HOT is (on\|off), after (\d+) askings in a row\)` | `(\d+) pages hot now; ([\d.]+) left out of askings` | stale copies with `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_ASK_EARLY_MIN` (16) | `VICTORY_ASK_EARLY` | (not echoed) | the preparing line's `([\d.]+) under the count, of ([\d.]+) pages found written` | |
| `VICTORY_WC_NO_BACK_KB` (1024) | `VICTORY_WC_NO_BACK` | `write-combined title memory per frame \(VICTORY_WC_NO_BACK (on\|off), ranges of (\d+) KiB and up\)` | `([\d.]+) declared ranges of shader writes left on the card, ([\d.]+) MB` | dark cutscenes (0 made them near black upstream): captures are mandatory |
| `VICTORY_TEXTURE_COOL_FRAMES` (16) | `VICTORY_TEXTURE_COOL` | (not echoed) | `([\d.]+) of hot textures` | intro videos, loading animation stuck |
| `VICTORY_FRAMES_AHEAD` (2) | `VICTORY_ASYNC_PRESENT`, which needs `VICTORY_ASYNC_SUBMIT=1` | `the title's present returns with up to that many frames not done` (`frames=`) | frame time; latency | `VICTORY_ASYNC_PRESENT=1 needs VICTORY_ASYNC_SUBMIT=1` (it did nothing) |
| `VICTORY_SLOT_EVICT_PERCENT` (85), `_LOW_PERCENT`, `_MB` (256) | `VICTORY_SLOT_EVICT` | (not echoed) | `memory switches since the start: (\d+) host copies of textures let go with their slots under pressure` | a null view where a slot is read by index: captures |
| `VICTORY_ALLOCATOR_TRIM_S` (30) | `VICTORY_ALLOCATOR_TRIM` | (not echoed; rewritten in the user's `main`) | `(\d+) host list allocators and (\d+) prelude allocators taken anew` | private memory over a long session |
| `VICTORY_UMA_POOL_OPEN_MB`, `_COMMIT_MB` | (read once too: see `VICTORY_UMA_POOL`) | `open_mb=`, `commit_mb=` | `let go for others`, `over the budget` in the pool line | commit limit |
| `VICTORY_REBAR_WINDOWS`, `VICTORY_REBAR_QUEUED` | (read once too: see `VICTORY_REBAR_COPIES_MB`) | `windows=`; `VICTORY_REBAR_QUEUED is (on: every run goes by the queue\|off)` | MB alive; runs written straight in against runs sent by the queue | captures |
