# 05: VIctory-Neo, LowStutter, RipcuBAN and CCS03, checked against our tree (research question 7)

Our tree: this repository at `4d19562`. It is a shallow clone with 61 commits, so "already here" was checked by grepping the code, not only by `git log`.
Sources were read with `raw.githubusercontent.com` (curl) and WebFetch on github.com `.patch` pages. The downloads are in
`research notes: dl05/`.
**[V]** means I read it in code or on the page. **[I]** means I inferred it.

---

## Q7 answer first: which limit comes next once the submitting thread is shorter

### What Neo measured (KyleS98/VIctory-Neo, RTX 3090 Ti, Ryzen 9 9950X3D, Win 11, Series S 1080p, the prologue's cell, about 4,450 draws)

Sources: README https://github.com/KyleS98/VIctory-Neo/blob/main/README.md and
docs/speed-methods.md https://github.com/KyleS98/VIctory-Neo/blob/main/docs/speed-methods.md. **[V]**

- **README, "What Neo adds" item 4, at 38.9 fps:** "What limits it now, each at about 25 ms a frame: the title's own main thread (22 ms of its own work), the layer's thread that prepares the card's work (23 ms), and the card (23 ms). (A later test took the card off that list: with half the pixels to draw the frame rate is the same.)"
- **speed-methods "What the frame waits for now":**
  - *Not the card.* With half the pixels (DLSS Performance, the scene at 960x540) it ran 39.7 fps against 39.4 (39.5 with Quality). The card stays in its highest power state at **83-87 % busy**.
  - *The title's own main thread and its render thread.* A timeline of the frame shows them as "the longest chain in four frames of five, about 22 ms of the title's own code."
  - *The preparing thread: 18-19 ms a frame.* It is close behind. The PGO-instrumented build, whose layer code is slower, runs the same scene at 29.4 fps.
- **Direct evidence that shortening the preparing thread no longer moves the frame at 39 fps** (speed-methods tables) **[V]**:
  - `VICTORY_WRITE_SITES`: preparing thread 18.5 to 17.9 ms, fps 39.4 to 39.3 (nothing).
  - `VICTORY_WC_BAR=1` (upstream PR 481): preparing thread −0.6 ms, fps 39.4 (nothing).
  - `VICTORY_GUARDS_SPIN=40` (commit edbc9c66a0, 27 Nov, at about 31 fps):
    - Preparing thread 31.0 to 28.8 ms a frame, refreshes 10.1 to 7.8 ms.
    - Frame 32.2 to 31.9 ms. With FSR 4: 32.7 to 32.6 ms.
    - "The GPU was 96 % busy in both runs." The README says: "the graphics card is as close to its limit as that thread is."
    - At that time the card keep-awake loop was still on. It was later found to take about a tenth of the card (below).
  - "Not built" section: the game telling the layer what it wrote would save "6 to 9 of its 19 ms" of the preparing thread's refreshes, but "the gain is bounded by the other: the title's own main thread". A two-stage preparing thread has "the same bound".
  - The one opt-in that still gained at 39 fps was `VICTORY_LAZY_COMPARE_MB=64` + `VICTORY_LAZY_NARROW=1` (below): 40.1 and 40.0 against 39.4 and 39.0.
- **Where threads run mattered more than any switch** **[V]**:
  - Nothing pinned: 34.8 fps. As shipped (`VICTORY_OWN_CPUS=auto`, list threads on the other die, four of them): 39.4.
  - Commit 346bd2cf: "the title's main thread shared its two processors with these list threads … That main thread's work is the longest part of a frame's chain, at 22 of 27 ms."

**Neo's conclusion [V]:** once the preparing thread is at about 18-23 ms on that PC, **the title's own main and render thread (about 22 ms of its own code) is the limit, not the card**. Further preparing-thread cuts are then bounded by it.

### What this means for our PC (RTX 5070, Ryzen 7 7700, Win 10) [I]

- **Our base defaults differ from Neo's.**
  - Neo runs `VICTORY_THIN=1`. Lists are translated by the layer's threads, and `thin::wanted()` turns on `ASYNC_SUBMIT`, so a layer thread prepares beside the title's render thread.
  - Our launcher sets `VICTORY_THIN='0'` (scripts/play-nvidia.ps1:46, "Deferred list recording can wash out the whole 3D scene on NVIDIA").
  - `VICTORY_ASYNC_SUBMIT` is off (crates/victory-gpu/src/queue/behind.rs:636-648). CHANGES.md (about line 664) records the A/B: 0.0 fps, preparing −3.3 ms, +1 GB, dynamic slots run out.
  - So in our default the **preparing runs on the title's own submitting thread** (cores.rs:69 doc: "The thread that prepares is the title's at time-critical"). The title's own render-thread work and our preparing run in series on one thread.
  - When the preparing shrinks, the next limit is that thread's own work plus the title's main-thread chain. Neo puts that chain at about 22 ms on a 9950X3D. A 7700 has a smaller L3 and lower clocks, so expect somewhat more; I have no measurement.
- **The card on our PC is much busier than Neo's.**
  - From the brief: frame about 49 ms, with the card idle 10.7-13.3 ms, so it is busy about 36-38 ms.
  - Our launcher keeps `VICTORY_CARD_AWAKE='1'` (play-nvidia.ps1:42). Neo measured that loop at "a tenth of the card" (86 % → 76 % busy, 30.7 → 31.7 fps, later 34.5 → 39.4 fps with p95 44 → 31 ms).
  - Our own A/B (commit a85b802) found no difference at our submitting-thread-bound frame (−0.9 ± 1.4 ms). Once the thread is shorter, that loop's share of the card will matter.
- **Prediction:**
  - After roughly 10-12 ms of submitting-thread cuts, the frame should first meet the card's busy time (about 36 ms, about 27 fps). Part of that busy time is the layer's own hash and compare passes and the keep-awake loop.
  - It meets the title's own chain only after that.
  - This is untested. Run Neo's check: `-Resolution 540` (half the pixels) at the same scene. If the frame does not move, the card is not the limit. Then run `VICTORY_AB=23,VICTORY_CARD_AWAKE` again once the submitting thread has shrunk.

---

## (a) KyleS98/VIctory-Neo: commits checked against our tree

Commit list: https://github.com/KyleS98/VIctory-Neo/commits/main (70 commits read, all dated 28 Nov 2026). The second page contains upstream merges (trustno1 `a4d05e7`, `63b902f`).

| Neo commit | What | Measured (Neo's PC) | In our tree? |
|---|---|---|---|
| `9165dd03eb` "Retired objects: a queue to each thread" (host.rs +34/−11) | `RETIRED` becomes 32 `Mutex<VecDeque>` queues. A thread-local index comes from an atomic counter mod 32. `bury()` drains all queues and drops with no lock held. | Each of 8 recording threads lost 3.3 of its 22 ms a frame. **Submitting thread 0.7 ms.** Frame 32.60 → 30.47 ms in one diag run (the message measures it with other changes). | **Yes, equivalent.** `RETIRED_SHARDS` has 16 shards, `VICTORY_RETIRE_SHARDS` defaults on. `bury` drains all shards and sends to the reaper thread (crates/victory-gpu/src/host.rs:74-100, 492-560). Nothing to port. |
| `b50184c687` "VICTORY_OWN_CPUS" (new cores.rs +162) | `SetProcessDefaultCpuSets` to the processors of every last-level cache except processor 0's (`auto`) or a range. `VICTORY_OWN_CPUS_MANY`, `_ON`, `VICTORY_THREAD_CPUS=<prefix>=<range>` for experiments. Called once in `Host` setup (host.rs about 5994). | All of the layer's threads on the other die: mean 29.24 vs 29.93 ms. With roaming list threads: 28.23 vs 29.87 ms (35.4 vs 33.5 fps). The preparing thread on its own cores: +0.3 fps (noise, not adopted). | **No.** Our crates/victory-gpu/src/cores.rs only does efficiency-class "fast cores" (`VICTORY_FAST_CORES`). **It does not apply to a Ryzen 7 7700:** one CCD, one L3, so `auto` finds a single last-level cache and does nothing. Our CHANGES.md already tried `VICTORY_TITLE_AFFINITY=none` (−0.1 fps). Skip. |
| `346bd2cf` "list threads keep to our processors, half as many" (cores.rs +49/−18, list/thin.rs +2/−1) | `roaming()` only with `_MANY=1`. `list_threads()` = own processors / 4, clamped 2-8. | Four list threads: 39.4 (eight: 38.4). New defaults 39.1 / 38.7 (from 30.7). **Preparing thread 24.4 → 22.8 ms.** | **No, and not applicable while `VICTORY_THIN=0`.** Our thin threads only run with THIN=1 (list/thin.rs:303 is still `unwrap_or(8)`). If THIN is ever enabled on a 16-thread 7700 (the title pins 0-13), try `VICTORY_THIN_THREADS=4` first. |
| `edbc9c66a0` "VICTORY_GUARDS_SPIN" (watch.rs +35/−1, 27 Nov) | `guards_awake()`: spin in rounds of 24 `spin_loop` with `try_lock` up to N µs, then block. Default 0. | Preparing thread 31.0 → 28.8 ms, refreshes 10.1 → 7.8 ms, frame 32.2 → 31.9 (card-bound). A second pair showed nothing. | **Yes, better.** Ours is `VICTORY_GUARD_SPIN` (no S), **on by default at 200 µs**: `guard_spin()` / `take_guards()` in crates/victory-gpu/src/watch.rs:1958-2025. Measured here: the faults' wait 30.3 → 10.6 ms a frame. Nothing to port. |
| `0fb1e38e` "a write fault asks about its one page" | `QueryWorkingSetEx` instead of `VirtualQuery` | title threads 15.5-17.3 → 2.8-3.3 ms | **Yes.** Our `97a97be` (watch.rs:3298-3314, `VICTORY_PAGE_ASK`) credits Neo. |
| `3a6b62e5` "vectorised compare at the two places that still compared word by word" (shadow.rs +2/−2) | `put_changed` and `Shadow::take`'s stale-page refresh: `dword_runs(...,0)` → `word_runs(...)` (AVX2). From trustno1 PR 145 (lido772): 2.61 → 2.40 µs a span. | Neo: inside noise | **No, but mostly moot here.** Our `put_changed` (shadow.rs:2364-2410) goes through `safecopy::put_changed` (asm, 32-byte blocks) by default (`VICTORY_SAFE_COPY` on). The `dword_runs` fallback at shadow.rs:2396 only runs with SAFE_COPY=0. `Shadow::take` at shadow.rs:4299 only runs with `VICTORY_SEND_CHANGED=1` (off). A two-line port is possible but gains nothing in the default set. |
| `c800cb2` "thin LTO, one codegen unit, x86-64-v3; mimalloc" | build | 31.7 → 31.9 fps; **preparing thread 29.3 → 28.7 ms** | **Partly.** We have thin LTO (Cargo.toml:79) and mimalloc (workspace dep). Our CHANGES.md measured x86-64-v3 + one CGU at +0.2 fps, inside the noise, so it was not kept. |
| `38b768c7` play defaults (apps/victory/src/play.rs) | `CARD_AWAKE=0`, `FAULT_UNLOCKED=1`, `STORE_BESIDE=1`, `OWN_CPUS=auto`, `FRAME_INTERVAL_MS=16.667` | CARD_AWAKE 30.7 → 31.7 fps (card 86 % → 76 % busy). FAULT_UNLOCKED 29.87 → 28.97 ms. STORE_BESIDE 32.60 → 31.17 ms (30.47 → 30.07 after the others). Combined: 37.1 fps. | FAULT_UNLOCKED: on here by default. STORE_BESIDE: here, off; our A/B −0.11 ms, left off for risk (CHANGES.md:36). **CARD_AWAKE: our launcher still sets `'1'`**, so re-test it once the card is near the limit. **`VICTORY_FRAME_INTERVAL_MS`: not in our tree.** It only matters above 30 fps (the title steps 1/30 s a frame and runs fast); not a speed item. |
| `b71075ea` "VICTORY_TITLE_CPUS" (victory-hle kernel.rs +123) | HLE `SetThreadGroupAffinity` rewrites the title's masks: range / `even` / `all` | no numbers (for measuring) | No; we have `VICTORY_TITLE_AFFINITY` already (−0.1 fps here). |
| `8556a378` **"Card copies: big ones compared where written lately, and steps wait only for that"** (ballsimulation, upstream PR 501, cherry-pick of f7cc776d; host.rs about +137/−20, card_steps.rs ±3, new host/lazy.rs 311 lines) | `VICTORY_LAZY_COMPARE_MB=<MiB>`, `VICTORY_LAZY_HOT` (64), `VICTORY_LAZY_SWEEP` (128), `VICTORY_LAZY_NARROW=1`. Details below. | RTX 4070, Series S, 30 fps cap, same walk: frame 53.7→50.4 / 56.8→54.4 / 59.2→57.1 / 62.7→58.8 ms by draw band. **Submitting thread 49.5 → 45.8 ms. Planning of card steps on the submitting thread 7.4 → 1.7 ms.** Neo 3090 Ti: 40.1/40.0 vs 39.4/39.0 fps, "the picture the same cell by cell". | **No** (no `lazy` module, no `LAZY_COMPARE`). **This is the only submitting-thread item in Neo after 0fb1e38e.** Port sketch below. |
| `37b0ace` (Neo) / `d780a1f20d` (LowStutter): shader waterfall "proven by its shape" | translator | **card** 27.6 → 24.4 ms a frame; 35.8 → 36.9 fps | **No** (no `waterfall_shape` in crates/victory-shader/src/resource.rs; `track` at :347/:360 calls only `t.waterfall(...)`). Card-side only, but it becomes relevant when the card is the next limit (Q7). Neo once suspected it of a dark wall patch, then found the patch appears as often without it. |
| Others after 0fb1e38e | 316a8c0/a6e85c6/3aca295 ambient light, 7485770 diag passes skipped, cfecf35/9a8e317 play/input, docs | n/a | Picture and input items, not the submitting thread |

**Other submitting-thread work in Neo after 0fb1e38e [V]:** only `8556a378` (LAZY_COMPARE, opt-in) and `346bd2cf` (thread placement, preparing 24.4 → 22.8 ms by contention only). The README lists things tried and left out, none kept, all between −1.2 and +0.5 fps:
- asking the write tracker for a submission's memory on a helper thread beside its start (Neo's form of our `VICTORY_ASK_EARLY`; relevant to Q4)
- lock-free last-write stamps
- leaving out barrier waits where no shader ran (67 of 694 a frame)
- the preparing thread on its own core
- `VICTORY_SUBMIT_FRAMES=2`
- joining more submissions into one (also brought the dark patch, 3 runs of 5)

### Neo launch defaults that our tree lacks entirely (all from its upstream base: trustno1-coder/VIctory-NVIDIA and foxhound)

From apps/victory/src/play.rs `SETTINGS` (https://raw.githubusercontent.com/KyleS98/VIctory-Neo/HEAD/apps/victory/src/play.rs) **[V]**. A grep of our crates finds none of these:

- **`VICTORY_HEAP_SYNC_FIRST=1`** (Neo host.rs about 8463).
  - A submission sent ahead begins the heaps' records round as soon as it holds the submission lock.
  - Doc: "The submitting thread waited for those rounds at the end of its preparing, 2.7-5.8 ms a frame … while the planning ahead of the round's start took 2-4 ms a frame."
  - Ours starts `begin_sync_heaps()` right after `ask_once` (crates/victory-gpu/src/host.rs:5853-5858, `late_sync`). That may already cover part of it. Check the "ms waited for" figure on our heaps' records log line before porting.
- **`VICTORY_PASSES_HOT=1`** (Neo shadow.rs about 1574, `passes_hot_us`).
  - The helpers are woken at the submission's start and wait awake for the next pass.
  - Measured on a 7950X3D + 4090 at the 30 fps cap: longest frame 525 → 145 ms, 29.1 → 29.3 fps.
  - With more threads busy than cores, a pass's overhead grew from 28 to 119 µs. That is a real risk on an 8-core 7700.
  - Our nearest is `VICTORY_WIDE_SPIN` (shadow.rs:1634; "no effect in the run above", CHANGES.md).
- **`VICTORY_TEXSPK_PASS_MS=8`** (Neo draw.rs about 5964). A frame's texture passes over textures picked by index take at most 8 ms together. Measured 39.4 → 47.0 fps walking (4090). A picture cost: a texture may show a frame or more late (`VICTORY_SHOW_NEW_LATER=1`).
- **`VICTORY_WC_NO_BACK=1` + `_MIN_KB=1024`** (Neo shadow.rs about 2368).
  - Shader writes into big write-combined copies stay on the card: about 360 of 730 MB a frame compared, 36 MB back.
  - Picture risk: with no minimum size, cutscenes went near black. That is why the 1 MB floor exists.
  - This is the "LAND_NOT_KB / SKIP_WC_BACK" family from the brief.
- `VICTORY_PRELUDE_UPLOADS=1` (texture uploads decided at submission; a flicker fix, from Belobug 5d6bd84). Also `VICTORY_TABLED_REREAD`, `VICTORY_SOFT_VIEWS=copies`, `VICTORY_HEAP_SYNC_AT_SUBMIT`, `VICTORY_POOL_SMALL=0`, `VICTORY_QUEUE_HOST_TEXTURES=0`, `VICTORY_EARLY_DEPTH`, `VICTORY_LEAVE_OUT`.
- In our tree but with other defaults:

  | Switch | Neo | Ours |
  |---|---|---|
  | `VICTORY_SPANS_QUICK` | 1 | 0 |
  | `VICTORY_SYNC_FINE` | 1 | 0 |
  | `VICTORY_SYNC_IN_PLACE` | 1 | 0 |
  | `VICTORY_HELPER_PRIORITY` | 1 | 0 |
  | `VICTORY_TEXTURE_STAGE_MS` | 16 | 250 |
  | `VICTORY_TEXTURE_CATCHUP` | 0 | on |
  | `VICTORY_RIPE_BLOCKS` | 0 | 12 |
  | `VICTORY_TEXTURE_NO_WAIT` | 1 | 0 |
  | `VICTORY_THIN` | 1 | 0 |
  | `VICTORY_CARD_AWAKE` | 0 | 1 |

  Ours keeps TEXTURE_NO_WAIT=0 and THIN=0 on purpose, for picture reasons (play-nvidia.ps1:38, 45-46).

---

## Port sketch: LAZY_COMPARE (Neo 8556a378, upstream PR 501) in our tree

Our code still has the shape that diff was written against: `CardRange`, `CardPlan::picked_found`, `Line { written }`, `late_blocked`, `blocked_by`, `relay_wait` and `card_steps::cut_for`. So the port is close to mechanical. **[V]**, by diffing Neo's host.rs at `8556a37~1` and `8556a37` against ours.

1. **Add `crates/victory-gpu/src/host/lazy.rs`** (Neo's 311 lines; GPL-3.0; keep ballsimulation's authorship).
   - Per-copy `State { hot, pending, forced, cursor }` in a global map keyed by shadow id.
   - Functions: `min()`, `narrow()`, `on(shadow)`, `select`, `hold_back`, `sweep`, `found`, `hot_within`, `log`.
   - A piece is "hot" for `VICTORY_LAZY_HOT` (64) compares after it was last found written. Pieces left out are "pending" and keep their old hashes. Pending pieces about to be sent up are "forced" into the next compare. A round-robin sweep of `VICTORY_LAZY_SWEEP` (128) pending pieces runs per submission.
   - Add `mod lazy;` beside `mod card_steps;`.
2. **`CardRange`** (host.rs:2377): add `lazy: bool`. Add `CardPlan::lazy_found(&self, differs)` next to `picked_found` (host.rs:2394), and call it at both `plan.picked_found(differs)` sites (host.rs:4896, 5290).
3. **`Host::card_before`** (host.rs:4527):
   - **In the sync list's per-copy runs** (just before `joined_piece_runs`, about host.rs:4648): for `lazy::on(shadow)` copies not in `whole`, `runs = lazy::hold_back(shadow, runs)`.
   - **In the `declared` loop** (about host.rs:4696-4720): when `twin && lazy::on(shadow)`, push only `lazy::select(shadow, &span)` runs as `CardRange { lazy: true, compared, .. }` and `continue`.
   - **After the `looked` loop:** for copies that are declared or in `plan._synced`, push `lazy::sweep(shadow)` spans as lazy ranges.
   - **In the compare list:** use `mode = if r.lazy || flown && !r.picked { 2 } else { 1 }` in the `card_pass(...)` call (about host.rs:4778).
4. **`Line`** (host.rs:2872-2910, static `LINE`):
   - Add `narrow: Vec<(usize, usize)>`.
   - Add `Line::blocking()`, which returns `narrow` when `lazy::narrow()` is on, else `written`.
   - Add `Line::joined(back, textures)`. It replaces the two inline `join_ranges(written, sent.back… .chain(texture_back_ranges))` blocks at host.rs:5458 and 5513.
   - Rebuild `narrow` where flights land; clear it where `line.written.clear()` is (host.rs:5579).
5. **Use `line.blocking()` in place of `line.written`** at host.rs:2984/2987 (`late_blocked`), host.rs:5776 (`blocked_by` in the relay wait), and card_steps.rs:738/741. Leave refreshes on `written`: Neo's message says refreshes still see every declared write.
6. Run Neo's/ballsimulation's tests if any came with it, plus ours: `cargo test -p victory-gpu` (with and without `diagnostics`) and `cargo xtask policy`.

**What it saves:**
- Upstream's 4070: 3.7 ms of the submitting thread (5.7 ms of it card-step planning, because the 174 MB constants heap is declared written whole by skinning passes), plus about 2.2 GB a frame of card reads → 2.6 MB found.
- Our brief has about 474 compare passes a frame. Check first how many bytes our compares read a frame (`CARD_PASSES` in the frame line) and whether the constants heap dominates.

**What keeps the picture:**
- Write-back is unchanged. A piece compared and found takes the same fetch-and-merge path.
- Two documented risks, both opt-in:
  - (a) A piece written for the first time is seen up to a full sweep later: about 174 MB / 64 KiB / 128 ≈ 21 submissions, roughly 1/3 frame at our 64 flushes a frame **[I]**.
  - (b) "shader bytes in a 4 KiB page that the CPU sends up before the piece's compare are lost" (lazy.rs header). The forced set exists to limit this.
- Neo found the cell's picture the same "cell by cell". Validate with `scripts/autotest.ps1` captures and `VICTORY_AB=23,VICTORY_LAZY_COMPARE_MB`. That only works if the switch is made AB-pickable; it is a OnceLock in Neo.

---

## (b) tiadiff/VIctory-NVIDIA-LowStutter

All five commits were made 28 Nov 2026 00:08-00:09 +0100 by tiadiff. Every message is a subject line with no body and no numbers. **[V]** via `https://github.com/tiadiff/VIctory-NVIDIA-LowStutter/commit/<sha>.patch`.

| Commit | Diff | In our tree? |
|---|---|---|
| `365d157315` "pack HostHeap::dynamic slots into a u64 bitset" (descriptor/host.rs +194/−25) | New `DynamicBits { words: Vec<u64>, len }`: padding bits set to 1; `find_run_in(start,end,n)`, `set_range`, `clear_range` returning the bits that were set. `HostHeap.next: Mutex<(u32, Vec<bool>)>` → `Mutex<(u32, DynamicBits)>`. The allocation's linear scan becomes `find_run_in(cursor..end)` then `find_run_in(0..second_end)`. Release uses `clear_range` + `free.fetch_add`. Test against a reference `Vec<bool>` ring (lengths 1, 63, 64, 65, 131, 300; 400 iterations). | **Yes, equivalent.** `pub(crate) struct Taken { words: Vec<u64>, len }`, `next: Mutex<(u32, Taken)>` (crates/victory-gpu/src/descriptor/host.rs:166, 1502-1513; its doc cites 558 ms of recording threads in the source fork). Recording threads, not the submitting thread. |
| `a18910fba7` "draw: pack active HeapRanges by bucket and trim heap_buffer_pass overhead" (draw.rs +151/−48) | `HeapRanges<T>` becomes `parts: [Vec<(slot, range)>; HEAP_ROUND]` + a per-slot index; `set` with `swap_remove`; a `forget_part` fast path when `parts == HEAP_ROUND`; `clear()`. In `heap_buffer_pass`: a `last_spans` capacity hint, the `device_removed()` check once after `each_view`, `into_values()` without `shadow.clone()` when `every <= 1`. | **Yes, ported:** draw.rs:515-600 ("after tiadiff … a18910fb, written here for this tree"); CHANGES.md:431 commit `72d8e21`, the heap pass's spans 1.1-1.4 → 0.8-0.9 ms a frame. Possible leftover: the `last_spans` capacity hint and the `device_removed()` hoist in `heap_buffer_pass` (draw.rs:833). Check whether 72d8e21 took them; tiny. |
| `9693551ce3` "pipeline: avoid repeating per-frame waits for slow in-flight pipelines" (pipeline/make.rs +40) | `Pending.waited_out: AtomicBool`; `wait_once()` (`VICTORY_PIPELINE_WAIT_ONCE`, default on); `wait()` returns early for non-screen pipelines that timed out once; `wait_with_budget` extracted. | **Yes** (pipeline/make.rs:334-402; play-nvidia.ps1 comment). |
| `e4d5707f0c` "gpu: remove hot-path scratch allocations in relay_merge, send::take, and refresh_front" (host.rs +4/−1, host/send.rs +9/−4, shadow.rs +12/−5) | (1) `Batch`: `PREPARING` deltas as a fixed `[..; 2]` array, not `collect::<Vec<_>>()`. (2) `send::take`: one pass over `ranges` that both pushes non-short runs and counts `words` (it was two filtered passes). (3) shadow.rs merge: `let was = title.clone()` → a thread-local `MERGE_WAS` buffer. | **No.** Ours still has: host.rs:8423 `…collect::<Vec<_>>()`; crates/victory-gpu/src/host/send.rs:236-240 (two passes, plus a third `filter(short)` at :256 and :266); shadow.rs `let was = title.clone()` in `land_as_before` :2427, `relay_merge` :3504, `card_merge` :4579 and `card_merge_relay` :4648. **Submitting thread: `send::take` runs in `card_before` ("copies in the card's memory: taken", host.rs about 4570) over about 80,000 runs a frame (send.rs comment).** Port: in `take` build `runs` and `words` in one loop; in the `work` loop reuse the per-chunk count. Expected saving well under 1 ms **[I]**. The clones are on the relay and landing threads, so thread time only. |
| `d780a1f20d` "shader: prove console table-offset waterfall loops by shape" (victory-shader resource.rs +367/−1) | `track`: `t.waterfall(...).or_else(\|e\| t.waterfall_shape(block,&accesses,&reads,&loads).ok_or(e))`. New `Tracer::waterfall_shape` (about 340 lines): only a self-loop block with `s_cbranch_execnz`, limited to `v_readfirstlane_b32`, `v_cmpx_eq_u32/_i32`, table `s_load`, waits, read-only loads and the retry update; the EXEC mask is checked at the predecessors. Test on `WATERFALL_INDEXED_WAVE32`. | **No.** Same idea as Neo `37b0ace`. **Card**, not submitting thread: Neo measured card 27.6 → 24.4 ms a frame and +1.1 fps. Port point: crates/victory-shader/src/resource.rs:360 (the `offset_at` loop; ours only calls `t.waterfall`). It changes the translated shaders, so the shader cache must be rebuilt and the picture compared. |

---

## (c) RipcuBAN/victory-fork (branch `win10-playable`, 421 commits; fxceless line, not our tree) and JozefDeTremmerie/CCS03

### `VICTORY_CHANGED_RUNS`: changed runs by 64-byte masks (default on)

Source: README https://github.com/RipcuBAN/victory-fork/blob/win10-playable/README.md (about line 297) and code at
https://raw.githubusercontent.com/RipcuBAN/victory-fork/win10-playable/crates/victory-gpu/src/shadow.rs:2614-2770. **[V]**

- README: "64 bytes at a time as one mask of differing bytes. **3.8 ms less work a frame on the submitting thread at equal draws**; the frame's gain is inside the noise."
  - Measured on that fork's PC at about 3,300-4,100 draws and frames of about 100 ms.
  - A first form (64 equal bytes, then eight at a time) was a fifth slower on sparse changes and never ran.
- Code (`changed_runs_wide`):
  - Four `_mm_cmpeq_epi8` / `_mm_movemask_epi8` per 64 bytes make a `u64 differ` mask, and runs are read off it with `trailing_zeros` on `differ` and `!differ`.
  - An `open` run carries across blocks, and an all-equal or all-different block is a fast path. A byte tail follows.
  - `VICTORY_CHANGED_RUNS=0` gives the old walk; `alt` switches every 20 s.
  - Microbench on 48 MB: all equal 4.3 vs 4.3 ms; all different 4 vs 12; 1 byte in 64 differing 14 vs 21; 12 of 16 differing 24 vs 34.

**Where our tree finds changed bytes [V], and whether a 64-byte mask scan applies:**

- `fn changed_runs` (crates/victory-gpu/src/shadow.rs:2160) is the same byte walk. It has an extra 512-byte equality skip, then 8 at a time, then **byte by byte through every differing run**.
  - A mask scan applies directly: replace its body with Ripcu's `changed_runs_wide`, keeping the 512-byte skip only as a first test (AVX2 two `_mm256_cmpeq_epi8` per 64 bytes would also do).
  - Port it with Ripcu's equivalence test (`changed_runs_are_the_ones_a_walk_byte_by_byte_finds`) next to ours (`changed_runs_are_exactly_the_bytes_that_differ`, shadow.rs:2632).
- **Callers on the submitting thread's path:**
  - `Shadow::merge_page_under_writes` (shadow.rs:3841). It is called from `merge_under_writes` ← `stale_of` (host.rs:3269), in the "title bytes under flights' writes" stage of `HostQueue::submit` (host.rs:5861), spread over helpers by `VICTORY_UNDER_WIDE`.
  - **For copies in the card's memory with `VICTORY_SEND_OWN` and `VICTORY_UNDER_WORDS` on (both default on), it already uses `word_runs` → `word_runs_avx2`** (shadow.rs:2294-2346). That is the same masks idea at dword granularity: 256 bytes, eight `_mm256_cmpeq_epi32`, one 64-bit mask.
  - Only copies in the PC's memory (`self.card.is_none()`, shadow.rs about 3880), or UNDER_WORDS=0, still take the byte walk.
  - The frame line already gives the volume: "title bytes put in under flights' shader writes per frame (VICTORY_LATE_WAIT=2): N pages looked at, M changed runs" (host.rs:3943).
- `dword_runs` → `changed_runs` (shadow.rs:2278). Used by `put_changed` only when `VICTORY_SAFE_COPY=0` (default goes through `safecopy::put_changed`, asm 32-byte blocks), and by `Shadow::take` (shadow.rs:4299) only with `VICTORY_SEND_CHANGED=1` (off).
- `back_piece` (shadow.rs:2067-2125, the copy-back merge; called from `copy_back` at shadow.rs:3413):
  - Its branch-free merge loop is already vectorisable.
  - The final `mask` → runs extraction is a byte-by-byte walk (`while mask[i] == 0 { i += 1 }`). A 64-byte zero test or movemask over `mask` applies there.
  - It runs where `copy_back` runs: `hand_back` (host.rs:4163, 4221) and the relay and landing threads. Which thread carries the 12.6 ms of copy-back is still open in the brief.
- **Expected here [I]:** less than Ripcu's 3.8 ms, because our card-side under-writes path is already masked (word_runs_avx2) and `put_changed` is asm. What remains is PC-side copies under flights, plus `back_piece`'s run walk. Worth a 30-line port with a test and an A/B, after reading the "pages looked at" line to size it.

### `VICTORY_MASKED_PATCH` (default on in Ripcu)

[V] Ripcu shadow.rs:603-690, README about line 99.
- A page whose changed runs under flights' shader writes exceed `VICTORY_MERGE_RUNS` used to make the merge give up and the flights be settled. It now goes to the card as a masked patch: per dword the offset, a byte mask and the value, one dispatch storing `(old & !mask) | (value & mask)`.
- Measured (run 362): waiting for the card 21 → 2 ms, the usual frame −10 ms.

**In our tree: an equivalent exists.**
- `VICTORY_UNDER_WORDS` (crates/victory-gpu/src/host/send.rs:43-61, default on with SEND_OWN): whole words under flights go up as (offset, value) pairs in one `SCATTER` dispatch a copy and are **not counted** against `runs_left` (4096 with card steps, host.rs:3264-3268).
  - Its doc: "4 to 14 ms of a steady frame … for some 20 KB" was the settle this removed.
- The difference: ours writes whole dwords (a byte the title changed in a word a shader also writes keeps the pre-flight value). Ripcu's byte mask is exact to the byte.
- Our run shows "the thread waited for the card 0.0 ms" (brief), so a port would gain nothing now. Skip unless settles for "more changed runs than a submission sends up" appear (`stale_why`, shadow.rs:2140).

### `VICTORY_HEAP_LOCKS` (Ripcu: default 1, after fork PR #1146 part 1; CCS03: default 0)

[V] Ripcu crates/victory-gpu/src/descriptor/host.rs:37-78, CCS03 the same file :23-55, Ripcu diagnostics/README.md (run 301).
- `HostHeap::mirror` finds a slot already made from the same record through a lock-free `made_now: Vec<AtomicU64>`.
- `keep` holds only its own slot's piece of `kept`, not one line across the letting go.
- Run 301:
  - the slots' lock taken 79,142 → 10,240 times a frame
  - its waits 53.3 → 15.1 ms, the other lock 25.7 → 0.1 ms
  - recording −23.1 ± 5.9 ms summed over threads
  - **frame +0.7 ± 5.2 ms (no gain)**

These are recording threads, not the submitting thread.

**In our tree: equivalent.**
- `HostHeap::mirror` (descriptor/host.rs:3418) has a lock-free `quick` check (`quick_mirror()`, "15 % of a recording thread's time in the opening").
- `keep`/`keep_ref` (descriptor/host.rs:3091-3125) lock only that slot's `kept` mutex.

Nothing to port. CCS03 adds nothing beyond it. Its README: "the write-watch journal and the heap's slot lock no longer held across kernel calls (268 to 219 ms a frame in the cell)" on a much slower base.

---

## Ranked actionable list (submitting-thread ms)

1. **Port LAZY_COMPARE (Neo 8556a378 / upstream PR 501).** −3.7 ms submitting thread on a 4070 (card-step planning 7.4 → 1.7), +0.6-0.7 fps on Neo at 39 fps, and it also cuts card reads. That helps the next limit (Q7). Opt-in, with known first-write latency. Sketch above (host.rs `card_before`, `Line`, `late_blocked`, card_steps.rs `cut_for`).
2. **Consider foxhound/upstream switches absent here:**
   - `VICTORY_HEAP_SYNC_FIRST` (2.7-5.8 ms of end-of-preparing wait upstream; check our heaps' line first)
   - `VICTORY_TEXSPK_PASS_MS=8` (39.4 → 47 fps on a 4090, a picture-latency trade)
   - `VICTORY_WC_NO_BACK` with a ≥1 MB floor (copy-back volume)
   - `VICTORY_PASSES_HOT` (risky on 8 cores)

   These are verified as present in Neo and absent here. Their upstream measurements come from other PCs.
3. **CHANGED_RUNS mask scan in `shadow::changed_runs` and `back_piece`'s run walk.** Ripcu: −3.8 ms submitting thread. Here less, because the card-side path is already AVX2 `word_runs`. Small, safe and testable.
4. **e4d5707 `send::take` single pass.** Under 1 ms **[I]**, trivial.
5. **For Q7: re-test `VICTORY_CARD_AWAKE` (on in our launcher) and port the waterfall-by-shape proof (d780a1f / Neo 37b0ace, card −3.2 ms).** Do this once the submitting thread is no longer the limit, and run Neo's half-pixels test (`-Resolution 540`) to tell whether the card or the title's own thread is next.

Already in our tree (no action):
- Neo's retired queues (`RETIRE_SHARDS`)
- GUARDS_SPIN (our GUARD_SPIN=200 default)
- page asks (`97a97be`)
- LowStutter's bitset (`Taken`), HeapRanges (`72d8e21`) and PIPELINE_WAIT_ONCE
- Ripcu's MASKED_PATCH (UNDER_WORDS pairs) and HEAP_LOCKS (`quick_mirror` + per-slot `kept`)

Not applicable to a Ryzen 7 7700: Neo's OWN_CPUS (single L3) and the list-thread count (THIN=0).
