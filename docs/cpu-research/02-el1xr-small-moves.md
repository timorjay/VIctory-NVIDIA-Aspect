# Q5: El1xr's smaller moves off the submitting thread, and Blueyes' wake/touched changes, compared with our tree

Researched 2026-11-28. El1xr sources were read from `raw.githubusercontent.com/kylepelham/El1xr/HEAD/third_party/victory/...`. The tree was 32c42b8 at the time. The El1xr launcher and README are at the repository root. Commit pages were read with WebFetch. Our tree is `this repository` at 4d19562.

Legend: **[code]** means I read it in source. **[page]** means I read it on a GitHub page or in a README. **[inferred]** is my reasoning and has not been measured.

## 0. Corrections to the brief

- **`VICTORY_WAKE_FEW` and `VICTORY_TOUCHED_LIST` are not in El1xr.** They are not in any El1xr branch's settings table: stage, exp/critpath, exp/feedcard, exp/entryhitch, exp/worldstream, exp/lowersplit and exp/memcut were all checked. Both are in **Vaximous/Victory-Blueyes** `crates/victory-gpu/src/shadow.rs` **[code]**. Blueyes ported them from trustno1-coder/VIctory-NVIDIA commits **8c1fa5d578b8** ("Spread work wakes only as many kept threads as there are jobs for them") and **441446d47fc7** ("Card copies: take the touched ones from a list, not by walking all") **[page]**. El1xr's version of the first is `VICTORY_WIDE_WAKE_ONE`.
- **`VICTORY_WC_NO_BACK` is not in our tree.** `grep -rn WC_NO crates/` finds nothing. It exists upstream (trustno1-coder/VIctory-NVIDIA `shadow.rs:2368-2405`, `3456-3466`) and in tapin, Neo, naixue2233, TRIDENT, LowStutter, Kemerd-RT and fxceless. Our tree has none of the write-combined skip.
- The phrase "0.5-1.8 ms each, same-run A/B" comes from El1xr's root `README.md`, lines 60-69 **[page]**. The per-switch numbers are in El1xr's launcher `tools/lancer_victory.ps1`, lines 314-327 **[code]**. The launcher numbers are **"prep" deltas**. "prep" is the sum of the submitting thread's wall-clock "preparing breakdown" timers (`PREP_PARTS[0..9]` in `host_late.rs:855-860`: sync_heaps, make_waiting, ask_once, stale_flights, run_flush_one, run_other, batch_flush, snapshots, card_before, exec_submit). So "prep" is **submitting-thread ms**, not all-thread CPU. The README calls the same numbers "CPU time per frame".
- El1xr's measuring machine: RTX 5090 (driver 621.24), Ryzen 9 9950X3D, 64 GB, Windows 11 26200, the title 1.0.2.1. These were "batch 5" quiet runs, with the medians read from the emulator's frame log (README:52, 80-87) **[page]**.
- **Default state, all ten:** in El1xr code each switch is `Live` and **off by default**. The settings table `crates/victory-core/src/settings/table.rs` gives `default: "0"` for every one. El1xr's launcher turns **all of them on** ("Batch 5 kept these changes, now on by default in the launcher", README:60). Blueyes' `WAKE_FEW` and `TOUCHED_LIST` are **on by default** in code (`is_none_or(|v| v != "0")`).

## Summary table

| Switch (fork) | Work moved / removed | From → to | Measured (where) | Ours |
|---|---|---|---|---|
| `VICTORY_SKIP_WC_BACK` (El1xr) | Fetch and merge of shader writes to write-combined (WC) memory over 1 MiB | Removed (left on card) | **prep -7 ms; 21.5 → 24.6 fps; "7.3 ms less CPU"** (b5, 2/2 runs) | **Missing** (no WC tracking reaches the GPU crate) |
| `VICTORY_TEXTURE_HASH_BEHIND` (El1xr) | Every-8th-frame blind hash of guarded textures | Texture checks the submitting thread joins → 2 own threads | **run_other 7.83 → 6.30, prep -1.78** (b5K) | **Missing** (hash runs inside the flush's `wide_each`) |
| `VICTORY_RESET_ASIDE` (El1xr) | Landed lists' resets, plus prelude allocator/list reset | Submitting thread → `victory-land-aside`, and to the list's own reset | **prep -1.0, run_other -0.57** (b5M); prelude-ahead alone run_other -1.1, frame unmoved (b5g) | **Partial**: list resets are on `victory-reaper` already; prelude reset is **missing** |
| `VICTORY_FLUSH_BESIDE` (El1xr) | Final flush's refreshes overlap prelude recording | Submitting thread serial → `victory-flush-beside` + wide pool | **batch_flush 7.88 → 6.23, prep -0.85** (b5J/K) | **Missing**; our preludes are recorded in the list loop, before the final flush |
| `VICTORY_WIDE_WAKE_ONE` + `VICTORY_WAIT_SPIN=50` (El1xr) / `VICTORY_WAKE_FEW` (Blueyes) | Fewer futile helper wakes; caller spins ≤50 µs for the last helper | Syscalls on the submitting thread removed | **+1.4 fps with WAIT_SPIN** (b5); upstream: wakes were 2.4 % of submitting-thread samples | **Have wake-one** (no switch). **Spin partial**: `VICTORY_WIDE_SPIN`, default 0, spins helpers *and* the caller |
| `VICTORY_COPIED_SHARED` (El1xr) | Page-stamp looks take an RwLock shared | Less lock queueing across wide-flush pieces | **batch_flush -0.6, prep -0.55** (b5J); clean checks were 8,835 calls / 17 ms all-thread (b5g) | **Missing** (`copied: Mutex<Vec<u64>>`). Likely smaller gain here [inferred] |
| `VICTORY_RESULT_RING` (El1xr) | Compare result area reused as a ring; flights forced to land at ¾ full, not ½ | Fewer forced settles (card wait + copy-back) on the submitting thread | **prep -0.47, +0.85 fps** (b5K) | **Missing** (bump counter, settles at ½: `host.rs:4786`, `5926`) |
| `VICTORY_TOUCHED_LIST` (Blueyes) | `card_dirty` walks a list of touched copies instead of all ~3,900 | Removed walk on the submitting thread | Upstream 441446d47: **2.5 % of submitting thread**, ~28 submissions/frame | **Partial**: `CARD_DIRTY_FLAGS` walks every copy by flag (`shadow.rs:653`) |
| `VICTORY_HEAP_WARM` (El1xr) | Heap buffer copies made and filled on the loading screen | First world frame → below-normal loading-screen thread | **First world frame 1048 → 614 ms** (781 → 702 first pair) (b5N/O) | **Missing**; world entry only, no steady-state gain |

All El1xr numbers are from El1xr `tools/lancer_victory.ps1:314-327` and README:60-70, batch 5, RTX 5090 / 9950X3D. None was measured on our tree or hardware.

---

## 1. `VICTORY_SKIP_WC_BACK` (El1xr), the largest

**Source [code]:** El1xr `crates/victory-gpu/src/wc_skip.rs` (227 lines). Commits **00950ac41389** ("perf: gpu: add VICTORY_SKIP_WC_BACK with VICTORY_SKIP_WC_KEEP (default 1 MiB)", 2026-11-27), **4d0660454e2a** (made Live) and **825cdde45c48** (adds `VICTORY_DEFAULT_NO_BACK` beside it). It was ported from Peppacodes/playablegames-peppa 6035addd51, 3cc0a8d63e and ca2432bd64, which come from fxceless/victory-fork #868 and #1379 (comment at wc_skip.rs:1-13).

**What it does:**
- `title_memory_reserved(at, len, protect)` records every `XMemVirtualAlloc` reservation with the title's console protect bits, before host masking, in a `BTreeMap` (wc_skip.rs:80-110).
- In `Host::card_back` (El1xr host.rs:4001-4040), each differing piece of a card copy's declared range is fetched unless `wc_skip::skip_back(r.declared, bytes)` is true. That needs the declared range to be **larger than `VICTORY_SKIP_WC_KEEP`** (1 MiB by default) and to lie wholly inside **one** reservation with `PAGE_WRITECOMBINE` (0x400).
- So it removes the fetch from the card's read-back and the merge into title memory. **It does not remove** the snapshot, hash and compare passes, which are still recorded.

**Measured [page]:** "24.6 fps in 2 of 2 runs, against 21.5 fps in the best quiet run without it, and 7.3 ms less CPU time per frame" (README:66). The launcher comment says "prep -7 ms" (lancer_victory.ps1:317).

**Correctness:** the title's CPU no longer sees shader writes to WC memory over 1 MiB. Premise: the CPU does not read WC memory. Small ranges (≤1 MiB) still come back, so exposure and occlusion read-backs stay correct.
- Upstream's version (`VICTORY_WC_NO_BACK`, trustno1 shadow.rs:2366-2405) lists the risks:
  - a CPU write to a mixed 4 KiB page uploads the whole page and drops the shaders' bytes;
  - another host copy of the same bytes (for example a texture placed there) misses the shader writes.
- Upstream found that leaving *all* WC copies on the card made cutscenes near-black (4070 SUPER, run xd-wcnoback). Hence `VICTORY_WC_NO_BACK_MIN_KB` there and `SKIP_WC_KEEP` in El1xr.

**Upstream's variant skips earlier:** in `Shadow::gpu_writes` (trustno1 shadow.rs:3456-3466) it returns before `list.defer_gpu_write`. That also drops the **snapshot, the hash and compare pass recording, and the fetch** for those copies. So it can also cut our "card copies 10.6 ms", not only the copy-back. On the 4070 SUPER log, 7 of the 8 largest compared ranges (about 360 of 730 MB a frame) were in WC memory (protection 0x2404), and 36 MB a frame came back (comment at trustno1 shadow.rs:2372-2378) **[code]**.

**Our tree [code]:** missing.
- `crates/victory-hle/src/modules/xmem.rs:104` keeps `asked` (the console protect bits), but they only reach `note_protection` (`xmem.rs:188`, `:197-212`), which only logs.
- `victory_gpu::title_memory_allocated(at, size)` (`xmem.rs:181`, `watch.rs:1625`) gets no protection bits.
- `Shadow::gpu_writes` (`shadow.rs:3225-3236`) always defers. Fetch sites: `Host::card_back` (`host.rs:5270`, piece loop at `host.rs:5291-5303`) and `Host::relay_card_back` (`host.rs:4875`, piece loop at `4910-4935`).

**Porting sketch (runs on the submitting thread here):**
1. In `xmem.rs`, after a successful non-placeholder alloc, call a new `victory_gpu::title_memory_write_combined(at, size)` when `asked & 0x400 != 0`. Also forget the region on free (`XMemVirtualFree`, the `write_combined_freed` equivalent). Keep a `RwLock<Vec<(start, end)>>`, or El1xr's `BTreeMap` with overlap eviction (wc_skip.rs:91-110).
2. Add to `Shadow` a cached `wc: AtomicU8`: 0 unknown, 1 no, 2 yes (trustno1 shadow.rs:3471-3490).
3. **Option A** (El1xr, safer): in `card_back` and `relay_card_back`, skip a piece when the range's declared length is over `VICTORY_SKIP_WC_KEEP` (default 1 MiB) and the whole range is in one WC region. This saves only the fetch and merge.
   **Option B** (upstream, bigger): in `gpu_writes`, return early when `self.card.is_some() && wc && self.len >= MIN`. This also saves the snapshot and the hash/compare recording.
4. Count the bytes left on the card per frame and log them. Make it switchable from `VICTORY_AB` (diagnostics) so the gain is measured against draws per frame within one run.
5. **Picture check is mandatory:** compare autotest PNGs of the opening cutscene and a gameplay route against the baseline. Watch for exposure, black cutscenes and particles. A/B at 23 s phases.

---

## 2. `VICTORY_TEXTURE_HASH_BEHIND` (El1xr)

**Source [code]:** El1xr `crates/victory-gpu/src/texture/hash_behind.rs` (≈300 lines) and `texture.rs:1890-1960`, the `refresh` path that calls `hash_behind::look`. Commit **30ae82173b99** ("perf: gpu: VICTORY_TEXTURE_HASH_BEHIND takes the looks for unseen texture writes off the texture checks the submitting thread waits for (#88)", 2026-11-28).

**What moves:**
- Every `hash_every` frames (8; `VICTORY_TEXTURE_HASH_EVERY`), a guarded texture with no seen write is read whole and blake3-hashed anyway, in case a write bypassed the guards. That is the "turn", texture.rs:1903-1915.
- With the switch on, `look()` returns `Look::Behind(expect)` and the check returns 0 (texture treated as unchanged). The hash is queued to a **2-thread pool** `victory-hash-behind-{0,1}` (hash_behind.rs:186-255).
- The pool thread hashes the texture memory **in place, under the same mapping lock** and compares it with the hash the staging was detiled from. On a mismatch, `Behind::Found` makes the **next** check read the texture whole (`Look::Read`).
- These are still read at the check as before:
  - textures with a seen write;
  - textures in their "unguarded" window after an unseen write;
  - films (linear, one mip);
  - partly mapped textures;
  - `through_copy` textures;
  - sampled-hash mode.

**Synchronisation:**
- At most one look per texture (`Behind::Pending(hash)`).
- A result is dropped if the staging was re-read since the look began (`landed()` checks `behind == Pending(expect)` and `hash == Some(expect)`, hash_behind.rs:130-158).

**Picture cost:** a write the guards missed shows **at most one check later** than before. In b5 such looks found no change (0-3 changes a run in batch 3, all during world streaming).

**Measured [page/code]:**
- Launcher: "run_other 7.83 -> 6.30, prep -1.78" (b5K).
- Doc comment (hash_behind.rs:7-12): "b5 part I settled: 33 joins a frame, 204 textures, 4.4 ms of check time on the threads and 3.2 ms of the submitting thread at the joins, of which the looks were 48 textures, 16.8 MB and 3.2 ms".
- So that is 3.2 ms all-thread for the looks and up to 3.2 ms of submitting-thread join time.

**Our tree [code]:** missing.
- `StagingTexture::refresh_timed` (`texture.rs:1273`) does the same turn hash, `HASH_EVERY = 8` (`texture.rs:1318-1324`).
- Ours adds "hot" textures (`hot_textures`, `texture.rs:134-165`, `HOT_FRAMES = 64` at start and `VICTORY_VIDEO_HOT_FRAMES = 1024` after a blind change). Hot textures are hashed at every check.
- The hash runs inside the flush's `crate::shadow::wide_each` (`host.rs:8404-8408`: textures first, then spans) or `refresh_textures` (`host.rs:8507-8518`). The submitting thread is a worker in it and waits for the last job.
- Sizing is already logged: `textures hashed per frame, by why: … MB their turn (every 8th frame), … MB hot …` (`host.rs:9195-9205`, `HASHED_WHY` at `texture.rs:456`).

**Porting sketch:**
1. Check the `HASHED_WHY[2]` (turn) and `[3]` (hot) MB per frame in a baseline log. At blake3 roughly 3-5 GB/s per thread, 16 MB is about 3-5 ms of thread time [inferred].
2. Add `behind: Behind` to `Last`. In `refresh_timed`, at `unwritten && turn && !hot` with `last.hash.is_some()`, queue a job and return 0. The job holds an `Arc<StagingTexture>` and the expected hash. Keep `hot` and `!unwritten` on the inline path.
3. The job takes `crate::watch::title_memory_reading()`, then checks `committed()`. If not committed it gives `Seen::Unread`; otherwise it hashes `from_raw_parts(memory, size)`. It then locks `last` and applies El1xr's `landed()` rules. On `Found`, the next check must go the `Read` path and also run `found_blind` (set `hot_until`), as the inline blind change does.
4. **Risk specific to us [inferred]:** our `title_memory_reading` is a single global hold, not El1xr's per-range `title_memory_reading_range`. A behind thread hashing while holding it delays the runtime's remaps, which are the title's streaming threads. Keep the pool small (2) and below normal priority, or hash in ≤1 MiB slices and re-take the hold between slices.
5. The texture's `turn_hashed` bookkeeping (`turn_once`, `texture.rs:1332-1336`) stays as it is.

---

## 3. `VICTORY_RESET_ASIDE` (El1xr), with `VICTORY_PRELUDE_AHEAD`

**Source [code]:**
- El1xr `land_aside.rs`. Commits **d1a453b50980** (`VICTORY_LAND_ASIDE`, from Peppacodes cb412956cf, originally fxceless/victory-fork PR #1146) and **5875dfcc88df** ("perf: gpu: VICTORY_RESET_ASIDE resets landed lists and their preludes on victory-land-aside, off the submitting thread (#88)").
- `host_run_wait.rs:1-30`, `166-226` (`open`, `reset_ahead`). El1xr host.rs:5341 calls `run_wait::reset_ahead(self)` at the end of `HostList::reset`, and host.rs:5765 calls `run_wait::open` before recording a prelude.

**What moves:**
1. `crate::host::land()`, the reset and recycle of landed flights' lists, goes from the end of each submission on the submitting thread (`after_submission`, El1xr host.rs:4266) to a coalescing worker `victory-land-aside`. Only settled flights land (their fence was reached), and a landed list is reached by nothing else until it is back in the pool.
2. **Prelude reset ahead:** when a host list is reset (title's reset on its recording thread, or the recycle on the land-aside thread), its prelude's `allocator.Reset()` and `prelude.Reset()` run then and the prelude is left **open and empty** (`prelude_open = true`).
   - At submission, `open()` finds it open and skips the reset.
   - If the list needs no prelude, it stays open (it is never executed).
   - Safety: "every submission of the list has run then, the prelude's with it".

**Measured [page/code]:** launcher "prep -1.0, run_other -0.57" (b5M). `PRELUDE_AHEAD` alone gave "b5g: run_other -1.1 ms, the frame unmoved", because the reset moved into `land()`, which still ran on the submitting thread (land_aside.rs:13-22).

**Our tree [code]: partial.**
- `fn land()` (`host.rs:3471-3492`) already sends landed lists to the **`victory-reaper`** thread (`reaper()`, `host.rs:571-607`, on unless `VICTORY_REAPER=0`). There `crate::list::recycle` (`list.rs:378-402`) calls `HostList::reset()` (`host.rs:6559-6613`, allocator and list `Reset` at `6602-6610`). So **part 1 is already done** here. The comment at `host.rs:561-569` says this was about 13 ms a frame.
- **Part 2 is missing:** `HostList::prelude()` (`host.rs:6890-6984`) resets the prelude's allocator and list on the submitting thread (`host.rs:6963-6966`) for every list with transitions or twin copies, inside the submission loop (`host.rs:5893-5899`).

**Porting sketch:**
- Add `prelude_open: AtomicBool` to `HostList`.
- At the end of `HostList::reset()`, after the list's own `Reset` (and not on the `pristine` early return), do the following:
  - if `self.prelude.get()` is `Some(Some((a, l)))` and the prelude is not already open, call `a.Reset()` then `l.Reset(a, None)`;
  - set `prelude_open`.
- In `prelude()`, after the `barriers.is_empty() && syncs.is_empty()` early return (which leaves an open prelude open), call `prelude_open.swap(false)`. If it was true, skip the two `Reset` calls; otherwise reset as now.
- On error, keep `fail()`.
- This runs on the reaper or the title's recording thread, both after all submissions of the list have run (the reset's precondition).
- Not covered: `CardWork` sync and check preludes (`host.rs:4588`, `4743`) are still reset when recorded. That belongs to the card-record-send question (Q2).

---

## 4. `VICTORY_FLUSH_BESIDE` (El1xr)

**Source [code]:** El1xr `host_flush_beside.rs` (270 lines, commit **4c9f4e9b311b**, "feat: VICTORY_FLUSH_BESIDE runs the last flush's refreshes beside the preludes (#88)", 2026-11-28, no message body).

**What moves:**
- In El1xr, the preludes are recorded *after* the submission's last flush.
- With the switch on, `run()` does three things in order:
  1. it does the fills and the **texture checks first on the submitting thread** (`flush_fills`, `flush_textures`), because preludes record title-texture uploads from staging;
  2. it hands the copies' refreshes (with `ask_ahead`/`ask_ahead_done`) to a persistent thread `victory-flush-beside`, which spreads them on the kept threads as before;
  3. it records the preludes on the submitting thread meanwhile, then waits on a `Condvar`. A panic in the job is re-raised on the waiter.
- All of this happens before snapshots, the card plan and `ExecuteCommandLists`.
- It is used only when there are at least 2 copies and the wide refresh is on (`wanted()`).
- Correctness argument: a prelude reads no host copy and writes no title memory. Preludes were already recorded with refreshes pending mid-submission.

**Measured [page]:** launcher "batch_flush 7.88 -> 6.23, prep -0.85" (b5J/K). No all-thread number. The line `flush beside the preludes per frame` gives the refresh, prelude and wait ms.

**Our tree [code]: missing, and the structure differs.**
- In `HostQueue::submit`, our preludes are recorded **inside the per-list loop**, interleaved with `run_deferred` (`host.rs:5893-5899`), *before* `batch.fill(); batch.flush();` (`host.rs:5901-5904`). So nothing overlaps the final flush today.
- Our prelude (`host.rs:6890-6984`) records only state transitions and depth/colour twin copies, with no staging uploads. It reads and swaps `HostCopy::state` and `twin.behind`, which `run_deferred` does not touch: grepping `.state.load/swap` finds only `prelude`, `queue.rs:1109` and `resource.rs` (title side).

**Porting sketch:**
1. In the loop, push a placeholder index for each list's prelude slot, and record no prelude yet.
2. After `batch.fill()`, hand `batch.flush()` to a beside thread. It is a scoped job: `Batch` is `&mut` and must be `Send`, so use `std::thread::scope` or the persistent-thread pattern with a raw pointer and an explicit wait.
3. Record all preludes in list order on the submitting thread, filling in the slots, then wait for the flush.
4. The order of preludes across lists must be kept, because `state.swap` chains through the lists.
5. Gain is at most min(prelude ms, flush ms). Measure prelude ms first: add a timer around the `prelude()` calls. If §3 is ported, preludes get cheaper and this gain shrinks [inferred].
6. The beside thread is not a wide worker, so the pool loses the submitting thread as a worker during the flush.

---

## 5. `VICTORY_WIDE_WAKE_ONE` + `VICTORY_WAIT_SPIN` (El1xr) and `VICTORY_WAKE_FEW` (Blueyes)

**Source [code]:**
- El1xr `shadow_wide_wake.rs` (commit **65acbc8a8a66**, 2026-11-27, which also adds `VICTORY_COMPARE_APART`), used at El1xr shadow.rs:3312 and 3324.
- Blueyes `shadow.rs` around 1673-1745 (`wake_few`).
- Upstream 8c1fa5d578b8.

**What it does:**
- **Wake-one:** wake `min(jobs-1, threads)` kept threads per `wide()` call instead of `notify_all`.
- **WAIT_SPIN** (El1xr only): once the caller has run out of jobs, it spins up to N µs (≤2000; launcher 50) on an **atomic** `left` before sleeping on the condvar. Only the caller spins.
- Same jobs, same threads. A busy helper rechecks the queue, and the caller takes untaken jobs.

**Measured [page]:**
- El1xr launcher: "+1.4 fps with WAIT_SPIN" (b5).
- Upstream 8c1fa5d: wake calls were 2.4 % of the submitting thread's samples (profile-y-prof60), 1.3 % under `shadow::wide`. Woken-but-not-running time was 1.4-6.1 ms of the frame's chain (timeline tl.170).

**Our tree [code]:**
- **Wake-one: have it.** `shadow.rs:1709-1745` (`let wake = (jobs.len() - 1).min(wide_threads())` at `1716`; `notify_one` per job at `1736-1740`). It is always on, with no switch.
- **Spin: partial.** `spin()` (`shadow.rs:1634-1657`, `VICTORY_WIDE_SPIN`, default 0, A/B-able in diagnostics builds) is used both by **helpers** before they sleep (`1680`) and by the **caller** (`1748`).
- The caller's spin polls `left.0.try_lock()` on the same `Mutex<usize>` every finished job locks to decrement (`1722-1730`). That is contention exactly when the last helper finishes.

**Porting sketch:**
- Split the caller's spin from the helpers' spin: add `VICTORY_WAIT_SPIN` (caller-only, try 50 µs).
- Replace `Mutex<usize>` with `AtomicUsize left` and `Mutex<bool> done` + `Condvar`, as El1xr's `wide()` does (El1xr shadow.rs:3278-3330). The caller spins on `left.load(Acquire) == 0`.
- Helpers burning cores would compete with the title's threads on 8 cores [inferred].
- Measure "the submitting thread waited for helpers" ms in the same run with `VICTORY_AB=23,VICTORY_WAIT_SPIN`.

**Blueyes' extra fix, worth taking [code]:** Blueyes tags each queued job with the `wide` call number. The caller pops **only its own call's jobs** (`queue.iter().position(|j| j.0 == call)`). In Blueyes, running another call's job inside a job "re-entered what that job held: a texture refresh inside a texture refresh's read buffer panicked (run ow20-move)".

Our tree nests `wide`: the flush's `wide_each` (`host.rs:8404`) calls `Self::update` → … → `Shadow::take_all` (`shadow.rs:4129-4157`), which calls `wide_each` again (`4150`). The inner caller's loop (`shadow.rs:1741-1747`) pops *any* job, for example another copy's refresh or a texture refresh. So a nested `take_all` returns only after an unrelated job finishes, and that lengthens the critical path [inferred]. Our `with_read` (`texture.rs:481`) is a thread-local `RefCell`, so the Blueyes panic path would only appear if a texture refresh ever called `wide` inside it (it does not today).

---

## 6. `VICTORY_COPIED_SHARED` (El1xr)

**Source [code]:** El1xr `shadow_copied_shared.rs`. Commit **604d12128d00** ("perf: VICTORY_GUARD_4K_KEEP, VICTORY_COPIED_SHARED, VICTORY_PORT_CBV_WRITTEN (MAXAWER), import-heap card bench"; PR #183 "feedcard r18"). It was later extended by **303de83280f5** (`VICTORY_PLAN_SNAPSHOT`, PR #188).

**What it does:** a copy's page stamps (`CopiedPages`) move from a `Mutex` to an `RwLock`.
- Sites that change stamps take `write()`.
- Looks (`watch::nothing_new` clean checks, flight checks) take `read()` when the switch is on. With it off they take `write()`, which is exactly the old lock.
- No writer runs beside a shared look, so the answers are identical.
- The motivation: El1xr's wide flush cuts a big copy into pieces on up to 16 threads, and each piece first runs `nothing_new` on its stamps.

**Measured [page/code]:**
- Launcher: "batch_flush -0.6, prep -0.55" (b5J).
- Doc comment: b5g FLUSH_PROF put clean checks at "8,835 calls and 17 ms a frame over all threads", with plans waiting on the lock "1 ms of their 2.5".

**Our tree [code]:** missing. `Shadow.copied: Mutex<Vec<u64>>` (`shadow.rs:45`).
- Read-only sites: `3682` (busy check), `3744` (stale pages), **`3954`** (`nothing_new`, the clean check, then `watch.rs:913`), and `716` and `2981` (diagnostics).
- Writing sites: `3818`, `4064` (`copy_stale`), `4804` (`landed`).
- Our flush spans are one per copy (`front_spans`, `host.rs:8368-8372`), so clean checks on *different* copies do not contend. Only `take_all` parts of one big copy run concurrently. **Expected gain is smaller than El1xr's [inferred]**.

**Porting sketch:**
- Change the field to `RwLock<Vec<u64>>`. Use `.read()` at 3682, 3744, 3954, 716 and 2981, and `.write()` at 3818, 4064 and 4804.
- `ranged` stays a `Mutex` "locked inside copied's lock". Writers of `ranged` already hold `copied` exclusively, so a reader under shared `copied` that then locks `ranged` sees a consistent pair.
- Before porting, measure lock-wait time at 3954 (diagnostics timer). Port only if waits are noticeable.

---

## 7. `VICTORY_RESULT_RING` (El1xr)

**Source [code]:** El1xr `result_ring.rs`. Commit **cd42d77fc1fc** ("perf: gpu: VICTORY_RESULT_RING gives the card compare's result stretches back as plans land…", with VICTORY_WIDE_COPY and VICTORY_SYNC_MASKS_LEAST, 2026-11-28). It credits Skyfrye's LooperSalty/AnyXboxX 3f7a8c0434 + 5c5d6c9970. It is used at El1xr host_card.rs:72, 676 and 1382-1387.

**What it does:**
- The card-compare result area (`CardWork::differs`, 262,144 dwords) was a bump counter, reset only when no plan was out. With the relay a plan is nearly always in the air, so the area only filled.
- `card_results_low` then made the **submitting thread land every flight** (wait for the card, then every flight's copy-back) each time the area was half taken.
- With the switch, each plan takes a stretch after the newest one's, wrapping to the start, and gives it back in `card_done` once its results are read. Flights are forced to land only at **¾ held**.
- Correctness: every dword of a plan's stretch is written by its compare and read before it is given back, so no two plans in the air share a dword. A range with no room is not compared and is fetched whole, as before. The switch flips only when no plan is out (`wants_landing` forces one landing on a flip).

**Measured [page]:** launcher "prep -0.47, +0.85 fps" (b5K). Table: "Batch 5K: prep -0.47 ms, +0.85 fps".

**Our tree [code]:** missing, with the same "old way" as El1xr:
- `CardWork.taken` and `out` (`host.rs:2207-2211`);
- placement from `work.taken` (`host.rs:4685`, `4732`);
- `card_results_low()` returns true when `taken * 8 > bytes` (half; `host.rs:4786-4792`);
- `card_done` resets `taken = 0` only when `!relay() || out == 0` (`host.rs:4798-4818`);
- the caller does `self.settle(&mut submitted, WHY_MOST)` on the submitting thread (`host.rs:5926-5930`).
- `WHY_MOST` ("lists in the air", `host.rs:2927`) is shared with the late-most cap, so the why-settle line cannot tell these settles apart today.

**Porting sketch:**
- Copy El1xr's `Ring` (pure, unit-tested, about 150 lines) and replace `taken: u32` with `Ring::new(RESULTS/4)`.
- At plan placement, call `let (start, limit) = ring.room(work.out, on)` and place ranges in `[start, limit)`. A range that does not fit is not compared. Store `ring.took(start, end)` in `CardPlan`.
- In `card_done`, call `ring.give(stretch, !relay() || out == 0)`.
- Make `card_results_low` return `ring.wants_landing(out, on)`.
- First add a separate why-settle slot (for example `WHY_RESULTS`) to count these settles and their ms. That is the ceiling of the gain.

---

## 8. `VICTORY_TOUCHED_LIST` (Blueyes, port of upstream 441446d47)

**Source [code]:** Blueyes `shadow.rs:369-401` (`TOUCHED`, `touched_list`, `carded`), `726-760` (`card_dirty`) and `4650-4670` (the push when `touched` flips false→true under the `dirty` lock, via `card.me: OnceLock<Weak<Shadow>>`).

**What it does:**
- `card_dirty`, called once per submission from `card_before`, takes and dedups a list of copies whose `touched` was set, instead of walking all copies in the card's memory.
- `CARDED` is pruned when it doubles.
- Correctness: the push happens under the same `dirty` lock that `card_dirty`'s `touched.swap(false)` pairs with, so a set flag is always on the list.

**Measured [page]:** upstream 441446d47: ~28 submissions/frame × ~3,900 copies, which was **2.5 % of the submitting thread** in a gameplay profile. No ms figure. At our ~43 ms submitting thread that would be about 1 ms if the cost were the same [inferred].

**Our tree [code]: partial.**
- `card_dirty` (`shadow.rs:653-689`) still walks every entry of `CARDED` (`shadow.rs:320`: `Vec<(Weak<Shadow>, Arc<AtomicBool>)>`). With `VICTORY_CARD_DIRTY_FLAGS` on by default (`shadow.rs:340-350`) it checks the separately allocated flag and `weak.strong_count()` instead of upgrading.
- That is still 2 pointer-chasing loads per copy per submission (~3,700 copies per the comment) [inferred: a cold miss each is likely; not measured].
- Flag set at `shadow.rs:4382`; called from `host.rs:4549`.

**Porting sketch:**
- Add `me: OnceLock<Weak<Shadow>>` to `Card`, set in `card_joins` (`shadow.rs:323-328`).
- At `shadow.rs:4382`, replace `store(true)` with `if !card.touched.swap(true, AcqRel) { TOUCHED.lock().push(me.clone()) }`, still under the `dirty` lock.
- In `card_dirty`, `mem::take` the `TOUCHED` vector, sort and dedup by pointer, upgrade each and take it as now. Keep the full walk behind `VICTORY_TOUCHED_LIST=0`.
- Prune `CARDED` when it doubles.
- Time `card_dirty` first (diagnostics), because the flags walk may already be cheap.

---

## 9. `VICTORY_HEAP_WARM` (El1xr)

**Source [code]:** El1xr `heap_warm.rs` (called from El1xr draw.rs:2175 `heap_warm::offer(&self.heaps)` on binds) and `shadow_warm.rs` (`warmable`, `fill` → `update_free`). Commit **0d40ef1ab4fc** ("perf: VICTORY_HEAP_WARM brings the heap's buffer copies in on the loading screen").

**What it does:**
- While no world frame has been seen (`load_rate::in_world`), at most once a second, a bind that sets a view heap hands that heap (with an added reference) to a `victory-heap-warm` thread at below-normal priority.
- That thread asks each buffer view for its host copy (made if absent), and refreshes each copy's span from title memory.
- It skips copies that are in place, windows, rebar, transient, unwatched, or have pending shader writes.
- No descriptor slot is written. It stops at the first world frame.

**Measured [page]:** "first world frame took 614 ms instead of 1048 ms (second pair; first pair 781 to 702 ms)" (README:70). Launcher: b5N/O. The first world frame's heap pass was 59,422 views over 5,274 copies, 1,850 MB, 604 ms (heap_warm.rs:4-12).

**Our tree [code]:** missing.
- We have the related `VICTORY_HEAP_PASS_ASIDE` (`crates/victory-gpu/src/host/aside.rs`, on by default). It moves the heap-views pass off the title's recording thread into a "beside" job, but it does not pre-warm during loading.
- **No steady-state frame gain**, only world entry, so it is out of scope for the 49 ms frame.

---

## Ranking for our submitting thread

The ranking is by El1xr's prep deltas. Transferability is my inference.

1. **WC write-back skip** (`SKIP_WC_BACK` / upstream `WC_NO_BACK`, upstream style at `gpu_writes`): El1xr prep -7 ms, +3.1 fps. Upstream style may also cut part of our 10.6 ms card copies (hash and compare recording) and part of the 12.6 ms copy-back. It needs WC tracking wired from `xmem.rs:104/188` into the GPU crate. The picture risk must be checked.
2. **Texture hash behind:** El1xr prep -1.78. Size it from our `textures hashed per frame, by why` line (`host.rs:9195`). Keep hot textures inline.
3. **Prelude reset ahead** (the missing half of `RESET_ASIDE`): El1xr prep -1.0 and run_other -0.57 for both halves together. We already have the list-reset half on `victory-reaper`.
4. **Caller-only wait spin + atomic `left`** (`WAIT_SPIN`) and **call-scoped job taking** (Blueyes): El1xr +1.4 fps. We already have wake-one. The spin can be tried today without code via `VICTORY_AB=23,VICTORY_WIDE_SPIN` (diagnostics), but ours also spins the helpers.
5. **Touched list:** about 2.5 % of the upstream submitting thread before flags. Ours has flags, so time `card_dirty` first.
6. **Flush beside preludes:** El1xr prep -0.85. Our preludes come before the final flush, so restructuring is needed and the gain shrinks if (3) lands.
7. **Result ring:** El1xr prep -0.47. Count the `card_results_low` settles first.
8. **Copied shared:** El1xr prep -0.55. Likely less here because our flush spans are one per copy.
9. **Heap warm:** world entry only.

Nothing in this list was measured on our tree or the RTX 5070 / Ryzen 7 7700 / Windows 10 19044 machine. Every ms figure above is El1xr's (RTX 5090 / 9950X3D / Windows 11) or upstream's profile.

## Sources

- El1xr README, batch 5 results: https://github.com/kylepelham/El1xr (README.md:50-87), raw `https://raw.githubusercontent.com/kylepelham/El1xr/HEAD/README.md`
- El1xr launcher: `https://raw.githubusercontent.com/kylepelham/El1xr/HEAD/tools/lancer_victory.ps1` (lines 314-327)
- El1xr settings table: `.../third_party/victory/crates/victory-core/src/settings/table.rs` (lines 80, 115, 149, 233, 256, 258, 287, 316, 367)
- El1xr sources under `.../third_party/victory/crates/victory-gpu/src/`: `wc_skip.rs`, `default_back.rs`, `texture/hash_behind.rs`, `texture.rs`, `land_aside.rs`, `host_run_wait.rs`, `host_flush_beside.rs`, `host_late.rs` (PREP_PARTS, preparing breakdown), `shadow_wide_wake.rs`, `shadow.rs`, `shadow_copied_shared.rs`, `result_ring.rs`, `host_card.rs`, `heap_warm.rs`, `shadow_warm.rs`, `host.rs`
- El1xr commits: 4c9f4e9b311b (FLUSH_BESIDE), 5875dfcc88df (RESET_ASIDE), d1a453b50980 (LAND_ASIDE), 604d12128d00 (COPIED_SHARED), 303de83280f5 (PLAN_SNAPSHOT), 30ae82173b99 (TEXTURE_HASH_BEHIND), cd42d77fc1fc (RESULT_RING), 65acbc8a8a66 (WIDE_WAKE_ONE/WAIT_SPIN), 00950ac41389 / 4d0660454e2a / 825cdde45c48 (SKIP_WC_BACK, DEFAULT_NO_BACK), 0d40ef1ab4fc (HEAP_WARM). Pages are at https://github.com/kylepelham/El1xr/commit/<sha>
- El1xr issue #88 (batch_flush 8-12.5 ms): https://github.com/kylepelham/El1xr/issues/88; PR #188: https://github.com/kylepelham/El1xr/pull/188
- Blueyes: `https://raw.githubusercontent.com/Vaximous/Victory-Blueyes/HEAD/crates/victory-gpu/src/shadow.rs`
- Upstream: https://github.com/trustno1-coder/VIctory-NVIDIA/commit/441446d47fc7ec2254a0c7c3e1dd704646c3105d, https://github.com/trustno1-coder/VIctory-NVIDIA/commit/8c1fa5d578b859f8399da3963a2de64b980f8f98, `https://raw.githubusercontent.com/trustno1-coder/VIctory-NVIDIA/HEAD/crates/victory-gpu/src/shadow.rs` (WC_NO_BACK, lines 2329-2405, 3446-3490)
