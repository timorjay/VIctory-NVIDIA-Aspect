# CPU-WORK switches: what each does, and how to check it

Branch `CPU-WORK` implements the findings of [cpu-research.md](cpu-research.md). Each finding sits behind a
switch. All of them are **off by default**, except `VICTORY_WIDE_OWN`, which is on.

**None of this has run in the title.** The work was done on a Linux PC without Windows or a card. Every change was
type-checked for `x86_64-pc-windows-msvc`, with and without diagnostics and with the tests, and checked with
`cargo clippy`. No new warnings were added. Logic that could be lifted out of the Windows code was tested on Linux
in scratch copies. The `victory-formats` and `victory-shader` tests ran in the tree. Nothing was measured.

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
| `VICTORY_HELPER_CPUS=auto\|<list>` | off | yes | Helpers kept to processors the title does not pin | Biskwit; research 11 | |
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
| `VICTORY_DECLARE_ACROSS_LISTS` | off | yes | A repeated declaration of shader writes in one submission is skipped | Kemerd | |
| `VICTORY_BATCH_DECLARED` | off | yes | Declared ranges gathered as the steps run; `joined()` in place | upstream PR 1345 | |
| `VICTORY_SEND_COPIED_FIND` | off | yes | Card copies found by start, not a walk of all | Kemerd | |
| `VICTORY_ONE_JOIN` | off | yes | One wait for helpers per submission: refreshes are handed over and waited for only before title writes, shader use, snapshots and sending | RPCS3 offload; research 16 | captures, `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_FLUSH_BESIDE` | off | yes | The last flush runs on its own thread while preludes are recorded | El1xr 4c9f4e9b | |
| `VICTORY_RESET_ASIDE` | off | yes | A list's prelude is reset with the list, off the submitting thread | El1xr 5875dfcc | `VICTORY_D3D12_DEBUG=1` once |
| `VICTORY_COPIED_SHARED` | off | yes | `Shadow::copied` read under a shared lock | El1xr 604d1212 | |
| `VICTORY_HEAP_SYNC_FIRST` | off | yes | The heap-record round begins when a late submission takes the lock | upstream f1edd66 | "ranges held" waits |
| `VICTORY_PLAN_ONCE` | off | yes | The card-step plan made once a submission | Biskwit | |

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
| `VICTORY_SEND_DMA` | off | yes | The copy engine moves the sent bytes; CPU-side writers wait for it (gives way to `CARD_MERGE`) | research 06 stage A | waits near 0; captures |
| `VICTORY_SEND_FUSED` | off | yes | Refreshes write changed runs into the send memory while in cache | research 10 | runs falling back |
| `VICTORY_UNDER_MASKS` | off | yes | Changed words under shader writes sent as one mask per 4 KiB | Biskwit 649f5df | captures |

## 6. Card copies (`card_before`, `host/lazy.rs`, `host/card_table.rs`, `host/ring.rs`, `wc.rs`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_LAZY_COMPARE_MB=<MiB>` (+ `VICTORY_LAZY_NARROW`) | 0 | yes (64) | Big card copies compared where written lately plus a rotating sweep | Neo 8556a378, upstream PR 501 | captures; a first write lands up to one sweep late |
| `VICTORY_CARD_INDIRECT` | off | yes | The hash and compare passes as one `ExecuteIndirect` a list | research 16 | debug layer once; card ms |
| `VICTORY_RESULT_RING` | off | yes | The compare's result area as a ring | El1xr cd42d77f | |
| `VICTORY_WC_NO_BACK` (+ `_KB=1024`) | off | yes | Shader results of 1 MiB or more in write-combined title memory stay on the card | El1xr 00950ac4, upstream | **mandatory** captures of the opening cutscene and a route (upstream went near-black) |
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
| `VICTORY_TEXTURE_IN_PLACE_READ` | off | yes | Committed watched textures detiled in place | research 08 | |
| `VICTORY_CARD_DETILE` | off | yes | Detiling in a compute shader on the card (all modes the CPU detiler has; tested byte for byte in Rust) | Xenia, RPCS3 | the shader compiles (logged); captures; debug layer |
| `VICTORY_TEXSPK_PASS_MS=<ms>` | 0 | yes (8) | A time budget for the texture pass | upstream | a texture can show a frame late |
| `VICTORY_QUEUE_MARKS` | off | yes | Lock-free marks for the texture queue (part of upstream 2ff3e4a) | upstream | |

The all-zero scans in `texture.rs` now check 64 bytes at a time, with no switch: the answers are the same.

## 8. Card-side work (shaders; read at translation, so compare two launches)

| Switch | Default | What | Source |
|---|---|---|---|
| `VICTORY_WATERFALL_SHAPE` | off | Waterfall loops proven read-only by their shape run as one pass | Neo 37b0ace, LowStutter d780a1f |
| `VICTORY_DISJOINT_BARRIERS` | off | LDS barriers between writes proven disjoint are left out | VIctory-Hydra |

Both are in the shader cache's key, so each setting has its own cache. Measure warm runs only, by card time.

## 9. Third round (`CPU-WORK` after `8a66ccc`)

| Switch | Default | A/B | What | Source | Check |
|---|---|---|---|---|---|
| `VICTORY_CARD_ROOM_AUTO` | off | no | Card room for title buffers (18% of the budget, 512-2,048 MiB) and windows (9%, up to 1 GiB) from the video-memory budget, where `VICTORY_CARD_BUFFERS_MB` / `_WINDOWS_MB` are unset. Under the launcher only the windows half applies | trustno1-coder 22035389 | compute-pass times, peak VRAM |
| `VICTORY_HEAP_SYNC_AT_SUBMIT` | off | yes | The heap-record round asked for at the title's submit, marked per submission (`heap_marks.rs`) | d2e24b3b | "waiting for the heaps' records"; tables picked by index |
| `VICTORY_HELPER_PRIORITY` (wider) | 0 | yes | Also raises `victory-aside`, `victory-flush-beside` and the relay's landings; the heap-sync thread rechecks each round | 80c70b71 | no starvation at level 3 |
| `VICTORY_EXACT_NO_WAIT` | off | yes | A texture refresh that meets a remap first reads the texture through the kernel and waits only if a page is away; keeps `TEXTURE_NO_WAIT=0`'s skin fix | 3cb7b8f1 | faces and the opening cutscene |
| `VICTORY_QUEUE_BATCH` | off | yes | The texture pass tells the queue 16 slots at a time under one lock | abf1020d | late or black slots |
| `VICTORY_QUEUE_DUE_KNOWN` | off | yes | What the queue knows of a slot comes with the due slots in the same lock take (uses `QUEUE_MARKS`' marks) | abf1020d | |
| `VICTORY_PLACED_SNAPSHOT` | off | yes | Constants read only from bytes a copy at its place wrote are copied at the draw's place on the card; `VICTORY_PLACED_ORDER` now works only with it | af242dab (k0ma) | captures; debug layer once; card time |
| `VICTORY_PLACED_WAITS` | **on** | yes | With card steps taken, a copy at its place that waits for flights refuses the plan. It closes a hole where such a copy read title memory before the flights landed. Refusing falls back to the wait: it may cost time, never the picture. `=0` is the old behaviour | found in the port | late waits |
| `VICTORY_EARLY_DEPTH` | off | no (shader) | Pixel programs keep the console's early depth test (also the glass-over-heads fix) | 41b4a056 | glass in front of and behind characters |
| `VICTORY_WAVE_MEETINGS_LEAN` | off | no (shader) | No group barrier for LDS accesses no plain write can reach without a waiting barrier; gives way with `DISJOINT_BARRIERS` | 89cfae29 (part) | decals; card time |
| `VICTORY_SOFT_VIEWS=copies` | off | no | Page views made by mapping copies kept in the books until touched, against freezes at scene cuts | fb838e82 (copies mode) | scene cuts with captures; `VICTORY_REFRESH_CHECK=1`; a long run for hangs |
| `VICTORY_ALLOCATOR_TRIM` (+ `_S=30`) | off | yes | A list's or prelude's allocator older than that is renewed at its next reset | 64d4931b (skornuta/victory-memory-stack 57fb136) | private memory over a long session |
| `VICTORY_BUDGET_PACK` | off | yes (new lists) | Lists' mapped indirect budgets packed into shared 64 KiB buffers | same | debug layer once |
| `VICTORY_SLOT_EVICT` (+ `_PERCENT`, `_LOW_PERCENT`, `_MB`) | off | yes | Above 85% of the card's budget, idle texture copies only table-read slots show are let go and made again when needed | same | **picture risk:** a slot picked by index can read a null view until remade; captures |

## Not done, or partial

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
- **A single sparse mirror of title memory on the card (Xenia's model): not attempted.** It is a rewrite of the
  copy model, not a change behind a switch.
