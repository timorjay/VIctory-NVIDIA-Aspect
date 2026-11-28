# 15 — Newest public work on the submitting / preparing thread (questions 1-3, 7)

Researched 2026-11-28 (session date). Local tree: `this repository` at `4d19562` (61 commits, Aspect12's own history: upstream SHAs are not in it, so "do we have it" was checked by grepping switch names, function names and code in `crates/victory-gpu/src`).

## How this was gathered, and limits

- **The port tracker's site is unreachable from this session**: WebFetch gives `getaddrinfo ENOTFOUND` and curl gives a proxy `403` on CONNECT. The host has to be allowed in the session's network settings. **Nothing from the tracker is in this report.**
- The GitHub MCP tool only reaches `aspect12/victory-nvidia-aspect`. Sources were read through WebFetch of github.com pages and `curl` of `raw.githubusercontent.com`. Only read, nothing cloned or run. Downloaded copies are in `.../scratchpad/research/dl15/`.
- GitHub **code** search needs sign-in. **Commit** search works without it (`github.com/search?type=commits`), but after about 8 queries it returned HTTP 429, so the identifier searches are only partly done. Underscore identifiers such as `CARD_RECORD` tokenise badly. Quoted full names (`"VICTORY_CARD_RECORD_SEND"`, `"VICTORY_ASK_EARLY"`) worked.
- Legend: **[code]** = I read the source. **[page]** = taken from a PR, commit or README page (the author's own numbers). **[inferred]** = my reading.

---

## A. Ranked findings for our submitting thread

The estimated ms for our tree is my judgement from the source numbers and what our tree already has. Re-measure it with `VICTORY_AB` before trusting it.

| # | Change (source) | Their measured effect | Have we got it? | Est. for us |
|---|---|---|---|---|
| 1 | **PR #1278** (qlfu), write watch + Batch: a single-pass `ask_once`, `ahead` sorted with binary search, `nothing_new` fast path with a single-page `BTreeMap::get`, one-entry MRU caches in `Batch::add`, and skipping the `ranges` allocation and `ask_ahead` calls while `ask_once` stands | prep 46.95 → 41.75 ms, median fps 15.65 → 17.75 (+13.4%), 5700X + 4070 Ti, 1440p Series X [page] | **Partly.** Ours has a sorted `Ahead::holds` with `partition_point` (watch.rs:202), the `KEPT` atomic, and an early return in `ask_ahead` (watch.rs:463). Missing: the caller still builds `ranges` every flush (host.rs:8400, 8571), no MRU cache, no single-page fast path [code] | 1-3 ms |
| 2 | **PR #1373** (qlfu): `nothing_new` checks for 32 spans under one `JOURNAL.read()`, with a stack `[CopySnap; 32]` | submitting thread 52.45 → 50.16 ms (−2.29), "in the lists' steps" −3.6%, fps +3.4%; about 5,100 of 6,100 copies a frame skipped [page] | **No.** Ours takes `copied` plus a journal read per span (shadow.rs:3938, watch.rs:913; host.rs:8393/8411/8464/8555/8587) [code] | 1-2 ms |
| 3 | **Biskwit `VICTORY_REFRESH_STAMPS`**: a copy keeps a stamp of its up-to-date range, cleared by any journal write on its pages, so the refresh is skipped with no lock | −0.5 ms a frame; about 9,000 of 10,500 refreshes skipped; a check against 1.7 M skips found none wrong [page] | **No** [code] | 0.5-1.5 ms. It overlaps #2: pick one |
| 4 | **Biskwit**: the write-watch journal in 4 MiB pieces instead of one tree | a look 111 → 20 ns, about 10,000 looks a frame, about 1 ms off the submitting thread [page] | **No.** Ours is one `BTreeMap` (watch.rs:237) [code] | ≈1 ms |
| 5 | **Kemerd `VICTORY_REFRESH_SET=1`** (host/sets.rs): one `Step::RefreshSet` per list instead of one `Step::Refresh` per title-memory copy (about 245 × 191 lists, "about 52,000 single steps a frame"). Every walk (`copy_spans`, `refresh_front`, `refresh_ahead`, `run_deferred`/`Batch::add`, `stale_under_flights`, upcheck) takes the set once. `_CHECK=1` runs both forms and falls back | in the "fast" set, no isolated figure [code+page] | **No.** `Memory::bring_up` pushes one refresh per copy (memory.rs:746-753) [code] | unknown, probably 1-3 ms (the walks are a large part of the 13.9 ms) [inferred] |
| 6 | **Kemerd `VICTORY_REFRESH_PROBE_US=300`** (+`_TEXTURES=1`): a small flush is run on the submitting thread first and goes to `wide_each` only after the probe runs out, so most flushes need no wake or barrier | the reason is measured: 38-40 flushes a frame at 0.27 ms each; the gain is not [code] | **No.** Every flush of 2 or more goes to `wide_each` (shadow.rs:1755) [code] | 0.5-2 ms with our 64 flushes [inferred] |
| 7 | **Kemerd `VICTORY_TITLE_WRITE_RANGE=1`**: a title write of ours drops only the refreshes ahead that overlap its pages, not all of them | no figure [code] | **No** [code] | unknown |
| 8 | **PR #1345** (qlfu): dedup `Step::GpuWrite`/`shadow.writing` in `Batch`, `take_declared` handed to `card_before` (removes a 25,000-step walk and a `HashSet`), in-place `joined()` that skips sorting already-sorted input, `Arc` shared dirty ranges, single-pass `send::take`, a per-piece fast skip in the `card_before` rehash loop | "copies in the card's memory" 11.7-12.6 → 8.7-11.4 ms; relay "which pieces to fetch" 6.0-7.05 → 3.06-3.86 ms; fps +1.6% [page] | **No.** `joined()` always sorts (shadow.rs:787); `card_dirty` clones ranges [code] | 1-3 ms of our 10.6 ms of card copies |
| 9 | **Kemerd `VICTORY_DECLARE_ACROSS_LISTS=1`**: a range shaders write is declared once a submission, not once per list (10-16 lists each redeclare the big heap's views) | no figure [code] | No (ours has `VICTORY_DECLARE_ONCE`, which is per frame for dispatches, host.rs:4068) [code] | overlaps #8 |
| 10 | **Kemerd `VICTORY_SEND_COPIED_FIND=1`**: `send_copied` finds the card copies a CPU-side title buffer copy touches through a `BTreeMap` by start, instead of upgrading all about 4,029 | bench: 34 µs a call; 0.5 ms a frame at 15 copies, 3 ms at 100 [code] | **No.** Ours walks `carded_copies()` with an `Arc` upgrade each (shadow.rs:766-784) [code] | 0.5-3 ms, depending on our copies a frame |
| 11 | **Biskwit `VICTORY_CARD_NEAR`** / upstream `441446d` (a TOUCHED list for `card_dirty`) | Biskwit: submitting thread's card copies −1.6-1.7 ms, frame −0.7-1.0 ms. Upstream: the walk was 2.5% of the submitting thread [page] | **We measured our version and dropped it**: CHANGES.md, "a queue of touched card copies for card_dirty (review CC-2): −0.05, so it was not kept". Ours skips untouched copies by flag (`VICTORY_CARD_DIRTY_FLAGS`, shadow.rs:348) [code] | ≈0 (already measured) |
| 12 | **Upstream `80c70b7` helper priority on by default** (`VICTORY_HELPER_PRIORITY`, above normal; `victory-wide`, land pools, heap-records thread) | i5-12400F: refreshes 23.1 → 17.6 ms, heap-records wait 6.2 → 2.5, card idle behind the submitting thread 24.7 → 13.2, 8.6 → 9.6 fps. The ViceLite port says 0.935 in-run A/B [code comment + page] | **Have the switch, off by default** (cores.rs:69-87, `cf018a3`), never measured in CHANGES.md [code] | A/B it now. It is one switch, and the large gain was on 6 cores |
| 13 | **Upstream `wide_threads()` 3/8 of logical processors, 2-8** (was /4, 2-6) and **`VICTORY_PASSES_HOT`** (helpers stay awake while a submission is prepared) | 3/8: cutscene seconds at ≥40 ms 28 → 13 of 256; streaming 41.6 → 38.9 ms. HOT: pass overhead 18 → 3 µs idle but 28 → 119 µs when overloaded; game: longest frame 525 → 145 ms, 29.1 → 29.3 fps [code comment] | **No.** Ours is `n/4`, clamp 2-6 = 4 threads on the 7700 (shadow.rs:1660); no HOT [code] | A/B: 6 threads, and HOT=1 |
| 14 | **Biskwit `VICTORY_ONE_WALK`, `VICTORY_STALE_WALKED`**: one walk of a submission's steps for asking, refreshing and copies under flights | −0.55/−0.60 ms and −0.40/−0.35 ms [page] | **No** [code] | ≈1 ms |
| 15 | **Biskwit `VICTORY_UNDER_MASKS`**: title words under flights' writes go up as a bitmask per 4 KiB plus one store pass (was about 100,000 runs a frame) | 37.8 → 36.0 and 38.1 → 36.6 ms a frame [page] | **No.** Ours has `VICTORY_UNDER_WORDS` (pairs) [code] | 1-1.5 ms |
| 16 | **Kemerd `VICTORY_UNDER_PARTS=1`**: `merge_under_writes` reads only the 4 KiB parts written since | no figure [code] | **No** [code] | small |
| 17 | **PR #1279** (qlfu), `card_steps` planner: fast path with no `Does::Copy`, batched `FillTo`, sorted writers with `partition_point`, barrier dedup | prep 46.95 → 45.55 ms, fps +4.2% [page]. Biskwit `VICTORY_PLAN_ONCE`: −0.5 ms [page] | **No** (`collect_fill_tos` absent) [code] | 0.5-1.5 ms |
| 18 | **Biskwit `VICTORY_PLACE_APART`/`_LANE`**: our pools away from the processors the title pins; the submitting thread on the fast ones it leaves | 42.3 → 40.0 ms (2×2, 3 launches) [page] | **Partly**: ours has `VICTORY_TITLE_AFFINITY` (kernel.rs:459), a different mechanism [code] | A/B |
| 19 | **Upstream `2ff3e4a` texture-queue lock** (`VICTORY_QUEUE_MARKS`, `VICTORY_QUEUE_BATCH`, on) + `VICTORY_STAGED_ASK_ALL=0` (no Windows question per texture, about 13 µs each) | gameplay 39.5 → 33.9 ms (p95 54 → 34.7), cutscene 40.4 → 38.8 ("Chain z1", no hardware given) [page]. Xbygone `with_texture_batch`: descriptor sync 5.57 → 1.94 ms [page] | **No** (`QueueMarks`, `Tells`, `all_there` absent) [code] | Unclear for the submitting thread: the lock is taken by recording threads, the heap-records thread and the texture pass in `draw.rs` `heap_textures`. It helps if our submitting thread waits on heap records [inferred] |

Already in our tree, so not counted: the reaper (our `VICTORY_REAPER` moves list resets and buries off; it covers PR #1298's "land() 3.6 → 0.1 ms"); heap sync beside the submission (`VICTORY_HEAP_SYNC_ASIDE`, `_SYNC_IN_PLACE`, `_SPANS_QUICK`, `_SYNC_FINE`); `VICTORY_LAND_THREADS` (n/4, 1-4; this matches Xbygone's "relay landing merged on 4 threads 19.14 → 4.22 ms"); the relay fetch issued with the merge running meanwhile (`relay_card_back(..., meanwhile)`, host.rs:4875; this matches Ryanabcraft's 150-197 → 1.4-2.1 ms, see C.6); helpers woken only for their jobs (`8c1fa5d`); a batch kept for the next submission (`SPARE_BATCH`); `VICTORY_CARD_REHASH_RUNS=1` set by our launcher (this matches Radeon-Lab's "combined card hash passes", see C.7).

---

## B. Question by question

### Q1. What costs the time in refreshes, and who took it off the submitting thread?

What forks found the refresh time made of. The pattern matches ours: about 5,900 refreshes in 64 flushes, 5,026 known to copy nothing.
- **Kemerd lean.rs header (run 9, foxhound-20261126-232504)** [code]: preparing 55-80 ms = asking the write watch 16, lists' steps 19-20, of which "refreshes 10-11 in 38-40 flushes of 7,400 spans (6,300 of them known to copy nothing)", card copies 5-6, card-step planning 4-5. "a flush takes 0.27 ms of the thread on average"; the refresh rate was the same with and without ray tracing (2-3 GB/s), "so the time per flush is not memory speed". The cost is the **wake and join per flush plus the per-step walks**, not hashing bandwidth. https://raw.githubusercontent.com/Kemerd/VIctory-NVIDIA-RT/HEAD/crates/victory-gpu/src/host/lean.rs
- **Kemerd sets.rs** [code]: `Memory::bring_up` pushes about 245 refresh steps into about 191 lists a frame (about 52,000 steps). Every walk (`copy_spans`, `refresh_front`, `refresh_ahead`, `run_deferred` + `Batch::add`, `does_of`, `blocked_by`, `stale_under_flights`, `copied_read`, upcheck) goes over all of them. https://raw.githubusercontent.com/Kemerd/VIctory-NVIDIA-RT/HEAD/crates/victory-gpu/src/host/sets.rs . **Ours is the same**: `crates/victory-gpu/src/memory.rs:746` `bring_up` → `shadow.refresh(list, ..)` per copy.
- **Issue #985** (bossqunt, RTX 4080 / i7-14700KF, ETW 30 s) [page], shares of `Host::submit` samples: `card_before` 16.7% (D3D12Core 35%, `shadow::wide` 17%, memcpy 15%, `joined` 7%), `take_steps` 15.0% (`land::Pool::each` 27%, `card_steps::plan` 14%, `does_of` 13%), `shadow::wide` 12.9%, D3D12Core 12.6%, `watch::ask_once` 9.5%, `stale_of` 6.3%, the Batch flush/fill/refresh_textures/copy_spans/update group 9.9%, `nothing_new` 2.2%. About 23% of samples end in the kernel. Nothing above 17%. https://github.com/trustno1-coder/VIctory-NVIDIA/issues/985
- **PR #1373** [page]: 82-84% of refresh checks are `nothing_new` skips. Each takes the `JOURNAL` RwLock and bounces `FLUSHES[2]` atomics.
- **Kemerd `VICTORY_TEXTURE_LOOK_ONCE`** [code]: a guarded texture with no write seen is read and digested at most once a frame. Without this it is read whole "once per submission whose lists sample it, and again after every step of that submission that writes title memory (17-30 submissions a frame)". Kemerd's own note says texture refreshes on the submitting thread were "0.9 ms of 24 in ordinary frames", so it saves helper time, not frame time. Ours has a turn-frame hash once (`a1225d1`); worth comparing.

Who took the time off, with numbers (full details in section A):
- Batched `nothing_new` under one journal lock: PR #1373 (−2.29 ms), PR #1298 `parallel_dirty_indices`/`retain_dirty_spans` (NexiaMoe; refreshes "15+ → 10.2-12.5 ms", SUBMIT BUSY 45-56 → 32.3-37.0 ms on 5800X3D + 5060 Ti Series S, with other changes in the same PR) [page + diff read in `dl15/nexia_host.diff`].
- Lock-free skip by stamp: Biskwit `VICTORY_REFRESH_STAMPS` (−0.5 ms frame).
- Fewer steps to walk: Kemerd `VICTORY_REFRESH_SET`, Biskwit `VICTORY_ONE_WALK`.
- No wake for small flushes: Kemerd `VICTORY_REFRESH_PROBE_US`; upstream `VICTORY_PASSES_HOT` (helpers kept awake).
- Faster helpers: upstream helper priority on by default; Biskwit fewer worker threads on CPUs under 32 logical processors (8/6/3 list, under-write and landing threads instead of 12/8/6: 58.0-60.4 → 54.3-56.1 ms a frame).
- Faster journal: Biskwit 4 MiB pieces; PR #1278.

### Q2. Who records or submits card copies (hash and compare passes) off the submitting thread, and with what ordering rules?

1. **Biskwit/VIctory-reloaded `VICTORY_SUBMIT_SPLIT`** (07292fc, then 821867c OFF_LINE, 75daf09 preludes, a82c8c6 the sender presents) [page]. The lane thread prepares, runs `card_take` and publishes under the submission lock. `victory-send` records the card sends and the compare (`card_record`), waits for heap records, makes the slots waiting on textures, calls ExecuteCommandLists and signals. Measured on i9-12900K + RTX 4090, Series S prologue cell, in-run A/B over 4 launches: **53.1 → 50.5 ms**, submitting thread worked 51.9 → 48.9, title wait at presents 19.9 → 16.0, card idle 22.4 → 18.9. The sender worked 8.1 ms a frame; of the about 7 ms it took over, the lane lost only about 3 ms. Side costs: card_dirty 3.0 → 5.1 ms, title bytes under flights' writes 6.0 → 7.1. https://github.com/Biskwit/VIctory-reloaded , https://raw.githubusercontent.com/Biskwit/VIctory-reloaded/HEAD/docs/optimizations.md
   - Ordering rules and hazards found in review (PR #1066 port; wildheathen review):
     - The split is enabled only with the relay's copy queue (`bda893c`; Biskwit `7bfa28d`).
     - The sender waits for **every flight with a lower fence value** (`f.fence < h.fence`). An earlier `SENT_FENCE` skipped unpublished flights (`5b24308`).
     - The `card_take` wait for the card work was put back (Biskwit `2ddf804`, reverting `bc43515`). Without it the next submission's take overlapped the sender's recording of the one before, and the up-copy check's stale values rose from 0-2% to 9-18% of looks. With the wait, 1-5%, for about 0.36 ms of that thread. **This is the main correctness hazard for any card_record move.**
     - OFF_LINE: card-step slot writes are done by the sender after the heap records they wait on. A count found 0 slots whose title record changed between the steps and the write. Synchronous submissions still write on the lane.
     - Preludes: what they hold is still decided on the submitting thread, in submission order. Only the recording moves.
2. **PR #1066** (yeedgrthfgv; upstream port of 1. as `VICTORY_SUBMIT_SPLIT`, `VICTORY_OFF_LINE`, off by default, open) [page]: the results are mixed.
   - 14600KF + 5070 Ti, static scene: 56.18 → 52.93 ms (17.80 → 18.89 fps).
   - 9600X + 5080: about +1 fps (3-4%), preparing −1.5-2.5 ms.
   - 9800X3D + 5080: lane 33-35 → 28-31 ms but fps unchanged (card about 50% busy).
   - wildheathen: 36.6 vs 36.6 ms in gameplay, −1.5 ms on a loading screen.
   - **POMXARK, 5700X 8C/16T + 5080: worse**. The 1k-4k draws bucket −9.4%, ≥10k −22.5%; the submitting thread 62.0 → 72.8 ms (refreshes 22.6 → 25.15, write_watch 5.95 → 7.10, heaps_end 0.6 → 2.6, wait_flights 0.1 → 1.1). Frames >100 ms +23.5%, memory +762 MB.
   - **An 8-core CPU like our 7700 is the case that regressed.** https://github.com/trustno1-coder/VIctory-NVIDIA/pull/1066
3. **ReZOnGithub/VIctory-lap `a1e82bc` `VICTORY_SUBMIT_STAGES=1`** (off) [page]:
   - Stage 1 (submitting thread): asking, refreshes, lists' steps, under-writes, card steps, `send::take`.
   - Stage 2 (sending thread, in order): the sync list with its **hash passes**, the compare, the preludes, the sends. The sync job takes dirty ranges by move. The line holds at most `VICTORY_SUBMIT_STAGES_DEPTH` = 4. It also turns on `VICTORY_SEND_SYNC_BESIDE`, `VICTORY_SYNC_RECORD_BESIDE` and `VICTORY_PRELUDE_BESIDE` (1.5 ms a frame of waiting for the line before the sync list removed, profile r3).
   - Result: **preparing −5.4 ms, but the line's thread gained +5.5 ms of waits for memory values (runs n4/n9 vs r2), so no fps gain.** Flush waits 1.4 → 0.9 ms. https://github.com/ReZOnGithub/VIctory-lap/commit/a1e82bc2b2f4c96a283e14d5710bbbfd31d2fc01
4. **kylepelham/El1xr `fe16a09` `VICTORY_CARD_RECORD_SEND`** (already in the brief; commit search confirms the title: "records card_before's sync and compare lists on the send thread, from what the plan read", #88, about 13 h old).
5. **PR #1123** (101Leafy, `VICTORY_SEND_PASS_AWAY=1`, off): only moves the *creation* of the changed-words pass to `victory-send-pass` (it guards the 30 s watchdog stall). No steady-state gain [page].
6. **Our tree**: none of these. `card_before` records hash and compare passes on the submitting thread [code; brief].

### Q3. Has anyone shipped the send thread on by default, with an fps figure and a list of every queue path that waits?

- **Kemerd/VIctory-NVIDIA-RT**: the recommended launcher setting turns it on. `scripts/play-foxhound.ps1` `-Fast` ("fast (recommended)" in the README) sets `VICTORY_SEND_THREAD = '1'`, together with `REFRESH_SET`, `TITLE_WRITE_RANGE`, `UNDER_PARTS`, `REFRESH_PROBE_US=300`, `DECLARE_ACROSS_LISTS`, `HEAP_SYNC_FIRST`/`AT_SUBMIT` and others (line 129-130) [code]. In the runtime it is off unless `=1` (`send_thread::on()` requires `late()`).
  - **fps**: only for the whole fast set. RTX 5090, 2560×1440, DLSS Quality, open world: median 11.8 → **21.9 fps**, best 18.3 → 31.9 ("official settings" vs "this fork (fast)"). **No isolated send-thread figure.** Present's wait for the send thread is "0.03 ms per frame" (`4c0d0e9`). The releases page gives no device-lost counts [page]. https://github.com/Kemerd/VIctory-NVIDIA-RT , https://github.com/Kemerd/VIctory-NVIDIA-RT/releases
  - **Wait sites** in `host/send_thread.rs` and `host.rs` (from `d06b7ab` "parallel submit steps 0-3, 5a", then `4c0d0e9`) [code]:
    1. `Host::card_before`: `send_thread::wait_idle()` just before `ExecuteCommandLists` of the sync list (k_host.rs about 4965), under `QUEUE_ORDER`. This is deadlock-free because the send thread takes no host lock.
    2. The relay fetch on the host queue: read `line().target` **first**, then `wait_idle()`. The other way round, a fetch could claim to have run behind a flight it overtook (k_host.rs about 5316).
    3. Present: `wait_idle()` before `swap_chain.Present` (k_host.rs about 10935). Without it, device lost `0x887A002B` within the first few submissions, without the Streamline FG proxy.
    4. **Every other queue path** (synchronous submits, `card_back` fetch, tile mappings) relies on the rule that "the synchronous paths settle first, and a settle waits for the fences, which only this thread signals". These paths have no explicit wait [code comment]. I did not find a `wait_idle` in `tiles.rs` (levels on demand, off by default) [code].
  - **Invariants** (module doc) [code]: the fence value is reserved on the submitting thread; the `Flight` enters `line()` from the submitting thread before the next submission looks; jobs run in order (`in_order` check; violations are counted and run anyway so no value is left unsignalled); **the thread always signals**, even on a panic (`catch_unwind`, then `Signal` if `!signalled`), and books `done` before `fail()`.
  - Ported unchanged into vsajjadx, privacydied, Leandroazc/Azc-Low-End and biega-dev (commit search) [page].
- **crbns/victory-tapin `d86d0eb`** "fox2 r8: Present waits for the send thread (startup crash fix)" (already in the brief: device lost 5/5 → 0/46).
- **Biskwit/VIctory-reloaded**: `SUBMIT_SPLIT`, `OFF_LINE`, `PRELUDE_OFF_LINE` and `PRESENT_OFF_LINE` are on by default (README: "Most sit behind a switch (`=0` brings the old path back)"; the docs list each as `=0: as before`). **Round 3 (`36dc2028`): 28.8 fps (34.7 ms)**, preparing 25.1 / card busy 20.2 / copy-back 17.4 ms, on i9-12900K + RTX 4090, Series S prologue cell. 12-minute session 29.6 fps.
  - Present path: the present's copy is sent by the sender, which also calls `Present` behind it; "every other call on the swap chain first waits until the presents handed over are made, and at most one is in the air". Measured 35.9 → 35.0 and 36.2 → 35.5 ms; title wait at presents 8.4 → 6.65 [page].
  - No full list of queue paths is published.
- **Upstream trustno1-coder/VIctory-NVIDIA**: no send thread in HEAD (no `VICTORY_SEND_THREAD` in its victory-gpu sources) [code]. PR #1066 is the open port, off by default.
- **Our tree**: absent (grep) [code]; CHANGES.md "Not done yet" says the same.

### Q7. Once the submitting thread is shorter, what is the limit?

Evidence from forks:
- **Biskwit** [page]: "about half of any time taken off that thread reaches the frame now, and the title's own work is part of the frame's chain since the sending thread presents"; "the frame's chain now holds about 8 ms of the title's own work". At 34.7 ms the card is busy only 20.2 ms, so the title's CPU becomes the next limit there. That is a 4090; we have a 5070.
- **VIctory-lap a1e82bc** [page]: preparing −5.4 ms was eaten by +5.5 ms of the line's waits for memory values, which are the title's own CPU-side signals. Shortening preparing exposed the title's submit/wait chain, with no fps gain.
- **PR #1066, tippythetaidum** [page]: lane 33-35 → 28-31 ms but fps unchanged, with the card about 50% busy. The time moved to waits ("lists in the air", present waits).
- **Issue #1151** (RTX 5070 12 GB, i9-14900F, 1440p Series X) [page]: about 51 ms preparing, card idle about 22 ms. `VICTORY_INPLACE=1` cut preparing 50.9 → 25.1 ms but GPU time rose 0.7 → 54.0 ms (card about 90% busy), 9 fps. **Moving work onto the card can make the 5070 the wall.**
- **Issue #985** (4080, 1440p): card about 79-80% busy (about 42 ms of 53), so the card is close behind the submitting thread. At Series S 1080p (960×540 inside) the card is idle 7.3 ms.
- **upstream docs/findings.md** (as copied in Kemerd, RX 7900 XTX) [page]: "The thread that prepares submissions: 48 ms. It is the wall … The card: about 41 ms busy, the next wall."
- **Our own numbers** (brief): frame 48.5-49.3 ms, the card idle 10.7-13.3 ms a frame waiting on us, so card busy is about 36-38 ms. [inferred] Taking about 11-13 ms off the submitting thread brings the frame to about 36-38 ms (about 26-27 fps), and then the **card** sets the frame unless the title's own chain (its waits for memory values and fences, and present pacing) arrives first. The Biskwit and VIctory-lap results say to watch the line's "waits for memory values" and the title's present wait as the submitting thread shrinks. If they grow by what preparing loses, the title's own submit chain is the limit. On a 5070, card-side moves (INPLACE, card steps) can turn the card into the wall, as in #1151.

---

## C. Per-repository notes (what changed recently)

### C.1 trustno1-coder/VIctory-NVIDIA (upstream)
Commits of the last days touching host.rs/shadow.rs, from https://github.com/trustno1-coder/VIctory-NVIDIA/commits/main/crates/victory-gpu/src/host.rs and `.../shadow.rs`:
- `f1edd66` (Nov 26) Merge agent/submit: "time split in release, host lists reused, a submission's batch kept, spread work wakes only the threads it needs; on" plus `VICTORY_HEAP_SYNC_FIRST`, `_SYNC_IN_PLACE`, `_SPANS_QUICK`, `_SYNC_FINE`, `_HEAP_SYNC_AT_SUBMIT` (off; the last three from Belobug 15ab94e, a284ca7, 673be0e+a609a2f). "not yet measured in the game". Belobug numbers in the comments: the copy and compare passes 7.4 and 5.3 ms a frame over six threads for 35 MB; release run 233354, heap round 2.6-3.1 ms. **Ours has the SYNC_* switches. HEAP_SYNC_FIRST and HEAP_SYNC_AT_SUBMIT are absent.** The heap_marks.rs header says the submitting lane waited 2.7-5.8 ms a frame for heap records (release run 233354), and Belobug port 7 took 2.4 ms off it [code].
- `2ff3e4a` (Nov 26) texture-queue lock work (see A.19).
- `441446d` (Nov 26) card copies from a TOUCHED list (see A.11; ours tested and dropped).
- `80c70b7` (Nov 27) helpers at the submitting thread's priority (see A.12).
- `64d4931` (Nov 27) includes `wide_threads` 3/8 and `VICTORY_WIDE_THREADS` (see A.13).
- `8c1fa5d` (Nov 26) spread work wakes only as many threads as jobs (**ours has it**, CHANGES B8 `8895bc6`).
- `50c15a1`, `2f81d0c` (Nov 26) `VICTORY_WC_NO_BACK`/`_MIN_KB` (shader writes to write-combined title memory stay on the card) and `VICTORY_WC_BAR`. **Absent from ours.** This is the LAND_NOT_KB family. PR #1298 adds `VICTORY_WC_BAR_MIN_KB` (≥1 MiB default) to keep small dynamic buffers such as face skinning on copy-back.
- `7d51f42` (Nov 25) Merge night/cpu: heap-sync thread `VICTORY_HEAP_SYNC_ASIDE` (sync_heaps was about 13 ms a frame on the submitting thread, session play-1125-0203) and `VICTORY_QUICK_MIRROR`. **Ours has both.**
- `6bc69a0` (Nov 25) "Refreshes copy and send the 4 KiB parts of a page that were written (`VICTORY_PAGE_PARTS=0`: the 64 KiB page); **the early asking is off**". This bears on Q4.
- `9fed897` (Nov 28) frame meter spread (median/p95/p99); `e205498`, `2cffd2d` fence fixes; `78e99b9` parallel compare first cut saturates.

Open PRs and issues about the submitting thread (search "submitting thread": 71 results, all opened about Nov 28) [page]:
- PRs: #1373, #1345, #1298, #1279, #1278, #1123, #1066, #1014, #849 (64 KiB dirty-page bitmap for shader buffer writes), #1358 (offload `bury()` COM drops; ours has the reaper).
- Issues: #985 (profile), #1151 (RTX 5070), #833 (about 70 ms submit-busy, 4070 Super / 5700X; not opened), #855 (submit-thread fps limit on a 5090), #1338 (Ryzen 5 3600: saturated CPU), #1223 (renderer port: CPU savings but the GPU waits on the in-place heap on Ampere).
- **PR #1014** (mikael-jarvinen, `VICTORY_GPU_RO_SKIP`, on): GPU-read-only `PAGE_GRAPHICS_EXECUTE_READ` sub-ranges (27 MiB of the 174 MiB heap) are clipped from shader UAV writes.
  - RTX 3080: preparing 44.3 → 40.0 ms, waiting for flights 2.9 → 0.9, `card_steps` fills 3,986 → 1,023, +16% fps.
  - 5070 Ti + 9800X3D: preparing 32.7 → 30.0 ms, +11%.
  - **5700X 8C: −12% overall**; refreshes 22.5 → 28.1 ms, because work moves from flight waits to CPU copies.
  - Correctness review found a zero-length MEM_RELEASE bug (fixed in `068ef3f`, not re-tested).
  - Ours: absent. Risky on 8 cores.

### C.2 Kemerd/VIctory-NVIDIA-RT
See Q3 and A.5-A.10. Files: `crates/victory-gpu/src/host/send_thread.rs` (320 lines), `host/lean.rs` (788), `host/sets.rs` (473), from `d06b7ab` "Test snapshot: parallel submit (steps 0-3, 5a) … before review" (Nov 27). The README's "What is next" is the same as upstream findings.md item 1: "split what one submission does over two threads in a row; ask for the next submission while this one is sent".

### C.3 Xbygone/victory-bygone (RX 9060 XT, 7500X3D 6C) [page, README]
- Coalesced texture-queue lock `HostHeap::with_texture_batch`: descriptor sync 5.57 → 1.94 ms a frame. Its counterpart is upstream `2ff3e4a`'s `QUEUE_BATCH`; **absent in ours**.
- Relay landing merge on 4 threads: 19.14 → 4.22 ms. **Ours has `VICTORY_LAND_THREADS` (4 on the 7700).**
- `VICTORY_CARD_CLOCK` defaults to off when INFO logging is off; it saves a Signal, a mutex and a condvar wake per submission, no timing given. Ours always signals in `card_sent` (host.rs:4424). It is small, and our frame line needs it (CHANGES.md "Not done yet").
- `VICTORY_REFRESH_LOCKLESS=1`: non-streaming textures read without the global mapping lock. AVX2 `word_runs` in `put_changed`/`refresh` (**ours has `word_runs`**). `VICTORY_PC_TEX_CACHE=1`: hits of 64 KiB or more skip CPU detiling. Upload buffer pool `VICTORY_UPLOAD_POOL_MB`. None of these is timed.
- Recommended: `VICTORY_WIDE_THREADS=5`, `VICTORY_LAND_THREADS=4`.

### C.4 fxceless/victory-fork [page]
- README: the repository is now VIctory-NVIDIA at `959dcaf` plus water fixes. VIctory-NVIDIA "took about half the frame time of this fork's last code in the busiest scenes" (RTX 4070, 1440p, not controlled).
- `52dfd12`: `VICTORY_DYNAMIC_WAIT=1`. A draw with no free dynamic slot waits for the next landing without the submission lock. The submitting thread had waited for that lock 12.4 ms a frame (run 402, 9-11k draws); frames with a settle took 92.7 ms against 68.1 ms. Ours sets `VICTORY_DYNAMIC_SLOTS=524288` in the launcher and has no settle on that path that I found. Probably not our problem [inferred].
- `50c79c3` "fps48 02-patch-lean" (`VICTORY_PATCH_LEAN`, off) and `b63b465` prep meter: not opened.

### C.5 Biskwit/VIctory-reloaded (TaynanGT lineage)
The strongest measured submit-thread work found. See Q2, Q3 and A.3, A.4, A.14, A.15, A.18. README: https://raw.githubusercontent.com/Biskwit/VIctory-reloaded/HEAD/README.md

### C.6 Ryanabcraft (DexNom lineage; i3-10105 + RTX 3050) [page]
`relay_card_back` used to issue the fetch and wait for it at once. Now it issues, keeps the pieces in `RelayFetch::pending`, and `relay_fetch_merge` waits only after the CPU merged the other copies: 150-197 → 1.4-2.1 (1.5-3.5) ms a frame (PERFORMANCE.md, Portuguese). Later the remaining 157-167 ms was pure fetch wait, "queued behind" other work, not bandwidth. Their next step was a copy queue of its own. **Ours already has both**: `relay_card_back(..., meanwhile)` (host.rs:4875) and `VICTORY_RELAY_COPY=1` in our launcher. This runs on the landing thread, not the submitting thread [code].

### C.7 arafanh1/VIctory-Radeon-Lab (RX 6600, 5700X, Win10, Series S 720p) [page]
"Combined card hash passes": 3.8 → 4.35 fps median (264.6 → 231.5 ms), 10-13 samples, uncontrolled. The repository has 3 commits (Nov 28); the switch is not named in the README or docs/BENCHMARKS.md. [inferred] It is the same idea as `VICTORY_CARD_REHASH_RUNS` / `joined_piece_runs`, which our launcher already sets to 1 (scripts/play-nvidia.ps1:40).

### C.8 Others found by commit search (not opened unless noted)
- RoxBuilds/Rox-box `0a03e87`: "The submitting thread stands less: landings wake it, and work moved beside it". `VICTORY_LANDING_WAKES` (a landing wakes the line instead of the 1 ms poll), `VICTORY_BURY_ASIDE`, `VICTORY_SNAPSHOTS_BESIDE` (snapshots on kept threads while card-side copies are recorded), `VICTORY_PIPE_TABLE_ASIDE`; all on, "Not yet measured on a title" [page].
  - Ours: the line polls `wait_timeout(1 ms)` (queue/behind.rs:234). `late_helper` calls `release_held` → `behind::wake()` after a landing (host.rs:3529, queue.rs:321), so a wake on landing mostly exists already [code]. Snapshots beside is not in ours (`take_snapshots` runs `wide` on the submitting thread, shadow.rs:1772).
- ReZOnGithub/VIctory-lap `f789f84` "Early write-watch asking by default…" (Q4 lead, not opened); nogs010/P1nkman-Coolfox `19b5edb` sets `VICTORY_ASK_EARLY=0`.
- DarxKey/quadra `ae16ebf` "prepare a submission while one is sent" (another SUBMIT_SPLIT port).
- zocram4cc/victory-linux-perf `0f4de9e` `VICTORY_BURY_ASIDE`; insenzaboor/victory-rtx3060 `00ef923` `VICTORY_LAND_ASIDE` (our reaper covers both).
- privacydied `VICTORY_HEAP_PASS_AT_SUBMIT=1`, `VICTORY_SETTLE_ROOM`.

---

## D. Suggested order to try in our tree (all [inferred], to be A/B'd with `VICTORY_AB=23,…`)

1. One-switch A/Bs first: `VICTORY_HELPER_PRIORITY=1` (we have it, unmeasured); a `wide_threads` change to 3/8 (6 threads on the 7700) or a `VICTORY_WIDE_THREADS` override.
2. Batched or lock-free `nothing_new`: PR #1373's 32-span JournalRead batch, or Biskwit's REFRESH_STAMPS. Add Biskwit's 4 MiB journal pieces. Target `host.rs` `Batch::refresh_front`/`refresh_ahead`/`flush_all` (8393-8610) and `watch.rs` `nothing_new` (913).
3. Kemerd's REFRESH_SET (memory.rs `bring_up`, plus every walk listed in sets.rs) and REFRESH_PROBE_US (a probe in front of `wide_each` for small flushes).
4. PR #1345's Batch dedup, `take_declared`, in-place `joined`; Kemerd's SEND_COPIED_FIND (shadow.rs:766).
5. Only after these, the send/split thread. If we do it, take Kemerd's invariants (always signal, in-order check, `wait_idle` before card_before's sync list, before the relay fetch with the target read first, and before Present) and Biskwit's fixes (the sender waits for every lower fence; copy queue required; `card_take` waits for the card work). Gate it on an 8-core run. POMXARK's 5700X regressed with SUBMIT_SPLIT, and VIctory-lap's stages moved 5.5 ms into waits for memory values.

## E. Source URLs
- Upstream commits: https://github.com/trustno1-coder/VIctory-NVIDIA/commits/main/crates/victory-gpu/src/host.rs ; https://github.com/trustno1-coder/VIctory-NVIDIA/commit/f1edd66379e9f598b196088bee89857d66bec02f ; https://github.com/trustno1-coder/VIctory-NVIDIA/commit/2ff3e4a ; https://github.com/trustno1-coder/VIctory-NVIDIA/commit/441446d47fc7ec2254a0c7c3e1dd704646c3105d ; https://github.com/trustno1-coder/VIctory-NVIDIA/commit/7d51f4241884fc7fa22b1da45a4b05eeba3d3140
- Upstream sources (raw HEAD): `crates/victory-gpu/src/{shadow.rs,host.rs,cores.rs,heap_marks.rs,descriptor/host.rs,draw.rs,texture.rs}`
- PRs: https://github.com/trustno1-coder/VIctory-NVIDIA/pull/1066 , /pull/1123 , /pull/1278 , /pull/1279 , /pull/1298 , /pull/1345 , /pull/1373 , /pull/1014
- Issues: https://github.com/trustno1-coder/VIctory-NVIDIA/issues/985 , /issues/1151 ; search https://github.com/trustno1-coder/VIctory-NVIDIA/issues?q=submitting+thread
- PR #1298 sources: https://raw.githubusercontent.com/NexiaMoe/VIctory-NVIDIA/b08eab5132c8c3c728b2703f29048d3fa7c7673b/crates/victory-gpu/src/ (base `9ce3cf9e340adb1cc8de3a681e0f1b8016d46b3e`)
- Kemerd: https://github.com/Kemerd/VIctory-NVIDIA-RT ; /commit/4c0d0e9603e36711a2bf510d95f768ed3aabe15e ; /commit/d06b7ab ; raw `crates/victory-gpu/src/host/{send_thread,lean,sets}.rs`, `scripts/play-foxhound.ps1`, `docs/findings.md`
- Biskwit: https://github.com/Biskwit/VIctory-reloaded/commits/main ; raw `README.md`, `docs/optimizations.md`
- VIctory-lap: https://github.com/ReZOnGithub/VIctory-lap/commit/a1e82bc2b2f4c96a283e14d5710bbbfd31d2fc01
- Rox-box: https://github.com/RoxBuilds/Rox-box/commit/0a03e8740b78edc0f55f305eea56ab8c9cbaa081
- Xbygone: https://github.com/Xbygone/victory-bygone
- fxceless: https://github.com/fxceless/victory-fork/commit/52dfd12ea1f2c3ec9dd80b983aa6558ce115b51e ; raw README.md
- Ryanabcraft: Ryanabcraft's `PERFORMANCE.md`
- arafanh1: raw https://raw.githubusercontent.com/arafanh1/VIctory-Radeon-Lab/HEAD/README.md , docs/BENCHMARKS.md
- Commit search: https://github.com/search?q=VICTORY_SEND_THREAD&type=commits ; `"VICTORY_CARD_RECORD_SEND"` ; `"VICTORY_ASK_EARLY"` ; `"submitting thread"`
