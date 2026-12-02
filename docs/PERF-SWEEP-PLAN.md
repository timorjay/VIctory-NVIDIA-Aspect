# Performance sweep: the plan and its progress

This is the working plan for taking the scored list "VINA performance research: the scored list" (2026-11-29, a
Claude Docs page shared by the user). It holds:
- why the plan's order differs from the list's own;
- how each change is measured, fast;
- the batches, each item with its status.

**Keep the status column current** as items land, are measured or are dropped, so the plan survives across
sessions. Item numbers (#n, Pn, Rn) are the list's.

PC: RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044. Baseline: Series S at 1080p, warm cache, from a copy of the same
save ([testing.md](testing.md)).

## 1. Why this order, not the list's

- **The frame is set by the title's five command-list recording threads, not by the submitting thread.**
  - A delay on the submitting thread (`VICTORY_PAD_US`) reaches the frame at about 5 %: +4.0 ms of preparing gave
    +0.21 ms of frame.
  - A delay in the recording threads' list closes (`VICTORY_PAD_CLOSE_US`) reaches it 1:1.
  - In a profile of those threads, about 62 % of their time is our gpu layer: `State::bind` 49 %, `State::tables`
    42 %, `make_listed` 20 %, `readable` 9 %, `keep_ref` 6 %, `shadow::lookup` 5 %.

  The list ranks by upstream's evidence, measured where the submitting thread was the wall. Its step 2 (#2-#6, #10,
  #15, #20) therefore goes behind a fresh profile here, and items that act on the recording threads go first.
- **The best gains measured on this PC are not in the list.** CPU-WORK-2's `VICTORY_REFRESH_MEMO` and
  `VICTORY_TABLE_COPY_ONE` measured about -2.6 ms of frame each (in-run A/B, three switches per run; see
  [CPU-WORK-2-STATUS.md](CPU-WORK-2-STATUS.md)).
- **Some items are done here already, or overlap work in hand:**
  - #91: the launcher sets `VICTORY_INDIRECT_BATCH=2`.
  - #12 overlaps `VICTORY_SWEEP_BESIDE` (CPU-WORK-2).
  - #9 and #18 overlap the `VICTORY_MAP_*` switches (CPU-WORK-2).
  - #2 and #55 overlap `REFRESH_MEMO` and `REFRESH_STAMPS`.
  - #23 overlaps the reaper and `VICTORY_LIST_HOLDS`.
  - #26 and #45 overlap the allocator trim and `VICTORY_DEFERRED_POOL`.
  - P1 relies on `POOL_FULLEST`, which measured +287 MB at start in RAM-WORK.
- **Picture correctness goes alongside speed, not after it.** P2 fixes shader maths that gives wrong results.

## 2. Rules of the sweep

- **One commit per change, each behind a switch.** Diagnostics-gated counters only; nothing per draw that is not asked
  for (the lesson of `VICTORY_LISTED_AGAIN`: a diagnostic set on the recording threads cost 0.5 fps).
- **A switch becomes a default** only with:
  - a frame or memory gain measured here;
  - a picture checked from captures;
  - no new warning kind.
- **Credit the source in the code and the commit.** Licences are checked before code is taken (batch 1, step 1).
  Research stays read-only: other repositories' code is read, never built or run.
- **Picture trades stay out** (the list's "Do not take").
- **CHANGES.md:** one docs commit per batch.

## 3. How to measure fast

The time budget is the PC's. Each measurement is the cheapest one that can decide the item:

| Kind of change | Measurement | Time |
|---|---|---|
| A switch `VICTORY_AB` can flip (read through `asked!`/`toggled!`) | One in-run A/B, **two switches a run** (three left too few phases per combination), 600 s, fitted against draws a frame (`abfit.py`) | 11 min |
| Read once at start, memory or VRAM is the claim | **One 300 s run each side**, compared by the memory lines, which are exact within a run | 8 min a side |
| Read once at start, fps is the claim | `ab.ps1`, 3 pairs of 300 s, PC otherwise idle; 4 pairs if inconclusive | 40-50 min |
| Correctness or picture fix | Its unit test (where the host can run it) and captures of the scene it targets; fps only if it touches a hot path | 8 min |
| Shader translation change | One cold run each side (`autotest.ps1 -FreshCache`), then warm; judge fps only warm | 2 x 12 min |

Rules that save time:
- **Write switches A/B-able from the start** (`asked!`), so they need in-run A/Bs, not launches.
- **Port the next item while a run measures the last.** Build only between runs, since a build disturbs a measurement.
- **Gather several new switches (all off) into one build,** then measure them two per run.
- **Read upstream PRs in parallel** (subagents, read-only): where the change lands in this tree, what it depends on.
- **Skip measurement** for items that do nothing in this configuration (ray tracing off, a 31 GB PC). Port them only
  if cheap, and mark them "for others".
- **Profile only at checkpoints** (after each batch): `VICTORY_PROFILE` 60 s windows, `profdiff.py`.

## 4. The batches

Status: `todo`, `porting`, `measuring`, `default`, `kept off`, `dropped`, `n/a`.

### Batch 1: the measured wins, quick settings, the top small ports

| Item | What | Measure | Status |
|---|---|---|---|
| licences | Verify: the list's claim that XCL went GPL-2 to GPL-3 on 27 Nov (06f90c1); XSEmu's core, forked from XCL; the GPL-3 licences of ReVIctory, cxchhh, nightmarecatt and upstream | Read their LICENSE files and that commit | **done**: all eight GPL-3.0 (this tree too); XCL 06f90c1 (2026-11-27) is "relicense XCL to GPL-3.0-or-later", so XCL code from then on may be taken with credit |
| CPU-WORK-2 | Bring the branch into `main` (a fast-forward from `be95ffd`; already merged with `main` and pushed) | Gated by the next row | **merged** (`d530c6e`) |
| RAM-WORK | Bring it in with `VICTORY_POOL_FULLEST` off by default (+287 MB measured) | Gated by the next row | **merged** (`876693e`), `POOL_FULLEST` off by default |
| defaults | `main` with both against `be95ffd`: the merge's defaults must not cost fps | `ab.ps1`, 4 pairs | **done**: -0.3 fps (-1.7 to 1.1), 3 of 4 pairs within 0.6 fps, private memory -25 MB (-309 to 260), no new warning |
| `WC_NO_BACK` | **Lime-green far vehicles and boats.** cxchhh leaves `VICTORY_WC_NO_BACK` off: with it on, far vehicles' and boats' paint, read through the title's tint records, came out flat lime green (its run lk10), gone with it off at equal frame time. It is on by default here since the CPU-WORK merge, and this tree's test scene shows no far traffic. The list's P13 (lime cars) may be this | Captures of a street or harbour with it on and off; `VICTORY_WC_READS=1`. If confirmed: off by default, or `WC_BACK_ON_READ` | todo |
| CW2 `REFRESH_MEMO` | Recording threads: the deferred lock skipped for a refreshed range | In-run A/B with `TABLE_COPY_ONE` | **kept off**: -2.62 +- 0.50 (600 s, with `DYN_BLOCKS`), -0.01 +- 1.36 (600 s), +1.00 +- 1.03 (900 s): no consistent gain once `TABLE_COPY_ONE` is on |
| CW2 `TABLE_COPY_ONE` | A fresh table's descriptor copies in one call | (same run) | **default** (`e28ff43`): -2.61 +- 0.53 and -1.79 +- 1.22 ms; main's own version -1.21 and -0.68 |
| #14 | `VICTORY_TEXTURE_HASH_EVERY` 8 -> 64 | In-run A/B (it flips 8/64) | **dropped**: 64 measured +0.86 +- 0.70 ms of frame and +38 +- 18 ms of CPU a frame (600 s); no gain here |
| #1 | The shader's constant table starts after its instructions (upstream #1880; #550's switch). The `.min()` in `code_dword` is confirmed in this tree. #550 also reports the card at 76-224 ms a frame with it on the Series X profile (RTX 3080 Ti), 18-19 without; Series S fast either way | Cold and warm runs each side; VRAM peak, fps warm, captures | **kept off** (`c730a21`, `VICTORY_CODE_TABLE_AFTER=1`): -0.9 fps (-2.8 to 1.1, 2 pairs), the card's memory 8.8-9.2 GB against 8.35 |
| P2 | Translator fixes: `v_mad`/`v_mac` signed-zero add, LDS out-of-bounds reads give 0 and writes are dropped, empty or NaN BVH boxes miss (cxchhh) | Unit tests; captures | **done**, unconditional (correctness): `5a79e11` multiply, `41776b7` LDS, `e3112ab` BVH boxes; their tests pass (271 translator tests, +2) |
| #43 | Ray-tracing resolve programs not compiled without the builder (`RT_RESOLVE=0`) | Cold run: compiles counted; captures | **deferred**: in cxchhh it leaves the pipelines out and drops their dispatches ("distant coloured specks may show"), through a leave-out mechanism this tree does not have and the list puts under picture trades; its gain is card time, and the frame here is CPU-bound |
| #44 | The heap buffer-view pass does not mark slots it read as written (`HEAP_LOOK_QUIET`) | In-run A/B | ported (`f1f39cc`), `VICTORY_HEAP_LOOK_QUIET` (upstream efc721780); -1.69 +- 0.94 ms, CPU -27 (600 s); -0.42 +- 1.00, CPU -11 (900 s): leans faster (about -1.1 +- 0.7), not clear; off, in the batch's final combined check |
| #25 | Decoration bakes upload only the slots they sample (ReVIctory `BAKE_PICKS`, f641546686) | In-run A/B; stall count | **deferred to a driving route**: its gain is while driving (396 stalls of 10-150 ms in 375 s there); this tree's test save bakes 8 times a run, so nothing here can show it |
| checkpoint | Profile the recording and submitting threads; `PAD_US` and `PAD_CLOSE_US` again: which chain sets the frame now | 2 runs | **done** (delays): `PAD_CLOSE_US` -0.45 +- 1.35 ms of frame (1:1 before); `PAD_US` +3.72 ms preparing -> +0.99 +- 1.14 ms of frame, about 27 % (5 % before). No one chain sets the frame; batch 3's submitting-thread gate (30 %) is about met. Profile: at the start of batch 2 |

### Batch 2: memory, the picture set, the recording threads' next costs

| Item | What | Measure | Status |
|---|---|---|---|
| #26 | Command memory from a pool, one allocator per submission in flight (ReVIctory `PRELUDE_POOL`); its claim is -2.1 GB of 4.3 GB of command memory. First read how much command memory this tree holds after the allocator trim | Memory lines, one run each side | todo: here 1,018 host lists alive and 888 preludes in a 300 s run, 7,057 allocators already made again by the trim |
| #28 | Indirect batch scratch buffers to a pool (#1441); this tree uses `INDIRECT_BATCH` | Memory lines over a long run | ported (`VICTORY_BATCH_SPARES`, off): no frame effect (+0.22 +- 0.93); its gain is VRAM growth over long runs, not seen in 900 s |
| #19 | `VICTORY_CARD_BUFFERS_MIN_MB=1` (setting) and #641's `_MIN_KB` | One run each side | **n/a**: the launcher already sets `VICTORY_CARD_BUFFERS_MIN_KB=64`, lower than either |
| P1 | The card full: a small level, not a neutral or old texture; grows back. Taken as one set (cxchhh, without `POOL_FULLEST` unless it is measured) | Captures indoors (black models, faces); VRAM | todo |
| P8 | Frame generation re-armed after menus; DLSS past the budget not a failure | Manual check with frame generation on | **n/a**: this tree has no Streamline (DLSS frame generation); frame generation here is the driver's Smooth Motion |
| P3, P4 | Violet and magenta probe values dropped; hue check | Captures in the scenes named, by eye | ported (`dccd32f`), on as in their sources (`VICTORY_AMBIENT_HUE=0` turns the hue check off); eye check pending |
| P6, P7, P10-P12 | Tail mip tiling; rechecks of rewritten and part-mapped textures; exact buffer copies a slot binds; the placed-view rule | Captures | P6 ported (`VICTORY_XG_TAIL_SURFACE`, on as in its sources); with it from cxchhh: idle textures let go no longer re-sorted by every look (foxhound #12), the staging table not held while a staging is made; P7, P10-P12 todo |
| recording threads | Whatever the batch 1 checkpoint names in `bind`/`tables`/`readable`, from this tree's own profile | In-run A/B | profiled: `tables` 42 % (listed views 18 %, new views 9.4 % of it, mostly the driver; `readable` 10 %; `shadow::lookup` 6.5 %). The switches aimed there measured nothing or worse in batch 1; no new target |
| #52, #36 | TextureQueue writes batched across descriptor copy paths; dense TextureQueue (only if the profile shows the queue) | In-run A/B | todo |
| checkpoint | Profile; a 4-pair `ab.ps1` of batch 2's defaults against batch 1's | 1 h | todo |

### Batch 3: the submitting thread, streaming, GPU time (gated by the checkpoints)

Take these only where a checkpoint shows their thread or the card limits the frame.

| Item | What | Gate | Status |
|---|---|---|---|
| #29 then #3 | Lock-free page results (#1400), then a 64-stripe shadow merge lock (#1561) | `PAD_US` passes through ≥ 30 % | **deferred**: `merge_under_writes` barely shows in the profile (7 samples parked); #1400's gain upstream was the relay thread |
| #2 | #1442 with #2175's wiring, if `REFRESH_MEMO` leaves the cost | Same | **deferred**: large, memory-ordering risk; the tree has `NOTHING_NEW_BATCH`, `REFRESH_STAMPS`, `REFRESH_MEMO` for the same cost; #2175 fixes upstream's merge only |
| #4, #5 + #10, #6 | AVX2 compare; CARD_WORK split + GPU-write dedup; safe copy and planning | Same | #4 parts 1-2 ported (`VICTORY_SHADOW_FUSED_UPDATE`, `VICTORY_STALE_LINEAR`); #10's rest (`VICTORY_CARD_DIRTY_SHARED`) **default** (`2f25eda`); #6's AVX2 safe copy and one-lock recycle (`VICTORY_SAFE_COPY_AVX2`, `VICTORY_RECYCLE_ONE_LOCK`) kept off; #4's two kept off. #5 (#1322) deferred: its gain upstream was on the relay thread, median fps flat |
| #15, #20 | Parts of #1449 and #1925, each behind its own switch | Same | **deferred**: the review found most of #1925 here already (reaper, sorted ahead); `GUARDS_SHARD` is large and risky; #1449's `JOURNAL_TREE` a candidate once the write watch shows in a profile |
| #9, #18 | Page-mapping copier beside the title; 2 MiB sections. First compare with CPU-WORK-2's `MAP_*` | Streaming stalls on camera turns | **n/a in this scene**: 8.5 mapping calls a frame, 2.2 ms on the title's threads; CPU-WORK-2's `MAP_*` measured nothing (`MAP_SAME_SKIP` skips nothing here). Needs a streaming route |
| #50, #56 | Blocks made ahead; decompress workers at low priority | Camera-turn hitches | **n/a in this scene** (no camera turns in the test save) |
| #71 | DirectStorage wake one worker, oldest batch first | CPU of DirectStorage workers | **deferred**: CPU-WORK-2's `DSTORAGE_BATCH` measured -1.43 then +1.34; little streaming here |
| #47, #48, #37 | Clamp scan, barrier fold, narrow barriers | The card busy ≥ 90 % | **n/a here**: the card idles about 11 ms a frame behind the submitting thread |
| #16 | Present queue, against this tree's asynchronous present | `Present` waits in the profile | **n/a here**: present is 1.2 % of the submitting thread |
| #7, #8 | Small textures at 4 KiB (#1491 + #1543 + #1264 together); streamed-out copies first | VRAM pressure here | **n/a here**: the scene peaks at 8.6 of 11.2 GB |

### Batch 4: opt-in features and decisions for the user

| Item | What | Why it waits | Status |
|---|---|---|---|
| R1-R4 | The ray-tracing structure builder on NVIDIA (nightmarecatt) | About 10 fps outdoors: an opt-in quality mode, not a default | **in, opt-in** (`47a28c3`): inert without `VICTORY_BVH_BUILDER=1`. The builder runs here only with `VICTORY_FIRSTLANE_OWN=1` too (without it 3 of its 53 programs do not translate: a first-lane read where not every lane runs); then 19.0 fps against about 21.4, no crash, captures right. One crash in the first, cold, builder-on run (before the world, a write to 0 in the title; the builder was not running yet) did not come back in five runs |
| #24, #72 | Title patches (submission merge; streaming ring and caps) | They rewrite the title's code in memory at fixed offsets of build 1.0.2.1: confirm the build, decide on a patch framework | **Decided 2026-11-30: to try** (the user has build 1.0.2.1); kept if they measure a gain. Source: ReTerryDavis/ReVIctory at `ed2a9f1` (`crates/victory-loader`, `submit_merge.rs`, `stream_limits.rs`; `docs/title-patch-candidates.md`) |
| #75 | Fat LTO, one codegen unit | Build time; measure once | **not taken**: pairs 1-3 -0.1, +1.0, -0.5 fps (pair 4 disturbed by builds); no gain for much longer builds. Branch and its caches deleted |
| P5 | Reflection stand-in without rays | A stand-in: by eye, with the user | decision |
| P13 | Empty vehicle palettes fall back to palette 0 | Only if lime cars show here | n/a until seen |

### Batch 5: the lower-scored items (54-99), measured together

The user asked for these to be tried together, so that small gains add up to one that a run can measure. Each item
that applies has its own switch and also follows the umbrella `VICTORY_SWEEP_LOW` (`fe7e389`). One in-run A/B of the
umbrella measures them all with the precision of one switch; where it wins, the items are split out.

A read-only triage of all 46 against this tree (evidence with file:line in the session's scratchpad,
`up-prs/items-54-99.txt`):

| Verdict | Items |
|---|---|
| Already here | 55 (`NOTHING_NEW_BATCH`, `REFRESH_STAMPS`, sorted ahead), 63 (`SAFE_COPY_AVX2`), 75 (fat LTO, measuring), 77 (`SEND_DMA`), 80's #125 (`WIDE_WAIT_SPIN`, `WIDE_SPIN`), 81 (`RETIRE_SHARDS`, `keep_ref`'s same-object return), 89 (`HEAVY_CARD_RUNS`), 91 (launcher) |
| Do not apply here | 54, 90 (card time; the card idles about 11.7 ms a frame); 56, 58 (no camera turns, not hybrid, 8 GB policy); 57, 92, 94, 95 (designs); 59 (under 200 `mapped()` waits a run); 60 (preludes not in the profile); 62's #1909 (no linear-plane path); 64 (native bridge, little streaming); 65 (no Reflex); 66, 67, 69, 83, 85, 87, 97 (VRAM only; the card is never full); 68 (builder fixes; builder off by default); 70's #1802 (`settle_now` has no caller); 71, 72 (deferred: little streaming; title patches a decision); 73, 96, 98, 99 (load or warm-up only); 78 (RAM only); 79 (0.0 ms here; picture risk); 80's #127 (1.1 ms overlap; `ASK_EARLY` exists); 82 (VRAM admission); 84 (needs `JOIN_PARTS`, off); 86 (little streaming); 93 (0.01 ms a frame) |
| Port | 62 (#1908 `OPEN_DONE`: 126.9 waits a frame, 3.46 ms on the title's threads, spinning on `writable()`), 88 (#653 `KEEP_GUARD_LOCK`: the guards' lock 175 spins, 4.75 ms a frame), 70 (#1786 `FORWARD_PLACED`: 3.7 ms a frame of the submitting thread waiting for flights over fills), 61 (#1848 `CBV_ONCE`), 74 (#941 `FILE_BUFFERED`, load time), 76 (#499: `VICTORY_LAND_THREADS`, `VICTORY_UNDER_THREADS` as settings) |

| Item | Status |
|---|---|
| 62, 88 | merged (`47539b5`): `VICTORY_OPEN_DONE`, `VICTORY_KEEP_GUARD_LOCK`, off, in the umbrella. The watch tests failed 2 of 30 parallel runs on that branch (0 of 120 on its base), in older tests: address-reuse and timing races, open |
| 70, 61 | merged (`868097d`): `VICTORY_FORWARD_PLACED`, `VICTORY_CBV_ONCE`, off, in the umbrella, with frame-line counters |
| 74, 76 | 74 merged (`d62c537`): `VICTORY_FILE_BUFFERED`, off, read at the first open. 76: `VICTORY_LAND_THREADS=6`, `VICTORY_UNDER_THREADS=8` (#499's values for 16 logical processors; defaults 4 and 6). Both to a launch A/B |
| Picture: P1, P7, P9-P12 | merged (`c91dcfa`): P1 (`SMALL_WHEN_FULL`, `SHRINK_UNREAD`, on; act only past the card's line) and P12 (`STALE_FOOTPRINT`, on); P7 (`RECHECK_HOT`), P10 (`RECHECK_PARTLY`), P11 (`BOUND_BUFFER_REFRESH`), P9 (`SHOW_MAPPED`) off |
| Umbrella A/B | two 900 s runs: frame **+6.13 +- 1.37** and **+6.46 +- 1.47** ms (preparing -1.89 +- 0.73 and -4.57 +- 0.58): the bundle slows the frame while shortening the submitting thread. Split into its four switches next |

### Not planned

These are out:
- the list's "Do not take" sections;
- items for hardware this PC is not: 8 and 16 GB cards and small RAM (#13, #17, #42, #58), hybrid Intel CPUs (#21);
- #11, unless ray tracing is on;
- #27 and #65 (Reflex), unless the launcher's profile uses Reflex.

Port any of these only when cheap, with no measurement here, and say so.

## 6. Part 2: "VINA performance research: part 2" (2026-11-29)

The user's second scored list (Broadside-RT, RAZDA4A XEN, TaynanGT, ViceTux, upstream picture fixes, a design note),
taken the same way: picture fixes applied, lower-scored items batched under `VICTORY_SWEEP_LOW`. A read-only triage
against `main` at `bb33b71` (evidence in the session's scratchpad, `doc2-src/triage.txt`):

| Verdict | Items |
|---|---|
| Already here | #3 (`PLACED_SNAPSHOT`, `PLACED_ORDER` exist), #7 (`MAP_SAME_SKIP`, `MAP_BATCH`: nothing to act on here), #8 (`SAMPLER_ORDER`, probably), #16 in part (`FORWARD_PLACED`), #30 (`FILE_BUFFERED`), P19 (`STALE_FOOTPRINT`) |
| Settings to A/B | #2 `CARD_STEPS=1` (launcher: 2), #3 `PLACED_SNAPSHOT=1` with `PLACED_ORDER` (only the snapshot alone was measured, +0.73), P13 `RELOOK_MS` (20,000; only if grey textures stay), P20 `TEXTURE_AWAY_MS` (3,000; only if faces vanish) |
| Do not apply here | #1 (no upload pool here), #4, #13, #18, #20, #21 (memory by address serves only the builder), #9 (declined before), #12, #23 (designs), #14 (acts at 20 GiB or less), #15, #25 (no GPU upload heaps on Windows 10 19044), #24 (warm cache), #26, #27, #35 (little streaming), #31 (card time), #34 (Wine), P12 (the title falls back to method 0x1f0, which exists here), P21 (no target aliasing), 6f179dd1 of P16 (no NaN guard on typed stores) |
| Decisions for the user | **Decided 2026-11-30:** P8 (a per-pixel miss stand-in: new work) **to build**: the floor grain shows indoors in the test scene. P11 (DLSS Ray Reconstruction) **dropped for now**: ghosting and smearing would cost picture; keep in mind. P18 (HDR10 output) **skipped**: no HDR display. R1 (Broadside's native ray tracing) **to compare** with the nightmarecatt builder already in, on frame time and picture; dropped if the picture is the same and it is slower |
| Large, later | #10 (content-keyed tables, aims at `State::tables`, 42 % of the recording threads), #11, P4 (pipelines from pieces), P22, #16's card-step redirect |

Port groups (no shared files between groups):

| Group | Items | Status |
|---|---|---|
| A: reflections, the ambient stand-in | P1, P2, P17 (upstream 2db59d48, 9f6fb779, 88e34a4c, a45bea7d, main's `State::ambient`), P9 (ViceTux 4e724959, TaynanGT settle), then #22 (RAZDA4A 6d62e1f5, `DIRECT_MEMO`) | **merged** (`fa07285`): `VICTORY_AMBIENT_SPECULAR` set to 1 by the launcher, `_ALPHA` on, `_BOUND` off; `VICTORY_AMBIENT_FLOOR` 0.1 (`f164b44`: the source launcher's value, not the research's 0.35), `VICTORY_AMBIENT_SETTLE=4000,0`; `VICTORY_DIRECT_MEMO` **on by default** (`003098b`, after the umbrella's split) |
| B: textures and views | P5 (RAZDA4A 75333d7b, its ahead-queue part only), P6 (b622a74f), P14 (25476f32, tiles part), P15 (TaynanGT), #17 (RAZDA4A 5e19c4a3) | **merged** (`806e505`): `AHEAD_REQUEUE`, `TILED_CLAMP_KEPT`, `SRGB_CAST`, `PLACED_CANONICAL` on; formats 189 and 190 laid out, 191 not (its size cannot be justified) |
| C: translator | P16 (TaynanGT), P10, P3 (upstream 64d4931b, shader part), #5 optional | **merged** (`0a69d91`): v_fmac modifiers and wave64 bpermute (no switch), `WATER_TILE_SLOTS` and `LDS_LOOP_ATOMICS` on, in the cache key; #5 not taken (warm-up only) |
| D: HLE, guards, builder | P7 (RAZDA4A 06c48b53), #32 (77d7fd44), R3 (Broadside `PLACE_TAKEN`: a real bug here, `hold` inserts `taken: 0`), R2 (`MEMORY_LAND_SENT`) | **merged** (`62d3745`): `PLACE_TAKEN` on (builder only), `MEMORY_LAND_SENT` off, P7's page-number reuse (past the limit only), `DSTORAGE_STAGING_ALL` on; `WRITTEN_UNGUARDED`, `UNDER_PARTS`, `XMA_VOICE_BITS` off, in the umbrella |
| Small, low | #19 (`UNDER_PARTS`), #28 (XMA table), #29 (DirectStorage cap), #33 (micro-tile offsets): with the groups where their files fall, under the umbrella | #19, #28 in group D; #29 on; #33 does not apply (no micro-tile path here) |

## 7. The codebase analysis (2026-11-30)

A profile of the build after both lists (60 s, Series S 1080p, warm cache; `VICTORY_PROFILE`), then each idea checked
against the title before any port:

- **Where the frame goes.** About 48 ms a frame, the card busy about 6 ms of it: the CPU sets the frame. The five
  recording threads are about 62 % busy; of their samples, `State::bind` 49 % (`State::tables` 40 %, of it
  `HostHeap::make_listed` 19 %, a third of that in the driver's view creation), the title's own code 13 %, waits the
  rest. The submitting thread is 88 % in `queue::execute`: memory coherence (`shadow::wide_each`, `Spread`,
  `Shadow::update`, the write watch) about 40 %, the driver about 20 %, waits on its helpers and locks about 30 %.
  About 22,000 views a frame are made through the driver for lists' tables, none twice in a frame.
- **Root signatures** (`ff14474`): all 40 kinds the title makes are version 1.1, and every one of their table ranges is
  `DESCRIPTORS_VOLATILE`; many set the heap-directly-indexed flags. The title promises nothing static about its
  descriptors: tables built once per list, or limited to the slots tables reach, do not apply. The per-draw and
  at-submission work is what the title's declarations require.
- **Tables holding constant views** are made afresh per draw because the host wants 256-byte constant buffers and
  the title packs its constants at 16. Showing aligned ones from the title's slots was built and counted: 252 a frame
  aligned against 16,115 that are not. Not kept (reverted).
- **Memory classes.** The title's memory: CPU-only (`0x4`), cached GPU-noncoherent (`0x2004`, about 4 GB), coherent
  (`0x22004`, about 2.5 GB) and write-combined (`0x2404`, about 2.2 GB); no GPU-read-only memory, so nothing to cut
  there. Skipping the write watch on CPU-only memory saves little: those ranges are never asked.
- **DirectStorage workers** use about 0.1 of a core in play: nothing to move off the frame's cores.
- **Load time:** the archive reads through the file cache (`4942c44`) cut about 8 s; reading the archives ahead in
  large requests is left for a cold-cache measurement.
- **Ported and measured next:** the title patches #24 and #72 (`88b5b5f`), R1 (`0564fa4`, a layer on the builder route,
  not a separate one: compared with `BVH_MISS=0` on both sides). P8 waits for the scene where the floor grain shows.

## 8. Toward 30 fps: every idea of the analysis (2026-11-30)

The target is 30 fps, which is also the ceiling: the title asks for a 33.3 ms interval and caps itself there. From
about 21.7 fps that is about 13 ms a frame. Three studies (descriptors and binding; memory coherence and submission;
threads and the frame's critical path) gave the ideas below. Every one is tried, the small ones too: they may add up.
Savings are the studies' estimates until measured.

What reaches the frame (from past measurements): work on the recording threads reaches it at about 4-5 %
(`TABLE_COPY_ONE`: 49 CPU-ms for 2.6 ms of frame), busy work on the submitting thread at about 27 % (`PAD_US`), and
the one drain a frame in full (the card idles behind it).

| # | Idea | Estimate, ms of frame | Risk | Status |
|---|---|---|---|---|
| T1 | The drain: constants behind another list's copy at its place read on the card (`VICTORY_PLACED_SHARED`) | 2-5 | stale constants | **measured worse, off**: the settle went (0.9 -> 0.0 a frame) but the frame +6.64 +- 0.67 ms (278 copies a frame behind barriers); with one copy a list (`7c9b869`, 96 made, 182 reused) still +1.94 +- 0.40 |
| T3 | The title's masks spread over the cores (`VICTORY_TITLE_AFFINITY=spread`): its recorders share 2.5 cores as asked | 1-4 | low | **kept**, launcher default (`3584df3`): +0.5 fps (-0.2 to 1.1), lowest 5 % +0.8, p95 -1.3 ms, every pair faster |
| D1 | Table constant buffers read through the raw twin, shown on the host copy (16-byte alignment, as the console's): no fill, no scratch copy, no view made | 1.5-4 | medium: constants read at run time | to build; changes the shader cache key |
| D2 | One view cache across frames and threads, by the record's entry index and generation, with an invalidation flag on each host copy (`VIEW_STAMPS` was per thread, 4,096 entries, and thrashed) | 1.5-3 | medium: a stale view | first read `VIEW_STAMPS`' counters |
| M3 | One asking of the write watch and one refresh for consecutive submissions (380 askings, 77 joins, 455 hash passes a frame) | 1-1.5 | low-medium | to build |
| T5 | List resets off the recording threads, on the reaper once their last flight landed (7.9 ms a frame of resets) | 1-1.5 | low | to build; count resets that hit `pristine` |
| M2 | Find the title's writes to cached non-coherent memory by its own cache flushes instead of guards (faults 7.2 ms, protection changes 6.8, guard spins about 8 ms of CPU a frame) | 1-4 | high: a write without a flush | first count faults by memory class, scan the title for its flush loops; a verify mode |
| M4 | Fence signals set early where the title asked for no cache writeback (23 a frame behind landing) | 0-1.5 | stale read-backs | first log the signals' flags |
| T4 | Helpers on lightly loaded processors (`VICTORY_HELPER_CPUS` as a list) | 0.3-1 | low | settings A/B |
| D3 | View entries read without the lock, per thread by (index, generation) | 0.3-1 | low | to build |
| M5 | Large GPU writes to cached non-coherent memory left on the card, as `WC_NO_BACK` does for write-combined | 0.3-1 | medium | first classify the compare passes by memory class |
| T6 | The relay raised while the submitting thread waits on it, or the waiter lands flights itself | up to 0.5 | low | to build |
| M6 | Whole 64-byte lines merged for cached non-coherent memory only | 0.1-0.3 | low | to build |
| D4 | Content-keyed tables (#10) | after D1, D2 | low | after D1 and D2 |
| T2 | The card's real busy time measured (timestamps per submission); then fewer cross-queue fences (29.6 copy-engine submissions a frame) and fewer, larger submissions | unknown | - | to measure; hardware GPU scheduling is a Windows setting for the user |
| D5 | Rewrite: the descriptor lookup on the card (records read by the translated shader, a persistent heap indexed by entry) | 3-6 | high | only if D1 and D2 together save under about 3 ms; on a rewrite branch |

Not worth doing (measured or argued): deeper frame pipelining (nothing throttles the title), more recording threads
(the title fixes them), parallel submission before T1, cutting repeated root arguments (`BIND_DIRTY` +2.19 ms),
mapping title memory into card memory (shaders must read video memory; no upload heaps on Windows 10 19044).

## 9. Part 3: "VINA performance research: part 3" (2026-11-30)

Twenty-nine scored items and fifteen picture fixes, from forks (another fork, edsuuu, El1xr and
others), other console-on-PC projects and vendor documents. Items here that section 8 already holds are named with it.
Checked against this tree on 30 Nov where marked.

**Corrections to section 7.** Part 3's #24: the title's 32-bit graphics heap (185 MB) is placed in five parts whose
protections come through `MEM_REPLACE_PLACEHOLDER`, which the census of memory classes did not see; two parts are GPU
read-only (`0x1004`, `0x1404`). And it counts a delay on the recording threads as reaching the frame one for one,
where section 8 took about 4-5 % from `TABLE_COPY_ONE`'s summed CPU time (49 CPU-ms over five threads is about 10 ms
on each, for 2.6 ms of frame: nearer a quarter). To settle with a measured delay (`PAD_*` on a recording thread).

**Step 0: settings and checks (no code).**

| # | Item | Status |
|---|---|---|
| 11 | Memory Integrity | checked 30 Nov: virtualization-based security **running**, Memory Integrity (HVCI) **not** running. Dropped 2 Dec: no Windows setting is a fix, since users can't be expected to change theirs; the gain has to be the runtime's own |
| 28 | Hardware GPU scheduling and SMT, one run each | HAGS not set (the Windows default, off on Windows 10). Dropped 2 Dec with #11: no system setting is a fix |
| 1 | Thin lists (`VICTORY_THIN=1`, then `VICTORY_THIN_THREADS=6`), whole runs (toggling `ASYNC_SUBMIT` in a run ends the title). The launcher keeps 0 after whiteout on an AMD fork; three NVIDIA forks run it (edsuuu 25.3 -> 27.5 fps). Watch whiteout, noise on clothes (P3 fixes it), dynamic slots | to measure: launch A/B, before P3; highest-scored code item (6.4) |
| P6 | `VICTORY_PICKED_WRITES=1` (torn, flashing skinned triangles) | to measure: in-run A/B and captures |
| 19 | `VICTORY_FORWARD_PLACED` alone (-1.54, -1.11 ms in the split run) | to measure; may overlap T1 |
| 10 | `VICTORY_CARD_AWAKE=0` (launcher sets 1; -0.9 +- 1.4 ms here before) | after #1 |

**Step 1: small ports.**

| # | Item | Status |
|---|---|---|
| P1 | BC7 from DirectStorage: the word after an entry's widths is pixel 0's index (73 % of the title's BC7 blocks differ from Microsoft's decoder) | **ported** (`bead87f`, UP f9de61c5); A/B with captures running |
| P2 | The 25 face programs exempt from the shared-memory bound (`LDS_BOUNDS_EXEMPT`: only eyes and teeth of cutscene faces drawn) | **ported** (`030cf7e`, UP 9eb44fa6; the hashes are among this title's shaders); not seen yet (no cutscene in the test scene) |
| P4 | A prelude never uploads a texture over another list's host write (`UPLOAD_GUARD`: a face in noise or black about one launch in three) | **ported** (`39f07ff`); A/B with captures running |
| P3 | `VICTORY_THIN_BAKE`: the clothes-decoration pass translated at the title's call, in order | to port (UP 1586707f) with #1 |
| 6 | No raw twins where no shader reads them | **done** (`0cf811a`): 0.0 fps (-0.4 to 0.3), lowest 5 % +0.9, p95 -2.1 ms (noise); kept as waste removed. Found 30 Nov: raw twins are off here (`raw_twins=false`, heaps of 1,000,000), yet `ListViews` passes a twin slot to `make_stamped` -> `make_twinned`, which makes a second view of every buffer view; the "raw twins made" line does not count these. To fix |
| 7 | Small copies into the title's own memory not waited for (another fork `PLACED_TITLE` with `PLACED_UNDECLARED`): the same drain as T1, from the destination side | to compare with T1 (`PLACED_SHARED`); take the one that removes the settle with the least risk, or both |
| 13 | The batched clamps' scratch shared between lists (`BATCH_SCRATCH_POOL`: card memory 3.6 GB rising -> 1.3 GB level) | to port |
| P7 | Mesh loops closed by a plain jump leave through their own exit (`MESH_LOOP_EXITS`) | to port (UP 6bbb6bca) |
| P8 (part 3) | Transparent surfaces' and particles' light held to 4 times the light around (`AMBIENT_ALPHA=4`: white specks indoors) | to port; by eye |
| P10 | NaN scrub keeps infinities in image stores (`NAN_SCRUB_STORE_INF`: a black disc toward the sun over water) | to port |
| P11 | Translator corrections: saturating float-to-int, SCC of `s_lshl{1..4}_add_u32`, `v_div_fixup_f32` zeros, a constant view with no description is null, global stores count as UAV writes | **done**: `eba25d1` `LSHL_ADD_SCC`, `6e78bca` `CVT_SATURATE`, `69695ef` `DIV_FIXUP_ZERO_FIRST` (on; tests on the card); the null constant view was here already; BC7 rotation was here already |
| P12 | Partly mapped textures read again after a write (`PARTIAL_WRITTEN`), painted textures looked at every few frames (`PAINTED_EVERY`) | **done** in part: `6fa4bb2` `PARTIAL_WRITTEN` (on, also in-run); `PAINTED_EVERY` not ported: `VICTORY_RECHECK_HOT` (on) covers most of it, only a slot painted after its five looks stays stale |
| P13 | Reflections held to a multiple of the light around (`REFLECT_MOST=0.5`: oily white sheen on wooden floors indoors) | **this is our P8 floor**: compare with the per-pixel stand-in by eye |
| 24 | GPU read-only parts of the 32-bit heap left out of shader writes (`GPU_READ_ONLY_NO_BACK`; 1,340 MB a frame declared written over them) | to port; corrects section 7 |
| 25 | A null view copied from one made once (`NULL_COPY`: 24.6 -> 2.4 ns) | to port |
| 23 | Upstream's coherence commits since part 2 (coalesced runs, parallel small runs, refresh without extra locks, one-pass asking, refused ranges not asked for 64 frames, SSE2 small copies, bounded fault spin) | **ported, off** (branch `port-coherence-recycle`): `VICTORY_REFUSED_KEEP`, `VICTORY_TAKE_LEAN` (with the coalesced runs), `VICTORY_COPY_RUNS_WIDE`, `VICTORY_TEXTURE_ASK_SCRATCH`; one-pass asking = `WATCH_RESERVATION`, SSE2 copies ~ `SAFE_COPY_AVX2`, the fault spin only under `FAULT_UNLOCKED` here (cpu-switches.md section 17); to measure in-run |

**Step 2: medium ports.**

| # | Item | Status |
|---|---|---|
| 8 | A larger view cache shared across threads (El1xr: 65,536 a thread, 524k shared, lock-free hits; only about 1.2k of 12-13k views a frame new within two frames) | = D2; after #6 |
| 9 | Constants without a constant view a draw (UP `PORT_CBV` with `ROOT_SAME`, VN #3102 `CBV_ROOT`) | = D1; check dropped surfaces |
| 12 | `ENTRY_ONCE`, `KEEP_BY_LIST`, `CLOSED_AHEAD` (lists reset and closed by the recycling thread), `AHEAD_SPLIT` | **`KEEP_BY_LIST` ported, off** (`port-coherence-recycle`); `ENTRY_ONCE` = `DIRECT_MEMO` (on); `CLOSED_AHEAD` = `LIST_AT_RESET` + `PRISTINE_LISTS` (on; T5 still to count); `AHEAD_SPLIT` needs another fork's list ahead of the frame, not here |
| 16 | Fewer lock waits on the recording threads: retires in batches of 256 or a queue to each thread; slots in blocks of 1,024; the texture-queue lock | **slots in blocks ported, off** (`VICTORY_LIST_BLOCKS`, per list, given back whole); retires by thread = `RETIRE_SHARDS` (on); the texture-queue lock: measure `QUEUE_MARKS`, `QUEUE_BATCH` first (PR #3514 does not fit this tree) |
| 14 | Submitting-thread ports measured on NVIDIA: `LIST_FRONTS`, `FRONTS_LEAN`, `SEND_TAKE_BESIDE`, `PORT_GUARD`, `COPY_SCOPED`, `PORT_DESCRIPTORS` | if that thread leads |
| 20 | Biskwit's `SUBMIT_SPLIT`, `OFF_LINE`, `CARD_NEAR`, `PRESENT_OFF_LINE`, `PRELUDE_OFF_LINE`, `ONE_WALK`/`STALE_WALKED`, `FAULT_FAST` | if that thread leads |
| 21 | Upstream's `HEAP_HOOKS` (a view-heap scan of about 25 ms a frame), `SETTLE_UNLOCKED`, `WAIT_SPIN=500` | to check which apply; `HEAP_HOOKS` first |
| 15 | `SECTION_MB=16`, `REMAP_SPANS` | only where the world streams |
| 22 | `TABLES_KEEP`, a lock-free view table, kept SRV bindings, immutable tables reused | low confidence (AMD only) |
| 26 | Card-time savings with the same output (`MINMAX_NONZERO`, `MED3_CLAMP`, `ALIAS_CAST`) | once the card is the wall |
| 27 | Pipelines with static samplers kept in the library, checked (`LIBRARY_STATIC_SAMPLERS`) | load and stutter |
| P5 | Programs named in a list take the paired form (another fork names 44: black cap in sunlight, white blotches, dropped particles; decals 2.9 -> 0.03 ms of card) | **built**: `cc0bd12` `VICTORY_PAIRED_FOR` (none named); first `VICTORY_WAVE64_PAIRED=1` against off, then which to name |
| P9 | The title's sample mask honoured through a masked twin pipeline (plants and trees fading between levels) | being ported on branch `port-sample-mask` |
| P14, P15 | Render-target room that follows use; idle list trimming | only if the log shows refusals or flashing trees |
| 17 | PGO of the layer from a gameplay run | last, on the finished build |
| 29 | Fewer `ExecuteCommandLists` calls and fences; `EnqueueMakeResident` | = T2; count first |

**Step 3: large ports (rewrite branch where they change the design).** #3 bindless descriptors (= D5), #5 one raw
view over title memory, #18 coherence by demand.

**Outside the code (the user's).** #2 a Ryzen 7 9800X3D (every report above 30 fps is on a 3D V-Cache CPU); #4
Windows 11 24H2 with Memory Integrity off (also enables upload heaps); #11 and #28 above. System notes from the
doc: NVIDIA shader cache unlimited, a fixed page file of 32-48 GB, no second hidden `victory.exe`, streaming and
overlay tools closed while measuring.

**Not taken** (part 3's "Do not take"): picture trades (lower DLSS modes, light estimate off, shadow masks off,
wave64 folding, fast-math and texture shortcuts, `TEXTURE_HASH_BACKOFF`, `CARD_COMPARE_EVERY`, `LAND_NOT`), unsafe
switches (`FAULT_UNLOCKED`, `GROUP_SYNC=0`, `LATE_WAIT>=2`, `ALIAS_TARGETS`), and those slower here or elsewhere
(`SEND_THREAD`, `COPYBACK_ELIDE`, `CARD_WINDOWS_MB`, `WIDE_HALF`, `D3D12_BACKGROUND=0`, frame generation, page guards).

## 9.5. Part 3.5: the "architectural wall" claims (2026-11-30)

A short check of two texts (29-30 Nov) that call the PC's split between system and video memory a wall for these
ports and propose "single instance, zero duplication" memory. Verdict: **no radical memory change**. Their figures
come from week-old builds (frames of 0.3-0.8 s); here the card is busy about 6 ms of 48, and the bus carries about
20 MB a frame. Keeping title memory in one place on a discrete card was built and measured, and was slower each
time: `VICTORY_IN_PLACE` (upstream PR #3102, RTX 5070 Ti, synthetic) 43.7 against 29.0 ms a submission, the card
reading system memory at about 23 GB/s against 720 GB/s; PR #2734 (RTX 4090) a compute pass 19-67 ms against 1-6 ms;
`PORT_CONSTANTS=1` (another fork) 290 ms a frame; lists recorded straight into D3D12 0.4-0.83 s a world frame.

| Item | Status |
|---|---|
| Title memory used in place on the RTX 5070; a "zero duplication" memory rewrite; a move to unified-memory hardware or a Mac for fps | **not taken** (measured slower everywhere) |
| Bindless descriptors (#3), one raw view over title memory (#5), coherence by demand (#18) | already in section 9 (step 3): the structural changes that aim at where the time goes |
| Upstream PR #3102's discrete-card mode: an image of title memory kept in video memory, changes found on the card (-46 % to -50 % a submission, synthetic, RTX 5070 Ti; open, unmerged, no in-game figure) | **to watch**; it acts on the submitting thread, so it matters once thin lists (#1) move the wall there: look again after #1 |
| Settle the bus question here: one run with the graphics slot at PCIe 4.0 x8 in the BIOS (if fps does not move, the bus is no limit) | the user's (a BIOS setting): a diagnostic only, later if the bus question is still open (the other system settings were dropped 2 Dec) |

### 9.5.1 Leila (part 3.5, added 30 Nov)

tshadofr/Leila: a one-click launcher for upstream at `93008750` with 32 patches (read at `3063d6a`), about a third of
them features (a mod menu, saves as JSON, mouse and keyboard). Its one result, 8-15 fps on an i5-14400F with an RTX
2060 SUPER, is not ahead of VINA, and it turns the title's ray tracing off by default (a picture trade, not taken).

| # | Patch | What it does | Status here |
|---|---|---|---|
| L1 | 0007: sweep every 15 s | With the present sent ahead, the engine waits every 1.5 s for all card work to land to free unused memory: 36-82 ms frames instead of about 31 (RTX 5070 Ti). Every 15 s (1.5 s under RAM or VRAM pressure): slowest 1 % of frames 60 -> 39 ms | **done** (`7059853`): card past the texture line, or memory 90 % used or under 4 GB of commit left, keeps 1.5 s |
| L2 | 0011, 0013: HDR clamp | Finite colours a pixel program writes held to +-65,024, NaNs left (the 16-bit stand-in for R9G9B9E5 stored past 65,504 as infinity, made black by the tonemap: black sun, glitter, sky) | **porting** with P10 (the translator worker) |
| L3 | 0011: `s_min`/`s_max` set SCC | The console sets the condition flag when the first source wins | **porting** (the translator worker) |
| L4 | 0011: null view size | A null view reads as one texel and one level, as the console's empty descriptor, not 65,536 texels and 16 levels | **done**: `ea87e6a` `NULL_VIEW_SIZE` (on); with it `d5badf4` `LEGACY_FMA`, 0011's legacy multiply-add (on) |
| L5 | 0025: light in mirrors | A mirror's view gets the light around it | only if rooms in mirrors show black here |
| L6 | 0006: `LIBRARY_PRIMED` | Pipelines whose static samplers were all made with the device stay in the library (half the early pipelines compiled in play on an RTX 2060 SUPER) | backs part 3's #27 |
| L7 | 0002: `DYNAMIC_WAIT`, `THIN_GATE` | A draw short of dynamic slots waits for the next landing without the submission lock | only if the frame line shows such waits (look again with thin lists) |
| - | Refresh batching (0007, 0026-0030), memory trim (0012), the title's ray tracing off (0002) | | not taken: `NOTHING_NEW_BATCH` is here; trim is for 16 GB PCs; ray tracing: Leila keeps the structure builder off, which is already this launcher's default (`-RayTracing` turns it on) |

## 10. Part 4: "VINA performance research: part 4" (2026-11-30)

Eight repositories (foxhound, VIctory-NVIDIA-HWRT, victory-amd, Slaktarn700, VIctory-xmem, NVIctory, an engine repository and a
list of lists) read against `7eaf5bf9`. Step 0's log checks done here on 30 Nov (the picture-fix A/B's runs): no
"no free dynamic descriptor slots" with thin lists off; "a texture copied back could not be tiled" once a run (P4);
all four of P5's particle emitters refused by the driver ("The parameter is incorrect") every run.

| # | Item | Source | Status here |
|---|---|---|---|
| 1 | `VICTORY_DYNAMIC_SLOTS=393216` with thin lists (262,144 ran out: 1,100-4,800 of 12,000-16,600 tables a frame refused, each a dropped draw) | foxhound 16605151, from upstream d7c2d8a7 | **with the thin-lists A/B** (part 3's #1): same run; watch refused tables |
| 2 / P2 | The water's tiled light on 32-lane cards: every lane stores the column (`WATER_ALL_WRITE`); local-light tiles that never finish go to the plain list (`WATER_LOCAL_PLAIN`). One dispatch looping to its limit, 8.5 ms of card; dark 16x16 blocks on water, 384 of 3,334 tiles unlit | foxhound 85b56b99 | **done**: `e0d9a5d` `WATER_ALL_WRITE` (on), `WATER_LOCAL_PLAIN` (off until the local-lights program is seen looping here). Both water light programs are among the 14 refused pipelines here |
| 3 | Texture turns that back off: a guarded texture whose hash finds nothing doubles its interval up to 64 frames, a change sends it back to every 8th (`TEXTURE_TURN_MAX`): refreshes 12 -> 3 ms a frame, submitting thread 2-5 ms less | foxhound PR #83 (open) | **built**: `5bbaf2e` `TEXTURE_TURN_MAX` (8, no change; in-run 64): to measure |
| 4 | The submitting-thread set re-measured: `SUBMIT_SPLIT` + `OFF_LINE`, `ASK_FIRST`, the asking thread at highest, preludes on their own thread (+4-6 % on an RTX 5080) | HWRT 0f953c09; foxhound 662ed959, 1af17abf, PRs #89, #93 | after thin lists (with part 3's #14, #20) |
| 5 | Per-thread shape numbers for placed views; the shared table asked only for new shapes | HWRT 05054212 | after thin lists |
| 6 | Exact host forms for max/min/med3 and the legacy product (`HOST_FLOAT`): card time | foxhound 03ab7396 | once the card is the wall (with part 3's #26) |
| 7 / R1 | Ray-tracing structures let go when unused (28,000 structures, 18 GB on a 16 GB card after a 20-minute drive) | HWRT 93d25392 | only with `RT_NATIVE` on (off): later |
| 8 | Dynamic slots given back many at a time | Slaktarn700 | here as `DYN_BLOCKS`, measured +1.06 ms (worse): not again without new evidence |
| 9 | Host lists let go after many resets (`LIST_RESETS_MOST`) | VIctory-xmem PR #3 | not seen on NVIDIA: low |
| 10 | `VICTORY_LATE_WAIT_LISTS=512` (256 here) | Slaktarn700 issue #15 | settings A/B after thin lists |
| P1 | Indirect mesh records run as their first count alone: (n, 0, 0) as (n, 1, 1) (black beaches, no shore sand, no plants on water) | victory-amd 803a301c, Slaktarn700, from ReVIctory f165475 | **done**: `b6ffc11`, the single, batched and bench clamps; A/B and captures under way |
| P3 | The terrain's page table gets its host copy when its view is written (`UNORDERED_NOW_KB`, 1 MiB): ground beside water from one atlas tile, black patches | foxhound 39e33eb0, from upstream cfa18bfb | **done**: `d7473d0` `UNORDERED_NOW_KB` (1024) |
| P4 | The ocean's height map read back in its console layout (`SW_64KB_R_X`): the CPU read stale waves | foxhound PR #71, from cool_fox d9f3ea6f8 | **done**: `2c0ddcc` (golden digests of both consoles match) |
| P5 | GPU particle emitters from models translated by widening (four digests refused on 32-lane hosts) | foxhound 4ec928a6 | **done**: `56e8a86`, the four widened by default (`WIDE_BY_DEFAULT`); to confirm they are no longer refused |
| P6 | Garbage light-probe colours filtered (neon green and blue patches) | VIctory-xmem 5a60834 | only if seen |
| P7 | Pixel quad reads guarded (`QUAD_GUARD`) | VIctory-xmem PR #28 (open) | low confidence; later |

Not taken (part 4's list): NVIctory's frame clock, victory-amd's reduced first uploads, HWRT's flat
`TEXTURE_HASH_EVERY=64`, swapping in HWRT's whole shader crate, two-die CPU switches, foxhound's card-hole texture
path, victory-amd's low-commit hysteresis, Linux-only work, and launcher features.

**The 30 fps step** (part 4's notes): the title steps its world by at least 1/30 s a frame, at most 1/15 s, so it runs
slow below 15 fps and fast above 30 if uncapped. Here the title asks for a 33.3 ms interval, so it caps itself; check
that the cap holds once a scene passes 30 (upstream's frame-rate patch if not).

### 10.1. Part 4's addendum: another fork's last 24 hours (2026-11-30, 17:40)

Another fork's `main` from 29 Nov 15:00 to 30 Nov 16:15, and its branches. Its README does not claim 30+
fps: 16-18 rendered fps on an RTX 4060 Ti + Ryzen 5 7600X at Series X settings, a steady 30 "not reached yet"; a
30+ figure is frame generation's shown rate. Checked here: `heap_buffer_pass` (`draw.rs`) and the single-lock
`PLACED_TEXTURES` map with `PLACED_CACHE` in front (`resource.rs`) are as the addendum says; none of A1-A4's
switches is here.

| # | Item | Source | Status here |
|---|---|---|---|
| A1 | Heap buffer spans kept indexed as slots change (`INDEX_HEAP_SPANS`): -1.6 ms median frame (RTX 4060 Ti, by turns), about -5 ms walking (RX 6800) | Another fork | **to port** next after the picture batch; in-run A/B |
| A2 | Quiet textures hashed one turn in 16 (`TEXTURE_HASH_BACKOFF`): -1.67 and -0.76 ms, submitting thread -2.6 to -2.9 ms, no texture late on a recorded tour | Another fork | confirms #3: `TEXTURE_TURN_MAX` (`5bbaf2e`) measured in-run next, default 64 if it holds |
| A3 | A title write forgets only the copies it touches (`COPY_SCOPED`): -2.2 ms (RX 6800) | Another fork | to port after A1 (submitting thread) |
| A4 | Placed textures looked up in 64 shared-lock tables (`PLACED_SHARDS`): 55 % of the list threads' contended waits were on that one map | Another fork | first `PLACED_CACHE`'s miss rate here; port only if it misses often |
| A5 | Texture queue by due frame, blocks made with the pool's lock released, heap-pass spans without per-copy holds, landing-pool limit asked once a batch | Another fork | each checked against our pools; with A1 (the heap pass) |
| A6 | BC block post-processing table-driven, eight bytes at a time | Another fork | low: CPU texture decode is not the wall |

Picture items on another fork's `main`: P1's mesh records (fixed here, `b6ffc11`: four forks and upstream agree; A/B -0.1
fps, no difference); three emitters in the paired form (here P5 widens four: if the widened ones are still refused,
name another fork's in `VICTORY_PAIRED_FOR`); image stores keep infinities (here, `10e9ccc`); `TWIN_BIAS` (AMD raw twins;
not here); `SIM_MAX_STEP_MS` (frames over 66.7 ms only; not taken).

Findings to check here: `ExecuteIndirect` calls of 50 us or more (51 ms a frame of list threads' time there); 785-841
of about 950 indirect batches a frame end at a compute program's undeclared stores, which bears on
`INDIRECT_BATCH=2` (count the batch ends here); their submitting thread waits 32 % of its time, over half for the
list ahead. Another fork's view cache, content tables and quick alias, retried by turns, did not move its frame: D2 and D4
stay behind the thin-lists run. `perf/ahead-split`: `AHEAD_EARLY` 0.7-1.9 ms but fell back on 90 % of frames; not
taken.

Order from the addendum: P1 (done), A1, #3 with A2's numbers, A4's miss rate.

## 11. A played session from a new game, and the order it gives (2026-11-30, evening)

65 minutes from a new game to the autotest's save (cutscenes, interiors, on foot, combat, boat, plane, car), with
every frame line, the busiest threads, CPU samples of the 28 busiest threads every 20 ms in 5-minute slices
(`VICTORY_PROFILE`), the card's load from `nvidia-smi` every second, and the player's notes of what was on screen.
Logs kept in `%LOCALAPPDATA%\victory\play\session-20261130-185130`.

**Where the frame goes.** Frame time follows the draws: 1,400-2,000 draws (interior cutscenes) reach the 30 fps cap;
3,000-4,500 (exterior cutscenes, boat) 21-25 fps; 5,000-7,000 (driving, on foot outdoors) 16-19; 7,000-7,800 (combat,
busy streets) 13-17. The autotest's balcony (5,400 draws, 22.5 fps) is lighter than ordinary open-world play. Fitted
over 459 frame lines with nothing compiling and no hitch: **33 ms a frame + 3.7 us a draw** (r 0.68); preparing grows
3.1 ms per 1,000 draws. Both parts must shrink for 30 fps outdoors, and the fixed one is the larger.

**The wall** is the title's submitting thread: 87 % of its time inside our `ExecuteCommandLists` (`queue::execute`),
2 % in the driver's submit. Of that thread: 14 % waits (5.7 % `Spread::finish`, the helpers' last job; 4.8 % a
`SyncedHeaps` drop waiting for the heap mirror's round), 6.6 % `NtGetWriteWatch` (`watch::kernel_written`), 4.4 %
`card_dirty`'s walk over every copy in card memory, 4.0 % the process heap, 3.9 % `safe_copy_at`, 2.3 % `watch::guards`,
2.0 % protection changes. The title's threads hold about 6 of the 8 cores in use (16 there); the audio thread 0.6
cores (13 % of it our Opus decoder); list threads show lock waits in `draw::State::tables`/`bind`.

**The card**: 92 W median (128 W most) of about 250; Task Manager's 3D engine 15-30 %. **Video memory 10.6 GB
median, 11.3 GB most, of 12**: "textures picked by index: the card has no room for more; they wait" once, a
pipeline refused for want of memory once; the pipeline library at 940 MB, past what NVIDIA's driver keeps (about
448-512 MB).

**Picture and sound noted in play** (grouped by likely cause): transparent and refractive surfaces pure black (clear
glasses, aircraft engine smoke, raindrops on glass); glossy surfaces blown out white with grain indoors only (a phone
screen, a varnished table, floors: P8/P13); car blinker lamps unlit though their glow shows; objects through hair;
a rare one-frame darkening of the whole world's light; floor reflections ghosting; low-detail models in the open world
(memory); the caller's voice missing in phone calls while off screen (twice, nothing logged); audio cutting out and
behind the picture while pipelines compile; hitches and 1-2 fps seconds where a scene's pipelines are made for the
first time. 201 "texture picked by index changed after its upload with nothing to tell of it" (P12's
`PAINTED_EVERY`), 29 calls of an unimplemented pipeline method (device slot 0x1c8, shaped like a ray-tracing state
object), pipeline refusals 14 -> 9 (P5's emitters).

**Order from here** (re-sorted 1 Dec at the player's request: by expected frame time saved per hour of work and
measurement, risk counted against it; items whose estimate is below what a run resolves, or that make no frame
claim, go to the end, not dropped; the player's session after all speed items). To save PC time: workers write the
next items in their own worktrees while runs measure (building at idle priority, two jobs); several switches go
into one build and are measured three or four a run; a 300 s screen run throws out clear losers before a 900 s
one; one checkpoint launch A/B at the end of the speed items instead of every five.

The overlay's DROPPED number (draws and dispatches not run on the host) is about 400 a frame at the test spot and was so before today: 217 stages of the ray-tracing structure builder, which is off on NVIDIA, and 189 of the ray-tracing shaders `rt_off_hashes.txt` skips (1 Dec, 14:30). Draws dropped for want of table slots are a separate count on the tables line ("draws dropped since the last line because a table found no free dynamic slots"); with `JOIN_HELD` off it is 0.

| # | Item | Estimate, ms of frame | Status |
|---|---|---|---|
| 1 | Chains 22-23: the launcher candidate (chain 15's winners with `SEND_THREAD`, `WAIT_RESIDENT=textures`, `TEXTURE_START_HOT=0`) by launch A/B, 4-5 pairs; on it, in-run: `SLOTS_BESIDE`, `TAKE_BLOCKS` again, then `RELEASE_BESIDE` (24 ms a frame of queue looks on the title's thread; 60 % of its submit in `release_held`), `FENCE_WAIT_EXACT`, `SHADOW_MEMO` with `SHADOW_RING` held on (earlier runs spoilt by builds, or meaningless). Chain 22: the candidate +0.6 fps (-0.9 to 2.1), preparing -1.8 ms (-2.6 to -1.0), lowest 5 % +1.3 fps, p95 -4.6 ms over 5 pairs: **in the launcher** (`fdb2492`) with `TAKE_BLOCKS` (-0.39, then -0.67 +- 0.69 ms on the candidate, preparing -2.0); `SLOTS_BESIDE` off (-0.71, then +0.37). Chain 23 on the candidate (ms of frame): `FENCE_WAIT_EXACT` +1.48 +- 0.50, `RELEASE_BESIDE` +0.42 +- 0.46: off; `SHADOW_MEMO` with `SHADOW_RING` -0.68 +- 0.53, then +0.28 +- 0.74 (chain 24): off | done |
| 2 | The winners on in the launcher; the session's keys (`VICTORY_AB=keys`, F5-F7) built and tested | - | done (`fdb2492`, `25110a0`) |
| 3 | D2 + D3: one view cache across frames and threads by the record's entry index and generation (`VIEW_STAMPS` was per thread and thrashed), view entries read without the lock (`make_listed` 18 % of the recording threads; 22,900 views made a frame). Built off as `VIEWS_SHARED` (64 shards of 1,024 across threads and frames, one entry evicted at a time) and `ENTRIES_LOCAL` (`2a67ab6`); the worker expects 0.5-1.5 ms. Chain 23: no stale copies, picture whole; `ENTRIES_LOCAL` +0.75 +- 0.54, `VIEWS_SHARED` +0.38 +- 0.51 (CPU +26 ms; its 65,536 places full, 9,500 evicted for room and 17,700 made a frame): both off. A larger cache is a tail item | measured worse, off |
| 4 | M3: one asking of the write watch and one refresh for consecutive submissions (327 askings, 3.4 ms a frame). Built off as `JOIN_HELD` (`858e43a`): held parts free together prepared as one host submission; back-to-back title calls with nothing held cannot be merged exactly. Chain 23: 17 parts a frame joined, no stale copies, picture whole; -0.41 +- 0.46 ms of frame, preparing -2.14 +- 0.39; chain 24 -0.42 +- 0.69, preparing -2.21: on in the launcher (`6d9bc59`), then **off again** (`6f22cd1`): with it tables found no free dynamic slots and draws were dropped, thousands while loading and 17-28 a frame in play (chain 28), also with the wait while slots are short (`ef4df32`). Today's checkpoint (`943a8f8` against main with it, 4 pairs: +0.7 fps, -0.9 to 2.4, preparing -6.5 ms) is therefore not clean; redone without it at the end. Why: the bury lag counted landed flights, and a joined flight of up to 8 parts was one entry, so the 64-entry lag held up to 8 times the lists and their slots. Fixed (`233d77c`): a joined flight waits out the lag a part each, and no part is joined that would leave a view heap short; a line counts the slots held. Chain 32: 0 dropped draws, no stale copies, the lag holding 64 parts; but in-run +1.47 +- 0.62 ms of frame (preparing -2.73): its earlier gain was the dropped draws. Off for good | measured slower, off |
| 5 | A4 (counter `b7d9024`, read from chain 24): `PLACED_CACHE`'s miss count here, then `PLACED_SHARDS` (another fork) if it misses often: 55 % of the list threads' contended waits were on that map there | 0.5-2 | done, not ported: 7,400 lookups a frame answered by the thread's cache, 160 through the map's lock |
| 6 | D1: table constant buffers read through the raw twin, shown on the host copy: no fill, scratch copy or view (shader cache key: cold and warm runs, picture). Weighed against row 1 of the old order: fewer fresh tables did not move the frame. The worker found it built already as `CBV_IN_PLACE` (shader side `emit/cbv_raw.rs`) and `DIRECT_CONSTANTS`, both measured without gain; the raw twins need a 2^22-view heap, which NVIDIA does not give. What is left is the tables past the host heap's end (D5-like) | covered (not built) |
| 7 | M2: the title's writes to cached non-coherent memory found by its own cache flushes instead of guards (faults 7.2 ms, protection changes 6.8, guard spins about 8 ms of CPU a frame): count faults by memory class, scan for the flush loops, a verify mode, then measure. Counters (`1d57f73`): guards 804 faults and 10.9 ms a frame in the handler, 6.2 ms of it in cached non-coherent memory, 2.7 in CPU-only memory (why guarded: to find), 2.0 GPU read-only; the title's code has 8 clwb sites, all one-line loops, run natively here. Next: the 8 loops patched to report their ranges, a verify mode against the guards. Step 2 (`3d6a37d`, chain 28): the title writes back 15.5 MB a frame of cached non-coherent memory from one loop (0x4e4b680), but of the blocks the guards found written there, 89 a frame were written back and 79 were not: write-backs cannot stand in for the guards. The CPU-only faults are all on pages shown at another address too (a reader exists): those guards stay | at the end (write-backs miss half) |
| 7r | **The recording threads' per-call cost** (the player's call, 1 Dec evening: hyper-focus here). Each of the five spends ~28 ms a frame in our list calls (54,000 calls; ~120-140 ms all five); judged by the fit's `rec` row. Round 1 (`d2f78e0`): `LISTED_PLACE` frame -0.82, then +0.44 ms, rec -5.6, then -3.3; `RECORD_SAMPLED` frame -0.09, -0.05, rec -6.3, -5.3, CPU -13, -19 ms: both **on in the launcher** (`8ae8bed`). `VIEWS_BY_RESOURCE` (`d3ffe07`, buffer views kept per thread by host copy and description): 28 % hits (10,000 copied, 25,800 made over evicted ones a frame), frame +1.12 +- 0.65: off. Round 2 (`463fc78`): retirements counted in striped slots and a fresh table's readers kept in place (no switch: same work, less contention and no allocation per draw); `CBV_COPY_ONE` frame +0.09 +- 0.54, rec -4.4 +- 5.3, CPU -8 ms; debug layer clean; alone +0.50 +- 1.06, rec -2.8 +- 3.6 (a noisy run, frame mean 45 ms): the frame does not follow, off; `LISTED_CONSTANTS` frame +0.22, rec +2.0: off. That run's frame mean 40.6 ms against ~42 before | round 3 after the playtest |
| 7a | Small upload and shared buffers placed in 64 MiB blocks made once (12.4 #3: VIctory-lap 9e11324, another fork `pool/small.rs`): `HostList::upload` makes a committed, residency-waited buffer per upload on the recording and submitting threads. First the memory line's made counts over a minute. Built off (`3960d2b`, `VICTORY_SMALL_BUFFER_POOL`): here only 3.6 such buffers a frame are made (0.17 ms); in-run +0.09 +- 0.51 ms | no gain here, off |
| 7b | The driver's background shader work off while the world draws, on in menus and loading (12.4 #1: another fork, `D3D12_BACKGROUND=world`; upstream PR #4727 always off). Warm runs here show those threads nearly idle, so the gain is the 9-15 minutes after a translation change, and stability (device losses with it on, upstream); also keeps translation A/Bs fair | 24.9 -> 26.1 fps there, fresh translations | built off (`4f7746a`); chain 29: the log turns the work off at the world (11,006 draws) and allows it while loading; a launch A/B on fresh translations to do |
| 7c | Small ports (12.4 #6-8): wide textures detiled a band of block columns at a time (upstream PR #4545, 1.1-2.4x faster detile); a guarded texture's blind hash at most once a frame (foxhound 3ec2d19); placed-constant buffers held at reset go back to the pool (upstream PR #4319; only with `PLACED_SNAPSHOT`, which is off). Built off (`4f7746a`): `DETILE_BANDS` (byte-identical over 1,200+ layouts), `TEXTURE_BLIND_ONCE`, `PLACED_POOL`. Chain 29: picture whole; blind-once passes over only 2.4 checks a frame; in-run -0.39 +- 0.95 and -0.34 +- 0.94 ms (the player was downloading and writing a USB stick from 14:44: a noisy run, frame mean 48 ms) | off; rerun at the end |
| 7d | The same constant bytes filled once per list, slots re-pointed on the card (12.4 #2: another fork): the half `CBV_ONCE` lacked (+4.70 ms with the shared fill on the CPU). On the submitting thread, which has slack now. Built off (`cf6553b`, `VICTORY_CBV_ONCE_CARD`): no stale copies, in-run +0.58 +- 0.43 ms | worse here, off |
| 7e | Written-to textures refreshed by rows of layout blocks (12.4 #4: upstream PR #4808, `TEXTURE_ROWS`); measure the texture pass first: texture refreshes take 1.5-1.8 ms a frame on all threads together, about 1 ms of it reading, hashing and detiling (1 Dec) | under 0.5 | at the end |
| 8 | M4 (fence signals set early where no writeback was asked), M5 (large GPU writes to cached non-coherent memory left on the card). Counters (`7090eec`): 26 plain fence signals a frame, 21 behind bytes written back, 0.28 ms each from the landing's start; bottom-of-pipe writes carry flush 0x0 or 0x800, undecoded: M4 to the end (no safe rule). Cached non-coherent copy-back 0.14 MB and 0.08 ms a frame: M5 closed | M4 at the end; M5 closed |
| 9 | Hitches: the pipeline book in play, then `victory warm`; the 10 s pipeline wait. `-Warm` on the play cache found no book (the 30 Nov session ran with `PIPELINE_BOOK=0`): the session runs with the book on, `-Warm` after it | stutter, not fps | in the session |
| 10 | Wall items: the heap mirror's `SyncedHeaps` wait (4.8 %), `safe_copy`. The profile of 1 Dec 13:15 (launcher with the winners, `TAKE_BLOCKS`, `JOIN_HELD`): the submitting thread now waits 31 % of its samples (`release_held` 60 -> 27 %), so its work no longer sets the frame; moved behind the recording threads' items | up to 0.5 now | at the end |
| 11 | D4: content-keyed tables (#10), if D1 or D2 paid: neither did (D1 covered, D2 worse) | unknown | at the end |
| 12 | T4: helpers on a list of processors (one in-run, beside another batch) | 0.3-1 | to do |
| 13 | VRAM (`ROOM_REAL`/`ROOM_BY_BLOCKS` in a heavy scene, `SMALL_WHEN_FULL`, XMem one view per page, merge stripes) and memory (placed-texture records 2-5 MB/min; write-combined buffers barely used) | memory | to do |
| 14 | A5: texture queue by due frame, blocks made outside the pool's lock, heap-pass spans, landing limit once a batch | unknown | at the end |
| 15 | T6: the relay raised while the submitting thread waits, or the waiter lands flights itself | up to 0.5 | at the end |
| 16 | The submitting thread's helper join (`refresh_front`'s `wide_each`: 2.3 ms a frame of waiting, of which about 5-27 % reaches the frame; `ONE_JOIN` +1.09 ms) | up to 0.5 | at the end |
| 17 | M6: whole 64-byte lines merged for cached non-coherent memory only | 0.1-0.3 | at the end |
| 18 | `DRAW_MAP` (victory-rx580, 12.1 #5): one frame's draws written out; built earlier if an item needs it | diagnostic | at the end |
| 18b | From 12.4, not ranked there: draws that wait for a landing instead of being dropped for want of slots (naixue2233); LRU bounds on loose title-memory copies (Marvisak ab99a148, a device removal after 542 windows in a second of streaming); upstream's hardware ray tracing (PR #4693, a picture gain with rays on, not fps) | - | at the end |
| 19 | PGO (profile-guided optimisation of the runtime: a profiled build run in the world, then a build using the profile; branchy code such as `State::bind`/`tables` usually gains 5-15 %; needs the `llvm-tools-preview` rustup component, the player's OK to install). Done 1 Dec: a 300 s training run in the world with the instrumented build (18 profiles, 27 MB), the build with the profile against the same commit (`aebbd1f`) built plainly, 3 pairs: **-2.1 fps (-3.1 to -1.1), preparing +2.5 ms**: slower. Likely the instrumented build's very different timing (spins, waits) misled the layout. Not taken; target\diag rebuilt plainly. The rewrite-branch candidates remain | 1-3 (estimate) | PGO measured slower; rewrite candidates later |
| 20 | Bindless beyond constant buffers (D5) | - | parked |
| 20b | PlayStation button prompts (12.2), before the session at the player's request (1 Dec): `VICTORY_PROMPTS` auto/xbox/playstation, Sony pads read directly, the prompt movie rebuilt and handed over at the title's read; the brief's five commits. Merged (`3f83fa6`), `VICTORY_PROMPTS=auto` in the launcher; tests pass (clippy stops at victory-gpu's older lints, row 25) | built; checks in the session |
| 21 | **The player's session** (one hour, prepared build and settings; `VICTORY_AB=keys` flips three A/B switches in place): indoor reflections (`AMBIENT_REFLECT` vs `REFLECT_MOST`); blinkers with `WAITING_AGAIN`, `LAZY_TEXTURES=0`; hair edges with `EARLY_DEPTH`; the phone call's voice and audio by ear; `AMBIENT_ALPHA=4` indoors; the overlay at 50 %; the black-glass fix in play; flicker with `AMBIENT_TYPICAL_BOUND`; part 5 P3's foliage and ghosting with and without `-RayTracing`; `PAIRED_FOR` ghosting; bodies near people with `FILL_TITLE=1`; whatever rows 3-13 changed in the picture; far vehicles and boats turning flat lime green (with `WC_NO_BACK`, seen in cxchhh; if seen, Biskwit's narrower `WC_ON_CARD`, 12.4 #5, keeps most of its gain); the PlayStation prompts' checks 2-9 (row 20b) and how Settings > Controls labels are drawn | - | after the speed items |
| 23 | Docs (CHANGES, settings, cpu-switches) | - | with each batch |
| 24 | PCIe x8 run (a diagnostic; VBS, HAGS and SMT dropped 2 Dec) | - | later, if still relevant |
| 25 | Clippy's older lints (CI red); upstream PR #4635 (present pace) | - | later |

**Done in this list:** `HEAP_HOOKS` removed (slower, -0.8 fps; its generated site tables failed the asset policy; `4275911`). Chain 15's in-run groups (results in the log); the launch A/Bs of `HEAP_HOOKS` (-0.8 fps, slower), `GUARD_REST=500`, `HASH_WIDE`, `LOCK_SPREAD`, `JOIN_PARTS` 4 and `SUBMIT_FRAMES` 3 (no difference; all stay as they were); part 5's ports (precompiled compute pipelines on; `RELAY_EACH`, `TABLED_BITS` noise, off), pushed `8e5abac`. Measured in the old order: `CBV_IN_PLACE` (off), `TITLE_HIGHEST` (off), the repo watch (off but `WAIT_RESIDENT=textures`; two again in row 1), the copy-destination barriers and the driver stamp (on, `cf2513b`), T5 dropped (0.2 of 8 ms of resets off the reaper), `FILL_TITLE` (no frame cost; picture in the session).

### 12.1 The victory-rx580 fork (doc "VINA research: victory-rx580", 1 Dec)

`bymsec/victory-rx580` (`4eb021c4f`), Simo's build with 41 commits for an RX 580; 5-13 fps there and GPU hangs, so
not a speed source. Taken: #1 `FILL_TITLE=1` (row 3; the switch is here, never measured), #2 `TITLE_HIGHEST` (row
4), #4 the copy-destination barrier (row 16), #5 `DRAW_MAP` (row 7). Its #3 (`PRELUDE_OFF_LINE`,
`PRESENT_OFF_LINE`, `ONE_WALK` after `SUBMIT_SPLIT`) is already here and measured in chain 15 (the doc read
`7eaf5bf9`, before the merge): `SUBMIT_SPLIT` -2.07 ms and `ONE_WALK` -0.89 ms go on to chain 17, the two
`OFF_LINE` switches were noise. Not taken (the doc's reasons hold): the shared command allocators (AMD's driver),
the emulated mesh path, `PLACED_NORMAL` (here as `PLACED_FILLER`/`PLACED_CANONICAL`), the window grid,
`FREE_RESET`, `SKIP_WC_*`, the skip lists and quality cuts, the second-GPU frame generation, convenience items.

### 12.2 PlayStation button prompts (doc "VINA: PlayStation button prompts", 1 Dec)

A feature brief, not speed: `VICTORY_PROMPTS` (auto by default; xbox an exact no-op), Sony pads read over USB and
Bluetooth (upstream's `gameinput/playstation.rs`, `VICTORY_DUALSENSE` kept), and the title's prompt movie recognised
by its export names in `dstorage.rs`'s zlib-only path and rebuilt once with PR #937's `swf.rs` and
`prompt_glyphs.rs` (Kenney CC0 path data), copied only at the same length. No new crates beyond two windows-sys
features, nothing from the game in the repository, no build step, the Settings controller picture left for later.
Five commits in the brief's order; the in-game checks join the player's session.

### 12.3 The repo watch of 1 Dec, 00:04-06:04 Athens (doc "VINA repo watch: 1 Dec")

183 repositories read, 11 items ranked for this tree (none costs picture). Ported (row 4b and 16): Biskwit's page
mappings made aside (ba4528a, a305f3d, e4a238d, 8184782, 412ee35; on by default there from 8b99a1f), upstream PR
#4653's narrower heap rounds, another fork's `TAKE_BLOCKS`, naixue2233's dynamic slots given back aside
, upstream's `WAIT_RESIDENT=textures` (275044b), the full-card refusal before `VirtualQuery` (PR #3832, the
draw.rs half), another fork's AES texture digest, the high-priority direct queue (PR #4655), the COMMON hand-back
of placed copies (PR #4589 and two forks) and the pipeline library's driver stamp (another fork). Later: upstream
PR #4635's even present pace (smoothness, not mean fps; conflicts with `SEND_THREAD`), Hydra's `PLACED_TEXTURES`
RwLock (beside A4), Hydra's scoped global barriers (once the card is the wall), VIctory-lap's root-argument cache,
VIctory-xmem PR #47 (face confetti, if seen). Set aside as the doc says (already here, measured, or not this tree's
code).


### 12.4 The second repo watch of 1 Dec (doc "VINA repo watch: 1 Dec, 00:04-12:04 Athens")

182 of 183 watched repos read for the six hours after the 06:04 watch, checked against `4cf578d`. Eight items, none a
picture cost; their figures are the sources' own. Taken into the order above: #3 upload pool (row 7a), #1 background
shader work (7b), #6-8 small ports (7c), #2 constants once on the card (7d), #4 texture rows (7e), #5 `WC_ON_CARD` as a
session check (row 21), the three unranked leads (18b). Ranked here by the recording threads first: the profile of
1 Dec 13:15 has the submitting thread waiting 31 % of its samples. Set aside as the doc did (already here, measured, or
no figures): `SYNC_THREADS`, NVIDIA min/max forms, `LEGACY_PLAIN`, the sampler-place precompile, another fork's micro PRs,
upstream's memory-guard and 32 GB-host PRs, DLSS presets, early depth, `FILL_TITLE_FILLS`, another fork's sharded guards lock, native DXR forks,
naixue2233's other ports, mimalloc/LTO. Watch-list candidates (101Leafy/victory-leafy, Steenax6/VIctory-NVID,
Jineggegg/VIctory, x86/VIctory-NVIDIA's memory-class branch for M2/M5, and others) are the watch's own business.

### 12.5 Part 8: the frame's chain, the twelve fronts and the 2 Dec repo watch (2026-12-02)

**Found** (the test spot, new diagnostics): the card works 32 of 40 ms, 31 of them on the title's lists, and waits
7-11 ms for our submitting thread; the frame does not follow resolution; all of the title's barrier-group waits are
worth 0.3 ms; title memory on the card takes 2.4 ms off the card and nothing off the frame; the title never waits on
our completions. The wait chain each present came out of runs through the recording threads (~10.6 ms a frame of it)
and the submission on the title's thread (~8 ms) in turn: why every single cut since 30 Nov measured flat.

**Taken:** `ASYNC_SUBMIT` + `CBV_IN_PLACE` together (24.7 -> 26.6 fps, every round ahead), `INDIRECT_LEAN`,
`LDS_ATOMIC_SUB_LOOP` (the weather particles' update NVIDIA refused), the depth-plane twins' UAV barriers. Left off with
figures: CHANGES.md part 8 and cpu-switches.md section 24.

**Order from here** (speed first, measured against the new base):

| # | Item | Why |
|---|---|---|
| 1 | The wait chain again on the new base (`VICTORY_TIMELINE`, two windows) | which link sets the frame now: with both cuts one long frame ran 34 of 44.5 ms through the card, but 2 GB of windows on the card bought only +0.1 fps |
| 2 | The recording threads' bind (13 us of an indirect call's 15 us, 5,100 calls a frame) and the 560 list calls a frame over 50 us | the larger of the two CPU links |
| 3 | Shader switches never measured here, launch A/Bs from a prepared cache: `WAVE_MEETINGS_LEAN`, `DISJOINT_BARRIERS`, `WATERFALL_SHAPE`, `LEAN_EXCHANGES=3` | the card's 31 ms of title work, if it becomes the link |
| 4 | `GUARD_SHARDS` as a launch A/B against its parent | refreshes -0.5 ms in-run; the refactor's own cost unmeasured |
| 5 | The playtest: the weather pipeline made outdoors, the floor flashing (the twins' barrier fix), `TEXTURE_STAGE_SHORT` with a turning camera | picture checks the test spot cannot make |
| 6 | The ray-tracing route's freezes (`LIBRARY_PIECES`, `PIPELINE_WAITED_FIRST`, `_PREFETCH`, `_BURST_WAIT_MS`) and long-run memory (`PLACED_SHELLS`, `BLOCK_DRAIN`, `RESIDENCY_PRIORITY`) | built, off, unmeasured |

### 12.6 Part 9: the night of 2 Dec, and the order from here (2026-12-02)

**Taken:** `GUARD_SHARDS`, `HEAP_RECHECK_JOURNAL`, `TEXTURE_BACK_READ`, `WC_PIECES`, `RANGE_MEMO`, `LEAN_EXCHANGES=3`
(launcher, `7fccc4ab`). The final set measured 26.9-27.6 fps median at the test spot (lowest 5 % 26.3-27.0).
**Found:** the slow list calls are the 12,500 tables a frame made afresh past the end of the host's view heap (the
title's heap passes 1.2 M slots, the host's holds 500,000 in place); a cache of them (`FAR_TABLES`) loses (15 % hits:
new contents every frame). The card's shader switches, more view threads and `SUBMIT_FRAMES=2` move nothing; with the
night's set the wait chain alternates between the card (7-19 ms of a 28-29 ms chain) and the recording threads.

| # | Item | Why |
|---|---|---|
| 1 | ~~`DYNAMIC_SLOTS=393216` confirmed in 3 more rounds~~ done: 26.4 against 27.0 fps, off. Card windows retaken instead: `CARD_WINDOWS_MB=1024` in the launcher (+0.9 fps, `434d048c`) | the card sets the frame more often now |
| 2 | Small fills that wait 8-33 ms for a whole flight: built (`SMALL_FILL_ON_CARD`, off); in play 94 % stand behind a copy that `FORWARD_PLACED` covers: both for the playtest on F-keys | p95 hitches (0.05-0.1 a frame), in play only |
| 3 | Far tables made cheaper (views the driver makes: 1,182 a frame; views listed 1,308) | the recording threads' largest cost |
| 4 | The playtest: weather pipeline made outdoors, cloud holes (mask counters), floor flashing, the picture switches (`PACKED_WORD_STORE`, `SHADOW_RAYS_OCCLUDED`, `SAMPLE_MASK_RESET`) on F5-F7, the new overlay | what the test spot cannot show |
| 5 | Ray-tracing route freezes; long-run memory switches; SandBar's `PRESENT_PACE`; the guard-free set (M2). `ARENA_UPLOAD` ported but parked on local branch `parked-arena-upload`: the title's GPU reservation is no big refresh source here (its pages sent up: under 1.6 MB in the whole session) and the CPU writes its pages through other views untold (~160 faults a frame) | built or listed, unmeasured |

## 5. Log

| Date | What happened |
|---|---|
| 2026-11-29 | Plan written. Facts checked: `.min()` in `code_dword` (#1) present; `TEXTURE_HASH_EVERY` defaults to 8 and flips by `VICTORY_AB`; the launcher sets `INDIRECT_BATCH=2`; CPU-WORK-2's CA package does not cherry-pick cleanly alone (35 commits under it), but the whole branch fast-forwards `main` |
| 2026-11-29 | Batch 1: licences checked; CPU-WORK-2 and RAM-WORK merged, `POOL_FULLEST` off; defaults A/B clean; #1, P2, #44 ported and committed; #43 and #25 deferred; `WC_NO_BACK` lime-car lead added |
| 2026-11-29 | In-run A/Bs (600 s, two switches): `TABLE_COPY_ONE` made the default; #14 dropped; `REFRESH_MEMO` and #44 to a 900 s run. Hitch filtering dropped 6-7 of 20 phases (the scene's 15 fps cutscene stretches): confirmations use 900 s |
| 2026-11-29 | Batch 1 finished: #1 kept off (slower, more card memory); checkpoint by delays; docs (`CHANGES.md`, `cpu-switches.md` 14, `settings.md`) |
| 2026-11-29 | Batch 2 began. Profile of main (60 s): the submitting thread 83 % in `queue::execute`, about 30 % of it waiting (the title's own wait 13 %, helpers in `Spread::finish` 5 %, `Host::submit` 6 %); its work: shadow compare/update 11 %, `GetWriteWatch` 6 %, `copy_stale` 5 %, `card_dirty` 4.5 %, safe copy 3.7 %, heap 3.5 %. Contended locks under 0.4 %. A read-only review of upstream PRs ranked #1400, #1637 (parts 1-2), #1561, the rest of #1345, #1298 parts; #2175 not needed; much of #1345, #1298 and #1925 already here. Ported in parallel worktrees: #1637 + the rest of #1345; #1441 + #1298 (safe copy, recycle). Also in: P6, the idle-texture stamp, the staging lock (`2532a52`, `fe78228`, `10ae978`); P3 + P4 (`dccd32f`). #19 n/a |
| 2026-11-29 | CPU-WORK-2's `RELEASE_BESIDE` (the title's submit no longer prepares other queues' freed parts; `release_held` was 55 % of the submitting thread) and `FENCE_WAIT_EXACT`, 900 s: +0.74 +- 1.38 and +0.29 +- 1.41 ms of frame (workers were building during the run): both off. The two workers' ports merged (`432d7c4`, `5ede8e8`), six switches, all off; measuring two a run, 900 s |
| 2026-11-29 | Series of four 900 s in-run A/Bs (ms of frame): `SHADOW_FUSED_UPDATE` +1.08 +- 1.35, `STALE_LINEAR` +0.22 +- 1.35, `CARD_DIRTY_SHARED` -1.08 +- 1.22, `SAFE_COPY_AVX2` -0.91 +- 1.22, `RECYCLE_ONE_LOCK` +1.35 +- 1.33 (CPU +42 +- 14 ms a frame), `SUBMIT_ROOM` -0.39 +- 1.58, `BATCH_SPARES` +0.22 +- 0.93, `HEAP_LOOK_QUIET` +0.36 +- 0.93 (its third run: -1.69, -0.42, +0.36: off). Runs 3 and 4 overlapped a download on the PC (run 4's frame mean 54 ms, about 49 otherwise). Only `CARD_DIRTY_SHARED` and `SAFE_COPY_AVX2` lean faster: a second 900 s run. Each 900 s run resolves about +-1.2 ms; the scene's cutscene stretches are dropped as hitches (6-11 of 34 phases) |
| 2026-11-29 | Second 900 s run of `CARD_DIRTY_SHARED` and `SAFE_COPY_AVX2`: -1.66 +- 1.19 and +1.91 +- 1.28 ms of frame. `CARD_DIRTY_SHARED` (about -1.4 +- 0.85 over both runs, preparing -1.47 +- 0.99 in the second) made the default (`2f25eda`); `SAFE_COPY_AVX2` off (-0.91, then +1.91). A power cut stopped the PC before that commit; the edit, the build and the repository were intact. Batch 3 started: CPU-WORK-2's 16 switches for the title's threads, four a run, 900 s |
| 2026-11-29 | Batch 3: CPU-WORK-2's 16 switches for the title's threads, four a run, 900 s (ms of frame): `HLE_FAST_WAIT` -0.04, `XASYNC_SHARDS` +1.34, `XTASK_TIMER` +0.12, `HLE_FAST_THREAD` +0.13 (preparing -2.53 +- 0.85), `XTASK_LEAN` -0.62, `XTASK_MONITORS_ARC` -0.10, `SWEEP_BESIDE` -0.01, `XASYNC_WAIT_GONE` +0.83, `GUARD_OPEN_KB` +3.47 +- 1.48 (CPU +21), `GUARD_ADAPT` +0.20, `IO_UNLOCKED` -0.81, `DSTORAGE_BATCH` -1.43, `GUARD_BATCH` +0.13, `MAP_SAME_SKIP` -2.57 +- 1.15, `MAP_KEEP_SPLITS` +0.87, `MAP_BATCH` -0.89 (each about +-0.8 to 1.5). Confirmation of the two: `MAP_SAME_SKIP` -1.03 +- 1.21 with 0 views kept by it in the run (it acts on nothing here), `DSTORAGE_BATCH` +1.34 +- 1.18. None taken; no crash or device loss in any run. The rest of batch 3 does not apply to this scene (see its rows) |
| 2026-11-30 | Batch 4: R1-R4 merged (`47a28c3`, by a worker in its own worktree). The builder needed `VICTORY_FIRSTLANE_OWN=1` as well to run (3 programs refused otherwise); with both: 53 pipelines, 19.0 fps, no crash. One crash in the first cold builder-on run, not reproduced (bisected: each of R1, R2, R4 alone, all off, the pre-sweep build, and all on warm, all pass). Fat LTO in measurement |
| 2026-11-30 | Storage: my run folders in %TEMP% and `target/release` deleted (free space 42 -> 82 GB). Batch 5 triaged (6 of 46 to port); four workers porting in parallel (picture fixes; groups A, B, C). The fat-LTO A/B overlaps their builds |
| 2026-11-30 | Fat LTO: no gain. All four workers' branches merged (picture fixes, groups A, B, C); 24 GB more of A/B caches freed (133 GB free). The umbrella `VICTORY_SWEEP_LOW` measured in two 900 s runs |
| 2026-11-30 | The umbrella `VICTORY_SWEEP_LOW` (`OPEN_DONE`, `KEEP_GUARD_LOCK`, `FORWARD_PLACED`, `CBV_ONCE`) slows the frame by about 6 ms in two runs while the submitting thread prepares 2-4.5 ms faster. `FORWARD_PLACED`'s line: 8 fills a frame took a copy's bytes. Split run started. Doc 2 triaged (four port groups, settings #2, #3, P13, P20; decisions P8, P11, P18, R1) |
| 2026-11-30 | Split of the umbrella (900 s, four switches): `CBV_ONCE` +4.70 +- 2.07 ms of frame (+7.28 +- 1.43 with every phase), `FORWARD_PLACED` -1.54 / -1.11, `OPEN_DONE` -0.06 / -2.00, `KEEP_GUARD_LOCK` +0.12 / -1.44. `CBV_ONCE` taken out of the umbrella (`a2f0919`); the umbrella (three items) measured again with P7 and P10. Part 2's plan written |
| 2026-11-30 | The umbrella without `CBV_ONCE` (two 900 s runs): +0.11/+0.57 and -0.93/-0.67 ms of frame: no gain, so batch 5's performance items stay off. P7 and P10 cost nothing measurable (-0.45, +1.27; +0.20, +0.72) and are on (picture fixes). Part 2's four port groups started in parallel worktrees |
| 2026-11-30 | Part 2 ported by four workers in parallel and merged: groups A (`fa07285`), B (`806e505`), C (`0a69d91`), D (`62d3745`). The floor default lowered to 0.1. The watch tests fail about 2 of 20 parallel runs (`faults_that_go_by_the_bit_tell_the_same`, `faults_that_take_no_lock_tell_the_same`), which CI on Windows would see: to fix. Measuring: the umbrella (seven items) with `PLACED_SNAPSHOT` and `PLACED_ORDER`, two 900 s runs |
| 2026-11-30 | After part 2's merges (cold caches warmed): the umbrella with seven items -1.38/-2.35 and -1.11/-0.71 ms of frame (about -1.4 +- 0.7), `PLACED_SNAPSHOT` -0.35/-1.70 and -0.39/-1.01, `PLACED_ORDER` -0.59/-0.63 and -1.06/-0.13. `DIRECT_MEMO` acts: 52,993 of about 55,900 direct entries a frame left as the list had them. No crash or device loss. Splitting the umbrella next |
| 2026-11-30 | The umbrella split (900 s): `DIRECT_MEMO` -0.80/-1.11, +0.14/-1.76, -0.56/-2.45 ms of frame, CPU -22 and -27 ms a frame: on by default (`003098b`). `XMA_VOICE_BITS` -2.24/-1.74 then -0.02/-0.50, `WRITTEN_UNGUARDED` +0.01/-0.35, `UNDER_PARTS` +0.58/+0.02: off. Launch A/B of part 2 as a whole (`7ce7137` against `003098b`, three 300 s pairs): median fps -1.4 (-4.7 to 1.9, no clear difference; one new run at 19.7), lowest 5 % +0.7 (0.4 to 1.0), p95 frame -3.8 ms (-8.1 to 0.4); no warnings either build alone, frames at matching times the same picture (the largest differences are cutscene shots a moment apart). The settings at launch measured next |
| 2026-11-30 | Settings at launch (three pairs each): `FILE_BUFFERED=1` with `LAND_THREADS=6`, `UNDER_THREADS=8`: world -7.9 s (-10.7 to -5.0), fps 0.0; `FILE_BUFFERED` alone: world at 43-45 s against 51-67 s, so the launcher sets it (`4942c44`), the thread counts not. `CARD_STEPS=1`: +0.4 fps (-2.0 to 2.8), the launcher keeps 2. P13 and P20 not needed (no grey textures or vanishing faces seen). **Both lists done.** Open: the watch tests' race, the cold builder crash, `WC_NO_BACK`'s lime cars (no far traffic in the test scene). For the user: P8, P11, P18, R1, #24, #72. Next: a profile-led analysis of the whole codebase |
| 2026-11-30 | The user's decisions: P8 to build, P11 dropped for now, P18 skipped, R1 to compare with the builder already in (frame time and picture), #24 and #72 to try. Order: the codebase profile (running), then the title patches and R1 in parallel worktrees, P8 here |
| 2026-11-30 | The codebase analysis (section 7): the frame is set by the CPU; the title's root signatures declare every table volatile, so the table work stays; aligned constant views in tables are 1.5 % (reverted). Title patches and R1 merged off; launch A/Bs running: `TITLE_SUBMIT_MERGE`, the streaming patches, R1 against the builder |
| 2026-11-30 | Launch A/Bs, 3 pairs, warm: #24 `TITLE_SUBMIT_MERGE` +0.8 fps (-2.8 to 4.4), #72 (ring 32, job caps 2, pump retire) -0.6 fps (-4.7 to 3.5): no gain, both stay off. R1 against the builder with rays traced (`BVH_MISS=0`, `-RayTracing`): -0.3 fps (-3.6 to 3.0), the same speed; the builder alone left a dark brown smear over the house wall for a whole run in one run of four (region mean 47 against 70), R1 in none. R1 kept (off by default). P8 seen in both: the interior floor through the window reflects grainy sky blue (rays that miss indoors get the sky) |
| 2026-11-30 | Section 8 written: every idea of the three studies toward 30 fps. T1 (`PLACED_SHARED`) and T3 (`TITLE_AFFINITY=spread`) built and measuring |
| 2026-11-30 | Part 3 triaged into section 9. Checked here: #6 is real (twins off, a second view made of every buffer view in lists' tables); #11 VBS running, HVCI not; HAGS not set. #7 targets the same drain as T1. P13 is the P8 floor. Section 7's "no GPU-read-only memory" corrected by #24 |
| 2026-11-30 | Part 3.5 triaged into section 9.5: no memory rewrite (in-place title memory measured slower on discrete cards); PR #3102's discrete-card mode to watch after #1; a PCIe x8 run joins the deferred system settings |
| 2026-11-30 | `PLACED_SHARED` off (worse twice: +6.64, then +1.94 ms with one copy a list). Spread kept in the launcher. #6 done (no fps change). P1 (BC7 indices), P2 (face programs' shared memory), P4 (upload guard) ported; A/B with captures running |
| 2026-11-30 | Part 3.5's Leila section triaged (9.5.1): L1 sweep every 15 s to port; L2 HDR clamp and L3 `s_min`/`s_max` SCC given to the translator worker; L4 null view size to check with #25 |
| 2026-11-30 | P1, P2, P4 against the build before them: +0.3 fps (-0.5 to 1.0), no errors, no warning of one build only, captures alike: kept. Merged: P3 (`6b25977`), #25, #24, part 3's P8 (`8de0ec9`, all off), P7, P10, L2, L3 (`ea7244e`, on); L1 (`7059853`, `24a0fc8`: commit under 4 GB also counts as pressed). `lower.rs` past the size policy: its tests moved (`925e855`). Running: merged main against `0ea02f6` with captures, then `NULL_COPY`, `GPU_READ_ONLY_NO_BACK`, `BATCH_SPARES` in-run |
| 2026-11-30 | Part 4 triaged (section 10). Checked here: P1's clamp bug present (fixed in the work tree), P4's tiling message in every run, P5's four emitters refused every run. Thin lists to be tried with `DYNAMIC_SLOTS=393216` |
| 2026-11-30 | Merged main (translator fixes on) against `0ea02f6`: +0.1 fps (-0.3 to 0.5), captures alike. In-run: `GPU_READ_ONLY_NO_BACK` -1.50 +- 0.54 ms (to a launch A/B), `NULL_COPY` -0.50 +- 0.55 (noise, off), `BATCH_SPARES` +0.85 +- 0.55 (worse, off). Built and committed: the test runtime (`79db605`, gpu 624/0, shader 322/0), the fingerprint (`60a5228`), part 4's P1-P5 and #3, part 3's P5 (`PAIRED_FOR`), P11, P12, Leila's L4 and legacy multiply-add. Found: 14 compute pipelines refused by the driver every run since 27 Nov (64-lane waves kept), among them both water light programs |
| 2026-11-30 | Part 4's addendum triaged (10.1): A1 `INDEX_HEAP_SPANS` to port next, A2 confirms #3 (in-run next), A3 `COPY_SCOPED` after A1, A4 after a `PLACED_CACHE` miss count. P1 against the build before it: -0.1 fps (-0.5 to 0.2), no warning of one build only |
| 2026-11-30 | Played session from a new game (section 11): 33 ms a frame + 3.7 us a draw; the wall is the submitting thread inside `queue::execute`; video memory near full. Order revised (section 11); mimalloc on (`1a60ceb`); A1 merged; `card_dirty` walks only touched copies (`bdfc82b`); `GPU_READ_ONLY_NO_BACK` on (+1.2 fps, `60e6bb2`). Caches cleaned (163 GB) |
| 2026-12-01 | Section 12: the whole list. Thin lists parked (picture, n.s.); constant-buffer tables in place next (34,000 of 51,000 tables a frame made afresh for a CBV). 23 ports merged and built, smoke runs clean; tested commits pushed to `efc7255` |
| 2026-12-01 | Chain 16: the part 5 merge and `CBV_IN_PLACE` pushed (`8e5abac`; precompiled pipelines on, smoke clean). Launch A/Bs: `HEAP_HOOKS` slower (-0.8 fps), `GUARD_REST=500`, `HASH_WIDE`, `LOCK_SPREAD`, `JOIN_PARTS` 4, `SUBMIT_FRAMES` 3 no difference; `RELAY_EACH`, `TABLED_BITS` noise in-run. `CBV_IN_PLACE` +0.7 fps n.s.: the CBV tables now fall past the in-place end (13,400 a frame); trying fewer dynamic slots |
| 2026-12-01 | Section 12 rearranged (speed first, then the player's session, then the rest). Two docs triaged: victory-rx580 (12.1: `FILL_TITLE=1`, `TITLE_HIGHEST`, `DRAW_MAP`, the copy-destination barrier) and the PlayStation prompts brief (12.2) |
| 2026-12-01 | `HEAP_HOOKS` removed (the player's choice over a policy exception). The repo watch of 00:04-06:04 triaged (12.3): ten items given to three workers in worktrees, off by default |
| 2026-12-01 | Chain 19: `CBV_IN_PLACE` with 262,144 dynamic slots -0.3 fps (off); `ONE_WALK`, `TEXTURE_START_HOT`, `TITLE_HIGHEST=-1` off; `FILL_TITLE` no speed change (a picture check). The three workers' branches merged and built; tests pass after `d1f8e8a`; clippy's older victory-gpu lints still fail CI |
| 2026-12-02 | Twelve fronts merged (card timeline, barrier census, card waits, indirect counters, RAM, pipelines, shaders). The frame's wait chain found: recording threads and the title-thread submission in turn; the card 7-11 ms idle, barriers 0.3 ms, windows on the card nothing. `ASYNC_SUBMIT` + `CBV_IN_PLACE` together +1.9 fps, in the launcher with `INDIRECT_LEAN` |
| 2026-12-02 | The repo watch of 1-2 Dec: four ports (the depth-plane twins' barriers, the LDS atomic loop on, `TEXTURE_STAGE_SHORT` and `GUARD_SHARDS` off). History rewritten upstream of this work; local commits moved onto it and pushed (`16c0745c`). Section 12.5 is the order now |
| 2026-12-02 | Part 9 (night): six cuts on in the launcher (`7fccc4ab`); the slow list calls traced to tables past the host heap's end; `FAR_TABLES`, `GUARD_PAGES`, `HEAP_PASS_AHEAD`, `WC_NO_BACK_KB=64`, `SUBMIT_FRAMES=2` and the card's shader switches measured and left off; the overlay panel; section 12.6 is the order now |
| 2026-12-02 | Morning: `CARD_WINDOWS_MB=1024` in the launcher (27.3 -> 28.15 fps); `SMALL_FILL_ON_CARD` (with the chain its random test found) and `PLACED_READS_TITLE` built, off; `FORWARD_PLACED`, `DYNAMIC_SLOTS=393216` measured and left off; the playtest cache prepared |
| 2026-12-02 | The owner dropped the system settings (VBS or the hypervisor off, HAGS on, SMT off): users can't be expected to change their Windows settings, and a gain from them would not be the runtime's own. Only the PCIe x8 run stays, as a diagnostic for later |
