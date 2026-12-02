# Settings and changes

The reference behind the [README](../README.md): what this tree changes, what each
setting does, and what was measured. Smaller fixes, one commit each with testing
notes, are in [CHANGES.md](../CHANGES.md).

## What this fork changes, and how it gets its frame rate

Everything below is what `scripts\play-nvidia.ps1` turns on. The settings apply to any title; the measurements
and the title behaviour described here come from the most-tested title, on an RTX 5070 12 GB with a Ryzen 7
9800X3D, in its opening:

| Setup | fps | GPU time a frame |
|---|---|---|
| The 7900 XTX fork's own settings, Series X | high, but thousands of draws a frame skipped (the picture jumps) | - |
| With the descriptor fix, Series X, full scale | 6.0 | 110 ms |
| The same, half render scale | 7.2 | 82-88 ms |
| Series S, half scale, own upscaler, ray walks skipped | 11.0 | 33 ms |
| Plus memory compares on the card | 21.8 | about 6 ms |

### Settings that lower the picture a bit

1. **Series S profile** (`--console series-s`). The title believes it runs on
   the smaller console and picks that console's settings. The biggest change
   is resolution: the game image is 1920x1080 instead of the Series X's
   4K-class target. Menus, the HUD and subtitles are still drawn at 4K on a
   separate plane, so they stay sharp.
2. **A pinned render scale** (`VICTORY_RENDER_SCALE`). A patch to the title's
   1.0.2.1 executable pins its internal render scale. On Series S the default is
   now its full 1080p output, drawn 1,079 lines high (0.999) and upscaled by a
   line; until 2026-11-28 it was half width and half height (960x540, a quarter
   of the pixels), which is why older screenshots are softer than the menus.
   Other resolutions: see [Picking a resolution](#picking-a-resolution).
3. **The title's own upscaler** (`VICTORY_OWN_UPSCALER=1`). On Series S the
   title upscales with AMD FidelityFX (FSR), whose compute programs cannot be
   translated here, so that step drew nothing. A patch makes the title use its
   own temporal upscaler on every profile. It is not a quality setting in
   itself, but Series S needs it for a scale below 1.
4. **Ray walks end at the root** (`VICTORY_BVH_MISS=1`). The part of the title
   that builds its ray-tracing structures is off, so their nodes are stale.
   Instead of walking stale nodes, every box and triangle test is a miss. That
   avoids a hang and saves about 10 ms a frame, but light bounced off nearby
   surfaces is lost, so some dim rooms look darker.

### Settings that make it faster without changing the picture

5. **Memory compares on the card** (`VICTORY_CARD_BUFFERS_MIN_KB=64`,
   `VICTORY_CARD_BUFFERS_MB=2048`). Once the settings above had cut the GPU's
   work, the CPU was the limit: every frame it compared about 190 MB of title
   memory to find what the title had changed. These move the compares of copies
   to the graphics card. With copies of 1 MiB or more (the first setting),
   copying back fell from about 27 to 10 ms a frame, and the frame rate doubled
   (11 to 21.8 fps). Copies from 64 KiB, up to 2 GB in all, gave about 15-20%
   more frames again on an RTX 5070, with the same picture and VRAM
   ([CHANGES.md](../CHANGES.md)).
6. **Wait for new shaders** (`VICTORY_PIPELINE_WAIT_MS=10000`). Draws wait for
   a pipeline still being made instead of being skipped: nothing is missing,
   with a short hitch the first time a place is seen.
7. **NVIDIA Smooth Motion** (by default in `play-nvidia.ps1`). The script
   starts a copy of the build named `victory_sm.exe`; with Smooth Motion turned
   on for that exe in the NVIDIA App, the driver inserts a generated frame
   between real ones, so motion looks about twice as smooth. The title still
   runs at the real rate underneath, so controls respond at about 20 fps.

### Code changes (what makes it work on NVIDIA at all)

8. **No more skipped draws on NVIDIA** (`VICTORY_DYNAMIC_SLOTS=524288`,
   `crates/victory-gpu/src/descriptor/host.rs`). NVIDIA caps the shader-visible
   view heap at 1,000,000 views, below the 1,245,184 the title asks for. The
   pool of dynamic descriptor slots (2^18) then ran out, and 1,100-4,800
   descriptor tables a frame were refused, each one a dropped draw: the screen
   rarely updated and the character jumped from place to place. The pool can
   now take up to half the heap: 0-33 refused a frame.
9. **Series S interface plane** (`VICTORY_COMPOSE=1`,
   `crates/victory-gpu/src/compose.rs`, `host.rs`, `queue.rs`). A Series S
   title presents two planes: the game (1080p) and the interface (4K). Only the
   first was shown, so menus, loading screens and subtitles were black until
   gameplay. One compute pass now lays the interface over the game before it
   is shown. Ported from fxceless (Tissma95),
   without its FSR stand-in (the own upscaler is used instead).
10. **Title patches** (`crates/victory-loader/src/hooks.rs`, `lib.rs`,
    `windows.rs`): render scale, own upscaler, and `VICTORY_NO_WATCHDOG`
    (keeps the title's watchdog from ending a slow frame), taken from the
    victory-perf patches.
11. **Ray walks end at the root** (`crates/victory-shader/src/emit/intersect.rs`,
    `crates/victory-gpu/src/shader_cache.rs`): the `VICTORY_BVH_MISS` switch, made
    part of the shader cache key so translated shaders with and without it are
    kept apart.
12. **`scripts/play-nvidia.ps1`**: the launcher with all of this list.
13. **Faces move** (`crates/victory-shader/src/emit/halves.rs`, `lower.rs`,
    `crates/victory-gpu/src/descriptor/host.rs`, `draw.rs`). Faces are driven by
    a network of compute programs whose numbers travel as 16-bit values through
    integer views; they were read as floats and came back as zeros on NVIDIA, so
    no face moved. They now move as integers. Ported from fxceless/victory-fork
    pull request 927 (tippythetaidum).

14. **Ray tracing mostly off** (`scripts/rt_off_hashes.txt`, used by
    `play-nvidia.ps1` through `VICTORY_SKIP_PIPELINES`; `-RayTracing` keeps the
    passes). The title's ray-tracing structure builder cannot run on NVIDIA (its
    64-lane programs are refused; Marvisak/VIctory pull request 2311), so every
    ray misses. The passes that turn those misses into light made rooms go white
    and hazy depending on the view angle. The 1,000 `CS_RaytracingResolve` and
    34 traced-shadow shaders are skipped. The screen-probe and visibility traces
    keep running: skipping them too (all 1,052 shaders of fxceless pull request
    465's rule) left their outputs as garbage, rainbow glitter everywhere. Needs
    the `diag` build (the skip list is a diagnostics switch).
15. **The intro video no longer flickers** (`crates/victory-gpu/src/texture.rs`).
    The movie's planes (linear, one-level R8 textures in a ring of three) were
    written by the decoder through another view of the same memory, judged
    clean when the frame was recorded, and copied a list late: frames from the
    ring showed out of order. Video planes now always record their copy.

### Settings

The upstream speed preset measured about 18–22 FPS on the RTX 5070. The current
launchers default to `VICTORY_THIN=0` following NVIDIA whiteout reports. To
compare with deferred command-list recording enabled, pass `-More @{VICTORY_THIN='1'}`.
With it, the clothing decoration bake's draws are translated at the title's own
call (`VICTORY_THIN_BAKE`: 2 by default, also waiting for every live list; 1,
for the bake's own list only; 0, the old way, which can bake blocks of
coloured noise into clothes).
`-Quality` also changes the relay to reduce the first defect below; the texture
wait for the second is on in every set.


| Fault | Cause | Fix |
|---|---|---|
| Stretched bodies that jump | The relay's second stage and card steps hand skinned meshes back before they are done (avatarmanz issue 13; fxceless issue 89 on an RTX 5070) | `-Quality`: `VICTORY_RELAY=1`, `VICTORY_CARD_STEPS=0` |
| Rainbow, pixelated skin | A texture refresh that does not wait for the runtime's remapping fills its upload from pages not there yet | Always: `VICTORY_TEXTURE_NO_WAIT=0` (no frame-rate cost measured) |
| Some views far too bright | Without rays the light probes keep the sky's light indoors, and the fog takes it too | Always: `VICTORY_AMBIENT_AIR=1.5` (fog at most 1.5 times the light around), `VICTORY_AMBIENT_MOST=2` (new, `ambient.rs`; was a fixed 4) |
| The picture stops until you look away | A pipeline that takes longer than the wait was waited for again in every frame it was in view | Always: each pipeline is waited for once at most (`VICTORY_PIPELINE_WAIT_ONCE`, on; `pipeline/make.rs`; the problem of fxceless issue 1181) |
| Black blobs on faces and in the air | A NaN that a shader writes is spread by blur and the temporal upscaler | Always: `VICTORY_NAN_SCRUB=3` (`emit/lower.rs`; the launcher's value since 2026-11-30, 1 before): colours and image stores with NaN become 0, and a colour's infinity becomes the largest finite value (+-64512) with its sign; NaN in the fog volume is cleared too. Mode 1 made infinities 0 as well, which drew the sun's disc black. Image stores keep their infinities (`VICTORY_NAN_SCRUB_STORE_INF`, on), and colours are held to +-65,024 (`VICTORY_HDR_CLAMP`, on). `VICTORY_NAN_SCRUB=2` (opt-in, to compare) leaves image-store data that no float operation made, so integer images are not zeroed |

Known faults left: the common room by its sunlit windows still goes beige and
hazy (sky light in the fog); smearing when the camera moves fast at half scale
(the title's own temporal upscaler); two orange glows on some corridor walls.
Render scale 1.0 on Series S has not been tested.

Also in, on by default:

- `VICTORY_TARGET_VARIANTS` (`=0` turns it off), a port of fxceless
  a35c557393: a pipeline is made again for the render target formats bound at
  the draw, and for a depth view of another depth format than the pipeline's
  (typeless views taken from their texture excepted).
- `VICTORY_KEPT_SWEEP=120` (`=0` only counts), from edsuuu: a
  descriptor slot still showing a texture 120 frames after the title swapped
  in a new one (the swap was lost) is made again from its new view.
- The room kept on the card for render targets follows their peak (plus a
  quarter, 384 MB to 3 GB) once the world has drawn 300 frames, from
  edsuuu. `VICTORY_CARD_ROOM_FOR_TARGETS_MB=<n>` still fixes it.
- Placed-view shapes leave out the padding and unused words the title's stack
  left in them, so they no longer grow by thousands a second
  (tuffn3ss/victory-plus). `VICTORY_PLACED_FILLER=1` keeps those words, as
  before.
- Static samplers reach the host in the same order in every launch
  (`pipeline/samplers.rs`, `static-samplers.txt` beside the pipeline library;
  KyleS98, trustno1-coder pull request 69), so stored pipelines keep matching.
  The first launch after updating finds no sampler list, drops the pipeline
  library once and builds it again: expect the first-launch hitches once more.
- `scripts/play-nvidia.ps1` sets `VICTORY_D3D12_DRED=faults`: device-removed
  data records only the faulting address, without per-submission breadcrumbs.
- CPU and memory work from other forks (2026-11-28; [CHANGES.md](../CHANGES.md)).
  Each does the same work in less time or holds less, with no change to the
  picture; the ones with a switch can be turned off with it:
  - release and diag builds use thin LTO;
  - objects let go are queued per thread (`VICTORY_RETIRE_SHARDS=0`: one
    locked list);
  - card copies with nothing to send are passed over by their mark
    (`VICTORY_CARD_DIRTY_FLAGS=0`), and card-step fills next to each other
    are read by one copy (`VICTORY_HEAVY_CARD_RUNS=0`);
  - refreshes that copy nothing are found by a binary search
    (`VICTORY_REFRESH_SKIP=0`);
  - the guards' lock is spun on for 200 µs before sleeping
    (`VICTORY_GUARD_SPIN=0`);
  - a write fault opens its block without the guards' lock, whose notes the
    next holder brings up to date (`VICTORY_FAULT_UNLOCKED=0`: under it, as
    before; readmet3xt-lab, with fixes by Machad3x, GRG-DA and henriazz10), and
    a fault that waits for a block another thread is opening asks about its
    one page, not the whole region (`VICTORY_PAGE_ASK=0`: the region; KyleS98's
    VIctory-Neo). Together: waits for the guards' lock 13.1 → 5.7 ms a frame of
    all threads, time in faults 7.7 → 4.5 ms, the frame about 0.4 ms shorter;
  - the frame meter's lines are written on a thread of ours
    (`VICTORY_METER_THREAD=0`), and the memory map is walked every 60th memory
    line instead of every 6th;
  - the pipeline library is saved at most every 180 s while pipelines are
    still being made (`VICTORY_LIBRARY_SAVE_BUSY_S=20`: as before), and every
    600 s while the PC is short of memory;
  - dynamic descriptor slots are searched a word at a time, a list keeps each
    object once, descriptor slots take a reference only when they view another
    resource, per-draw maps use a cheaper hash, helpers are woken only for the
    jobs there are, and the texture queue is sorted outside its lock;
  - memory held for good is let go: the idle snapshot pool, texture read
    scratch over 32 MiB a thread, the ranges of destroyed heaps, the
    DirectStorage walls-trace list, compressed bytes once inflated;
  - title memory reads zero only the bytes no run covers, card memory by
    address is counted right, and array views of held copies show the right
    levels;
  - DirectStorage runs one worker per physical core (8 instead of 16 here,
    about 9 ms less CPU a frame; `VICTORY_DSTORAGE_WORKERS=<n>` sets the count);
  - host lists that have run are reset, and retired objects dropped, on a
    thread of ours (`VICTORY_REAPER=0`: by whichever thread is done with them;
    Grein), and a submission's bookkeeping is kept for the next one
    (readmet3xt-lab): with the rest of that batch about 1.5 fps more here;
  - a pipeline worker that a draw waits for runs at normal priority until it
    is done (`VICTORY_PIPELINE_BOOST=0`: they stay at "lowest");
  - the interface plane is filtered by its alpha when it is scaled down, so
    letters and icons get no dark fringes (`VICTORY_PLANE_WEIGHTED=0`: a plain
    bilinear sample, as before);
  - BCPack's first BC7 dictionary entry is read right (it lost its first
    index, and textures predicted from it with it);
  - from a review of this tree (2026-11-28): the heap sync reads only the
    slots that have host slots (`VICTORY_SYNC_MIRRORED_ONLY=0`) and begins
    after the submission's write-watch asking (`VICTORY_SYNC_AFTER_ASK=0`);
    view memory is not asked of the kernel (`VICTORY_PLACEHOLDER_LIST=0`);
    placed textures are found through a cache of each recording thread
    (`VICTORY_PLACED_CACHE=0`); the echo check of landed pages reads title
    memory once (`VICTORY_ECHO_ONE_PASS=0`); the slow-pipeline list keeps
    what the driver last took (`VICTORY_SLOW_BY_DRIVER=0`), so the first
    launch after a translator change is no longer held to two pipelines at
    a time;
  - memory: staging buffers come from 16 MB blocks
    (`VICTORY_STAGING_BLOCK_MB=64`: as before), idle host lists go after
    30 s (`VICTORY_LIST_IDLE_S`), spare send memory after 10 s
    (`VICTORY_SEND_SPARE_S`): about 0.7 GB less private memory;
  - textures the guard saw no write to are hashed once in their turn frame,
    not at every refresh (`VICTORY_TURN_ONCE=0`: as before), about 30 MB a
    frame less; a pipeline a draw waits for goes ahead of the others
    (`VICTORY_PIPELINE_URGENT=0`); placed views come from each recording
    thread's copy of their shapes (`VICTORY_SHAPES_LOCAL=0`);
  - game saves no longer fail ("COULDN'T AUTOSAVE") when an old version's
    folder is held; console threads of compute groups come from a group
    counter on NVIDIA (`VICTORY_THREAD_TICKET=0`: as before); a shader whose
    cache entry cannot be used is translated without it.
  - the XMA audio decoder reads its codes through a table (about three
    times faster a code); `victory warm` makes the static samplers in the
    cache's order, as a run does; the translator lowers a program again
    once for all its unfillable joins and makes a wave64 program's other
    forms only when tried (the same output, byte for byte); the memory lines
    count host copies under 64 KiB and the log names each display's HDR
    state.
  - CPU (first round of the CPU list): a title list's next host list is left
    open and its reset skipped (`VICTORY_PRISTINE_LISTS=0`: as before);
    texture read-back buffers are kept and used again
    (`VICTORY_TEXBACK_POOL=0`); refreshes of copies in place, of copies with
    no shader writes pending, and the write-watch journal take fewer locks;
    the heap buffer pass walks only the slots that have ranges.
  - memory kept for the run without need is let go (not measured in game
    yet; [CHANGES.md](../CHANGES.md)): idle DirectStorage workers' buffers,
    spare list scratch past 128 MiB after 60 s (`VICTORY_SCRATCH_SPARE_S`),
    translated shader containers, oversized fetch buffers and list tables;
    pipelines share equal graphics states; a submitted list gets its next
    host list at its reset (`VICTORY_LIST_AT_RESET=0`: at once, as before).
  - memory, second pass, after a research report on trustno1-coder's tree
    ([CHANGES.md](../CHANGES.md)): host lists' command allocators are made
    again at a reset once 30 s old (`VICTORY_ALLOCATOR_TRIM_S`, 0: never;
    about 250 MB less of the PC's memory for about 0.5 fps on an RTX 5070
    with 31 GB); a full scratch pool lets its oldest
    chunks go (`VICTORY_SCRATCH_EVICT=0`: as before) and PCs with 32 GB or
    less keep 128 MiB of spare scratch (`VICTORY_LIMITED_RAM`); indirect
    budgets share 64 KiB slabs (`VICTORY_BUDGET_PACK=0`); commit headroom
    counts what page files can still grow by (`VICTORY_PAGEFILE_GROWTH=0`),
    and pipeline workers past the first wait near the commit limit
    (`VICTORY_PIPELINE_COMMIT_GATE=0`); at the commit limit the title's commit
    is tried again after the layer lets go of its spare memory; the log warns
    of a missing or small page file.
  - memory, third pass (with the second, about 180 MB less texture staging
    and some card memory, at no fps cost apart from the allocator trim, on an
    RTX 5070 with 31 GB): a texture's staging memory
    goes once the texture has not changed for 10 s, 60 s over 8 MB
    (`VICTORY_STAGING_QUIET_S`, 0: kept while sampled); empty texture blocks past those made ahead go
    after a minute (`VICTORY_TEXTURE_BLOCK_IDLE_S`, 0: kept); PCs with under
    24 GB get 64 KiB windows with tails (`VICTORY_SMALL_RAM_WINDOWS=0`: not);
    lists' indirect-argument and batch buffers are trimmed with their
    allocators; over the card's line, dead
    render-target copies go before live textures (`VICTORY_DEAD_TARGETS=0`:
    not).
  - memory, dead host copies (2026-12-01; off, also by `VICTORY_AB`;
    [CHANGES.md](../CHANGES.md)): `VICTORY_DEAD_COPIES=1` lets go, after
    `VICTORY_DEAD_COPIES_MS` idle (30000; 1500 to 600000) and whatever the
    card's fill, placed host copies that no list or slot holds and that are
    dead: another description at their title address was used after them,
    or their title memory is not mapped now. Render-target copies and their
    depth twins count too (re-described only by another texture the host
    writes). The memory line "memory, placed textures" says what went.
  - set by `scripts\play-nvidia.ps1` since 2026-11-30 (and so by `autotest.ps1`
    and `ab.ps1`; [CHANGES.md](../CHANGES.md)): `VICTORY_NAN_SCRUB=3` (see the
    table); `VICTORY_WAVE64_PAIRED=1`, a wave64 program the card refuses tried
    once more with two console lanes per host lane (refused compute pipelines
    7 -> 1 here, +1.1 fps); `VICTORY_AMBIENT_ALPHA=4`, the light transparent
    surfaces and particles take from around them held to 4 times the light
    around (unset or 0: as the title has it); `VICTORY_TITLE_AFFINITY=spread`,
    the title's processor masks spread over the cores (+0.5 fps);
    `VICTORY_ALLOCATOR=mimalloc` (`=system`: the process heap).
  - the submitting thread (2026-11-30; each `=0` turns it off):
    `VICTORY_GPU_READ_ONLY_NO_BACK`, shader writes over title memory the title
    made GPU read-only are not copied back (+1.2 fps here);
    `VICTORY_CARD_TOUCHED_LIST`, only the copies in card memory touched since
    their mark was taken are asked at a submission; `VICTORY_WATCH_RESERVATION`,
    the write-watch asking cut at reservation ends; `VICTORY_COPY_SCOPED`, a
    title write forgets only the copies refreshed ahead it touches;
    `VICTORY_INDEX_HEAP_SPANS`, the heap buffer pass's spans kept indexed as
    slots change. `VICTORY_TEXTURE_TURN_MAX=64`: a quiet texture's hash turns
    back off up to every 64th frame (8: as before). `VICTORY_SWEEP_EVERY_MS`
    (15000): the sweep that waits for every flight to land comes every 15 s,
    and every 1.5 s while memory is pressed (1500: always, as before).
    `VICTORY_LIBRARY_SAVE_PLAY_MB` (256): a pipeline library larger than this is
    saved only at exit (0: every save, as before).
  - picture fixes (2026-11-30; each `=0` turns it off):
    `VICTORY_GUARDED_DESCRIPTORS` (black glasses, smoke and raindrops on glass),
    `VICTORY_EARLY_DEPTH` with `VICTORY_EARLY_DEPTH_COVERAGE_LATE` and
    `VICTORY_EARLY_DEPTH_KILL_LATE` (objects through hair),
    `VICTORY_SAMPLE_MASK` (the title's sample mask, used to fade between
    levels of detail), `VICTORY_UPLOAD_GUARD` (a face in noise or black about
    one launch in three), `VICTORY_PARTIAL_WRITTEN` (a partly mapped texture
    read again the frame after a write), `VICTORY_WATER_ALL_WRITE` (dark blocks
    on water). `VICTORY_PAINTED_EVERY=16`: memory a texture's looks found
    painted is looked at every 16 frames for good (at most 120; 0: no more
    looks). `VICTORY_UNORDERED_NOW_KB=1024`: small unordered-access textures
    get their host copies with their views (the terrain's page table; 0: as
    before). The rain particles' `ds_sub` and the four particle emitters from
    models (`VICTORY_WAVE_WIDE=0` turns these off too) are no longer refused,
    mesh records `(n, 0, 0)` draw, and the ocean's height map is read back in
    its console layout: no switch.
  - translator corrections (2026-11-30; in the shader cache's key, each `=0`
    turns it off): `VICTORY_MESH_LOOP_EXITS`, `VICTORY_NAN_SCRUB_STORE_INF`,
    `VICTORY_HDR_CLAMP`, `VICTORY_SCALAR_MINMAX_SCC`, `VICTORY_LSHL_ADD_SCC`,
    `VICTORY_CVT_SATURATE`, `VICTORY_DIV_FIXUP_ZERO_FIRST`,
    `VICTORY_NULL_VIEW_SIZE`, `VICTORY_LEGACY_FMA`. The face network's 25
    programs keep shared memory past their header's size
    (`VICTORY_LDS_BOUNDS_EXEMPT=<hash>[,..]` replaces the list, `=0` exempts
    none).
  - audio (2026-11-30): `VICTORY_DSP_CONVOLVE` (`=0` off), the audio DSP's
    mono convolutions on the CPU (phone calls, TVs, radios, reverb), scaled by
    `VICTORY_DSP_GAIN` (2); `VICTORY_XMA_PRIORITY` (1, above normal; -2 to 2)
    for the XMA decoder thread; `VICTORY_XMA_REFILL` (`=0` off), an ended voice
    resumes when the title refills it.
  - `VICTORY_LIBRARY_KEEP_MB` (1024; 0: never): at the end of a run a pipeline
    library past it is rebuilt with the pipelines the run used.
  - `victory warm` marks pipelines done by their library name too, so after a
    translator change only pipelines whose translation changed are made again,
    and loads the runs' pipeline library read-only (`VICTORY_WARM_LIBRARY=0`:
    not).
  - the window's title reads `<title's caption> | VINA`, set once;
    `VICTORY_TITLE_STATS=1` adds fps, ms a frame and draws every second, as
    before.

Also in, off by default:

- `VICTORY_CARD_THIN=1` (`buffers` or `windows` for one kind; branch `RAM-WORK`, not run in the
  title yet): a copy in the card's memory has no copy in the PC's memory while no shader is
  declared to write it. That covers title buffers' copies (`VICTORY_CARD_BUFFERS_MB`) and windows
  of title memory on the card (`VICTORY_CARD_WINDOWS_MB`, `VICTORY_CARD_ROOM_AUTO`). Its refresh
  copies the pages the title wrote straight into the bytes the next submission sends up. A copy
  that shaders come to write gets its PC side back then, once, at a single copy of the buffer.
  With it, `VICTORY_CARD_WINDOWS_MB` moves windows (the largest part of the memory the card shares)
  out of the PC's memory and into the card's, as XCL mirrors title memory on the card. Without
  it, a window on the card also keeps its PC-side copy. The memory line's "CPU sides" figures
  give the bytes that are kept and that are not. It needs `VICTORY_SEND_OWN` on, and
  `VICTORY_CARD_RECORD_SEND`, `VICTORY_CARD_MERGE`, `VICTORY_SEND_CHANGED` and the refresh checks
  off; the log says if it was left off for that.

- `VICTORY_WINDOWS_BAR_MB=auto`: windows of title memory go to card memory the CPU maps, as on a
  PC with little shared memory (3,072 MiB, at most a quarter of the card's budget), on any PC.
  Use it to measure the RAM this saves, and what it costs the frame, on a PC where it is not the
  default.

- `VICTORY_XMEM_USED=title`: the title is told its own memory as what it uses
  (its sections' committed pages and what it committed itself), not all the
  process has committed. victory-tapin saw an 8 GB card stay under its budget
  with it. The log's "the title asks how much memory it uses" line gives both.

- `VICTORY_KEEP_RAM_GB=<n>`: the process keeps at least `n` GB in the PC's
  memory (a hard minimum working set). On a 32 GB PC with paging episodes
  (frames falling to 5-10 a second while Windows pages the world back in), 14
  ended them upstream. It saves no memory: other programs are paged out
  instead.

- `VICTORY_SHARPEN=<0 to 1>`: the game picture is sharpened (RCAS, as AMD's FSR
  1.0.2 does it) before the interface is laid over it; 0.8 is a good start. Set
  it with the launcher's `-More @{VICTORY_SHARPEN='0.8'}`. Only with
  the planes laid over each other (`VICTORY_COMPOSE=1`, the launcher's default).

- `VICTORY_SKIP_BINK=1` (`=all`: looping movies too), by C-GDev (fxceless pull
  request 613, carried by CuteBooty and trustno1-coder): a movie that plays once,
  such as the intro, is put on its last frame before it shows, so the title ends it
  at once. About 15 s less to the start screen. `scripts\autotest.ps1` sets it.

- `VICTORY_CONSTANT_MARKS=1`, a port of fxceless pull request 1216
  (GamingRipperDoc): a slot picked from the heap is read as a constant buffer
  only if it holds one (else a texture's descriptor was read as one, in the
  meshlet culling passes).
- `VICTORY_NAN_SCRUB=2`: the NaN scrub above, but integer image data is left
  as it is (see the table).
- `VICTORY_F16_NEAREST=1`: half-precision results, packed ones included,
  rounded to nearest as the console does, instead of toward zero as NVIDIA's
  conversion does. About a dozen instructions more per result.
- `VICTORY_FLOAT_SHORTCUTS=6`: the cheaper legacy multiply (2) and median (4)
  of `VICTORY_RDNA_FLOAT`, on cards that are not AMD RDNA.

  These three change the translated shaders; the shader cache keeps each
  setting apart. They pass the DXIL validator on every shader of the title but
  are untried in a game run: compare them with `-More`, one at a time. See
  [CHANGES.md](../CHANGES.md).
- F9 frame capture (`capture.rs`): with `VICTORY_CAPTURE=<folder>` and
  `VICTORY_DUMP_TARGETS=1`, F9 saves the next frame's picture, its commands and
  every 2D target.
- `VICTORY_ADAPTER=<part of a card's name, or #index>` (`host.rs`): the card to
  run on when there is more than one (`play-nvidia.ps1 -Adapter`).
- `VICTORY_HEAP_SAMPLE=<KiB>` (diagnostics builds): one allocation in every
  that many KiB is noted with its call stack, and the memory line names the
  stacks holding the most heap (tuffn3ss/victory-plus).
- `VICTORY_COPY_OVERLAP=1`: a copy into title memory makes due again only the
  textures it writes (other views of its pages included), not all of them. No
  measurable gain here, and a texture it missed would show stale.
- `VICTORY_ALLOCATOR=mimalloc`: the runtime's own heap is mimalloc instead of
  Windows' process heap. About 0.5 fps more and 2.5 ms less on the submitting
  thread here, but about 1.1 GB more private memory. Off in the runtime, but
  `scripts\play-nvidia.ps1` sets it since 2026-11-30 (in play the memory levels
  off at about 18.9 GB on this 31 GB PC); `VICTORY_ALLOCATOR=system` gives the
  process heap.
- `VICTORY_SYNC_IN_PLACE=1`, `VICTORY_SPANS_QUICK=1`, `VICTORY_SYNC_FINE=1`
  (readmet3xt-lab): the heaps' records read where they are, the spans' lock
  spared, finer jobs. Measured only on an AMD fork: compare them with `-More`.
- `VICTORY_HELPER_PRIORITY=1` (or `2`, `3`): the helpers a submission joins run
  above normal (or at highest, or time-critical). Unmeasured here; upstream
  turned `2` on. Seen before each helper job, so `VICTORY_AB` can switch it
  (to 2, or the level given, and back to normal).
- The submitting thread's helpers (`CPU-WORK`, see `docs/cpu-research.md`):
  - `VICTORY_WIDE_OWN=0`: a caller waiting for its helpers runs any queued job
    again, the relay's included, as before. It is on by default: a caller now
    runs only its own jobs.
  - `VICTORY_WIDE_PROBE_US=<us>`: a refresh flush does its items alone for that
    long before it wakes a helper.
  - `VICTORY_WIDE_TWO_ENDS=1`: the caller takes the short items from the back
    while the helpers take the long ones from the front.
  - `VICTORY_WIDE_WAIT_SPIN=<us>`: the caller alone stays awake that long for
    its last job.

  The last three are off by default. `VICTORY_AB` can switch all four; then the
  probe is 100 us and the spin 50 us, unless their variables give a value.
  The frame line "the submitting thread's work spread over helpers" shows the
  time waited for helpers.
- `VICTORY_SEND_THREAD=1`: a late submission's `ExecuteCommandLists` calls and
  signals are sent by a thread of its own, and every other use of the drawing
  queue, the present included, waits for it first. Off by default; not run in
  the title yet. Check device removal over many starts before trusting it.
- `VICTORY_TEXTURE_HASH_EVERY=<frames>` (8): how often a guarded texture the
  guard saw no write to is hashed, by turns (`VICTORY_AB`: 64 and 8). A change
  made through another view shows up to that many frames late. Since
  2026-11-30 a turn that finds nothing doubles that texture's interval up to
  `VICTORY_TEXTURE_TURN_MAX` frames (64; 8: as before), and a change found sends
  it back to every 8th.
- `VICTORY_ASK_SERIAL=1`: one resetting write-watch asking at a time (a
  reported kernel race between disjoint askings of one reservation; not seen
  here). `VICTORY_ASK_EARLY` can now be switched by `VICTORY_AB`, and
  `VICTORY_ASK_EARLY_MIN` (16) sets the count a piece needs.
- Branch `CPU-WORK` (merged 2026-11-29) adds about 95 switches. Eight that took time off the frame here are
  on by default: `VICTORY_WC_NO_BACK` (-2.2 ms), `VICTORY_SEND_DMA`, `VICTORY_PLAN_ONCE`,
  `VICTORY_QUEUE_DUE_KNOWN`, `VICTORY_REFRESH_SCRATCH`, `VICTORY_TEXTURE_IN_PLACE_READ`,
  `VICTORY_RESET_ASIDE` (each `=0` turns it off) and `VICTORY_HELPER_CPUS=auto` (`=0`: off). The rest are
  off by default. Every switch, what it measured here and what each needs checked: [cpu-switches.md](cpu-switches.md).
- Branches `CPU-WORK-2` and `RAM-WORK` (merged 2026-11-29) add about 60 more, all off by default but
  `VICTORY_TABLE_COPY_ONE` (on since the first batch of the performance sweep: a fresh table's descriptors in one
  call, -1.8 to -2.6 ms of frame here). `RAM-WORK`'s `VICTORY_POOL_FULLEST` is off here (`=1` turns it on): at
  its defaults the branch held 287 MB more at the start. Measured here: [cpu-switches.md](cpu-switches.md) section 14.
- The sweep's part 2 (2026-11-30): `VICTORY_DIRECT_MEMO` on (`=0` off); the launcher sets
  `VICTORY_FILE_BUFFERED=1` (loading through Windows' file cache, about 8 s sooner to the world here) and
  `VICTORY_AMBIENT_SPECULAR=1`; picture fixes on as listed in CHANGES.md. Measured: [cpu-switches.md](cpu-switches.md)
  section 16.
- The sweep's batches 2 to 5 (2026-11-30): `VICTORY_CARD_DIRTY_SHARED` on, picture fixes `VICTORY_RECHECK_HOT`,
  `VICTORY_RECHECK_PARTLY`, `VICTORY_STALE_FOOTPRINT`, `VICTORY_SMALL_WHEN_FULL`, `VICTORY_SHRINK_UNREAD`,
  `VICTORY_XG_TAIL_SURFACE` on (each `=0` turns it off); the rest off. The ray-tracing structure builder:
  `VICTORY_BVH_BUILDER=1` with `VICTORY_FIRSTLANE_OWN=1` (about 2.4 fps in the test scene). Every switch and what
  it measured: [cpu-switches.md](cpu-switches.md) section 15.
- `VICTORY_CODE_TABLE_AFTER=1`: a program's constant table starts after its instructions (upstream #1880, #550;
  in the shader cache's key). Off: here it cost 0.9 fps and the card held more memory.
- `VICTORY_HEAP_LOOK_QUIET=1`: the heap's buffer-view pass does not mark the slots its own look made again as
  written (upstream efc721780). Leans faster here, not clear.
- `VICTORY_LIST_HOLDS=1`: the host list holds what its tables' listed views show, not their slots.
  `VICTORY_LISTED_AGAIN=1` (diagnostics): counts views a thread made again in a frame (costly).
  `VICTORY_DEFERRED_POOL` (on; `=0` off): a reset host list's emptied sets go to a pool for the next recording.
- `VICTORY_PAD_US=<us>` (diagnostics builds): a deliberate delay at the end of
  each submission's preparing, to measure how much of the submitting thread's
  time reaches the frame. `VICTORY_PAD_CLOSE_US=<us>` does the same in the
  title's list closes (its recording threads). Never for play.
- `VICTORY_MEMORY_COPY_STEP=1`: `CopyMemoryToMemoryX` is deferred as a buffer
  copy. Within the noise here.
- `VICTORY_NAN_SCRUB=3`: as 1, but an infinity becomes the largest finite
  value (+-64512) instead of 0. The launcher's value since 2026-11-30 (see the
  table above).
- `VICTORY_TITLE_AFFINITY=none`: the title's own processor masks for its threads
  (`SetThreadGroupAffinity`) are not set. The log names every mask it asks for.
  No difference here (4 pairs). `VICTORY_TITLE_AFFINITY=spread` (the launcher's
  value since 2026-11-30): each processor a mask names becomes one of this PC's
  by its cores, the title's 0-7 the first logical processor of every core and
  the rest the second ones; +0.5 fps here (3 pairs).
- `VICTORY_HEAP_TRIM_S=<seconds>`: the process heap's free pages are given back
  that often; the log says how long each took and what it gave back. Unset or
  0: never (the default). Since 2026-12-01 with `VICTORY_ALLOCATOR=mimalloc`
  too: the driver's, the D3D12 runtime's and the title's allocations are in
  the process heap whichever allocator is ours.
- Diagnostics builds also log the host's capabilities once ("host
  capabilities": GPU upload heaps, enhanced barriers, hardware GPU scheduling
  and more), the busiest threads every sixth memory line
  (`VICTORY_THREAD_METER=0`: not), each kind of sampler the title asks for, and a
  warning when the pipeline library nears NVIDIA's shader-code heap.
  `VICTORY_AB` can now switch `VICTORY_REAPER` and `VICTORY_WIDE_SPIN` too.
- `VICTORY_PROMPTS=auto|xbox|playstation` (`auto` in the launcher): the title's button prompts as PlayStation
  ones (cross, circle, square, triangle, L1/L2/R1/R2, the touchpad) when a DualShock 4, DualSense or DualSense Edge is
  connected as the title first reads its prompt movie (`auto`), always (`playstation`), or never (`xbox`: the
  title's own, untouched). `VICTORY_DUALSENSE`: `0` reads no Sony pad, `1` reads them beside XInput pads, unset reads
  them only while XInput lists none. See README, "Button prompts".
- `VICTORY_AB=keys,<switch>[,<switch>[,<switch>]]` (diagnostics builds): for
  picture checks in a played session, F5, F6 and F7 flip the first, second and
  third switch (any `VICTORY_AB` can switch), with the title's window in front.
  All start off. With `VICTORY_OVERLAY=1` the overlay's last line says which are
  on (`PIPES 0  AB F5:1 F6:0`); the log names each flip (`A/B key F5: ... on`)
  and gives each state's frame times as an A/B phase.
- `VICTORY_CAPTURE_TRIGGER=<file>` (diagnostics builds): the next frame is
  captured when that file appears, as with F9; `VICTORY_CAPTURE_POWERS_UNTIL=<n>`
  leaves out the powers of two above frame n. `scripts\autotest.ps1` uses both.
- `VICTORY_OVERLAY=1` (`play-nvidia.ps1 -Overlay`): the run's numbers at the top
  left of the picture, a line each with a dim label and its value: VINA with the
  build and time since the start, card, output and window sizes, render scale and
  upscaler asked for, fps (red below 30) and 1 % low, ms a frame and the longest,
  draws and host pipelines being made, draws dropped without a host pipeline (red
  while any are), CPU use (the process's and the system's), the submitting
  thread's preparing and waiting times, the card's 3D load, video memory in use of
  the budget (`VRAM 5.2 / 11.5 GB`), the process's memory of the PC's
  (`RAM 26.4 / 61.6 GB`: its private working set, as Task Manager's "Memory"
  column, where Windows gives it, else its working set), then the A/B keys.
  Anti-aliased letters of Consolas in bold, drawn by Windows (GDI) once at a size
  that follows the picture's height (19 pixels at 1080p), laid over the scene
  without a box or outline, in light inks over a soft dark shadow a pixel down and
  right of them (at 1080p), which keeps them readable over a bright sky or snow and
  hardly shows over a dark scene (`VICTORY_OVERLAY_SHADOW=0`: no shadow). Read and
  laid out again once a second on a thread of its own (lowest priority). Captures
  never show it. `scripts\autotest.ps1` and `ab.ps1` turn it on in every run since
  2026-11-30 (`-NoOverlay`: off). `VICTORY_OVERLAY_COUNTERS=0` leaves out its
  reading of Windows' GPU counters (the 3D load).
- Picture switches to judge by eye (2026-11-30; [CHANGES.md](../CHANGES.md)):
  - `VICTORY_WAITING_AGAIN=1`: a texture whose view is written again, in a
    later frame, into a slot that waits for it gets its host copy then (the
    car blinker lamps). `VICTORY_WAITING_AGAIN_TARGETS=1` includes targets,
    `VICTORY_WAITING_AGAIN_WRITES=1` targets whose unordered-access view was
    written again. Off pending a played check; video memory is near full.
  - `VICTORY_AMBIENT_REFLECT=<n>` (with `VICTORY_AMBIENT_REFLECT_IN=<names>`):
    reflections held after their temporal resolves to n times the light
    around; `VICTORY_REFLECT_MOST=<f>`: the reflections' history held to f
    times the room's mean; `VICTORY_AMBIENT_TYPICAL_BOUND=1`: the title's own
    light bounded by the estimate or its own typical light, whichever is more.
    For glossy surfaces blown out white indoors.
  - `VICTORY_AMBIENT_INDOOR_BOUND=1` (2 Dec, off; `VICTORY_AB` can flip it):
    the title's own diffuse light kept above the estimate only as far as its
    typical light reaches the estimate, so in a dark room the few surfaces its
    resolve leaves the sky's light on are held to the estimate instead of
    `VICTORY_AMBIENT_MOST` times it (pale shelves and bins lit as under the
    open sky, a pale wall at the picture's edge); out of doors as before.
    With `VICTORY_AMBIENT_TYPICAL_BOUND` the larger of the two bounds.
  - `VICTORY_REFLECT_SEEN=1` (2 Dec; `VICTORY_AB` can flip it): the stand-in
    after `CS_RayMiss` keeps the hue of the light around (one factor for all
    channels, not each channel leaned and held on its own) and leans by the
    reflected direction only as far as the ray goes on into what the screen
    shows; a ray back towards the camera takes the light around as it is. For
    saturated green or yellow eyes and glass, mirrors and phones bright only
    when they face the camera (`crates/victory-gpu/src/ambient/seen.rs`).
  - `VICTORY_WATER_LOCAL_PLAIN=1`: the water's tiles with lamps take the plain
    light list, for a host where that program loops to its limit; it drops the
    lamps' glow in the water's volume.
  - `VICTORY_PAIRED_FOR=<hash>[,..]` (16 hex digits of a program's BLAKE3, as
    the log names programs): those wave64 programs take the paired form first.
    None named.
- Video memory (2026-11-30): `VICTORY_ROOM_REAL=1`, no room for new textures
  while the card's memory in use as the system counts it is within 256 MB of
  its budget; `VICTORY_ROOM_BY_BLOCKS=1`, the idle sweep counts only empty
  blocks and holes in blocks at least half held as room.
- Measured and left off (2026-11-30; [cpu-switches.md](cpu-switches.md)
  section 17): `VICTORY_PLACED_SHARED=1` (+6.64, then +1.94 ms of frame),
  `VICTORY_NULL_COPY=1` (noise), `VICTORY_ONE_JOIN=1` (+1.09 ms). Thin lists
  (`VICTORY_THIN=1`) with `VICTORY_DYNAMIC_SLOTS=393216` ran out of dynamic
  slots, dropped draws and flickered: rejected.

## Resolutions

### Picking a resolution

There is one script per console and resolution in `scripts\`. Each one runs
`play-nvidia.ps1` with `-Resolution` set, and takes the same `-Exe` path and
other switches:

```powershell
scripts\play-S-720p.ps1 -Exe <path of your copy's executable>
scripts\play-X-1080p.ps1 -Exe <path of your copy's executable> -Quality
```

The resolution is the height the 3D world is drawn at. The title's own
upscaler then stretches it to the console's output, and menus, the HUD and
subtitles stay sharp either way. Series S outputs 1920x1080 and Series X
3840x2160, so the same height is a different render scale on each:

| Script | Console | World drawn at | Render scale | Tested on the RTX 5070 |
|---|---|---|---|---|
| `play-S-1080p.ps1` | Series S | 1920x1079 | 0.999 | yes: the default, about 18-19 fps, about 21 GB private memory |
| `play-S-720p.ps1` | Series S | 1280x720 | 0.667 | not yet |
| `play-S-540p.ps1` | Series S | 960x540 | 0.5 | yes: the default until 2026-11-28, about 18 fps, about 18 GB private memory |
| `play-S-480p.ps1` | Series S | 853x480 | 0.444 | not yet |
| `play-X-2160p.ps1` | Series X | 3840x2160 | 1.0 | yes, about 6 fps |
| `play-X-1440p.ps1` | Series X | 2560x1440 | 0.667 | not yet |
| `play-X-1080p.ps1` | Series X | 1920x1080 | 0.5 | yes: the `-SeriesX` default, about 7 fps |
| `play-X-720p.ps1` | Series X | 1280x720 | 0.333 | not yet |
| `play-X-540p.ps1` | Series X | 960x540 | 0.25 | not yet |
| `play-X-480p.ps1` | Series X | 853x480 | 0.222 | not yet |

What to expect:

- **Lower is faster, up to a point.** On this machine the frame time is mostly
  the CPU preparing the GPU's work (about 33 ms a frame on Series S), not the
  GPU drawing pixels. Going below 540p saves GPU time, but the frame rate stops
  rising once the CPU is the limit.
- **Series S is much faster than Series X at the same resolution.** The console
  profile changes far more than resolution: the title picks the smaller
  console's level of detail, effects and memory budgets. `play-S-540p` and
  `play-X-540p` draw the same number of pixels, but the Series X one does
  more work for each frame.
- **Lower is softer and smears more.** The title's temporal upscaler rebuilds
  detail from earlier frames. At low resolutions and low frame rates, fast
  camera moves (driving, turning quickly) leave visible trails.
- **Series S at 1080p works since 2026-11-28, and is the default.** It used to
  stop at a breakpoint as soon as it started: above Series S's own render scales
  the title ran out of two of its own memory budgets, sized for the console's
  lower resolutions. `play-nvidia.ps1` now gives those two Series X's sizes
  (`VICTORY_SERIES_S_POOLS=targets`) whenever the Series S scale is above 0.667.
  Series S's 1080 is drawn 1,079 lines high (render scale 0.999): drawn exactly
  1,080 high, thin railings came out black. On this PC 1080p ran at about the same
  frame rate as 540p (the CPU is the limit) and held about 3 GB more private
  memory. On a 16 GB PC, `-Resolution 720` or `540` leaves more room.
- Series S cannot go above 1080p: its output is 1080p, and the script says so
  and stops if asked for more.
- **16 GB PCs: turned on for you, best with resizable BAR enabled.**
  On the tested 16 GB PC with an RTX 3060, shared GPU memory approached its
  limit about a minute into the world (`0x8007000E`, then a driver fault).
  The 3072 MiB cap from [PR #6](https://github.com/trustno1-coder/VIctory-NVIDIA/pull/6)
  let eligible title memory windows use CPU-mapped VRAM while the card had room.
  The launcher sets it by itself on PCs with under 24 GB of RAM (Windows lets
  the card share half the RAM) and leaves it off on larger ones. Pass a cap in
  MiB to `play-nvidia.ps1` or any resolution wrapper to choose for yourself:
  `-WindowsBarMB 0` disables it, and `-More @{VICTORY_WINDOWS_BAR_MB='...'}`
  takes precedence. Every other launcher now gets the same from the runtime:
  when the memory the card may share is under 10 GiB and the card has
  CPU-mapped memory, windows go there (3,072 MiB, at most a quarter of the
  card's budget), unless set (`VICTORY_SMALL_SHARED=0` turns the rule off).
  Send memory stays in the PC's (`VICTORY_SEND_BAR=1` moves it too, at some
  5 ms a frame of the submitting thread).

### More than one card, and other cards

On a PC with two cards, `-Adapter` picks one by part of its name or its index
(`-Adapter 5060`, `-Adapter '#1'`); it sets `VICTORY_ADAPTER`, and the log says
which card the game is on. Without it the game uses Windows' default card, the
one the main display is on.

Measured on the same PC (Ryzen 7 9800X3D), same build and settings
(`play-S-540p`, the default), one run each in the prison prologue:

| Card | Slot it sits in | fps | Preparing a frame (CPU) | On the GPU |
|---|---|---|---|---|
| RTX 5070 12 GB | PCIe 5.0 x16, drives the display | 19.3 | 34 ms | 4.6 ms |
| RTX 5060 Ti 16 GB | PCIe 4.0 x4, no display attached | 14.9 | 50 ms | 5.4 ms |

The GPU work itself is close; the gap is in preparing frames, mostly copies of
title memory to and from the card. This layer moves tens of MB a frame, so the
link to the card matters: the 5060 Ti here has about an eighth of the 5070's
bandwidth, and its finished frames are also copied to the 5070 to be shown.
In a full-speed slot with the display on it, a 5060 Ti should land closer to
the 5070. Neither run lost the device; both refused the same 7 programs.

`-Resolution` works on `play-nvidia.ps1` itself too
(`-Resolution 720 -SeriesX`), and `-More @{VICTORY_RENDER_SCALE='0.6'}` still
sets any scale from 0.2 to 1.0.

Before the first run, ahead of time (both can be stopped and go on later):

```powershell
target\diag\victory.exe shaders <the shader archives>   # every shader translated, minutes
target\diag\victory.exe warm --used                     # pipelines earlier runs drew with, for a new driver or build
```

Commands, debugging switches and upstream's own description:
[docs/README-fxceless.md](README-fxceless.md). Every `VICTORY_...` switch is
described in a comment where it is read.

## Status as measured upstream (2026-11-25)

Tested on one machine only: Windows 11, AMD Ryzen 7 9800X3D, 64 GB RAM,
GeForce RTX 5070 12 GB, the Series S profile at half render scale
(`scripts\play-nvidia.ps1`).

| | |
|---|---|
| Prologue, indoors | about 20-22 fps on average, 24-31 fps in lighter places |
| Device losses | none in the measured runs |
| Menus, loading screens, subtitles | shown (they were black on Series S before) |
| First time a place is seen | slow for a moment while its shaders are made |

On the same card the fork's own settings skipped thousands of draws a frame
(the picture jumped and rarely updated), and the Series X profile at full scale
ran at about 6 fps.

What is known to be wrong:

- The picture is softer than Series X: half render scale, upscaled by the
  title's own upscaler.
- Rooms with little direct light can be dark: ray walks end at the root while
  the title's structure builder is off (`VICTORY_BVH_MISS`).
- Everything listed in the 7900 XTX fork's README still applies (flicker of far
  plants outdoors, textures appearing late while the title streams, a stutter on
  the first run with a new driver or build).

## What the 7900 XTX fork added

This fork's own changes are listed at the top of this file; smaller fixes,
one commit each with testing notes for other forks, are in
[CHANGES.md](../CHANGES.md). Everything the
7900 XTX fork added is kept: translation of list calls on threads
of ours, submissions prepared and joined on a thread of ours, the write relay,
fills done on the card, textures on their own copy queue, texture read-back
(boats float), and frame record and replay. Its
[docs/findings.md](findings.md) has the reasons and the measurements.
