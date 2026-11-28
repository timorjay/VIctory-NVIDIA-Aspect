# Victory NVIDIA Megafork

Victory NVIDIA Megafork is an experimental Windows compatibility layer for user-supplied Xbox Series X|S titles. It starts from trustno1-coder's NVIDIA tuning and adds the shared pipeline recovery fix and the Windows 10 Direct3D 12 runtime setup. The retained performance measurements come from the upstream NVIDIA branch.

[Agent setup guide](AGENTS.md) · [Build and first launch](#how-to-run-it) · [Windows 10 setup](#windows-10-setup) · [NVIDIA testing guide](NVIDIA-TESTING.md) · [Changes for other forks](CHANGES.md) · [Credits](#credits) · [AMD megafork](https://github.com/rorodev6/victory-megafork-amd)


## Built from many projects

The NVIDIA base carries changes from several VIctory branches. Its maintainers tested combinations of renderer and launch settings on an RTX 5070. This megafork keeps the sources and upstream measurements below for comparison.

Code that is in this repository:

- [avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX):
  Its threading, write relay, card fills, copy queue and texture
  read-back are all kept.
- [Marvisak/VIctory](https://github.com/Marvisak/VIctory): the original
  compatibility layer under everything else (loader, runtime services,
  Direct3D 12 back end, shader recompiler).
- [fxceless/victory-fork](https://github.com/fxceless/victory-fork) (formerly
  cxchhh): the fork the 7900 XTX one grew from, the Series S interface
  plane (Tissma95), which fixed the black menus, and the face
  network fix (pull request 927, tippythetaidum), which made faces move.
- victory-perf, carrying patches from
  ZigZagBoi1: the
  title patches for render scale, the title's own upscaler and the watchdog.
- Through the 7900 XTX fork:
  [DexNom/VIctory](https://github.com/DexNom/VIctory),
  [Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD),
  [FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY),
  [myokex/victory-amd](https://github.com/myokex/victory-amd), Geckomacabre and
  cxy0072019-sketch.

Projects we ran, tested or studied along the way, whose lessons shaped the
settings and fixes here (none of their code is in this repository unless listed
above):

- another project (no longer public): the first attempt, where the
  retail executable's boot was worked through.
- Our own builds of Marvisak/VIctory and fxceless/victory-fork, where the
  ray-walk skip, the half render scale and most of the measurements in the
  table below came from.
- [Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)
  builds with its fixes combined.
- zm0kiemedia.
- [xcl-dev/xcl](https://github.com/xcl-dev/xcl), another layer for the same
  title, read for how the title behaves there.

Full credits, with what each person contributed, are at the end of this README.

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
   ([CHANGES.md](CHANGES.md)).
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
`-Quality` also changes the relay to reduce the first defect below; the texture
wait for the second is on in every set.


| Fault | Cause | Fix |
|---|---|---|
| Stretched bodies that jump | The relay's second stage and card steps hand skinned meshes back before they are done (avatarmanz issue 13; fxceless issue 89 on an RTX 5070) | `-Quality`: `VICTORY_RELAY=1`, `VICTORY_CARD_STEPS=0` |
| Rainbow, pixelated skin | A texture refresh that does not wait for the runtime's remapping fills its upload from pages not there yet | Always: `VICTORY_TEXTURE_NO_WAIT=0` (no frame-rate cost measured) |
| Some views far too bright | Without rays the light probes keep the sky's light indoors, and the fog takes it too | Always: `VICTORY_AMBIENT_AIR=1.5` (fog at most 1.5 times the light around), `VICTORY_AMBIENT_MOST=2` (new, `ambient.rs`; was a fixed 4) |
| The picture stops until you look away | A pipeline that takes longer than the wait was waited for again in every frame it was in view | Always: each pipeline is waited for once at most (`VICTORY_PIPELINE_WAIT_ONCE`, on; `pipeline/make.rs`; the problem of fxceless issue 1181) |
| Black blobs on faces and in the air | A NaN that a shader writes is spread by blur and the temporal upscaler | Always: `VICTORY_NAN_SCRUB=1` (new, `emit/lower.rs`): colours and image stores with NaN become 0; NaN in the fog volume is cleared too. `VICTORY_NAN_SCRUB=2` (opt-in, to compare) leaves image-store data that no float operation made, so integer images are not zeroed |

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
- CPU and memory work from other forks (2026-11-28; [CHANGES.md](CHANGES.md)).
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
    yet; [CHANGES.md](CHANGES.md)): idle DirectStorage workers' buffers,
    spare list scratch past 128 MiB after 60 s (`VICTORY_SCRATCH_SPARE_S`),
    translated shader containers, oversized fetch buffers and list tables;
    pipelines share equal graphics states; a submitted list gets its next
    host list at its reset (`VICTORY_LIST_AT_RESET=0`: at once, as before).

Also in, off by default:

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
  [CHANGES.md](CHANGES.md).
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
  thread here, but about 1.1 GB more private memory, so it is off by default.
- `VICTORY_SYNC_IN_PLACE=1`, `VICTORY_SPANS_QUICK=1`, `VICTORY_SYNC_FINE=1`
  (readmet3xt-lab): the heaps' records read where they are, the spans' lock
  spared, finer jobs. Measured only on an AMD fork: compare them with `-More`.
- `VICTORY_HELPER_PRIORITY=1` (or `2`): the helpers a submission joins run above
  normal (or at highest). Unmeasured.
- `VICTORY_MEMORY_COPY_STEP=1`: `CopyMemoryToMemoryX` is deferred as a buffer
  copy. Within the noise here.
- `VICTORY_NAN_SCRUB=3`: as 1, but an infinity becomes the largest finite
  value (+-64512) instead of 0. Untested with every pipeline made.
- `VICTORY_TITLE_AFFINITY=none`: the title's own processor masks for its threads
  (`SetThreadGroupAffinity`) are not set. The log names every mask it asks for.
  No difference here (4 pairs).
- `VICTORY_HEAP_TRIM_S=<seconds>`: the process heap's free pages are given back
  that often; the log says how long each took and what it gave back.
- Diagnostics builds also log the host's capabilities once ("host
  capabilities": GPU upload heaps, enhanced barriers, hardware GPU scheduling
  and more), the busiest threads every sixth memory line
  (`VICTORY_THREAD_METER=0`: not), each kind of sampler the title asks for, and a
  warning when the pipeline library nears NVIDIA's shader-code heap.
  `VICTORY_AB` can now switch `VICTORY_REAPER` and `VICTORY_WIDE_SPIN` too.
- `VICTORY_CAPTURE_TRIGGER=<file>` (diagnostics builds): the next frame is
  captured when that file appears, as with F9; `VICTORY_CAPTURE_POWERS_UNTIL=<n>`
  leaves out the powers of two above frame n. `scripts\autotest.ps1` uses both.

---

A fork of [avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX),
itself a fork of [VIctory](https://github.com/Marvisak/VIctory), a compatibility
layer that runs an Xbox Series title natively on Windows from files the user
supplies. That fork is tuned for an AMD RX 7900 XTX. This one makes it **draw
everything on NVIDIA cards and run fastest there**, using the Series S profile.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's developer
or publisher.

## Where it stands (2026-11-25)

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

## Requirements

- Windows 11 x64 or Windows 10 22H2 x64 (build 19045) for the Windows 10 setup below. Run `winver` to check the version.
- An x64 CPU with AVX2 and a Direct3D 12 GPU with Shader Model 6.6 and mesh shader support. Use a current driver that supports your GPU and Windows version.
- Rust via rustup, the MSVC C++ build tools, and a Windows SDK. Cargo selects the Rust version pinned by the repository.
- Your own title files in a folder outside the clone. Keep local configuration, game files, generated shader caches, and saves out of Git.

## How to run it

Set your paths in the local `victory.toml` before launching.

```powershell
git clone https://github.com/rorodev6/victory-nvidia-megafork.git
Set-Location victory-nvidia-megafork
Copy-Item .\victory.example.toml .\victory.toml
```

On Windows 10, follow the [SDK setup](#windows-10-setup) first. From the root of the clone:

```powershell
cargo build --locked --profile diag -p victory --features diagnostics
.\scripts\play-nvidia.ps1 -Exe 'D:\Games\Example\game.exe' -Quality -Resolution 720 -NoSmoothMotion
```

| Preset or switch | What it changes |
| --- | --- |
| `-Quality` | Keeps texture synchronization and uses conservative relay settings. Start here if faces or geometry look wrong. |
| Default | Series S at 1080p (drawn 1,079 lines high and upscaled by the title's own upscaler; see [Picking a resolution](#picking-a-resolution)). Faster submission settings can introduce visual glitches. |
| `-SeriesX` | Raises the output to 4K and defaults to 1080p internal rendering. The upstream tests reported lower frame rates. |
| `-NoSmoothMotion` | Launches `victory.exe` directly. Use it to measure rendered FPS or to isolate driver frame generation. |
| `-Adapter` | Selects a GPU by name or index; the runtime log then names the card. Without it the runtime uses Windows' default card and does not name it, so pass it on a PC with two GPUs (an integrated one included). |

Each launch starts from the launcher's own settings: other `VICTORY_*` settings left in the window are cleared (the four path settings stay), and `RUST_LOG` is left out of the run and put back afterwards. Pass anything else with `-More`, for example `-More @{VICTORY_LOG='debug'}` for more log output. Numbers given to `-More` are written as the runtime reads them on any system language.

By default the launcher copies the build to `victory_sm.exe` beside the original. NVIDIA Smooth Motion uses a profile for this executable on supported GPU, driver, and OS combinations. It generates display frames between rendered frames. Record those separately from rendered FPS. Both executables use the same adjacent `D3D12` folder.

## Windows 10 setup

Windows 10's built-in Direct3D 12 runtime can stop at Shader Model 6.5. Victory needs Shader Model 6.6 to use direct descriptor heap indexing. The Windows 10 build uses Microsoft's app-local [D3D12 Agility SDK](https://devblogs.microsoft.com/directx/gettingstarted-dx12agility/).

From the repository root, install the SDK before building the executable:

```powershell
cargo xtask agility
cargo build --locked --profile diag -p victory --features diagnostics
.\target\diag\victory.exe config
```

`cargo xtask agility` downloads `Microsoft.Direct3D.D3D12` 1.620.2 from NuGet, checks its SHA-512, and extracts the x64 DLLs into `target\diag\D3D12\` and the corresponding `debug` and `release` folders. It requires an internet connection on the first run. The DLLs stay in the build directory. No administrator access is needed.

Check that `victory.exe config` reports `app-local SDK 620` and shows the path to `D3D12Core.dll`. If you move the executable, move its `D3D12` folder with it. An existing executable needs a rebuild after installing the SDK. On Windows 11 the SDK step is optional. If the DLL disappears from a build directory, rebuild before starting the executable from that directory again.

The Agility SDK build path has been checked on Windows 11. In-game validation on Windows 10 is pending. The Agility SDK still requires GPU and driver support for the features above.

The implementation comes from [rorodev6/victory](https://github.com/rorodev6/victory/commit/bdd68c2), based on [domints' Agility SDK change](https://github.com/fxceless/victory-fork/pull/402).

## Tuning the NVIDIA build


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
  takes precedence.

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
[docs/README-fxceless.md](docs/README-fxceless.md). Every `VICTORY_...` switch is
described in a comment where it is read.

### Testing without anyone at the keyboard

`scripts\autotest.ps1` starts the title, gets it to the world and measures it, with
no one pressing anything:

```powershell
.\scripts\autotest.ps1 -Exe 'D:\Games\Example\game.exe' -Quality -Captures
```

It copies your saves to a new folder outside the clone and runs on the copy, so your
own saves are never written (the title autosaves). Enter, the A button, is pressed
every 3 seconds until the world is shown (`-WorldSeconds`, 10 by default), then no
more keys. It then waits until no host pipeline is left to make: a build that is
still filling its pipeline library runs its compiler threads beside the game, which
made a new build look slower and use more CPU than it does. A run that has not got
there after `-ReadyTimeout` seconds (300) is measured anyway and reported as
"warming". It measures for `-Seconds` (60), ends the title and writes to the output
folder:
- `summary.txt`: how long the host device took, the time to the world and to ready;
  median and lowest-5% fps, median and p95 ms per frame; preparing and GPU time; CPU
  time a frame on all threads and the cores that keeps busy; private memory at the
  start and end and its growth per minute; pipelines still queued; errors, crashes,
  panics, device losses and DirectStorage failures;
- `summary.json`: the same numbers for scripts;
- `warnings.txt`: each kind of warning and error the log has, with its count.

The exit code is 0 for a run that reached the world and lasted, and 1 otherwise.
`-Captures` saves the frames shown as PNG files, interface included (powers of two
and every 150th). The intro video is skipped (`VICTORY_SKIP_BINK=1`, about 15 s;
`-WatchIntro` plays it). The title's pipelines are written down (`VICTORY_PIPELINE_BOOK=1`; `-NoBook` turns that off), so
that `play-nvidia.ps1 -Warm` (`victory warm --used` with the launcher's settings) can
make them ahead of the first run of a new build.

To compare two builds, `scripts\ab.ps1` runs both through `autotest.ps1`:

```powershell
.\scripts\ab.ps1 -Exe 'D:\Games\Example\game.exe' -Old origin/main -New .
```

`-Old` and `-New` are commits, or `.` for this clone as it is built now.
`-OldMore` and `-NewMore` add settings to one side, so one build can be compared
under two settings (`-Old . -New . -NewMore @{VICTORY_ALLOCATOR='mimalloc'}`). A commit gets
a worktree and a diagnostics build under `%LOCALAPPDATA%\victory\ab`, made once and
kept, and each build gets its own copy of your cache, so a build that changes the
shaders does not overwrite yours. Each build is warmed up first, then the runs
alternate (old new, new old, ...) for `-MinPairs` to `-MaxPairs` pairs (2 to 5): it
stops as soon as the 95% interval of the paired fps difference leaves 0 out. The
report (`report.md` in the run folder) has the verdict, each measure's paired
difference, every run, the kinds of warnings only one build logs, and the captured
frames of both builds at the same time after the first world frame, with how far
apart they are.

It needs a save that has been through the first start. A new save stops at the
title's legal terms, which you accept yourself; the script never clicks through
them. The player stands where the save left them: it does not walk a route.

`scripts\watch-run.ps1` watches such runs and prints a line only when one looks
stuck: the title runs but its log stops growing (STALL), the same while it keeps a
core busy (SPIN), nothing has run or changed for 15 minutes (QUIET, a step of
`ab.ps1` that does not end), or the title ended before its summary was written
(GONE); plus a heartbeat every 10 minutes. It only reads.

The parts can be used on their own in a diagnostics build:
- `VICTORY_KEYS` presses keys at set times.
- `VICTORY_KEYS_UNTIL_WORLD=<seconds>` stops those keys once every frame has run 500
  draws or more for that long, and logs "the world is shown".
- `VICTORY_CAPTURE` saves the frames as shown.

## Troubleshooting and benchmark reports

| Symptom | What to check |
| --- | --- |
| Shader Model 6.5 or `D3D12_ERROR_INVALID_REDIST` | Run the SDK setup and check `victory.exe config`. Keep the `D3D12` folder next to both executables and verify Shader Model 6.6 support in your driver. |
| White 3D scene with visible HUD or minimap | Both launchers default to `VICTORY_THIN=0` following [NVIDIA whiteout reports](https://github.com/avatarmanz/VIctory-7900XTX/issues/112). Use the diagnostics build and `play-nvidia.ps1`. If the problem persists, include the GPU, driver, exact launch command and where the view turns white. |
| Black loading screens or missing faces | Start with `-Quality -Resolution 720 -NoSmoothMotion` on Series S. Record where the issue begins and whether it repeats with a warm cache. |
| Minutes before anything shows, the log stopping after "host device on the card" | Making the host device can take minutes when NVIDIA's shader cache (`%LOCALAPPDATA%\NVIDIA\DXCache`) is very large: here 37 GB, with a 16 GB index for `target\diag\victory.exe`, took 4 s to 2.5 min, worst late in a series of launches. Moving that folder's files elsewhere (with the title and other 3D programs closed) brought it to under 1 s. The first launches after that make their shaders again. |
| Brief stalls on entering a new scene | Pipeline creation can delay a draw on first use. Compare a second run with the same settings, driver, and cache. |
| Falling FPS, high VRAM, or `0x8007000E` | Check the adapter, dedicated and shared GPU memory, and the RAM guidance [above](#picking-a-resolution). Compare the same scene at a lower internal resolution. |

Use `.\target\diag\victory.exe config` to see the resolved file paths. Cache and saves use separate directories (by default `%LOCALAPPDATA%\victory\cache` and `%LOCALAPPDATA%\victory\data`). Set `VICTORY_CACHE_DIR` and `VICTORY_DATA_DIR` to paths outside the clone to give each build its own cache and saves.

For a reproducible report, include the Windows build, CPU, GPU, driver, RAM, commit, profile, internal and output resolution, and cache state. Capture the same close-up and city route in each build. Count rendering defects, peak VRAM, median and p95 frame times, and any device loss. Measure with `-NoSmoothMotion` first. See the [NVIDIA testing guide](NVIDIA-TESTING.md).


## What is different here

This fork's own changes are listed at the top of this README; smaller fixes,
one commit each with testing notes for other forks, are in
[CHANGES.md](CHANGES.md). Everything the
7900 XTX fork added is kept: translation of list calls on threads
of ours, submissions prepared and joined on a thread of ours, the write relay,
fills done on the card, textures on their own copy queue, texture read-back
(boats float), and frame record and replay. Its
[docs/findings.md](docs/findings.md) has the reasons and the measurements.

## Credits

This is a tree of other people's work with more on top. The history is kept, and
commits taken from elsewhere name the commit and its author.

- **[trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA)**: the NVIDIA base, launch scripts, and RTX 5070 benchmarks.
- **[avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)**:
  the fork this one started from, and everything in it.
- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**: the fork
  the 7900 XTX one started from, the people whose pull requests it carries (Tissma95) for the Series S interface plane, 927
  (tippythetaidum) for the face network and 1216 (GamingRipperDoc) for the
  marked constant buffer slots.
- **[DexNom/VIctory](https://github.com/DexNom/VIctory)**: ray tracing fixes,
  cube gradients, sparse textures.
- **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**:
  the ambient light idea, pipeline workers, and work by romainhedouin.
- **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**.
- **[myokex/victory-amd](https://github.com/myokex/victory-amd)**: the guard over
  every view of a page (with Spexivus, joroyt and tightfall), and Joshua Odom's
  reads into title memory.
- **Geckomacabre** and **cxy0072019-sketch**: the texture read-back.
- **[XCL](https://github.com/xcl-dev/xcl)** (GPL-2.0-only) was read for how the same
  title behaves under another layer; no code of it is here.
- **[Filip722](https://github.com/Filip722)**: [pipeline job recovery](https://github.com/fxceless/victory-fork/pull/1353) adapted from fxceless.
- **[domints](https://github.com/domints)** and **[rorodev6](https://github.com/rorodev6)**: the upstream Agility SDK change and the public Victory port used here.
- This fork's changes were made with [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE); the one file that is not
covered is named in [docs/asset-policy.md](docs/asset-policy.md).
