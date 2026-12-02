# CPU-WORK switches: what each does, and how to check it

Branch `CPU-WORK` implements the findings of [cpu-research.md](cpu-research.md). Each finding sits behind a
switch. Most are off by default; the eight that gained in the title are on since the merge (below), and
`VICTORY_WIDE_OWN` and `VICTORY_PLACED_WAITS` were on before.

The work was done on a Linux PC without Windows or a card, and measured afterwards in the title on the PC below.

## Measured on the PC (2026-11-29)

RTX 5070, Ryzen 7 7700 (8 cores), 31 GB, Windows 10 19044, Series S 1080p, warm cache, from a copy of the same
save in the world. Each switch was switched every 23 s in a 600 s run with two others (`VICTORY_AB`), and its effect
fitted per phase against the scene's load (draws a frame); ± is one standard error. A deliberate delay of the
submitting thread (`VICTORY_PAD_US=100`: +3.41 ms there) lengthened the frame by only 0.99 ms: about 30% of what
is taken off that thread reaches the frame here, because the title's own work is nearly as long.

**On by default since the merge** (each `=0` turns it off; `VICTORY_HELPER_CPUS=0`):

| Switch | Frame ms | Submitting thread ms | Checks |
|---|---|---|---|
| `VICTORY_WC_NO_BACK` | -2.20 ± 0.14 | -4.09 | frames at the same times as without it match; no stale copies (`VICTORY_REFRESH_CHECK=1`); opening cutscene not checked |
| `VICTORY_SEND_DMA` | -0.67 ± 0.40 | -0.80 (card idle -1.21) | no stale copies; debug layer clean |
| `VICTORY_PLAN_ONCE` | -0.45 ± 0.27 | -0.13 | no stale copies |
| `VICTORY_QUEUE_DUE_KNOWN` | -0.43 ± 0.30 | -0.13 | |
| `VICTORY_REFRESH_SCRATCH` | -0.43 ± 0.17 with the others on (alone +0.08) | -1.16 | |
| `VICTORY_TEXTURE_IN_PLACE_READ` | -0.36 ± 0.18 | +0.05 | no stale copies; frames whole |
| `VICTORY_RESET_ASIDE` | -0.30 ± 0.30 | -0.54 | debug layer clean |
| `VICTORY_HELPER_CPUS=auto` | -0.26 ± 0.17 | -0.33 | |

Together (the first seven on): the frame 47.5 -> about 44 ms. `VICTORY_PLACED_WAITS`, on before, costs about
0.2 ms and stays on (a correctness fix). `VICTORY_WIDE_OWN`, on before: no difference either way.

**Faster on the submitting thread, not in the frame** (left off): `VICTORY_SEND_THREAD` (-1.22 ms there; no failures
or device losses in 14 switches), `VICTORY_CARD_RECORD_SEND` (-3.4 ms there with the send thread),
`VICTORY_HELPER_PRIORITY` (-1.07 there, the frame +0.20 alone and +0.68 with the others: the title's threads lose
the CPU), `VICTORY_TEXTURE_HASH_EVERY=64`, `VICTORY_TEXTURE_HASH_BEHIND`, `VICTORY_FLUSH_BESIDE`.

**Rejected:** `VICTORY_REFRESH_STAMPS` (its `=check` mode found 1-5 stamped looks a frame differing from the journal:
it would leave needed refreshes out); `VICTORY_GUARD_HOT` (+4.88 ms); CPU-WORK's own `VICTORY_ALLOCATOR_TRIM` (+8 ms
in the phase it turns on; main's allocator trim from the RAM branch is the one in use); `VICTORY_WIDE_PROBE_US`
(+1.02), `VICTORY_PASSES_HOT` (+0.79), `VICTORY_SEND_COPIED_FIND` (+0.77), `VICTORY_PLACED_SNAPSHOT` (+0.73),
`VICTORY_TEXTURE_SKIP_HASH` (+0.56), `VICTORY_DIRECT_CONSTANTS` (+0.33), `VICTORY_LAZY_COMPARE_MB` (preparing +0.49),
`VICTORY_SEND_FUSED`, `VICTORY_NOTHING_NEW_BATCH`, `VICTORY_HELPER_OFF_SIBLING`.

**No difference** (within about ±0.3 ms): the other A/B switches of sections 2 to 10, `VICTORY_CARD_DETILE` included
(its shader compiled and ran). Not measured: the switches read once (`VICTORY_TEXTURE_XXH`, `VICTORY_WIDE_THREADS`,
`VICTORY_CARD_MERGE`, the shader switches, `VICTORY_HEAP_WARM`, the UMA switches, `VICTORY_REBAR_COPIES_MB`,
`VICTORY_MESH_LAUNCH` and the others marked "no"), and `VICTORY_ASK_SHARED` and `VICTORY_ASYNC_PRESENT`, which need
`VICTORY_ASYNC_SUBMIT=1`.


Switches marked **A/B** can be flipped while the title runs:
`VICTORY_AB=23,<switch>[,<switch>...]` in a diagnostics build ([testing.md](testing.md)). The others are read
once: compare two launches (`scripts/ab.ps1`, or `autotest.ps1` twice with `-More`). Most switches add a frame
line that says what they did.

## Before turning everything on at once

The switches were written by separate passes, then merged. Where two meet, the merge made one give way, or
checked by reading that both can be on. But nobody has run them together. In the title, measure each group alone
first, against draws a frame (a faster phase with fewer draws fails). Then turn on what gained. Start each check
with the picture: captures, `VICTORY_REFRESH_CHECK=1`, and for queue changes `VICTORY_D3D12_DEBUG=1` once.

Suggested order:
1. Measuring tools.
2. The helper pool.
3. Refresh checks.
4. The write watch.
5. Sending.
6. Card copies.
7. Textures.
8. Card-side work.

## 1. Measuring

| Switch | Default | A/B | What | Check |
|---|---|---|---|---|
| `VICTORY_PAD_US=<us>` | 0 | yes (100) | A deliberate delay at the end of each submission's preparing (diagnostics only). The frame should grow by about 28 x the delay if this thread is the limit | the frame-rate line against "delay asked for" |

## 2. Helper pool (`shadow::wide`, `cores.rs`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_WIDE_OWN` | **on** | yes | A caller waiting for its helpers runs only its own call's jobs, not the relay's | Blueyes caada68 | "work spread over helpers" line |
| `VICTORY_WIDE_PROBE_US=<us>` | 0 | yes (100) | Items done alone before any helper is woken | Kemerd `REFRESH_PROBE_US` | calls done alone |
| `VICTORY_WIDE_TWO_ENDS` | off | yes | The caller takes from the back, the helpers from the front; textures go largest first (always) | VIctory-lap 6a3fef39 | wait after own part |
| `VICTORY_WIDE_WAIT_SPIN=<us>` | 0 | yes (50) | The caller alone waits awake for its last job | El1xr 65acbc8a | waits over 100 us |
| `VICTORY_WIDE_CHAIN` | off | yes | One helper woken; each wakes the next while work remains | upstream | "helpers per frame" line |
| `VICTORY_WIDE_THREADS=<n>\|auto38` | quarter, 2-6 | no | Helper count; `auto38` is upstream's 3/8 (6 on a 7700) | upstream 64d4931 | separate launches |
| `VICTORY_HELPER_PRIORITY=1..3` | 0 | yes (2) | Helper priority, set before each job (3: time-critical) | upstream 80c70b7 | refreshes ms |
| `VICTORY_HELPER_CPUS=auto\|<list>` | **auto** | yes | Helpers kept to processors the title does not pin | Biskwit; research 11 | |
| `VICTORY_HELPER_OFF_SIBLING` | off | yes | A helper on its caller's SMT sibling stops taking items | research 11 | |
| `VICTORY_PASSES_HOT=<us>` | 0 | yes (200) | Helpers stay awake while a submission is prepared | upstream | per-pass cost |

`VICTORY_HELPER_CPUS` also has one effect when off: the processor masks the title asks for are recorded, and logged
when the set grows.

## 3. Refresh checks and flush order (`host.rs` `Batch`, `shadow.rs`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_REFRESH_STAMPS=1\|check` | off | yes | A refresh whose copy was stamped clean and whose pages were not noted since is dropped, with no lock | fpPS4; Biskwit | run `=check` first: the differing count must be 0 |
| `VICTORY_NOTHING_NEW_BATCH` | off | yes | Up to 32 "nothing new" checks under one journal read; single-page fast path; lookup caches | upstream PR 1373, 1278 | refreshes ms |
| `VICTORY_TITLE_RANGE` | off | yes | A title copy flushes only the refreshes it overlaps (other views included) | VIctory-lap, naixue2233 | `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_COPY_SCOPED` | **on** | yes | A title copy or a copy at its place forgets only the copies refreshed ahead whose range it touches (other views' pages whole), while the submission's one asking stands; `Step::Run` and too many views forget all. In-run here -0.51 ms of frame, preparing -1.31 ms (another fork: -2.2 ms median, RX 6800) | Another fork | frame line "VICTORY_COPY_SCOPED", `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_DECLARE_ACROSS_LISTS` | off | yes | A repeated declaration of shader writes in one submission is skipped | Kemerd | |
| `VICTORY_BATCH_DECLARED` | off | yes | Declared ranges gathered as the steps run; `joined()` in place | upstream PR 1345 | |
| `VICTORY_SEND_COPIED_FIND` | off | yes | Card copies found by start, not a walk of all | Kemerd | |
| `VICTORY_ONE_JOIN` | off | yes | One wait for helpers per submission: refreshes are handed over and waited for only before title writes, shader use, snapshots and sending. Measured 2026-11-30: -0.15 +- 0.80, then +1.09 ms of frame; stays off | RPCS3 offload; research 16 | captures, `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_FLUSH_BESIDE` | off | yes | The last flush runs on its own thread while preludes are recorded | El1xr 4c9f4e9b | |
| `VICTORY_RESET_ASIDE` | **on** | yes | A list's prelude is reset with the list, off the submitting thread | El1xr 5875dfcc | `VICTORY_D3D12_DEBUG=1` once |
| `VICTORY_COPIED_SHARED` | off | yes | `Shadow::copied` read under a shared lock | El1xr 604d1212 | |
| `VICTORY_HEAP_SYNC_FIRST` | off | yes | The heap-record round begins when a late submission takes the lock | upstream f1edd66 | "ranges held" waits |
| `VICTORY_PLAN_ONCE` | **on** | yes | The card-step plan made once a submission | Biskwit | |

## 4. Write watch (`watch.rs`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_WATCH_HOT` (+ `_AFTER=8`) | off | yes | 64 KiB pages written at each of the last 8 askings are left out of the kernel asking and noted written whole | Box64, KVM | `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_GUARD_HOT=<ms>` | off | yes (50) | Guard blocks written every frame stay open longer | upstream 71fb272 | faults a frame |
| `VICTORY_ASK_EARLY=<ms>` (+ `_MIN=16`) | off | yes | The early-asking thread; the frame line now says why it skips pieces | (existing) | |
| `VICTORY_ASK_EARLY_ONCE` | off | yes | Early asking aims at pages written once, not hot ones | KVM docs; research 19 | |
| `VICTORY_ASK_SHARED` | off | yes | A submission skips ranges asked after it was queued (needs `VICTORY_ASYNC_SUBMIT=1`) | VIctory-lap c403372, 3dc581c | `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_ASK_AHEAD_NEXT` | off | yes | After a submission's refreshes, its ranges are asked again on a thread of its own | RustXenon PR 167 | asking ms |
| `VICTORY_ASK_SERIAL` | off | yes | One resetting kernel asking at a time (a reported kernel race) | upstream PR 38 review | stale counts |

## 5. Sending (`host/sender.rs`, `host/send.rs`, `safecopy.rs`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_SEND_THREAD` | off | yes | Late submissions sent by `victory-send`; every other queue use drains it first | El1xr a8c53e97, tapin d86d0ebb | 20+ cold starts without device removal |
| `VICTORY_CARD_RECORD_SEND` | off | yes | The card copies' lists recorded on the send thread (needs `SEND_THREAD`) | El1xr fe16a092 | debug layer once; captures |
| `VICTORY_SEND_ONE_PASS` | off | yes | `send::take` planned in one walk (same output, tested) | LowStutter e4d5707, PR 1345 | |
| `VICTORY_STREAM_COPY` | off | yes | Streaming stores into write-combined upload memory | research 10 | `copy_costs` test on the PC |
| `VICTORY_SEND_DMA` | **on** | yes | The copy engine moves the sent bytes; CPU-side writers wait for it (gives way to `CARD_MERGE`) | research 06 stage A | waits near 0; captures |
| `VICTORY_SEND_FUSED` | off | yes | Refreshes write changed runs into the send memory while in cache | research 10 | runs falling back |
| `VICTORY_UNDER_MASKS` | off | yes | Changed words under shader writes sent as one mask per 4 KiB | Biskwit 649f5df | captures |

## 6. Card copies (`card_before`, `host/lazy.rs`, `host/card_table.rs`, `host/ring.rs`, `wc.rs`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_LAZY_COMPARE_MB=<MiB>` (+ `VICTORY_LAZY_NARROW`) | 0 | yes (64) | Big card copies compared where written lately plus a rotating sweep | Neo 8556a378, upstream PR 501 | captures; a first write lands up to one sweep late |
| `VICTORY_CARD_INDIRECT` | off | yes | The hash and compare passes as one `ExecuteIndirect` a list | research 16 | debug layer once; card ms |
| `VICTORY_RESULT_RING` | off | yes | The compare's result area as a ring | El1xr cd42d77f | |
| `VICTORY_WC_NO_BACK` (+ `_KB=1024`) | **on** | yes | Shader results of 1 MiB or more in write-combined title memory stay on the card | El1xr 00950ac4, upstream | **mandatory** captures of the opening cutscene and a route (upstream went near-black) |
| `VICTORY_CHANGED_RUNS` | off | yes | Changed bytes found 64 at a time as a mask (tested against the byte walk) | RipcuBAN | |
| `VICTORY_HEAP_WARM` | off | yes, but run it alone | The view heap's host copies made on the loading screen | El1xr 0d40ef1a | first world frame over cold starts |
| `VICTORY_CARD_MERGE=1\|2` (+ `_KEEP`) | off | no | Carded copies opened in place and refreshed by a compute pass on the card | research 06 stage B | `VICTORY_INPLACE_PROBE=2` first; captures |

## 7. Textures (`texture.rs`, `texture/`, `victory-formats`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_TEXTURE_HASH_EVERY=<n>` | 8 | yes (64) | Turn-hash interval of guarded textures | VIctory-lap | late changes through other views |
| `VICTORY_TEXTURE_XXH` | off | no | An XXH3-style digest | PCSX2, PPSSPP | |
| `VICTORY_TEXTURE_COOL` (+ `_FRAMES=16`) | off | yes | A hot texture that stopped changing is hashed once a frame | PPSSPP | intro videos, loading animation |
| `VICTORY_TEXTURE_SKIP_HASH` | off | yes | No hash first when a change is near-certain | PCSX2 | captures |
| `VICTORY_TEXTURE_PIECES` | off | yes | Big textures detiled in bands on the helpers (needs `WIDE_OWN`) | Blueyes | |
| `VICTORY_TEXTURE_PARTIAL` | off | yes | Only the written blocks detiled (tested byte for byte) | PCSX2, Azahar | captures of streaming |
| `VICTORY_TEXTURE_HASH_BEHIND` | off | yes | The blind hash on two threads of its own | El1xr 30ae8217 | |
| `VICTORY_TEXTURE_WB_STAGING` | off | yes | Staging in cached system memory | research 08 | |
| `VICTORY_TEXTURE_IN_PLACE_READ` | **on** | yes | Committed watched textures detiled in place | research 08 | |
| `VICTORY_CARD_DETILE` | off | yes | Detiling in a compute shader on the card (all modes the CPU detiler has; tested byte for byte in Rust) | Xenia, RPCS3 | the shader compiles (logged); captures; debug layer |
| `VICTORY_TEXSPK_PASS_MS=<ms>` | 0 | yes (8) | A time budget for the texture pass | upstream | a texture can show a frame late |
| `VICTORY_QUEUE_MARKS` | off | yes | Lock-free marks for the texture queue (part of upstream 2ff3e4a) | upstream | |

The all-zero scans in `texture.rs` now check 64 bytes at a time, with no switch: the answers are the same.

## 8. Card-side work (shaders; read at translation, so compare two launches)

| Switch | Default | What | Source |
|---|---|---|---|
| `VICTORY_WATERFALL_SHAPE` | off | Waterfall loops proven read-only by their shape run as one pass | Neo 37b0ace, LowStutter d780a1f |
| `VICTORY_DISJOINT_BARRIERS` | off | LDS barriers between writes proven disjoint are left out | VIctory-Hydra |
| `VICTORY_GUARDED_DESCRIPTORS` | **on** (2026-11-30) | The descriptor tracer counts an access's own EXEC guard, so the glass transmission program (2da4beb386509b77) gets its 32-lane form: the black-glass fix | edsuuu; trustno1-coder 545f89019e |
| `VICTORY_MESH_LOOP_EXITS` | **on** | A mesh loop closed by a jump stops at the limit through its own exit, not a `ret` | trustno1-coder 6bbb6bca |
| `VICTORY_NAN_SCRUB_STORE_INF` | **on** | Under the NaN scrub, image stores keep their infinities (the sun's black disc) | vilocity 767369a1; another fork |
| `VICTORY_HDR_CLAMP` | **on** | Colour exports held to +-65,024 after the scrub; NaN written as it is | Leila 0011, 0013 |
| `VICTORY_SCALAR_MINMAX_SCC` | **on** | `s_min`/`s_max` set SCC when the first source wins | Leila 0011 |
| `VICTORY_LSHL_ADD_SCC` | **on** | `s_lshl{1..4}_add_u32` set SCC to their carry | ReVIctory 9c99926 |
| `VICTORY_CVT_SATURATE` | **on** | Float-to-integer conversions clamp their operand first | ReVIctory a892756 |
| `VICTORY_DIV_FIXUP_ZERO_FIRST` | **on** | `v_div_fixup_f32`'s zero cases before a NaN quotient | cool_fox 2b2b00fa; trustno1-coder feb90ade |
| `VICTORY_NULL_VIEW_SIZE` | **on** | A null view's size fields read as one texel and one level | Leila 0011 |
| `VICTORY_LEGACY_FMA` | **on** | The legacy multiply-add fused, sources flushed, a zero factor +0 | Leila 0011 |
| `VICTORY_WATER_ALL_WRITE` | **on** | Every lane stores the water's tiled light column | foxhound 85b56b99 |
| `VICTORY_WATER_LOCAL_PLAIN` | off | The water's tiles with lamps take the plain list (drops their glow in the water's volume) | foxhound 85b56b99 |
| `VICTORY_PAIRED_FOR=<hash>[,..]` | none | Wave64 programs named take the paired form first | Another fork |
| `VICTORY_LDS_BOUNDS_EXEMPT=<hash>[,..]` | the face network's 25 programs | Programs whose LDS accesses are not bounded to their header's size; `=0`: none | trustno1-coder 9eb44fa6 |

All of these are in the shader cache's key, so each setting has its own cache. Measure warm runs only, by card time.
The rows from `VICTORY_GUARDED_DESCRIPTORS` down (2026-11-30) are correctness fixes, judged by tests and captures, not card time
([CHANGES.md](../CHANGES.md)).

## 9. Third round (`CPU-WORK` after `8a66ccc`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_CARD_ROOM_AUTO` | off | no | Card room for title buffers (18% of the budget, 512-2,048 MiB) and windows (9%, up to 1 GiB) from the video-memory budget, where `VICTORY_CARD_BUFFERS_MB` / `_WINDOWS_MB` are unset. Under the launcher only the windows half applies | trustno1-coder 22035389 | compute-pass times, peak VRAM |
| `VICTORY_HEAP_SYNC_AT_SUBMIT` | off | yes | The heap-record round asked for at the title's submit, marked per submission (`heap_marks.rs`) | d2e24b3b | "waiting for the heaps' records"; tables picked by index |
| `VICTORY_HELPER_PRIORITY` (wider) | 0 | yes | Also raises `victory-aside`, `victory-flush-beside` and the relay's landings; the heap-sync thread rechecks each round | 80c70b71 | no starvation at level 3 |
| `VICTORY_EXACT_NO_WAIT` | off | yes | A texture refresh that meets a remap first reads the texture through the kernel and waits only if a page is away; keeps `TEXTURE_NO_WAIT=0`'s skin fix | 3cb7b8f1 | faces and the opening cutscene |
| `VICTORY_QUEUE_BATCH` | off | yes | The texture pass tells the queue 16 slots at a time under one lock | abf1020d | late or black slots |
| `VICTORY_QUEUE_DUE_KNOWN` | **on** | yes | What the queue knows of a slot comes with the due slots in the same lock take (uses `QUEUE_MARKS`' marks) | abf1020d | |
| `VICTORY_PLACED_SNAPSHOT` | off | yes | Constants read only from bytes a copy at its place wrote are copied at the draw's place on the card; `VICTORY_PLACED_ORDER` now works only with it | af242dab (k0ma) | captures; debug layer once; card time |
| `VICTORY_PLACED_WAITS` | **on** | yes | With card steps taken, a copy at its place that waits for flights refuses the plan. It closes a hole where such a copy read title memory before the flights landed. Refusing falls back to the wait: it may cost time, never the picture. `=0` is the old behaviour | found in the port | late waits |
| `VICTORY_EARLY_DEPTH` | **on** (branch `port-early-depth`) | no (shader) | Pixel programs keep the console's early depth test (also the glass-over-heads and objects-through-hair fix). `=0` is the old behaviour | 41b4a056 | glass in front of and behind characters, hair |
| `VICTORY_EARLY_DEPTH_COVERAGE_LATE` | **on** | no (shader) | Under `EARLY_DEPTH`, a program that writes its coverage (MASK_EXPORT_ENABLE or `SV_Coverage`) keeps the late test, so dropped samples write no depth | trustno1-coder #2043 (NotADonky43, merge 1683d1699d; fxceless/victory-fork#907) | hair, foliage and fence edges |
| `VICTORY_EARLY_DEPTH_KILL_LATE` | **on** | no (shader) | Under `EARLY_DEPTH`, a program that may discard (KILL_ENABLE) and writes no unordered views keeps the late test, so dithered fade-ins do not flash black | duckey-dev/VIctory-Duckey e762481474 | models coming into view at camera turns |
| `VICTORY_WAVE_MEETINGS_LEAN` | off | no (shader) | No group barrier for LDS accesses no plain write can reach without a waiting barrier; gives way with `DISJOINT_BARRIERS` | 89cfae29 (part) | decals; card time |
| `VICTORY_SOFT_VIEWS=copies` | off | no | Page views made by mapping copies kept in the books until touched, against freezes at scene cuts | fb838e82 (copies mode) | scene cuts with captures; `VICTORY_REFRESH_CHECK=1`; a long run for hangs |
| `VICTORY_ALLOCATOR_TRIM` (+ `_S=30`) | off | yes | A list's or prelude's allocator older than that is renewed at its next reset | 64d4931b (skornuta/victory-memory-stack 57fb136) | private memory over a long session |
| `VICTORY_BUDGET_PACK` | off | yes (new lists) | Lists' mapped indirect budgets packed into shared 64 KiB buffers | same | debug layer once |
| `VICTORY_SLOT_EVICT` (+ `_PERCENT`, `_LOW_PERCENT`, `_MB`) | off | yes | Above 85% of the card's budget, idle texture copies only table-read slots show are let go and made again when needed | same | **picture risk:** a slot picked by index can read a null view until remade; captures |

## 10. Fourth round: from Kelvaroq (`CPU-WORK` after `fb4b800`)

The source for every row is stellarr-studio/kelvaroq (GPL-3.0-or-later): the patch numbers in `native/patches/` and
the issue numbers named in the rows. Its measurements come from an RTX 5080 at 4K on its own, slower base, so expect
smaller gains here.

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_DIRECT_CONSTANTS` (+ `_ORDER`) | off | yes | A table's constant view shown on its host copy instead of filled into upload memory at submission. The view is given back to its fill whenever its bytes could differ from the fill's. `_ORDER` lets draws read earlier card writes of their own submission in queue order, which changes the picture | 0038 (all of their submitting thread's waits, 170-590 ms a frame) | captures; `VICTORY_REFRESH_CHECK=1`; debug layer once |
| `VICTORY_WATCH_RESERVATION` | **on** (`2dc1805`; `=0` off) | yes | The submission's asking cut at reservation ends. Views and guarded groups are not sent to the kernel. Here: -0.78 +- 0.78 ms of frame, preparing -0.78 +- 0.44 ms (section 17) | 0045 (heavy median 129 -> 110 ms) | kernel askings and refusals; `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_TRIM_SUBMIT_CLOCKS`, `VICTORY_REFRESH_SCRATCH` | off; **on** for `REFRESH_SCRATCH` | yes | One clock read per row of timed steps; no range list while the submission's asking stands; per-thread page buffers | 0053 | preparing ms (small) |
| `VICTORY_NO_DRAWS` | off | yes | Diagnostics only: nothing drawn (black), to measure the CPU floor | 0061 | not for play |
| `VICTORY_ASYNC_PRESENT` (+ `VICTORY_FRAMES_AHEAD=2`) | off | yes | With `VICTORY_ASYNC_SUBMIT=1`: the title's present returns while at most n of its frames are not done. Adds up to n frames of latency, not blur | 0046, 0048 (p95 568 -> 262 ms) | latency; scene cuts with `SOFT_VIEWS` |
| `VICTORY_BATCHED_RESIDENCY` | off | yes | Up to 256 blocks asked about in one QueryWorkingSetEx | 0002 (256 blocks 104 -> 6.6 µs) | heap pass time |
| `VICTORY_SHORT_REMAP_LOCK` | off | yes | The remap lock released once a copy of the texture is made (not with in-place reads) | 0004 (no gain in game for M1LK) | captures |
| `VICTORY_TEXTURE_SCOPED_REMAP` | off | yes | Texture refreshes wait only for remaps that overlap them (`watch/scoped.rs`, xmem extents) | 0037 | **access violations in `refresh_now` while the world streams** (runs 71, 74 before the lock) |
| `VICTORY_STAGING_CLASSES` (+ `_MB`) | off | yes | Staging buffers over 8 MiB reused by quarter-octave size classes within a budget | 0012 | |
| `VICTORY_MESH_LAUNCH` | off | no (pipelines) | Indirect mesh draws launched by an amplification stage of ours, written with the translator's DXIL writer; no clamp pass. When a list's budget runs out, the card's order decides which records run empty | 0041 (3,200 draws 30.5 -> 0.6 ms synthetic) | captures of mesh draws; PSO accepted; "records refused" unchanged; debug layer |
| `VICTORY_SCOPED_CARD_BARRIERS` | off | yes | The compare list's first barrier names its buffers instead of all writes (falls back for in-place copies or more than 32 buffers) | 0030 | **picture risk:** `VICTORY_REFRESH_CHECK=1`, `upcheck` |
| `VICTORY_RELAY_COPY_RUNS` | off | yes | Adjacent copy-back copies joined | 0032 | landing time |
| `VICTORY_REBAR_COPIES_MB=<MiB>` (+ `_WINDOWS`, `_QUEUED`) | 0 | no | GPU-read-only title buffers given a card side in CPU-visible VRAM, written at refresh while no shader writes them. **Needs GPU upload heaps (Windows 11); falls back on Windows 10 19044** | 0039 | captures; card time; debug layer |
| `VICTORY_FETCH_QUEUE2` | off | yes | `card_back`'s fetch on a second copy queue | 0040 | only without the relay or with `LATE_WAIT=1` |
| `VICTORY_SIZE_FROM_PC` | off | no | Card buffers (256/512/1,024 MB) and helper count from the PC's size, where nothing else set them. Note: 1,024 MB is below the 2,048 MB default for large cards | Kelvaroq launcher | peak VRAM |
| `VICTORY_ADAPTER_PREFER_HIGH` | off | no | The high-performance adapter (`EnumAdapterByGpuPreference`), for hybrid laptops; `VICTORY_ADAPTER` wins | issue #29 | log names both adapters |
| `VICTORY_WAVE64_PAIRED` | off; **launcher 1** (`5d32641`) | no (shader) | Wave64 programs still refused after every other retry translated with two console lanes per host lane. Here: refused compute pipelines 7 -> 1, +1.1 fps (-1.1 to 3.3), no device loss in three 150 s pairs | 0052 (6 -> 1 refused pipelines, but slower and one crash there) | black or red blocks; long runs |
| `VICTORY_UMA_POOL` (+ `_COMMIT_MB=8192`, `_OPEN_MB=256`) | off | no | The title's physical pages in 64 MiB pagefile slabs, committed while under the cap, so the card can open them. Refused on 16 GB PCs unless both caps are set | 0063 | `VICTORY_INPLACE_PROBE=2` first; commit charge |
| `VICTORY_UMA` | off | no | With the pool: constant-buffer fills whose source is in a slab point their slot at it instead of being copied | 0063 | **captures mandatory**: the card reads constants when it runs |

**One fix with no switch, from Kelvaroq issue #14:** CLZERO on a guarded line returned 0 and crashed in a loop. A
guarded line is now zeroed with plain stores, which fault and open it (`console_insn.rs`).

**Where the round's switches meet the earlier ones:**
- **`DIRECT_CONSTANTS` with `UMA`:** a fill shown on its host copy is skipped before UMA could bind it, so direct
  wins.
- **`VICTORY_UMA_POOL` with `CARD_MERGE`:** the 174 MB heap opens across slabs side by side. A per-driver self-test
  decides whether that works, and the copy stays on the CPU if it does not.

## 11. Fifth round (`CPU-WORK-2`): the title's threads, heap churn, near-misses

Made after the measurements above, for the six directions of "CPU-WORK in the title: results, merge notes and next
directions" (2026-11-29). The aim this time is the title's own threads, total CPU, and letting the two chains overlap.
Nothing here has run in the title. [CPU-WORK-2.md](CPU-WORK-2.md) gives the order to test them in.

| Switch | Default | A/B | What | Thread it should save on | Check |
|---|---|---|---|---|---|
| `VICTORY_RELEASE_BESIDE` | off | yes | After the title's submit, queue wait or CPU fence signal, `victory-late-wait` looks at what other queues hold, instead of the title's thread | the title's | captures; frame line |
| `VICTORY_FENCE_WAIT_EXACT` | off | yes | With the relay, a blocking fence wait waits for that fence's value only, not every flight, and without the submission lock | the title's | captures; `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_ASK_SHARED` (finished) | off | yes | Floors now raised by bottom-of-pipe and value writes and buffer read-backs; `CopyMemoryToMemoryX` raises its destination's only | ours | needs `VICTORY_ASYNC_SUBMIT=1`; `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_ASK_WANTED` | off | yes | The line's pieces wanted are asked ahead on `victory-ask-wanted` | ours | with `ASYNC_SUBMIT` |
| `VICTORY_WARM` (+ `_PARTS`, `_AFTER_S`, `_EVERY_MS`) | off | yes | `victory-warm` asks (and with `_PARTS=3` refreshes) the line's next 3 submissions ahead | ours | with `ASYNC_SUBMIT` |
| `VICTORY_DEFERRED_ROOM=<entries>` | off | yes (1,024) | A host list's tables keep their room over resets, up to that many entries each | the title's recording threads, the reaper | RAM line (worst case about 250 MB) |
| `VICTORY_SUBMIT_ROOM` | off | yes | About nine per-submission buffers reused (`submit`, `bury`, `release_held`, `join_ranges`, `relay_hand_back`, `Batch`) | ours, mostly | "room kept per frame" line |
| `VICTORY_REFRESH_STAMPS` (fixed) | off | yes | The two causes of `=check`'s disagreements are fixed: a replaced `ranged` range, and stamps joined across their ranges | ours | `=check`: "still holding" must be 0 |
| `VICTORY_WC_READS` | off | yes | Ranges left on the card by `WC_NO_BACK` are booked, and our readers' reads of them counted by kind | measuring only | line "reads of shader writes left on the card per frame" |
| `VICTORY_WC_BACK_ON_READ` | off | yes | Before a submission's steps, pages those reads need are fetched from the card and merged (the fallback if a cutscene goes black) | costs a settle when it acts | captures of exposure, particles, reflections |
| `VICTORY_HLE_FAST_WAIT` | off | yes | `XTaskQueueDispatch` with no timeout skips the clock, the condition variable and a reference count | the title's | |
| `VICTORY_HLE_FAST_THREAD` | off | yes | `SetThreadPriority` to the priority a thread set last skips the kernel call | the title's | keep off if the title uses MMCSS |
| `VICTORY_PAD_TITLE_SUBMIT_US=<us>` | 0 | yes (100) | Diagnostics: a spin at the start of the title's `ExecuteCommandLists`, before our work | measuring only | "the title's threads per frame" line |
| `VICTORY_PAD_HLE=<function>:<us>` | off | yes (100) | Diagnostics: a spin inside one named HLE or imported function (e.g. `Sleep:200`) | measuring only | do not profile while padding |

**Without a switch:**
- **Smaller HLE calls:** DLL name matching without lower-case copies, the default host policy built once, and
  `is_image` without a path copy.
- **The flaky watch test:** `two_views` now maps as the runtime does.
- **New lines:** diagnostics lines show the read-once shader switches and `VICTORY_TEXTURE_XXH` acted.

**New pages:**
- [async-submit-audit.md](async-submit-audit.md): who prepares a submission, and what the title waits for.
- [wc-no-back-reads.md](wc-no-back-reads.md): every CPU read of a range `WC_NO_BACK` leaves on the card.
- [hle-hot-calls.md](hle-hot-calls.md): the per-frame HLE calls, with blank columns for the profile.
- [read-once-checklists.md](read-once-checklists.md): one checklist per switch `VICTORY_AB` cannot flip.

**Offline:** `tools/heap-churn/` replays the hot paths' allocations.

## 12. Sixth round (`CPU-WORK-2` after `cffdea9`): calls the title's threads make

The fifth round found that a saving reaches the frame only if it is on the chain the title's own threads make. This
round cuts the costs those threads pay inside our calls: file reads, DirectStorage enqueues, binding while recording,
write faults, physical page mapping, and the sweep's settle. Everything here is off by default and can be flipped by
`VICTORY_AB`. Nothing here has run in the title.

| Switch | Default | A/B | What | Thread it should save on | Check |
|---|---|---|---|---|---|
| `VICTORY_IO_UNLOCKED` | off | yes | A `ReadFile`, `fread` or DirectStorage read into unguarded title memory takes a lock-free slot (`KERNEL_NOW`), not the guards' lock, twice a read | the title's I/O threads | line "the title's I/O per frame"; no reads cut short |
| `VICTORY_DSTORAGE_BATCH` | off | yes | Enqueues are staged in the queue behind its own lock; the scheduler's lock is taken only when the lane's last look runs out | the title's streaming thread | same line: enqueues without and with the lock |
| `VICTORY_BIND_DIRTY` | off | yes | A root argument the host list holds already is not set again | the title's recording threads | captures; line counts arguments left out |
| `VICTORY_BIND_SCRATCH` | off | yes | The vectors a bind fills are the list state's, emptied and filled again | the title's recording threads | line counts vectors reused |
| `VICTORY_LISTED_KEEP` | off | yes | A thread keeps the views of its last four recordings, not only the last | the title's recording threads | line: views made, switches back to a kept recording |
| `VICTORY_SWEEP_BESIDE` | off | yes | The 1.5 s sweep's settle runs on `victory-sweep`, not on the submission the title's thread prepares | the title's submitting thread | line "the sweep beside per frame"; no hitch every 1.5 s |
| `VICTORY_DEFERRED_ROOM=adapt` (+ `_LIST_KB`, 1,024; `_MB`, 64) | off | yes (set `=adapt`; flips it with off) | Each table keeps what the list's last four recordings needed, within budgets; a title list is given the idle host list that fits its last recording | the title's recording threads | line "room kept by idle and recording host lists"; RAM line |
| `VICTORY_GUARD_OPEN_KB=<KiB>` | off | yes (256) | A write fault opens its block and its read-only neighbours in the same aligned group of one view, with one protection change | the title's (fewer faults) | line "write faults per frame"; `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_GUARD_ADAPT` | off | yes | The open's width per 4 MiB region doubles after faults in a row and halves after misses (up to `OPEN_KB`, else 1 MiB) | the title's | as above; "failed wide opens" near 0 |
| `VICTORY_GUARD_BATCH` | off | yes | A re-guard over several views makes one change a view, not one failed call and one a block | ours (the asking thread, usually the title's submitting thread) | same line: changes saved |
| `VICTORY_MAP_SAME_SKIP` | off | yes | Mapping pages a view already shows makes no unmap and no map; the view's guarded blocks are opened as a new view's would be | the title's streaming and submitting threads | line "the title's mapping calls"; freezes at scene cuts |
| `VICTORY_MAP_KEEP_SPLITS` | off | yes | Placeholders are kept in a book of their own, so splits that fail on a whole placeholder are not tried | same | same line: splits left out |
| `VICTORY_MAP_LOOKUPS` | off | yes | With `VICTORY_SOFT_VIEWS=copies`, a split that succeeded is taken as one placeholder: no `VirtualQuery` | same | only with soft views |
| `VICTORY_MAP_BATCH` | off | yes | Notices to the GPU side merged into stretches; serial page-mapping copies and scatters under one lock per 64 pages | same | same line: lock takings saved |

**Known gaps:**
- `MAP_SAME_SKIP`: a view the title protected itself with `VirtualProtect` keeps that protection, where a new view
  would be read-write.
- `GUARD_OPEN_KB` and `GUARD_ADAPT`: a neighbour the title does not write is copied whole at each refresh while it
  rests. They pay only if about half the neighbours opened get written.

**New page:** [bind-audit.md](bind-audit.md), on what binding does per draw on the title's recording threads.

## 13. Seventh round (`CPU-WORK-2` after `4e80106`): recording threads, task queues, lookups, spinning

The same aim as section 12: the title's own threads and total CPU. Everything here is off by default and can be
flipped by `VICTORY_AB`. Nothing here has run in the title.

| Switch | Default | A/B | What | Thread it should save on | Check |
|---|---|---|---|---|---|
| `VICTORY_DYN_BLOCKS` | off | yes | A recording thread takes 512 dynamic descriptor slots at once and hands its tables out of them; the heap's lock is taken once a block | the title's recording threads | line "dynamic descriptor slots per frame": "before a refusal" stays 0; no "no free slots" warning |
| `VICTORY_REFRESH_MEMO` | off | yes | A thread remembers its last 64 refreshed ranges with the list's generation; a repeat skips the list's deferred lock | the title's recording threads | line "refreshes of host copies per frame" (its second count shows the most it could save, switch off too) |
| `VICTORY_TABLE_COPY_ONE` | **on** (2026-11-29) | yes | A fresh table's descriptors written with one `CopyDescriptors`, same slots | the title's recording threads | `VICTORY_D3D12_DEBUG=1`: no new messages; captures |
| `VICTORY_VIEW_STAMPS` | off | yes | Each recording thread keeps up to 4,096 views across recordings, copied only while their stamps hold | the title's recording threads | line "views kept across recordings per frame"; captures; RAM and VRAM flat over a long run |
| `VICTORY_SHADOW_MEMO` | off | yes | A thread remembers 8 lookup answers by the range they serve, windows too; a hit takes no lock | the title's recording threads | line "host copies looked up per frame"; `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_SHADOW_RING` | off | yes | The last 64 changes to the buffers' map kept, so a remembered answer outlives changes that cannot alter it | same | same |
| `VICTORY_WATCH_RUN_TOLD` | off | yes | A step of ours that told every range it wrote keeps the submission's asking standing | the title's submitting thread and helpers | line "kernel askings of the write watch per frame, by where"; `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_XASYNC_SHARDS` | off | yes | Async calls filed in 64 shards by block address, not one lock for the process | the title's threads, pool workers | line "the title's task queues per frame" |
| `VICTORY_XTASK_TIMER` | off | yes | One timer thread with a deadline heap for delayed callbacks, not a thread each | the title's threads; total CPU | same line: "given a thread each" falls to 0; no hang at exit |
| `VICTORY_XTASK_MONITORS_ARC` | off | yes | A submit shares the monitor list instead of copying it under a lock | the title's threads | same line |
| `VICTORY_XTASK_LEAN` | off | yes | The process queue taken without its lock while the title never set one; waits on finished blocks answered at once | the title's threads | same line |
| `VICTORY_XASYNC_WAIT_GONE` | off | yes | A fix, found by review: `XAsyncGetStatus(wait)` that looks between a failed call's release and its status no longer answers `E_PENDING` without waiting (waits up to 5 ms) | correctness | same line: waits that found no call |
| `VICTORY_SPIN_LESS` (+ `VICTORY_SPIN_US`) | off | yes (`SPIN_US` 20) | Learnt spins, then a park: the guards' lock, mapping changes (`WaitOnAddress`), the open wait; card-awake sends 4 dispatches a list | total CPU | line "waiting awake per frame"; frame time must not rise |
| `VICTORY_INPUT_POLL_MS=<ms>` | 8 | yes (16) | GameInput's poll interval | total CPU | adds about half of itself to input latency |

**Fixed without a switch:** the `VICTORY_ASK_WANTED` thread no longer wakes every 2 ms for nothing after
`VICTORY_AB` switches it off.

**New pages:** [spin-audit.md](spin-audit.md) (where our threads spin or poll, and the estimates);
[lookup-watch-audit.md](lookup-watch-audit.md) (shadow lookups and write-watch askings by site).

## 14. Measured on the PC: the sweep's first batch (2026-11-29)

RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044, Series S 1080p, warm cache, from a copy of the same save.
`VICTORY_AB=23,...`, fitted against draws a frame from phase 8 on (phases over 115 % of the run's median frame left
out). Values are ms of frame with the switch on. The plan and its log: [PERF-SWEEP-PLAN.md](PERF-SWEEP-PLAN.md).

| Switch | Runs | Frame, ms | Outcome |
|---|---|---|---|
| `VICTORY_TABLE_COPY_ONE` | 600 s with `DYN_BLOCKS`, `REFRESH_MEMO`; 600 s with `REFRESH_MEMO` | -2.61 +- 0.53; -1.79 +- 1.22; CPU lower in both | **On by default** (`e28ff43`) |
| `VICTORY_REFRESH_MEMO` | the same two; 900 s with `HEAP_LOOK_QUIET` | -2.62 +- 0.50; -0.01 +- 1.36; +1.00 +- 1.03 | Off: no consistent gain |
| `VICTORY_DYN_BLOCKS` | 600 s, three switches | +1.06 +- 0.50 | Off |
| `VICTORY_VIEW_STAMPS` | 600 s with `LIST_HOLDS`, `LISTED_KEEP` | +1.07 +- 0.61 | Off |
| `VICTORY_LISTED_KEEP` | the same | +0.33 +- 0.66 | Off |
| `VICTORY_LIST_HOLDS` | the same; two 900 s runs before the merge | +0.09 +- 0.61; -0.53 +- 0.44, -0.34 +- 0.54 | Off |
| `VICTORY_BIND_DIRTY` | 600 s with `BIND_SCRATCH`, `SHADOW_MEMO` | +2.19 +- 0.81 | Off |
| `VICTORY_BIND_SCRATCH` | the same | -3.45 +- 1.42 | Off: one run, entangled with the other two; re-run alone |
| `VICTORY_SHADOW_MEMO` | the same | +3.24 +- 1.31 | Off |
| `VICTORY_SHADOW_RING` | 600 s with `WATCH_RUN_TOLD`, `SPIN_LESS` | -2.41 +- 1.82 | Off: one run, wide |
| `VICTORY_WATCH_RUN_TOLD` | the same | +2.62 +- 1.68 | Off |
| `VICTORY_SPIN_LESS` | the same | **+13.72 +- 2.05** (the run's frame 57 ms against about 47) | Off: slows the frame heavily; find why before any work on it |
| `VICTORY_HEAP_LOOK_QUIET` (new) | 600 s with `TEXTURE_HASH_EVERY`; 900 s with `REFRESH_MEMO` | -1.69 +- 0.94 (CPU -27 ms a frame); -0.42 +- 1.00 (CPU -11) | Off: leans faster, not clear |
| `VICTORY_TEXTURE_HASH_EVERY` (64 against 8) | 600 s with `HEAP_LOOK_QUIET` | +0.86 +- 0.70 (CPU +38 +- 18 ms a frame) | 8 stays |

Read once at start, compared by `ab.ps1` (300 s runs):
- `VICTORY_CODE_TABLE_AFTER=1` (new, the constant table after the instructions, upstream #1880): -0.9 fps (-2.8 to
  1.1, both pairs lower), the card's memory in use 8.8-9.2 GB against 8.35. Off.
- The merge of `CPU-WORK-2` and `RAM-WORK` at their defaults (with `VICTORY_POOL_FULLEST` off) against `main` before
  them: -0.3 fps (-1.7 to 1.1, 4 pairs), private memory -25 MB (-309 to 260), no new warning.

## 15. The sweep's batches 2 to 5 (2026-11-30)

The same PC and method as section 14 (900 s runs). Switches marked "umbrella" are also on with `VICTORY_SWEEP_LOW=1`.

| Switch | Default | A/B | Source | Measured here |
|---|---|---|---|---|
| `VICTORY_CARD_DIRTY_SHARED` | **on** | yes | upstream #1345 (rest) | -1.08 +- 1.22, -1.66 +- 1.19 ms of frame |
| `VICTORY_SHADOW_FUSED_UPDATE` | off | yes | #1637 | +1.08 +- 1.35 |
| `VICTORY_STALE_LINEAR` | off | yes | #1637 | +0.22 +- 1.35 |
| `VICTORY_SAFE_COPY_AVX2` | off | yes | #1298 | -0.91 +- 1.22, then +1.91 +- 1.28 |
| `VICTORY_RECYCLE_ONE_LOCK` | off | yes | #1298 | +1.35 +- 1.33, CPU +42 +- 14 ms a frame |
| `VICTORY_BATCH_SPARES` | off | yes | #1441 | +0.22 +- 0.93 (a VRAM fix for long runs) |
| `VICTORY_SUBMIT_ROOM` (CPU-WORK-2) | off | yes | | -0.39 +- 1.58 |
| `VICTORY_HEAP_LOOK_QUIET` | off | yes | upstream efc721780 | -1.69, -0.42, +0.36 |
| `VICTORY_OPEN_DONE` | off | yes, umbrella | #1908 | -0.06 +- 1.15, -2.00 +- 1.37 |
| `VICTORY_KEEP_GUARD_LOCK` | off | yes, umbrella | #653 | +0.12 +- 1.21, -1.44 +- 1.36 |
| `VICTORY_FORWARD_PLACED` | off | yes, umbrella | #1786 | -1.54 +- 1.83, -1.11 +- 1.43 |
| `VICTORY_CBV_ONCE` | off | yes | #1848 | **+4.70 +- 2.07** (taken out of the umbrella) |
| `VICTORY_SWEEP_LOW` (the three above) | off | yes | | +0.11 +- 1.07, -0.93 +- 1.00 |
| `VICTORY_FILE_BUFFERED` | **launcher** | no (at open) | #941 | world at 43-45 s against 51-67 s, fps the same (section 16) |
| `VICTORY_RECHECK_HOT` (P7) | **on** | yes | cxchhh | -0.45 +- 1.19, +1.27 +- 1.00 |
| `VICTORY_RECHECK_PARTLY` (P10) | **on** | yes | nightmarecatt e3b717c7 | +0.20 +- 1.09, +0.72 +- 0.99 |
| `VICTORY_STALE_FOOTPRINT` (P12) | **on** | | nightmarecatt e308469a | picture fix |
| `VICTORY_SMALL_WHEN_FULL`, `VICTORY_SHRINK_UNREAD` (P1) | **on** | | cxchhh | act only past the card's line |
| `VICTORY_SHOW_MAPPED` (P9), `VICTORY_BOUND_BUFFER_REFRESH` (P11) | off | | nightmarecatt | as their sources |
| `VICTORY_XG_TAIL_SURFACE` (P6 of the first list) | **on** | no | MystifiedSky 77e3e6b | picture fix |
| `VICTORY_AMBIENT_HUE` | **0.15** | no | cxchhh | picture fix |
| `VICTORY_CODE_TABLE_AFTER` | off | no (translation) | upstream #1880, #550 | -0.9 fps, more card memory |
| `VICTORY_STORED_READ_BACK`, `VICTORY_PARTIAL_LANES`, `VICTORY_RT_ASYNC_RESOLVE` | on with the builder | | nightmarecatt (R1, R2, R4) | builder only |

CPU-WORK-2's 16 switches for the title's threads (four a run): none helped; `GUARD_OPEN_KB` +3.47 +- 1.48;
`MAP_SAME_SKIP` acts on nothing here (no view kept). `RELEASE_BESIDE` +0.74, `FENCE_WAIT_EXACT` +0.29.

## 16. The sweep's part 2 (2026-11-30)

| Switch | Default | A/B | Measured here (ms of frame, 900 s runs) |
|---|---|---|---|
| `VICTORY_DIRECT_MEMO` | **on** | yes | -0.80/-1.11, +0.14/-1.76, -0.56/-2.45 (hitches out / all phases); CPU -22, -27 |
| `VICTORY_XMA_VOICE_BITS` | off | yes, umbrella | -2.24/-1.74 (as a slow bit), then -0.02/-0.50 |
| `VICTORY_WRITTEN_UNGUARDED` | off | yes, umbrella | +0.01/-0.35 |
| `VICTORY_UNDER_PARTS` | off | yes, umbrella | +0.58/+0.02 |
| `VICTORY_PLACED_SNAPSHOT` with `VICTORY_PLACED_ORDER` | off | yes | -0.35/-1.70, -0.39/-1.01; order -0.59/-0.63, -1.06/-0.13 |
| `VICTORY_SWEEP_LOW` (seven items) | off | yes | -1.38/-2.35, -1.11/-0.71 |
| `VICTORY_FILE_BUFFERED=1` | **launcher** (`4942c44`) | no (at open) | launch A/B, three pairs each: world -7.9 s (-10.7 to -5.0) with the two below; alone 43-45 s against 51-67 s; fps 0.0 |
| `VICTORY_LAND_THREADS=6`, `VICTORY_UNDER_THREADS=8` | counted, 6 | no | nothing beyond `FILE_BUFFERED` |
| `VICTORY_CARD_STEPS=1` | launcher 2 | no | +0.4 fps (-2.0 to 2.8): no difference |
| Part 2 as a whole (`7ce7137` against `003098b`) | | | median -1.4 fps (-4.7 to 1.9), lowest 5 % +0.7 (0.4 to 1.0), p95 -3.8 ms |
| Picture and correctness fixes (see CHANGES.md) | on | | |

## 17. After a played session (2026-11-30)

The same PC and method as section 14 (`VICTORY_AB=23`, 900 s runs, fitted against draws a frame; launch A/Bs are
`scripts/ab.ps1`, three 300 s pairs). A 65-minute played session found the title's submitting thread to be the
frame's wall: 6.6 % of it in `NtGetWriteWatch`, 4.4 % in `card_dirty`'s walk, 4.0 % in the process heap.

| Switch | Default | A/B | Source | Measured here |
|---|---|---|---|---|
| `VICTORY_GPU_READ_ONLY_NO_BACK` | **on** (`60e6bb2`) | yes | Another fork | in-run -1.50 +- 0.54, then -3.41 +- 0.83 ms of frame (waits behind the card -1.38); launch +1.2 fps (0.5 to 1.9), p95 -1.5 ms |
| `VICTORY_CARD_TOUCHED_LIST` | **on** (`bdfc82b`) | yes | ours | -1.23 ms of frame |
| `VICTORY_WATCH_RESERVATION` | **on** (`2dc1805`) | yes | kelvaroq 0045 | -0.78 +- 0.78 ms of frame, preparing -0.78 +- 0.44 |
| `VICTORY_COPY_SCOPED` | **on** | yes | Another fork | -0.51 ms of frame, preparing -1.31 ms |
| `VICTORY_INDEX_HEAP_SPANS` | **on** | yes | Another fork | |
| `VICTORY_TEXTURE_TURN_MAX` | **64** (`ee1acc9`; 8: as before) | yes (64 and 8) | foxhound PR 83; another fork | -0.38 +- 0.60 ms of frame, refreshes -0.58 +- 0.31, waits behind -1.05 +- 0.42, CPU -16.6 ms a frame |
| `VICTORY_ALLOCATOR=mimalloc` | **launcher** (`1a60ceb`) | no | | about +0.5 fps, -2.5 ms on the submitting thread (earlier); memory levels off at about 18.9 GB in play |
| `VICTORY_TITLE_AFFINITY=spread` | **launcher** (`3584df3`) | no (at start) | ours | +0.5 fps (-0.2 to 1.1), lowest 5 % +0.8, p95 -1.3 ms, preparing -1.3 ms |
| `VICTORY_WAVE64_PAIRED=1` | **launcher** (`5d32641`) | no (shader) | kelvaroq 0052 | refused compute pipelines 7 -> 1, +1.1 fps (-1.1 to 3.3), lowest 5 % +3.9, p95 -27.8 ms (three 150 s pairs) |
| `VICTORY_SWEEP_EVERY_MS` | **15000** (1500: as before) | no | Leila 0007 | |
| `VICTORY_LIBRARY_SAVE_PLAY_MB` | **256** (0: every save) | no | Another fork | frame lines within 6 s of a save: median 18.2 fps against 20.4 |
| `VICTORY_PAINTED_EVERY` | **16** (0: no more looks) | no | trustno1-coder cbf5d68d, 76db3ec3 | picture fix |
| `VICTORY_PARTIAL_WRITTEN` | **on** | yes | trustno1-coder dbba4ad7 | picture fix |
| `VICTORY_UPLOAD_GUARD` | **on** | no | trustno1-coder e530c003 | picture fix |
| `VICTORY_UNORDERED_NOW_KB` | **1024** (0: as before) | no | foxhound 39e33eb0 | picture fix |
| `VICTORY_SAMPLE_MASK` | **on** | no | trustno1-coder 0938dd9; another fork | picture fix |
| `VICTORY_WAITING_AGAIN` (+ `_TARGETS`, `_WRITES`) | off | yes | ReVIctory e3444a65 | picture fix, pending a played check |
| `VICTORY_THIN_BAKE` | **2** (with `VICTORY_THIN=1` only) | yes | edsuuu; trustno1-coder 1586707f | picture fix |
| `VICTORY_HEAP_SYNC_FIRST` | off | yes | | +0.20 |
| `VICTORY_WATCH_HOT` | off | yes | | +0.50 |
| `VICTORY_ONE_JOIN` | off | yes | | -0.15 +- 0.80, then +1.09 |
| `VICTORY_PLACED_SHARED` | off | yes | ours | **+6.64 +- 0.67**, then +1.94 +- 0.40 with one copy a list (the settle 0.9 -> 0.0 a frame) |
| `VICTORY_NULL_COPY` | off | yes | paradise-fork f34b36d1; El1xr a5a801f3 | -0.50 +- 0.55: noise |
| `VICTORY_THIN=1` with `VICTORY_DYNAMIC_SLOTS=393216` | launchers: `THIN=0` | no | foxhound 16605151 | ran out of dynamic slots, dropped draws, flicker: rejected |

Picture and translator fixes of the same day, and the switches read at translation: section 8 and CHANGES.md.

## 18. Part 3's #23, #12 and #16 (branch `port-coherence-recycle`, 2026-12-01)

Each is off and switchable while the title runs (`VICTORY_AB`); none was built or run when written. Measure each
in-run against its own line where it has one.

| Switch | Does | From | Check |
|---|---|---|---|
| `VICTORY_REFUSED_KEEP` | A range the kernel refused a write-watch asking for is answered as refused, without the call, for the rest of the 64-frame stand or until the title is given memory over it | upstream 897b0f92 (101Leafy) | line "write-watch askings refused before per frame"; `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_TAKE_LEAN` | A refresh notes its changed runs for the card (dirty list lock) and adds to the send/echo counters once a call, not once a page; no journal parts asked when no page is taken again; parts gone through by runs; the copy's watch state stored only when it changes | upstream f37bf099 (qlfu), 9780f5c4 (Brazzo978) | the submitting thread's preparing; `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_COPY_RUNS_WIDE` | `copy_all` spreads 64 copies or more over the helpers when they make two pieces of work (over 1 MiB), not only over 4 MiB | upstream abf4fe07 (wrq2007) | "sending the lists" on the split line |
| `VICTORY_TEXTURE_ASK_SCRATCH` | A texture's refresh asks the write watch into the thread's buffer; a page list only where it is used | upstream 06ff01a6 (ghptc) | the refreshes' waits (`REFRESH_WAITS`) |
| `VICTORY_KEEP_BY_LIST` | As `VICTORY_LIST_HOLDS`, and the recording thread remembers, by list and epoch, what it had the list keep: each resource asked of the list once | VIctory-lap 1641cb6 (ReZ); another fork runs d65 | recording threads' CPU; debug layer once |
| `VICTORY_LIST_BLOCKS` | A list takes its dynamic slots 1,024 at a time under one take of the heap's lock, hands its tables out of them, gives the unused end back at its close and the rest whole; not with thin lists | vilocity d52fdcb (voidopcode) | line "dynamic descriptor slots per frame (VICTORY_LIST_BLOCKS ...)"; no "no free dynamic descriptor slots" warning |

What of the three items this tree had already, or did not take:

- **#23, one-pass asking (upstream 5c604fec):** `VICTORY_WATCH_RESERVATION` (on) asks a submission's ranges, lone ones
  too, in one pass; `ask_ahead_done`, `ask_once_end` and `wrote` look at `KEPT` before the journal's lock already.
- **#23, split probes limited to their merged range (3a9bb049):** in upstream's `ask_rest`; here `ask_rest` runs only
  with `VICTORY_WATCH_RESERVATION=0`, and looks its ranges up in sorted sets (`VICTORY_REFRESH_SKIP`).
- **#23, SSE2 small copies (36c23d49):** `VICTORY_SAFE_COPY_AVX2` (off) copies 32 to 1,024 bytes 32 at a time in AVX
  registers; under 32 bytes stays `rep movsb` here (upstream's SSE2 path takes those too).
- **#23, bounded fault spin (789d1ed0):** the wait it bounds is upstream's lock-free open wait; here a fault waits so
  only with `VICTORY_FAULT_UNLOCKED` (unsafe, off), and `VICTORY_SPIN_LESS` bounds that wait already.
- **#23, the pending check before the lock (part of f37bf099):** `pending_any` here.
- **#12, `ENTRY_ONCE` (VIctory-lap 1d52e85):** `VICTORY_DIRECT_MEMO` (on) leaves a direct entry as the list had it by
  its place, record, epoch and readers, and skips the slot's making too (52,900 of 55,900 a frame here);
  `ENTRY_ONCE` only skips the bringing up to date, by record.
- **#12, `CLOSED_AHEAD` (another fork):** `VICTORY_LIST_AT_RESET` and `VICTORY_PRISTINE_LISTS` (both on): a submitted list
  gets its next host list at its reset, from the pool, reset on `victory-reaper` and left open and pristine, so
  neither the submitting thread closes it nor the title's Reset resets it. T5's "7.9 ms a frame of resets" on the
  recording threads is not explained by that: count the resets that are not pristine before building more.
- **#12, `AHEAD_SPLIT` (another fork):** splits another fork's list ahead of each frame (`PASSES_AHEAD`, the heap's view passes
  recorded by a thread of their own), which this tree does not have.
- **#16, retires in batches of 256 or a queue to each thread (vilocity 4315c77, another fork `RETIRE_QUEUES`):**
  `VICTORY_RETIRE_SHARDS` (on) queues them by thread already; another fork measured a queue to each thread at no frame
  change once the one queue's spin was gone.
- **#16, the texture-queue lock (upstream PR #3514):** its first half raises the batch of upstream's
  write-side `QueueBatch`, which this tree does not have; its second keeps an O(n) census under the lock. This
  tree's answers to that lock are `VICTORY_QUEUE_MARKS` and `VICTORY_QUEUE_BATCH` (both off, unmeasured here) and
  `VICTORY_QUEUE_DUE_KNOWN` (on): measure the first two first.

## 19. The submitting-thread set (branch `port-submit-split`, 2026-12-01)

Part 4's #4 and part 3's #20 (docs/PERF-SWEEP-PLAN.md sections 9 and 10), for once the submitting thread is the
frame's wall (a played session: 87 % of it in `queue::execute`). All off, all `VICTORY_AB` switches; not built or run
when written. The first two and `PRESENT_OFF_LINE` need `VICTORY_SEND_THREAD=1`.

| Switch | Default | A/B | What | Source |
|---|---|---|---|---|
| `VICTORY_SUBMIT_SPLIT` | off | yes | A late submission's wait for its round of the heaps' records and the slots waiting for textures are done by the send thread, before its calls. The rest of upstream's split is `SEND_THREAD` + `CARD_RECORD_SEND` here | Biskwit d5bd9d8; HWRT 0f953c09; foxhound 662ed959 (PR 1066) |
| `VICTORY_OFF_LINE` | off | yes | The slots that steps done on the card fill are made by the send thread, after the heaps' records; a submission making its own at once drains kept ones first | Biskwit 821867c; foxhound 1af17abf |
| `VICTORY_ASK_FIRST` | off | yes | A late submission's one asking begun on `victory-ask` as soon as it holds the lock, beside the card steps' planning and the look at flights; made again whole after a wait or a settle, else only what it lacks | foxhound 1af17abf (upstream edbf86e8, 1mosce) |
| `VICTORY_ASK_HIGHEST` | off | yes | `victory-ask` at the highest priority (above normal otherwise) | foxhound PR 93 |
| `VICTORY_PRELUDE_OFF_LINE` | off | yes | A late submission's preludes decided in order, recorded on `victory-prelude`; its job waits for them before its calls | foxhound PR 89; Biskwit 75daf09 |
| `VICTORY_PRESENT_OFF_LINE` | off | yes | `Present` made by the send thread behind the present's copy; the swap chain's other calls wait for it | Biskwit a82c8c6 |
| `VICTORY_ONE_WALK` | off | yes | The asking's walk over the steps also takes what the refreshes in front need (with `JOIN_PARTS`) | Biskwit 0217262 |

Already here under other names: Biskwit's `CARD_NEAR` (`VICTORY_CARD_TOUCHED_LIST`, on), `STALE_WALKED`
(`Batch::stale_under_flights` from the asking's walk), the lists' closes of `OFF_LINE` (pristine lists). Not ported:
`FAULT_FAST` (write faults without the guards' lock: two lost-write races found by stress tests after it went in,
and no frame gain where it was measured).

## 20. The submitting thread's ports (2026-11-30, branch `port-fronts-heap`)

Part 3's #14 and #21 and part 4's #5, after section 11 of the plan put the wall on the title's submitting thread.
All off; not measured yet.

| Switch | Default | A/B | Source | What it does |
|---|---|---|---|---|
| `VICTORY_HEAP_HOOKS` (`_STRICT`) | **removed** (`4275911`) | no (load) | upstream 2840358105 | the title's stores into its view heap hooked: launch A/B -0.8 fps (-1.4 to -0.1), and its generated site tables failed the asset policy |
| `VICTORY_SETTLE_UNLOCKED` | off | yes | 101Leafy 3a943dad3d | `settle_now` waits for what was in the line, without the submission lock |
| `VICTORY_LAND_WAIT_SPIN` (`_US`, 500) | off | yes | upstream `land.rs` | the landing pools' caller spins before it sleeps |
| `VICTORY_SHAPE_NUMBERS` | off | yes | HWRT 05054212 | placed views' shape numbers per thread |
| `VICTORY_LIST_FRONTS` (`_CHECK`) | off | yes | VIctory-lap 0ced255, another fork | a list's refresh spans found at its close |
| `VICTORY_SEND_TAKE_BESIDE` (`_CHECK`) | off | yes | VIctory-lap 003e55a, another fork | the take's CPU copies beside the sync list's recording |

Already here under other names: `COPY_SCOPED`; `WAIT_SPIN`'s half for `crate::shadow` (`VICTORY_WIDE_WAIT_SPIN`);
HWRT's `SHAPES_SEEN` (`VICTORY_SHAPES_LOCAL`) and `mirror_range`; `FRONTS_LEAN` (how `LIST_FRONTS` joins here).


## 21. Part 5, the repo watch of 1 Dec, and what chains 15-21 measured (2026-12-01)

In-run results are ms of frame (switch on minus off, against the scene's load); launch results are fps.

| Switch | Default | A/B | Source | Result here |
|---|---|---|---|---|
| `VICTORY_SUBMIT_SPLIT` (with `SEND_THREAD`) | off | yes | upstream | -2.07 +- 0.68 (chain 15) |
| `VICTORY_LIST_FRONTS` | off | yes | VIctory-lap, another fork | -1.10 +- 0.60 |
| `VICTORY_ASK_HIGHEST` | off | yes | part 3 #23 | -0.71 +- 0.59 |
| `VICTORY_SHAPE_NUMBERS` | off | yes | HWRT | -0.59 +- 0.70 |
| `VICTORY_ASK_FIRST` | off | yes | part 3 #23 | -0.54 +- 0.63 |
| `VICTORY_REFUSED_KEEP` | off | yes | part 3 #16 | -0.35 +- 0.63 |
| `VICTORY_ONE_WALK` | off | yes | part 4 #5 | -0.89 +- 0.61 alone, +0.69 +- 0.58 with the six above |
| `VICTORY_SEND_THREAD` | off | yes | upstream | -0.28 +- 0.55 with the six above |
| `VICTORY_TEXTURE_START_HOT` | on | yes | upstream PR #4509 | +0.83 +- 0.57 on: to turn off |
| `VICTORY_LIST_BLOCKS`, `CLAMP_NO_UAV`, `TEXTURE_ASK_SCRATCH`, `DEAD_COPIES`, `KEEP_BY_LIST`, `TAKE_LEAN`, `LAND_WAIT_SPIN`, `COPY_RUNS_WIDE`, `PRELUDE_OFF_LINE` | off | yes | parts 3-4 | +2.77, +1.61, +1.11, +0.94, +0.91, +0.53, +0.50, +0.49, +0.14: stay off |
| `VICTORY_SEND_TAKE_BESIDE`, `SETTLE_UNLOCKED`, `OFF_LINE`, `PRESENT_OFF_LINE`, `RELAY_EACH`, `TABLED_BITS` | off | yes | parts 3-5 | within noise: stay off |
| `VICTORY_GUARD_REST=500`, `HASH_WIDE`, `LOCK_SPREAD`, `JOIN_PARTS=4`, `SUBMIT_FRAMES=3`, `TITLE_HIGHEST=-1` | as before | launch | parts 4-5, victory-rx580 | -1.2, -0.1, -0.4, -1.4, -0.2, -1.2 fps, none clear: as before |
| `VICTORY_CBV_IN_PLACE` (+ `DYNAMIC_SLOTS=262144`) | off | launch | this tree | -0.3 fps: off |
| `VICTORY_FILL_TITLE` | off | yes | vilaris, another fork, victory-rx580 | -0.13 +- 0.58: a picture check (bodies) |
| `VICTORY_HEAP_ASK_LINES`, `TAKE_BLOCKS` | off | yes | upstream #4653; another fork | +0.06 +- 0.64, -0.39 +- 0.67 (chain 21): the first stays off, the second again on the launcher candidate |
| `VICTORY_SLOTS_BESIDE`, `FULL_REFUSE_EARLY` | off | yes | naixue2233; upstream #3832 | -0.71 +- 0.70, +0.31 +- 0.66 (CPU +12 ms): the first again on the candidate, the second stays off |
| `VICTORY_PAGE_MAP_ASIDE` | off | yes | Biskwit | +0.23 +- 0.57, refreshes +0.38 +- 0.33: stays off |
| `VICTORY_DIGEST_AES`, `QUEUE_HIGH`, `WAIT_RESIDENT=textures` | off | launch | Another fork; upstream #4655, 275044b | -0.2 (-1.9 to 1.5), +0.2 (-1.5 to 1.9), +0.5 (-0.2 to 1.3) fps: the first two stay off, `textures` goes in the launcher candidate |
| Chain 15's six winners with `SEND_THREAD` together | off | launch | as above | -0.3 fps (-2.7 to 2.1) with preparing -2.7 ms (-3.0 to -2.4): again with more pairs (chain 22) |

The new counters of chain 21: the lists' resets take 7.8-8.4 ms a frame, but only 0.2 ms of it (10 resets) runs off
`victory-reaper`, and about 220 of the title's resets a frame find the list pristine. Plan item T5 (resets off the
recording threads) has nothing left to take. About 1,150 tables a frame reach past the host heap's end, spread
over the title's slots from 393k to 1.2M.

## 22. Part 6: the sorted list's ports and chains 22-31 (2026-12-01)

In-run results are ms of frame (switch on minus off, against the scene's load); launch results are fps. The launcher
now sets `SUBMIT_SPLIT`, `SEND_THREAD`, `LIST_FRONTS`, `ASK_HIGHEST`, `ASK_FIRST`, `SHAPE_NUMBERS`, `REFUSED_KEEP`,
`WAIT_RESIDENT=textures`, `TEXTURE_START_HOT=0` and `TAKE_BLOCKS` (5 pairs +0.6 fps, preparing -1.8 ms).

| Switch | Default | A/B | Source | Result here |
|---|---|---|---|---|
| `VICTORY_TAKE_BLOCKS` | on (launcher) | yes | Another fork | -0.39 +- 0.67, -0.67 +- 0.69 (preparing -2.0) |
| `VICTORY_SLOTS_BESIDE` | off | yes | naixue2233 | -0.71 +- 0.70, then +0.37 +- 0.70: off |
| `VICTORY_JOIN_HELD` | off | yes | plan M3 | -0.41, -0.42 (preparing -2.1), but draws dropped for want of table slots: off |
| `VICTORY_SHADOW_MEMO` (with `SHADOW_RING=1`) | off | yes | CPU-WORK-2 | -0.68 +- 0.53, then +0.28 +- 0.74: off |
| `VICTORY_RELEASE_BESIDE`, `FENCE_WAIT_EXACT` | off | yes | CPU-WORK-2 | +0.42 +- 0.46, +1.48 +- 0.50: off |
| `VICTORY_VIEWS_SHARED`, `ENTRIES_LOCAL` | off | yes | plan D2, D3 | +0.38 +- 0.51 (CPU +26 ms), +0.75 +- 0.54: off |
| `VICTORY_CBV_ONCE_CARD` | off | yes | Another fork | +0.58 +- 0.43: off |
| `VICTORY_SMALL_BUFFER_POOL` | off | yes | Another fork, VIctory-lap | +0.09 +- 0.51 (3.6 buffers a frame made here): off |
| `VICTORY_DETILE_BANDS`, `TEXTURE_BLIND_ONCE` | off | yes | upstream #4545, foxhound | -0.11 +- 0.55, +0.95 +- 0.59: off |
| `VICTORY_D3D12_BACKGROUND=world` | unset | through `VICTORY_AB` | Another fork | switches at the world as meant; a fresh-translation A/B to do |
| `VICTORY_PLACED_POOL` | off | yes | upstream #4319 | only with `PLACED_SNAPSHOT` (off): not measured |
| `VICTORY_FLUSH_SITES`, `FLUSH_VERIFY`, `RAW_NOT_CPU_ONLY` | off | load / yes / load | plan M2 | the title's write-backs miss 79 of 168 blocks a frame the guards catch: no switch to take |

## 23. Part 7: the recording threads (2026-12-01)

Each of the title's five recording threads spends ~28 ms a frame in our list calls. In-run results: frame ms; the
second figure is the five threads' list-call ms a frame ("recording per frame" line).

| Switch | Default | A/B | Source | Result here |
|---|---|---|---|---|
| `VICTORY_LISTED_PLACE` | on (launcher) | yes | this tree | -0.82 / -5.6, then +0.44 / -3.3 |
| `VICTORY_RECORD_SAMPLED` | on (launcher) | yes | this tree | -0.09 / -6.3, then -0.05 / -5.3 (CPU -13, -19 ms) |
| `VICTORY_VIEWS_BY_RESOURCE` | off | yes | this tree | +1.12 / +3.4 (28 % hits): off |
| `VICTORY_CBV_COPY_ONE` | off | yes | this tree | +0.09 / -4.4 (CPU -8): being confirmed |
| `VICTORY_LISTED_CONSTANTS` | off | yes | this tree | +0.22 / +2.0: off |
| `VICTORY_JOIN_HELD` (fixed) | off | yes | plan M3 | +1.47 (preparing -2.73) without the dropped draws: off |

## 24. Part 8: the frame's chain, the twelve fronts and four ports (2026-12-02)

The frame's wait chain (`VICTORY_TIMELINE`) runs through the recording threads and the submission on the title's
thread in turn, so cuts are measured together. Launch results in fps; in-run results in frame ms (on the base of the
time: before 2 Dec's launcher change, then on the new one).

| Switch | Default | A/B | Source | Result here |
|---|---|---|---|---|
| `VICTORY_ASYNC_SUBMIT` + `VICTORY_CBV_IN_PLACE` | on together (launcher) | no (at start) | this tree | 24.7 -> 26.6 fps, every round ahead; each alone 0.0 to +0.7 |
| `VICTORY_INDIRECT_LEAN` | on (launcher) | yes | this tree | -0.22 +- 0.14 (CPU -6.4) |
| `VICTORY_LDS_ATOMIC_SUB_LOOP` | on (launcher) | no (shader key) | readmet3xt-lab/foxhound | makes the weather particles' update NVIDIA refused (card test); outdoors to check |
| `VICTORY_LEAN_EXCHANGES` | off | no (shader key) | this tree | tests only |
| `VICTORY_GUARD_SHARDS` | off | yes | ported from Androtim | +0.19 +- 0.23, refreshes -0.49: not yet |
| `VICTORY_TEXTURE_STAGE_SHORT` | off | yes | ReZOnGithub/VIctory-lap | +0.74 at a still spot: judge with a turning camera |
| `VICTORY_SEND_WAIT_SKIP` | off | yes | this tree | +1.94 (preparing +3.9): off |
| `VICTORY_BARRIER_IDLE` | off | yes | this tree | +0.17, then +1.86 on the new base: off |
| `VICTORY_GROUPS_NOTHING_BEFORE` / `_SCOPED` | off | yes | this tree | +0.06; `_SCOPED` loses the device: off |
| `VICTORY_BARRIER_TEST_GROUPS/_INDIRECT/_SYNCS` | off (timing only) | yes | this tree | -0.31, +0.21, +0.66: barriers are not the wall |
| `VICTORY_PAD_TELL_US` | off (probe) | yes | this tree | +0.08 for 6 ms a frame: the title does not wait on our completions |
| `VICTORY_CARD_WINDOWS_MB` (1024 / 2048) | 0 | no | this tree | card -2.4 ms, frame the same; +0.1 fps on the new base for 1.7 GB of video memory: 0 |
| `VICTORY_ASK_SHARED`, `_ASK_WANTED`, `VICTORY_WARM` | off | yes | this tree, upstream | +0.30, +0.23, +0.57 on the new base: off |
| `VICTORY_DROPS_QUICK` | off (diagnostics) | yes | this tree | +0.05 |
| `VICTORY_PIPELINE_WAITED_FIRST`, `_PREFETCH`, `_BURST_WAIT_MS`, `VICTORY_LIBRARY_PIECES` | off | first: yes | this tree | for the ray-tracing route |
| `VICTORY_PLACED_SHELLS`, `VICTORY_BLOCK_DRAIN`, `VICTORY_RESIDENCY_PRIORITY` | off | yes | this tree | for long runs near the memory budgets |

## 25. Part 9: the night's ports and measurements (2026-12-02)

In-run frame ms on the launcher of the night (ASYNC_SUBMIT + CBV_IN_PLACE); launches in fps.

| Switch | Default | A/B | Source | Result here |
|---|---|---|---|---|
| `VICTORY_GUARD_SHARDS` | on (launcher) | yes | ported from Androtim | -0.45 +- 0.41 (CPU -12) |
| `VICTORY_HEAP_RECHECK_JOURNAL` | on (launcher) | yes | this tree | -0.50 +- 0.30 |
| `VICTORY_TEXTURE_BACK_READ` | on (launcher) | yes | this tree | -0.53 +- 0.28 |
| `VICTORY_WC_PIECES` | on (launcher) | yes | this tree | -0.47 +- 0.22 |
| `VICTORY_RANGE_MEMO` | on (launcher) | yes | after Stas Darevskiy | -0.10 +- 0.22 |
| `VICTORY_LEAN_EXCHANGES=3` | on (launcher) | no (shader key) | this tree | +0.4 fps (n.s.) |
| `VICTORY_GUARD_PAGES` | off | yes | SandBar-developer | +1.73 +- 0.21 |
| `VICTORY_FAR_TABLES` | off | yes | this tree | +9.5 (15 % hits) |
| `VICTORY_HEAP_PASS_AHEAD` | off | yes | this tree | +0.13 +- 0.15 |
| `VICTORY_SAMPLE_MASK_RESET` | off | yes | this tree | -0.03 (no masked draw carried at the test spot) |
| `VICTORY_PACKED_WORD_STORE`, `VICTORY_SHADOW_RAYS_OCCLUDED` | off | no (shader key) | ported from Saul5662; after Stas Darevskiy | picture fixes, to see in play |
| `VICTORY_SUBMIT_FRAMES=2` + `VICTORY_SUBMIT_DEPTH=128` | 1, 64 | no | SandBar-developer | 0.0 fps |
| `VICTORY_WAVE_MEETINGS_LEAN`, `VICTORY_DISJOINT_BARRIERS`, `VICTORY_WATERFALL_SHAPE` | off | no (shader key) | other forks | +0.15, +0.3, +0.15 fps (n.s.) |
| `VICTORY_VIEW_THREADS=8` | 4 | no | this tree | 0.0 fps |
| `VICTORY_WC_NO_BACK_KB=64` + `VICTORY_WC_BACK_ON_READ` | 1024, off | no | this tree | -8.7 fps |
| `VICTORY_DYNAMIC_SLOTS` 393216 / 262144 | 524288 | no | this tree | +0.5 (n.s.) / -1 fps |
| `VICTORY_BARRIER_CENSUS`, `VICTORY_SLOW_CALLS` | off (diagnostics) | census yes | this tree | - |

## Not done, or partial

- **Fourth round:**
  - Kelvaroq's `FILL_WAIT` per-block wait was not ported: it draws the first changed block with old bytes.
  - `COPY_SMALL`: this tree has no small-read kernel path.
  - `TEXTURE_STAGE_PER_FRAME`, `PIPELINE_WAIT_MS=4` and `TEXTURE_NO_WAIT` on were not ported: they delay
    textures or drop draws.
  - `SIZE_FROM_PC`: texture staging and landing sizes were not ported. The first would only delay textures, and
    the second has no equivalent pool here.
  - UMA: raw-address directory pooling, small private read-only buffers, and `VICTORY_INPLACE` over view memory
    are not done (reasons in `host/uma.rs` and `inplace/pool.rs`).
  - `FETCH_QUEUE2`: Kelvaroq's order fence is not ported.

- **Third round:**
  - `VICTORY_QUEUE_*`: the lock-by-place counters of 4cee21f3 are not ported; sorting outside the lock was already
    here.
  - `VICTORY_WAVE_MEETINGS_LEAN`: the cheaper one-lane meeting needs pair meetings this tree does not have.
  - `VICTORY_SOFT_VIEWS`: only `copies`; the `1` and `pool` modes are not ported. A host API the title calls itself
    on tiled-heap memory would find a placeholder.

- **Kemerd `VICTORY_REFRESH_SET`: not done.** It needs a new kind of step, and every walk over steps would have
  to handle it. A walk that missed it would leave copies stale.
- **Biskwit's single walk of a submission's steps (`ONE_WALK`, `STALE_WALKED`): not done.** It rests on parts of
  Biskwit's tree this one does not have.
- **`VICTORY_ASK_SHARED`: partial.** Its `ask_wanted` and warming thread are not ported. It acts only with
  `VICTORY_ASYNC_SUBMIT=1`. Values the CPU writes into title memory after a list ran were not audited.
- **`VICTORY_ASK_AHEAD_NEXT`: partial.** It harvests pages early; with `VICTORY_ASK_SHARED` the next submission
  can use that asking, which rests on that switch's argument.
- **`VICTORY_QUEUE_MARKS`: partial.** The rest of upstream 2ff3e4a (`QUEUE_BATCH`) is not ported.
- **Upstream PR 1278 and PR 1345: partial.** PR 1278's single-pass asking, and PR 1345's shared ranges in
  `card_dirty` and its rehash skip, are not ported.
- **`VICTORY_CARD_MERGE`: partial.**
  - Never compiled by FXC; it logs and stays off if the compile fails.
  - Level 2, GPU atomics on system memory, and a copy given back after a remap are untested.
  - Its default rule keeps today's bytes. The research's "shader wins" rule is `VICTORY_CARD_MERGE_KEEP`.
  - It was reviewed against every other package after the merge (`cpu/L2`). With the send thread its pass is
    handed over behind the sync list. With the lazy compare its pieces are held back as the compare's are. Title
    writes and copies at their place also wait for passes reading other views of their pages. Its own hash
    passes are recorded one by one even with `VICTORY_CARD_INDIRECT`.
- **`VICTORY_HEAP_WARM`:** ported from descriptions of El1xr's code; the pass could not fetch the source itself.
- **`PORT_GUARD` (renderer port #6, another fork/VIctory-lap): not done.** It turns the guards' one lock into a lock
  for readers with per-block claims over atomic block sets, and rewrites the fault, refresh-guard and publish paths;
  ours differ there (`FAULT_UNLOCKED`, `OPEN_DONE`, `put_beside`). Its planning half is covered by `LIST_FRONTS`.
- **`PORT_DESCRIPTORS` (renderer port #2): not done.** `HEAP_HOOKS` replaces the same page scan with the same six
  record stores hooked, and 334 more.
- **A single sparse mirror of title memory on the card (Xenia's model): not attempted.** It is a rewrite of the
  copy model, not a change behind a switch.
