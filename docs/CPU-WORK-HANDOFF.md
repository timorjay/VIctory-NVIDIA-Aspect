# CPU-WORK handoff: findings, changes, and what is left to do

This page is for the agent that takes branch `CPU-WORK` from here. It says:
- what the research found;
- what the branch changes;
- how to test it on the Windows PC;
- how to finish the remaining items;
- how to merge the results.

Read [AGENTS.md](../AGENTS.md) first: it covers setup, the baseline profile and the testing rules.

**State on 2026-11-28.** `CPU-WORK` is pushed. It has three rounds of work on `main` at `4d19562`, and `main` has not
moved since, so the branch merges as a fast-forward:
- **Round 1:** the helper pool, the send thread and a few switches.
- **Round 2:** 13 packages, A to L, plus a review of L.
- **Round 3:** 6 packages, M to R, from VIctory-NVIDIA's commits since the split.
- **Round 4:** 8 packages, S to Z, from stellarr-studio/kelvaroq's public patches.

**None of it has run in the title.** It was made on a Linux machine without Windows or a card. It was checked as
follows:
- `cargo check` and `cargo clippy` for `x86_64-pc-windows-msvc`, on the whole workspace with all features and
  targets. There are no new warnings: victory-gpu has 14, 7 with diagnostics, 8 in lib tests, and clippy 24/32.
- `cargo xtask policy`.
- `cargo test` for `xtask` (8), `victory-formats` (52) and `victory-shader` (226).
- Linux runs of each package's pure logic in scratch copies.

The rest of the `victory-gpu` tests only compile here; run them on Windows (step 3).

## 1. What the research found (brief)

Full findings: [cpu-research.md](cpu-research.md), with 19 source reports in [cpu-research/](cpu-research/).

- **The frame waits on one thread.** The submitting thread is busy about 43 of 49 ms, and the card idles
  10.7-13.3 ms a frame waiting for it. CPU saved on other threads does not show as fps, as the last round's
  0.4 ms showed.
- **The 13.9 ms of refreshes are mostly waiting, not copying.** About 64 flushes a frame each wake the helpers
  and wait for the longest job. On top of that:
  - The helpers run below the title's 13 "highest" threads.
  - The waiting thread ran the relay's copy-back jobs from the shared queue.
  - Hashing is only about 7.5 MB a frame.
- **Of the 10.6 ms of card copies, the byte copy is about 3 ms.** Recording about 920 hash and compare passes
  is about 3 ms, and `card_dirty` about 3 ms.
- **Sending is 1.9-2.2 ms.**
  - Forks that send from a thread of their own need every other user of the queue to wait for it. tapin lost
    the device in 5 of 5 starts when Present did not wait.
  - On 8 cores, moving more than the sending was mixed: upstream PR 1066 was 2.8-25% slower.
- **`VICTORY_ASK_EARLY` asked nothing because it was off.** The launchers clear `VICTORY_*` unless it comes
  through `-More`, and `VICTORY_AB` could not switch it. Even when on, it does not cheapen the submission's own
  asking.
- **Corrections to earlier notes:**
  - `VICTORY_WC_NO_BACK` did not exist in this tree.
  - naixue2233's "4.1 GB/s write-combined wall" was measured on cached memory with guard faults.
  - GPU upload heaps are not available on Windows 10 19044.
- **The next limit is probably the card,** at about 37-38 ms (26-27 fps), once 11-12 ms are off this thread.
  Neo found the title's main thread next, on a setup that prepares on its own thread.

## 2. What the branch changes

Every new behaviour is behind a switch that is **off by default**. There are four exceptions:
- `VICTORY_WIDE_OWN` is on. A caller of the helper pool runs only its own jobs; `=0` restores the old behaviour.
- Textures due in a refresh are ordered largest first.
- `VICTORY_PLACED_WAITS` is on. It is a correctness fix that only refuses more card-step plans; `=0` is the old
  behaviour.
- The CLZERO fix in `console_insn.rs` has no switch. A guarded line is zeroed with plain stores, which fault and
  open it; before, the emulation crashed in a loop (Kelvaroq issue #14).

[cpu-switches.md](cpu-switches.md) lists every switch, about 95, with:
- its default;
- whether `VICTORY_AB` can flip it;
- its source;
- what to check in game.

### Commits (first parent, oldest first)

| Commit | What |
|---|---|
| `a2c6922` | Helper pool: a caller runs its own jobs; probe, two ends, caller spin, per-job helper priority, `VICTORY_PAD_US`; frame line for the waits |
| `38f3794` | `VICTORY_ASK_EARLY` switchable in-run, with its skip reasons logged |
| `b9e066c` | `VICTORY_TEXTURE_HASH_EVERY` |
| `baaf811` | `VICTORY_ASK_SERIAL` |
| `39c1e63` | Send thread `VICTORY_SEND_THREAD` (`host/sender.rs`); every other queue use drains it first |
| `5a6032d` | docs: research page and reports |
| `9d14048` | Package B: lazy compare (`host/lazy.rs`), one `ExecuteIndirect` for card passes (`host/card_table.rs`) |
| `2bd3771` | A: write-combined copy-back skip (`wc.rs`, xmem.rs plumbing), 64-byte change masks (`runs.rs`) |
| `f1ea495` | K: detiling on the card (`victory-formats/src/texture/card.rs`, `victory-gpu/src/texture/card.rs`) |
| `a45302a` | H1: RESET_ASIDE, FLUSH_BESIDE (`host/beside.rs`), COPIED_SHARED, RESULT_RING (`host/ring.rs`), HEAP_WARM (`host/warm.rs`) |
| `d642022` | I: waterfall-by-shape proof, disjoint LDS barriers (`victory-shader`, `emit/disjoint.rs`) |
| `c68cc84` | E: write stamps and batched checks (`shadow/checks.rs`), TITLE_RANGE, SEND_COPIED_FIND, DECLARE_ACROSS_LISTS, BATCH_DECLARED |
| `78530cf` | D: hot pages (`watch/hot.rs`), GUARD_HOT, ASK_EARLY_ONCE, ASK_SHARED (`watch/stamps.rs`, `queue/behind.rs`) |
| `79db234` | H2: WIDE_THREADS, HELPER_CPUS, HELPER_OFF_SIBLING, PASSES_HOT, WIDE_CHAIN, HEAP_SYNC_FIRST, TEXSPK_PASS_MS, QUEUE_MARKS, PLAN_ONCE |
| `d79455c` | F: XXH digest, cooling, hash skips, pieces, partial detiling, hash behind (`texture/quick.rs`, `texture/behind.rs`), WB staging, in-place reads |
| `5d951f1` | C: card lists recorded on the send thread (`host/card_rec.rs`) |
| `9b17dc3` | J: ONE_JOIN (`wide_each_begun`), ASK_AHEAD_NEXT |
| `27ee2c0` | L: card merge of copies opened in place (`host/merge.rs`, `host/merge/rule.rs`) |
| `7ce7a14` | G: SEND_ONE_PASS, STREAM_COPY, SEND_DMA, UNDER_MASKS (`masked.rs`), SEND_FUSED |
| `5d0f443` | docs: switch page, CHANGES.md, settings.md |
| `06468f2` | L2: CARD_MERGE reviewed against the others (send thread, lazy compare, other views) |
| `f96bd1f` | docs: the review's notes |
| `8a66ccc` | docs: this handoff page |
| `da96123` | N: EXACT_NO_WAIT; QUEUE_BATCH, QUEUE_DUE_KNOWN |
| `2a38149` | M: CARD_ROOM_AUTO, HEAP_SYNC_AT_SUBMIT (`heap_marks.rs`), wider helper priority |
| `ad89609` | R: ALLOCATOR_TRIM, BUDGET_PACK, SLOT_EVICT, memory line |
| `09cf17b` | P: EARLY_DEPTH, WAVE_MEETINGS_LEAN (victory-shader) |
| `89f9275` | O: PLACED_SNAPSHOT (`host/place.rs`), PLACED_ORDER only with it; PLACED_SOURCE / PLACED_WAITS refusals in card_steps.rs. The merge commit also adds the `VICTORY_PLACED_WAITS` switch |
| `44575ad` | Q: SOFT_VIEWS=copies (victory-hle xmem books, guards, reads) |
| `fb4b800` | docs: round 3 |
| `ac882f0` | U: ASYNC_PRESENT, FRAMES_AHEAD (`queue/behind.rs`) |
| `7e7ea69` | T: WATCH_RESERVATION (`watch/reservation.rs`), TRIM_SUBMIT_CLOCKS, REFRESH_SCRATCH, NO_DRAWS |
| `b3b997c` | V: BATCHED_RESIDENCY (`texture/residency.rs`), SHORT_REMAP_LOCK, TEXTURE_SCOPED_REMAP (`watch/scoped.rs`, xmem extents), STAGING_CLASSES |
| `3144495` | S: DIRECT_CONSTANTS (+ `_ORDER`) (`host/direct.rs`) |
| `6365955` | X: REBAR_COPIES_MB (`shadow/rebar.rs`), FETCH_QUEUE2 (`host/lane.rs`) |
| `dc444e9` | W: MESH_LAUNCH (`launch.rs`, `victory-shader` `emit/launch.rs`), SCOPED_CARD_BARRIERS, RELAY_COPY_RUNS (`host/fetch_runs.rs`) |
| `87e3335` | Y: SIZE_FROM_PC (`host/pc.rs`), ADAPTER_PREFER_HIGH, the CLZERO fix (`console_insn.rs`), WAVE64_PAIRED (`paired.rs`) |
| `57c6237` | Z: UMA_POOL (xmem slabs, `inplace/pool.rs`), UMA (`host/uma.rs`) |

Each package merge has one commit per change under it. Every commit body names its source and the source's
measured numbers. Each says "not run in the title".

### Where packages meet (resolved at merge, by reading only)

- **ONE_JOIN with FLUSH_BESIDE:** the beside thread only hands its work out, and the single wait runs after the
  preludes.
- **ONE_JOIN with TITLE_RANGE:** a title copy waits only for handed-over work that reads its pages.
- **RESULT_RING with the lazy compare:** all compare slots use the ring's limit, the lazy sweep included.
- **COPIED_SHARED with REFRESH_STAMPS:** every read of `Shadow::copied` goes through `copied_look()`.
- **SEND_DMA with CARD_MERGE:** DMA gives way for merged copies.
- **SEND_DMA with CARD_RECORD_SEND:** the copy-fence wait lands just before the sync list in both modes.
- **CARD_MERGE with the send thread:** its pass is a send-thread job behind the sync list.
- **CARD_MERGE with the lazy compare:** its pieces are held back as the compare's are.
- **TEXTURE_PIECES:** it needs `WIDE_OWN`. Don't cycle the two together.
- **CARD_DETILE with WB_STAGING:** K's plan sets the staging size, and F's switch picks the memory kind.
- **WAVE_MEETINGS_LEAN with DISJOINT_BARRIERS:** a meeting is left out if either says so. Where they disagree,
  `disjoint.rs` gives way.
- **HEAP_SYNC_AT_SUBMIT with HEAP_SYNC_FIRST:** FIRST gives way when a mark is known.
- **SOFT_VIEWS with CARD_MERGE and in-place:** both are refused on soft memory, which reads as a placeholder.
- **DIRECT_CONSTANTS with UMA:** a fill shown on its host copy is skipped before UMA could bind it, so direct
  wins.
- **TRIM_SUBMIT_CLOCKS with DIRECT_CONSTANTS:** both live in `run_deferred`'s loop. Kept fills are skipped, and the
  clock rows close around them.
- **UMA_POOL with CARD_MERGE:** the 174 MB copy opens across slabs side by side, after a per-driver self-test.
  UMA_POOL never opens a soft view's slab.
- **SHORT_REMAP_LOCK with TEXTURE_IN_PLACE_READ:** the short lock gives way. In-place reads keep the lock until
  detiling ends.
- **REBAR_COPIES with copy-back:** BAR memory is never read by the CPU. A copy that shaders write goes by the queue.
- **ASYNC_PRESENT with the send thread:** Present still drains the send thread first.
- **SOFT_VIEWS and the guards:** a view is made real through the lock-free fault path's bits, never while holding
  the views lock. This differs from the source, to avoid a lock-order deadlock found here.

## 3. Testing steps (Windows PC with the card)

Hardware of record: RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044. Baseline profile: Series S at 1080p, warm
cache, `-NoSmoothMotion`.

1. **Get the branch and build.**
   ```powershell
   git fetch origin; git checkout CPU-WORK
   cargo xtask agility          # Windows 10
   cargo build --locked --profile diag -p victory --features diagnostics
   cargo test --workspace --locked
   ```
   Report any failing `victory-gpu` test by name. `depth_bounds_pipeline_loads_and_filters_draws` failed before
   this branch.

   These tests were never run, only compiled:
   - `wide_tests`
   - `begun_tests`
   - `sender` tests
   - `lazy`, `card_table`, `ring`, `card_rec` and `checks` tests
   - `watch` hot and stamps tests
   - `texture` digest and partial tests
2. **Baseline with all switches off.** Use `autotest.ps1` on a copy of the save for 420 s. Record the
   frame-rate line, `preparing per frame, the submitting thread`, `the card's clock per frame`, draws a frame,
   and captures. Compare against `main` with `scripts/ab.ps1 -Old 4d19562 -New .`. They should be equal, except
   for the effect of `VICTORY_WIDE_OWN` and the largest-first texture order. If not, bisect the package merges
   with `VICTORY_WIDE_OWN=0`.
3. **Check the critical path first.** Run `VICTORY_AB='23,VICTORY_PAD_US'`. The frame should grow by about 2.8 ms
   (28 x 100 µs). Then compare one launch at `-Resolution 540`: if fps rises, the card is near the limit.
4. **One group at a time, in the order of [cpu-switches.md](cpu-switches.md).** Use at most 3 switches per
   `VICTORY_AB` run (8 phases of 23 s, two or more cycles in 600 s).
   ```powershell
   $gameExe = 'D:\My Games\My Title\game.exe'   # the user's exact path; check it with Test-Path
   .\scripts\autotest.ps1 -Exe $gameExe -Seconds 600 -More @{ VICTORY_PIPELINE_BOOK='0'; VICTORY_AB='23,VICTORY_HELPER_PRIORITY,VICTORY_WIDE_PROBE_US,VICTORY_WIDE_TWO_ENDS' }
   ```
   Fit each switch's effect per phase against the scene's load (draws or list calls a frame), as in
   [testing.md](testing.md). A faster phase with fewer draws fails. Read each group's own frame line.
   Switches read once need two launches:
   - `VICTORY_TEXTURE_XXH`, `VICTORY_WIDE_THREADS`, `VICTORY_CARD_MERGE`;
   - `VICTORY_WATERFALL_SHAPE`, `VICTORY_DISJOINT_BARRIERS` (shader cache: measure warm runs);
   - `VICTORY_HEAP_WARM`: measure the first world frame over cold starts.
5. **Required checks before any switch can become a default:**
   - **Picture, for every switch:** captures of the opening cutscene and a fixed gameplay route, with the switch
     off and on.
   - **`VICTORY_REFRESH_CHECK=1`** for:
     - REFRESH_STAMPS, after its `=check` mode shows 0 differing;
     - TITLE_RANGE, ONE_JOIN, WATCH_HOT, ASK_SHARED;
     - TEXTURE_PARTIAL, SEND_DMA, SEND_FUSED, CARD_MERGE.
   - **`VICTORY_D3D12_DEBUG=1` once** for RESET_ASIDE, CARD_INDIRECT, CARD_RECORD_SEND, CARD_DETILE and
     CARD_MERGE.
   - **`VICTORY_SEND_THREAD`:** 20 or more cold starts without device removal, with Present in the scene.
   - **`VICTORY_WC_NO_BACK`:** screenshots are mandatory. Upstream got near-black cutscenes.
   - **`VICTORY_CARD_DETILE` and `VICTORY_CARD_MERGE`:** the log must show the shader compiled (FXC never saw
     either). Run `VICTORY_INPLACE_PROBE=2 VICTORY_INPLACE_PROBE_MB=256` once before CARD_MERGE.
   - **`VICTORY_TEXTURE_COOL`:** the intro and boot videos and the loading animation (wt5 regression).
   - **Third round:**
     - `VICTORY_SLOT_EVICT` and `VICTORY_PLACED_SNAPSHOT`: captures.
     - `VICTORY_EARLY_DEPTH`: glass around characters.
     - `VICTORY_SOFT_VIEWS=copies`: scene cuts, `VICTORY_REFRESH_CHECK=1`, a long run for hangs, the 10 s soft-view
       log line, and the three tests that came with it.
     - `VICTORY_BUDGET_PACK` and `VICTORY_PLACED_SNAPSHOT`: the debug layer.
     - `VICTORY_PLACED_WAITS`: A/B it off against on, and check that late waits stay small.
   - **Fourth round:**
     - `VICTORY_DIRECT_CONSTANTS`, then `_ORDER` separately: captures of the opening cutscene and a crowded
       scene, `VICTORY_REFRESH_CHECK=1`, the debug layer once.
     - `VICTORY_TEXTURE_SCOPED_REMAP`: watch for access violations in `Staging::refresh_now` while the world
       streams in.
     - `VICTORY_SCOPED_CARD_BARRIERS`: `VICTORY_REFRESH_CHECK=1` and `upcheck`.
     - `VICTORY_MESH_LAUNCH`: captures of mesh draws, and check that the PSO is accepted.
     - The UMA switches: `VICTORY_UMA_POOL=1 VICTORY_INPLACE_PROBE=2` first. Then the memory line, then
       `CARD_MERGE` with the pool, then `VICTORY_UMA` with captures (mandatory).
     - `VICTORY_WAVE64_PAIRED`: black or red blocks, and long runs for crashes.
     - `VICTORY_ASYNC_PRESENT`: input latency, with `VICTORY_ASYNC_SUBMIT=1`.
     - `VICTORY_REBAR_COPIES_MB`: needs Windows 11 with GPU upload heaps; on 19044 it is inert.
     - The CLZERO fix runs by default. Its Windows test (guarded, read-only, reserved and free pages) was only
       compiled.
6. **Record for each result:** the Windows build, CPU, GPU, RAM and driver; median and p95 frame ms; the
   submitting thread's ms; card idle; peak VRAM; crashes; visual defects. Measure the cutscene and the route
   separately. Then combine only what gained, and A/B the combination again.

## 4. Implementation steps for what is left

Each item below is not done or only partly done. Follow the same rules as before:
- a switch, off by default, through `crate::asked!` so `VICTORY_AB` can flip it;
- no `cargo fmt`, because the tree is not rustfmt-clean;
- a doc comment with the source and its numbers;
- the source fork credited in the commit.

1. **Kemerd `VICTORY_REFRESH_SET`.** One refresh step per list instead of about 52,000 single steps a frame
   (`memory.rs` about line 746). It needs a new `Step` variant, and every walk over steps must know it: `Batch`
   (`copy_spans`, `refresh_front`, `refresh_ahead`, `front_spans`), `card_steps.rs`, `upcheck.rs`, J's
   `Behind`, E's `BATCH_DECLARED`. Grep `Step::Refresh` for the full list. Source: Kemerd/VIctory-NVIDIA-RT.
2. **Biskwit `ONE_WALK` / `STALE_WALKED`.** One walk of a submission's steps (−1.0 ms there). It may now be
   possible on top of E's `REFRESH_STAMPS`. Source: Biskwit/VIctory-reloaded (report 15).
3. **`VICTORY_ASK_SHARED`.** Port VIctory-lap's `ask_wanted` and warming thread. Audit the CPU's writes into
   title memory after a list ran: the relay copy-back, read-backs, `Step::Run`. Each must raise the floors
   (`watch/stamps.rs`).
4. **`VICTORY_ASK_AHEAD_NEXT`.** Let the asking stand in for the next submission's own. It needs proof that
   nothing of ours writes title memory untold in between (report J notes; `wrote()` with no asking standing).
5. **`VICTORY_QUEUE_MARKS`.** Port the rest of upstream 2ff3e4a (`QUEUE_BATCH`).
6. **Upstream PR 1278 and PR 1345.** Port PR 1278's single-pass asking (watch.rs internals), and PR 1345's
   shared ranges in `card_dirty` plus its rehash skip in `card_before`.
7. **`VICTORY_CARD_MERGE`.**
   - Send its hash passes through `card_table` when `VICTORY_CARD_INDIRECT` is on.
   - Test level 2, GPU atomics on system memory, and giving a copy back after a remap.
8. **Third round's partial items:**
   - the lock-by-place counters of 4cee21f3;
   - the one-lane wave meeting of 89cfae29, which needs pair meetings;
   - the `1` and `pool` modes of soft views.
9. **Fourth round's partial items:** see "Not done, or partial" in [cpu-switches.md](cpu-switches.md). In short:
   - `FILL_WAIT` and `COPY_SMALL`;
   - two `SIZE_FROM_PC` sizes;
   - UMA's directory pooling and private read-only buffers;
   - Kelvaroq's order fence for `FETCH_QUEUE2`.
10. **Doc fix:** the `VICTORY_HELPER_PRIORITY` comment in `cores.rs` says the preparing thread is time-critical. With
   `VICTORY_ASYNC_SUBMIT=1` it is `victory-submit` at above-normal (`queue/behind.rs`).
11. **Decided against for now:**
   - **A sparse mirror of title memory on the card (Xenia SharedMemory, shadPS4 PR 5047/5100):** a rewrite of
     the copy model.
   - **Dolphin's sampled hashing and PPSSPP's partial-height hash:** they can miss changes.

To make a measured switch the default: change `crate::asked!(...)` to `crate::toggled!(...)` (or the knob's
default value). Then update its doc comment, [cpu-switches.md](cpu-switches.md), [settings.md](settings.md),
`CHANGES.md`, and the launcher if the launcher sets it.

## 5. Merging steps

1. **Into this repository's `main`.** `main` is still `4d19562`, so `CPU-WORK` fast-forwards. Do this only when
   the user asks. Open a pull request with the repository's template (if any), the test results of step 3, and
   the defaults that changed. The switches are off, so merging before measuring changes almost nothing.
   `VICTORY_WIDE_OWN` and the texture order still need the step 2 baseline first.
2. **Merging one package only** (for other forks): cherry-pick its merge commit with
   `git cherry-pick -m 1 <merge>`.
   - Packages B, C, E, F, G, H1, J and L assume the first-round pool and send thread (`a2c6922`, `39c1e63`).
   - C needs B; L2 needs L, G, C and B.
   - Conflict hot spots:
     - `host.rs`: `split_line`, where every package added one frame-line call (keep all); `card_before`;
       `Batch`; `submit`.
     - `shadow.rs`: `nothing_new`, `Spread`, `copied`.
     - `texture.rs`: staging.
3. **If `main` moves before the merge:** merge `main` into `CPU-WORK`, not a rebase, because the branch is
   pushed. Then re-run the type-checks with the shims described below, or a real Windows build, and step 2.
4. **Cleanup.** The package branches (`cpu/A` to `cpu/L2`, `worktree-agent-*`) were local only and are not
   pushed. Their worktrees under `.claude/worktrees/` can be removed with `git worktree remove`; `.claude/` is
   excluded in `.git/info/exclude`.

Type-checking the Windows target on Linux: the C and asm build scripts (blake3, mimalloc) need `cl.exe`,
`ml64.exe` and `lib.exe`. A shim that only creates the output file is enough for `cargo check`. With them on
`PATH`, run `cargo check --locked --target x86_64-pc-windows-msvc -p victory-gpu [--features diagnostics]
[--tests]`. This is a type-check only; it builds nothing that can run.

## 6. Credit and references

All ports keep the source's GPL-3.0 terms and name the source in the code and the commit.

**VIctory forks** (on GitHub):
- **trustno1-coder/VIctory-NVIDIA** (upstream):
  - helper priority 80c70b7;
  - GUARD_HOT 71fb272;
  - HEAP_SYNC_FIRST f1edd66;
  - helper count 64d4931;
  - texture queue 2ff3e4a;
  - write faults without the lock 3f55056 (readmet3xt-lab, fixes by Machad3x and GRG-DA, default by henriazz10);
  - PR 38 (kernel-asking race review), PR 501 (ballsimulation's lazy compare);
  - PR 1066, PR 1278 and PR 1345 (qlfu), PR 1373.
- **KyleS98/VIctory-Neo** (Kyle Soderlund): lazy compare 8556a378, waterfall shape 37b0ace, one-page fault 0fb1e38e,
  and its profiling of the next limit.
- **kylepelham/El1xr:**
  - send thread a8c53e9740, card lists on it fe16a09238;
  - SKIP_WC_BACK 00950ac4, TEXTURE_HASH_BEHIND 30ae8217;
  - RESET_ASIDE 5875dfcc, FLUSH_BESIDE 4c9f4e9b, COPIED_SHARED 604d1212, RESULT_RING cd42d77f, HEAP_WARM 0d40ef1a;
  - wait spin 65acbc8a;
  - port.rs.
- **crbns/victory-tapin:** Present waits for the send thread, d86d0ebb.
- **Vaximous/Victory-Blueyes:** a caller runs its own jobs (caada68), WIDE_PIECES 105305a, REFRESH_PIECES.
- **ReZOnGithub/VIctory-lap:** two ends, NOTE_CHUNKS, TITLE_RANGE 6a3fef39; ASK_SHARED c403372 and 3dc581c;
  LAND_NOT_KB; the hash interval.
- **The rest:**
  - tiadiff/VIctory-NVIDIA-LowStutter: e4d5707f0c, d780a1f;
  - RipcuBAN/victory-fork: CHANGED_RUNS;
  - Biskwit/VIctory-reloaded: UNDER_MASKS 649f5df, REFRESH_STAMPS, plan once;
  - Kemerd/VIctory-NVIDIA-RT: REFRESH_PROBE_US, SEND_COPIED_FIND, DECLARE_ACROSS_LISTS, REFRESH_SET, and the
    send-thread idea;
  - ToLIManl/VIctory-Hydra: disjoint barriers;
  - naixue2233: copy research;
  - Dathinel/victory-4gb, ECHOZwei/TRIDENT, Xbygone/victory-bygone, Proudnoob4/victory-perf,
    fxceless/victory-fork (3461f52faa), stellarr-studio/kelvaroq;
  - mobdon/RustXenon: PR 167.
- **The tracker:** a port tracker.

**Round 3, trustno1-coder/VIctory-NVIDIA:**
- 22035389 (card room), d2e24b3b (heap round at submit), 80c70b71 (helper priority);
- 3cb7b8f1 (exact refreshes), abf1020d / 2de963dd / 4cee21f3 (texture queue);
- af242dab (placed snapshot, k0ma);
- 41b4a056 (early depth), 89cfae29 (wave meetings);
- fb838e82 (soft views);
- 64d4931b (memory stack, from skornuta/victory-memory-stack 57fb136).

The comparison that chose them is "VIctory-NVIDIA vs VIctory-NVIDIA-Aspect: why upstream runs faster" (the user's
notes, 28 November).

**Round 4, stellarr-studio/kelvaroq** (main at 92606ea7, GPL-3.0-or-later; its engine is fxceless/victory-fork
f85101b plus patches):
- patches 0002, 0004, 0012, 0030, 0032, 0037, 0038, 0039, 0040, 0041, 0045, 0046, 0048, 0052, 0053, 0061, 0063;
- its launcher's hardware sizing;
- issue #14 (CLZERO), #29 (laptop adapter), #11, #19, #22 (testers' numbers).

The review that chose them is "Kelvaroq: what VIctory-NVIDIA-Aspect can take from it" (the user's notes,
28 November).

**Other projects and papers:**
- DXVK (doitsujin): `dxvk_queue.cpp`, submission thread.
- vkd3d-proton (HansKristian-Work): `command.c` queue worker, `swapchain.c`.
- Xenia: SharedMemory and the `texture_load_*` compute shaders.
- RPCS3: `cs_deswizzle_3d`, the RSX offload thread, `VKDMA.cpp`.
- shadPS4: page manager, PR 1973, 5047, 5100.
- PCSX2: MTGS, texture-cache hash cache, partial preloading.
- Dolphin: PR 2172, 7539, 11098.
- PPSSPP: texture hash back-off, PR 21808.
- Vita3K: `hash_generation`. Azahar (Citra): cached-page counts.
- fpPS4: `vm_track` counters. xemu: QEMU dirty bitmaps. Cxbx-Reloaded.
- Box64 (ptitSeb): `CheckHotPage`. FEX-Emu: invalidation tracker.
- Wine: write watch through userfaultfd and PAGEMAP_SCAN (Paul Gofman).
- QEMU/KVM: `KVM_DIRTY_LOG_INITIALLY_SET` (Jay Zhou's patch).
- .NET runtime: software write watch.
- C. Curtsinger and E. Berger, "Coz: Finding Code that Counts with Causal Profiling", SOSP 2015, the idea behind
  `VICTORY_PAD_US`.

Exact files and links are in [cpu-research/](cpu-research/) (reports 01-19) and in each commit message. Some vendor
pages were blocked during the research (learn.microsoft.com, developer.nvidia.com, gpuopen.com, dolphin-emu.org,
lwn.net, gitlab.winehq.org, the port tracker's site). Claims from them come from search summaries and are marked so in the
reports.
