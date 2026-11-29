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
  [CPU-WORK-2-STATUS.md](https://github.com/Aspect12/VIctory-NVIDIA-Aspect/blob/CPU-WORK-2/docs/CPU-WORK-2-STATUS.md)).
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
| #28 | Indirect batch scratch buffers to a pool (#1441); this tree uses `INDIRECT_BATCH` | Memory lines over a long run | todo |
| #19 | `VICTORY_CARD_BUFFERS_MIN_MB=1` (setting) and #641's `_MIN_KB` | One run each side | todo |
| P1 | The card full: a small level, not a neutral or old texture; grows back. Taken as one set (cxchhh, without `POOL_FULLEST` unless it is measured) | Captures indoors (black models, faces); VRAM | todo |
| P8 | Frame generation re-armed after menus; DLSS past the budget not a failure | Manual check with frame generation on | **n/a**: this tree has no Streamline (DLSS frame generation); frame generation here is the driver's Smooth Motion |
| P3, P4 | Violet and magenta probe values dropped; hue check | Captures in the scenes named, by eye | todo |
| P6, P7, P10-P12 | Tail mip tiling; rechecks of rewritten and part-mapped textures; exact buffer copies a slot binds; the placed-view rule | Captures | todo |
| recording threads | Whatever the batch 1 checkpoint names in `bind`/`tables`/`readable`, from this tree's own profile | In-run A/B | todo |
| #52, #36 | TextureQueue writes batched across descriptor copy paths; dense TextureQueue (only if the profile shows the queue) | In-run A/B | todo |
| checkpoint | Profile; a 4-pair `ab.ps1` of batch 2's defaults against batch 1's | 1 h | todo |

### Batch 3: the submitting thread, streaming, GPU time (gated by the checkpoints)

Take these only where a checkpoint shows their thread or the card limits the frame.

| Item | What | Gate | Status |
|---|---|---|---|
| #29 then #3 | Lock-free page results (#1400), then a 64-stripe shadow merge lock (#1561) | `PAD_US` passes through ≥ 30 % | todo |
| #2 | #1442 with #2175's wiring, if `REFRESH_MEMO` leaves the cost | Same | todo |
| #4, #5 + #10, #6 | AVX2 compare; CARD_WORK split + GPU-write dedup; safe copy and planning | Same | todo |
| #15, #20 | Parts of #1449 and #1925, each behind its own switch | Same | todo |
| #9, #18 | Page-mapping copier beside the title; 2 MiB sections. First compare with CPU-WORK-2's `MAP_*` | Streaming stalls on camera turns | todo |
| #50, #56 | Blocks made ahead; decompress workers at low priority | Camera-turn hitches | todo |
| #71 | DirectStorage wake one worker, oldest batch first | CPU of DirectStorage workers | todo |
| #47, #48, #37 | Clamp scan, barrier fold, narrow barriers | The card busy ≥ 90 % | todo |
| #16 | Present queue, against this tree's asynchronous present | `Present` waits in the profile | todo |
| #7, #8 | Small textures at 4 KiB (#1491 + #1543 + #1264 together); streamed-out copies first | VRAM pressure here | todo |

### Batch 4: opt-in features and decisions for the user

| Item | What | Why it waits | Status |
|---|---|---|---|
| R1-R4 | The ray-tracing structure builder on NVIDIA (nightmarecatt) | About 10 fps outdoors: an opt-in quality mode, not a default | todo |
| #24, #72 | Title patches (submission merge; streaming ring and caps) | They rewrite the title's code in memory at fixed offsets of build 1.0.2.1: confirm the build, decide on a patch framework | decision |
| #75 | Fat LTO, one codegen unit | Build time; measure once | todo |
| P5 | Reflection stand-in without rays | A stand-in: by eye, with the user | decision |
| P13 | Empty vehicle palettes fall back to palette 0 | Only if lime cars show here | n/a until seen |

### Not planned

These are out:
- the list's "Do not take" sections;
- items for hardware this PC is not: 8 and 16 GB cards and small RAM (#13, #17, #42, #58), hybrid Intel CPUs (#21);
- #11, unless ray tracing is on;
- #27 and #65 (Reflex), unless the launcher's profile uses Reflex.

Port any of these only when cheap, with no measurement here, and say so.

## 5. Log

| Date | What happened |
|---|---|
| 2026-11-29 | Plan written. Facts checked: `.min()` in `code_dword` (#1) present; `TEXTURE_HASH_EVERY` defaults to 8 and flips by `VICTORY_AB`; the launcher sets `INDIRECT_BATCH=2`; CPU-WORK-2's CA package does not cherry-pick cleanly alone (35 commits under it), but the whole branch fast-forwards `main` |
| 2026-11-29 | Batch 1: licences checked; CPU-WORK-2 and RAM-WORK merged, `POOL_FULLEST` off; defaults A/B clean; #1, P2, #44 ported and committed; #43 and #25 deferred; `WC_NO_BACK` lime-car lead added |
| 2026-11-29 | In-run A/Bs (600 s, two switches): `TABLE_COPY_ONE` made the default; #14 dropped; `REFRESH_MEMO` and #44 to a 900 s run. Hitch filtering dropped 6-7 of 20 phases (the scene's 15 fps cutscene stretches): confirmations use 900 s |
| 2026-11-29 | Batch 1 finished: #1 kept off (slower, more card memory); checkpoint by delays; docs (`CHANGES.md`, `cpu-switches.md` 14, `settings.md`) |
