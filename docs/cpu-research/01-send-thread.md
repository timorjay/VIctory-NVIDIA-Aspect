# 01 — The send thread and card-copy recording off the submitting thread (research questions 2 and 3)

Sources were read on 2026-11-28 with raw.githubusercontent.com (curl) and github.com pages (WebFetch). Local copies are in
`research notes: dl-send/`.
Tags: **[V]** means verified by reading code or a page. **[I]** means inferred.

## TL;DR

1. **Yes, two forks ship the send thread on by default with figures.** [V]
   - **kylepelham/El1xr** launcher `tools/lancer_victory.ps1` sets both switches to `'1'`:
     - `VICTORY_SEND_THREAD`: "exec_submit 1.56 -> 0.11 ms".
     - `VICTORY_CARD_RECORD_SEND`: "card_before 2.13 -> 0.57, prep -0.98, +0.8 fps".
     - Both are "batch 5J". The README credits the two switches together with "Sending time on the frame thread went from 1.56 to 0.11 ms".
     - Test machine: RTX 5090, Ryzen 9 9950X3D, Windows 11 26200, 4K.
     - In the code the switches default to `0`. Only the launcher turns them on.
   - **crbns/victory-tapin** turns `VICTORY_SEND_THREAD = '1'` on in `scripts/play-tapin.ps1` and `play-foxhound.ps1` (Kemerd's `-Fast` set).
     - Without the Present fix (r7), the device was lost in 5 of 5 starts within 3-18 s.
     - With the fix (r8, `d86d0ebb`), r8 to r26 had 0 device removals in 46 runs (about 4.3 h in the world).
     - tapin publishes no isolated fps figure for the send thread.
   - **Kemerd/VIctory-NVIDIA-RT** (where the idea came from) turns it on in `PLAY.cmd`'s recommended "Fast" mode. It publishes no isolated figure.
2. **El1xr is the only fork that records card-copy lists off the submitting thread.** It does this with `VICTORY_CARD_RECORD_SEND`, commit `fe16a09238`, new file `host_card_rec.rs`, 683 lines. [V]
   - The two lists of `card_before` are recorded by the send thread right before that submission's `ExecuteCommandLists`:
     - the sync list: copies up, masks, rehash;
     - the compare list, with the fetch inside the flight.
   - Every input is captured at plan time.
   - Kemerd's own comment calls this step "5b" and says it is "not built". tapin does not have it either.
3. **Ordering mechanism** (identical in El1xr, Kemerd and tapin): [V]
   - One FIFO `VecDeque` of jobs, a `Mutex<State{handed, done}>` and two `Condvar`s (work, idle).
   - Every other path that puts work on the host queue first calls `wait_idle()`, a condvar wait until `done == handed`.
   - No GPU fence and no "sent" flag are used. The fence value is reserved before hand-over, and every waiter waits by fence completion.
   - Every job signals its fence even if it panics (`catch_unwind` plus `rescue`). The job is booked done and waiters are woken *before* the run is failed.
4. **For our tree**, porting both switches would take an estimated **4-5 ms a frame off the submitting thread**. [I]
   - The sending tail is 1.9-2.2 ms a frame now and would be about 0.1-0.2 ms.
   - Recording the sync and compare lists is about 3 ms of the 10.6 ms of card copies (our own timeline, `CHANGES.md:539`), plus the sync list's own `ExecuteCommandLists`.
   - It needs `wait_idle()` at **8 places** in our source (list in section 4). Present is the one that crashed tapin.
   - Expected frame gain is smaller than the thread-time cut. El1xr saw prep -0.98 ms from a card_before cut of -1.56 ms, so plan on roughly 2-4 ms of frame time (about +1-1.7 fps at 20 fps). This must be measured.

---

## 1. kylepelham/El1xr

### 1.1 `a8c53e9740`: VICTORY_SEND_THREAD [V]

- Commit page: https://github.com/kylepelham/El1xr/commit/a8c53e9740
- Message: "feat: send ahead-submitted lists on a dedicated thread (VICTORY_SEND_THREAD) … opt-in … default off, Apply::Live … Every other queue send calls wait_idle() first, so queue order is preserved … Refs #88."
- Size: 11 files, +637/−14.
- The commit itself gives no fps figure. The figure is in the launcher (section 1.4).
- Main file: https://raw.githubusercontent.com/kylepelham/El1xr/HEAD/third_party/victory/crates/victory-gpu/src/host_send_thread.rs (395 lines). Tests are in `host_send_thread_tests.rs` (363 lines).

The order rules, quoted from the file's module doc:

> 1. The fence value is reserved by the submitting thread (`*submitted` was raised under the submission lock) and noted as submitted (`submitted_fence`, the copies' write fences) before the job is handed over … The value is not completed until this thread signals it, and every wait and every landing goes by completion, so no "sent" flag is kept.
> 2. Jobs run in the order they were handed over, by the one thread.
> 3. Everything else that puts work on the host queue calls `wait_idle` first … the card's fetch of pieces (submitting thread and relay thread, the latter under `QUEUE_ORDER`, so the send count it reads is on the queue), submissions not sent ahead, the swap chain's Present, tile mappings, the lazy copy-back's fallback on the host queue, defrag's counter reads. With the switch off nothing is outstanding and the wait returns at once.
> 4. The thread always signals: a job that panicked before its Signal is signalled after … then the job is booked as done (waiters wake), and only then the run is failed, as an error inline failed it.
>
> The thread takes none of the host's locks (submission, `QUEUE_ORDER`, line, `LAZY_GPU`): callers of `wait_idle` may hold any of them. It takes the card clock's lock in `card_sent`, which nobody holds while waiting.

The mechanism, verified in the code:

- `Sender<W>` holds:
  - `state: Mutex<State{jobs: VecDeque<W>, handed: u64, done: u64}>`;
  - `work: Condvar`, which the thread sleeps on;
  - `idle: Condvar`, which `wait_idle` sleeps on;
  - `started: OnceLock<bool>`, so the thread is made once. If it cannot be made, `hand_over` returns `Err(job)` and the caller runs the job inline.
- A thread-local `SENDING` flag makes `wait_idle` return at once on the send thread itself, so it cannot deadlock on itself.
- `wait_idle`: lock the state, return if `handed == done`, otherwise `idle.wait` until it is. The wait count and wait time are kept in stats.
- `worker`:
  - pops a job and checks `in_order(last, job.fence())`. A job out of order is counted and logged, then **still run**, because holding it back would leave its fence unsignalled;
  - runs `catch_unwind(job.run())`. On a panic it runs `catch_unwind(job.rescue())`, which signals if `!signalled`;
  - then `drop(job)`, `done += 1`, `idle.notify_all()`, and only then `W::failed(what)`, which is `super::fail(...)`.
- `Job { host, card: Option<card_rec::Pending>, lists, apart (the compare), fence, signalled }`.
- `run` is a `steps(record, send, signal)` combinator:
  - `record` records the card lists (only with CARD_RECORD_SEND);
  - `send` makes the calls the inline path made, in the same order: `ExecuteCommandLists(lists)`, then `compare_apart::send(queue, apart)`, then `Signal(fence, value)`, then `signalled = true`, then `card_sent()`;
  - if `record` fails, only `signal` runs: the fence is signalled, nothing is sent, and the error is returned.
- `send_ahead(host, lists, apart, card, fence, note)` is called from `Host::submit`:
  - it calls `note()` first (stores `submitted_fence` and the copies' `note_write_fence(fence)`), then hands over;
  - if the thread is missing it runs the job inline.

Call sites of `wait_idle`, verified in the El1xr sources at HEAD:

| File / function | What it precedes |
|---|---|
| `host.rs:4075` (card fetch, waited path) | `ExecuteCommandLists(fetch)` + `Signal(fence, *submitted+1)` |
| `host.rs:4854` (late path, thread did not take it) | `record_here` then inline `ExecuteCommandLists` + compare + `Signal` |
| `host.rs:4933` (non-late group loop, inside `lazy_submit_gpu_guard`) | `ExecuteCommandLists(group)` |
| `host.rs:8565` (swap chain resize, after `settle_now`) | `ResizeBuffers` |
| `host_card.rs:1107` (relay fetch, **inside `QUEUE_ORDER`**) | `ExecuteCommandLists(fetch)`, then `after = *order` |
| `pacing.rs:275` | `swap_chain.Present` |
| `tiles.rs:705` (only if there are batches to map) | `UpdateTileMappings` |
| `lazy.rs:895` | `copy_queue.Wait(&host.fence, carded_req)`: a **GPU wait** on the host fence from another queue. The comment says "waited for on the host queue itself, it would never come". |
| `lazy.rs:927` | lazy copy-back fallback on the host queue: `ExecuteCommandLists` + `Signal` |
| `defrag.rs:256`, `defrag.rs:336` | defrag counter reads: `ExecuteCommandLists` + `Signal` |

How `QUEUE_ORDER` is handled:
- El1xr's `card_before` returns its `QUEUE_ORDER` guard (`card_order: Option<MutexGuard<'static,u64>>`). `submit` drops the guard only *after* `send_ahead` has handed the job over.
- The relay thread takes `QUEUE_ORDER`, then calls `wait_idle()`, then executes. So every send that `*order` counts is really on the queue. [V] (`host.rs:4811-4870`, `host_card.rs:1100-1112`)

### 1.2 `fe16a09238`: VICTORY_CARD_RECORD_SEND [V]

- Commit page: https://github.com/kylepelham/El1xr/commit/fe16a09238
- Subject: "perf: gpu: VICTORY_CARD_RECORD_SEND records card_before's sync and compare lists on the send thread" (#88).
- 7 files: `table.rs`, `host.rs`, `host_card.rs`, the new `host_card_rec.rs`, `host_flush.rs`, `host_send_thread.rs`, `host_send_thread_tests.rs`.
- File: https://raw.githubusercontent.com/kylepelham/El1xr/HEAD/third_party/victory/crates/victory-gpu/src/host_card_rec.rs (683 lines).

The cost it measured, from its module doc:
> `card_before` is … 2.0-3.1 ms a frame on the submitting thread, of which the recording of the sync list (copies up, masks, rehash) is 1.1-1.8 ms and the compare's list (with the fetch inside the flight) 0.5-0.8 ms (`card_before split per frame`, b5g and b5h).

What the recording needs, all captured when the plan is made "so the recording reads nothing that can move after the plan is made":

- `SyncItem`, one per changed copy:
  - `shadow: Arc<Shadow>`;
  - `staging: ID3D12Resource`;
  - `before: Option<ID3D12Resource>`, read from `card_sides()` now;
  - `size`;
  - `ranges`, moved out of the dirty list;
  - `copies`;
  - `masked` table entries;
  - `whole`, set when the copy is declared for the first time;
  - `own`: with `VICTORY_SEND_OWN`, the chunk buffer and offsets holding the bytes taken at prepare time.
- `SyncRec`:
  - the items;
  - transient `uploads`, as (buffer, chunk, offset) per part;
  - the masked-patch root, PSO and mask buffer;
  - the rehash `root`, `pso` and `differs`, cloned from `CardWork`, so `CARD_WORK` is not locked on the send thread;
  - `join`: the `rehash_runs()` decision, taken now;
  - `own` chunks, which the plan keeps until its submission has run.
- `CheckRange`:
  - the copy pointer;
  - the `buffer`;
  - the `span`;
  - the result slot `at`;
  - `compared`;
  - `sides = (before, size)`, captured now.
- `CheckRec`:
  - the ranges;
  - root, pso and differs;
  - `keep`: the relay snapshot root, pso, buffer, slots and base;
  - `inflight`: the in-flight fetch root, pso, table, fetched buffer, slots and the `landed` ticket count at plan time;
  - `flown`.
- `Pending { sync: Option<(SyncRec, Prelude)>, check: Option<(CheckRec, Prelude)> }`. `record()` records the sync list, then the compare. It returns `Err` with the same text the inline failure produced.

Its order rules, from the module doc:
> 1. The lists are the plan's own (taken from `CardWork` by this plan and given back by `Host::card_done` only once its fence completed), so no other recording or run of them is in the way.
> 2. The thread records a job's lists before it sends that job's lists … everything else that puts work on the host queue waits for the thread first (`wait_idle`), so it also waits for the recording.
> 3. A recording that fails sends nothing of that job, signals its fence and fails the run.
> 4. A submission the thread does not take (switch off, no thread, not sent ahead) records inline before its lists go to the queue.

Integration in El1xr's `host.rs:4811-4925`:
- `let defer = late && send_thread::on() && card_rec::on();`
- `card_before(runs, flown, defer)` returns `(plan, card_order, card_pending)`.
- The (unrecorded) sync list is inserted at `lists[0]`. This works because "a list is the same object before and after it is recorded".
- The compare is split off with `compare_apart`.
- `send_ahead(..., &mut card_pending, fence, note)` hands everything over.
- If the thread does not take the job: `record_here(&mut card_pending)`, then `wait_idle()`, then the inline send.

### 1.3 Issue #88 [V]

- https://github.com/kylepelham/El1xr/issues/88, "batch_flush costs 8-12.5 ms of CPU prepare per frame". The issue is in the backlog.
- Breakdown in the issue:
  - batch_flush 8.3-12.5 ms
  - run_other 6.8-10.3
  - ask_once 4.2-5.3
  - card_before 2.5-4.2
  - stale_flights 1.6-2.7
  - exec_submit 1.9-2.6 ms
  - CPU-limited at 23.5 fps with about 27 ms of prep.
- The issue lists the SEND_THREAD and CARD_RECORD_SEND commits but has no A/B figures for them, and no mention of device loss or Present.

### 1.4 Default state and figures [V]

- `third_party/victory/crates/victory-core/src/settings/table.rs`: both switches are `default: "0", apply: Apply::Live`. "Live" means read per submission, so they can be toggled mid-run.
- `tools/lancer_victory.ps1:319-320`, the launcher's tuned set:
  ```
  VICTORY_SEND_THREAD      = '1'  # batch 5J: lists sent and fences signalled on a thread of their own (exec_submit 1.56 -> 0.11 ms)
  VICTORY_CARD_RECORD_SEND = '1'  # batch 5J: card sync/compare lists recorded on the send thread (card_before 2.13 -> 0.57, prep -0.98, +0.8 fps)
  ```
- README: "Batch 5 kept these changes, now on by default in the launcher … `VICTORY_SEND_THREAD=1` and `VICTORY_CARD_RECORD_SEND=1`: … Sending time on the frame thread went from 1.56 to 0.11 ms."
  - Machine: RTX 5090, 9950X3D (16C/32T), Windows 11 build 26200, 4K.
  - Frame rate 21.6-22.4 fps over 110 s runs and 25.8-26.0 fps over 180/460 s runs.
  - Batch 5 is described as CPU-bound.
  - https://raw.githubusercontent.com/kylepelham/El1xr/HEAD/README.md
- No device-loss problem is reported for El1xr. Present waits in `pacing.rs:275` from the original commit on.

## 2. crbns/victory-tapin, Kemerd/VIctory-NVIDIA-RT, TheUnrealZaka

### 2.1 tapin `d86d0ebb`: "fox2 r8: Present waits for the send thread (startup crash fix)" [V]

- Commit page: https://github.com/crbns/victory-tapin/commit/d86d0ebb. 2 files, +9.
  - `host.rs`: `send_thread::wait_idle()` right before the `match paced { fsr_fg_present::present_paced(...) | swap_chain.Present(0, …) }`.
  - `host/fsr_fg_present.rs`: `super::send_thread::wait_idle();` before the FSR FG generated-picture `Present`.
- The cause, from the comment at `host.rs:12090-12097`:
  > The present list above (and the frame's own lists) may still be on the send thread; `Present` goes on the same queue directly, so it must wait for them or the card writes a back buffer the compositor already holds (device removed with DXGI_ERROR_ACCESS_DENIED on the 3070, 2026-11-27).
- README evidence (https://raw.githubusercontent.com/crbns/victory-tapin/HEAD/README.md):
  - "with the send thread, r7 lost the device in 5 of 5 starts (3-18 s); r8 to r26: 0 device removals in 46 runs";
  - "0 in the 46 logged runs of builds r8 to r26 … about 4.3 hours in the world".
- Defaults: the feature table lists "Present waits for the send thread … always on". `scripts/play-tapin.ps1:81` and `play-foxhound.ps1:119` set `VICTORY_SEND_THREAD = '1'`.
- tapin publishes no isolated fps or ms figure for the send thread. Its benchmarks are build-to-build at matched draws, with 11.7 fps (r8) to 14.7 fps (r24) on an RTX 3070.

### 2.2 tapin's other send-thread waits [V]

From `crates/victory-gpu/src/host.rs` at HEAD; `send_thread.rs` is identical to Kemerd's.

- `host.rs:5714`: inside `card_before`, before the sync list's `ExecuteCommandLists`, **while holding `QUEUE_ORDER`**. The comment says the send thread never takes `QUEUE_ORDER`, "so holding it here cannot deadlock".
- `host.rs:5745`: before the DMA refresh list's ECL (`crate::dma`, which is tapin's own).
- `host.rs:6088-6097`, the relay fetch on the host queue. This is an **ordering subtlety worth copying**:
  > the line's target is read first and the thread waited for after: every flight at or below it was handed over before, and is on the queue by then. Read the other way round, the fetch could claim to have run behind a flight it overtook (and a landing would skip what that writes).
  ```rust
  let ahead = match copy_queue { Some(_) => 0, None => { let target = line().target; send_thread::wait_idle(); target } };
  ```
- `host.rs:12097`: Present (the r8 fix).
- No later tapin commit changed `send_thread.rs` itself: the file at HEAD is byte-identical to Kemerd's.

### 2.3 Kemerd/VIctory-NVIDIA-RT `host/send_thread.rs` (origin) [V]

- File: https://raw.githubusercontent.com/Kemerd/VIctory-NVIDIA-RT/HEAD/crates/victory-gpu/src/host/send_thread.rs (320 lines).
- Its doc calls it "step 5a; the recording on the thread is not built".
- `Job { lists, cuts, fence, sent_as, signalled, timeline }`. `Job::run` makes the same calls the inline path made:
  - `ExecuteCommandLists` per cut;
  - `Signal(fence)`;
  - `awake::sent`;
  - `timeline::sent`;
  - `card_sent`.
- The inline path calls the same `Job::run`, so "the old behaviour is this code".
- `in_order` also checks that the card plan's `sent_as` never decreases.
- Its original rule 3 was **too weak**: "the other paths settle first, and a settle waits for the fences". Present does not settle, which is exactly what tapin's r8 fixed.
  - Kemerd's README now says "Since test 8 the present also waits for the send thread".
  - Kemerd's `host.rs` now has `wait_idle` at 4965 (card_before sync), 5316 and 10935 (Present).
- Default: `PLAY.cmd` defaults to `C_FAST=1` ("1. Fast … parallel submitting thread (recommended)"), which adds `--set VICTORY_SEND_THREAD=1`. No isolated figure is given; `docs/findings.md` has no send-thread entry.
- TheUnrealZaka/VIctoryUnified-DLSS (`aeeb2f72`, cited by El1xr's `THIRD_PARTY.md:96`) carries the same file at `crates/victory-gpu/src/host/send_thread.rs`. Its README text is Kemerd's.
- Search coverage:
  - A WebSearch for `"VICTORY_SEND_THREAD"` found nothing indexed.
  - Raw-path probes found no `send_thread` file in KyleS98/VIctory-Neo, Vaximous/Victory-Blueyes, ReZOnGithub/VIctory-lap, trustno1-coder/VIctory-NVIDIA, RipcuBAN/victory-fork, Proudnoob4/victory-perf or tiadiff/VIctory-NVIDIA-LowStutter. The paths tried were `host/send_thread.rs`, `host_send_thread.rs` and the El1xr `third_party` path. [V for those paths only]

## 3. Precise answers to the extraction questions

**Which queue paths wait, and how.** [V]
- Every `ExecuteCommandLists` / `Signal` / `Present` / `ResizeBuffers` / `UpdateTileMappings` on the host queue, and every GPU-side `Wait` on the host fence, is preceded by `wait_idle()`. There is one exception: the send thread itself (thread-local `SENDING`).
- `wait_idle` is a Mutex plus Condvar wait on a counter pair (`handed`, `done`). There is no GPU fence.
- A GPU-side `queue.Wait(host.fence, v)` is legal before `v` is queued only when it is on *another* queue. On the same queue, a Wait queued ahead of its Signal would hang forever, which is why El1xr's `lazy.rs:895` waits first.

**How reserved fence values are guaranteed to be signalled.** [V]
1. The value is reserved (`*submitted += 1`) under the submission lock, before hand-over. Bookkeeping is noted before the Signal: El1xr notes `submitted_fence` and the copies' write fences; Kemerd and tapin push the Flight into `line()` after `submit` returns, still under the lock.
2. The worker wraps `run` in `catch_unwind`. On a panic, `rescue()` signals if `signalled` is false. `signalled` is set right after the `Signal` call, so a panic *after* it does not signal twice; El1xr has a test for this.
3. A failed recording signals only (El1xr `steps`).
4. An out-of-order job is still run.
5. `done += 1` and `notify_all` come before `fail()`, so no `wait_idle` caller or fence waiter hangs while the failure is reported.
6. If the thread cannot be spawned, the job runs inline.

**What the send thread owns.** [V]
- Closed lists, by value. Each job owns its `Vec<Option<ID3D12CommandList>>`, cuts, compare list and fence value. With CARD_RECORD_SEND it also owns the `Pending` recordings and their Prelude lists, which are the plan's exclusive lists.
- It takes no host locks: not the submission lock, `QUEUE_ORDER`, `line()`, `CARD_WORK` or `LAZY_GPU`. The one exception is the card clock's state lock in `card_sent`, which is never held across a wait.
- `unsafe impl Send` is justified because D3D12 objects are free-threaded and nothing records into closed lists.

**How card-copy hash and compare lists are recorded there (El1xr only).** [V]
- Inputs are captured at plan time: buffers cloned, `before` read under the copy's lock now, ranges moved, `rehash_runs` decided, root/PSO/`differs` cloned, result slots assigned, in-flight ticket count read.
- The lists are recorded right before that job's `ExecuteCommandLists`.
- What the recording must not race with, and what prevents each race:

  | Must not race with | What prevents it |
  |---|---|
  | Another use of the same allocator and list | Pool discipline: lists are given back only by `card_done` after the fence completes |
  | The CPU side (staging) being rewritten by later refreshes | `VICTORY_SEND_OWN`: sends read chunks taken at prepare time |
  | A later `card_make_before` replacing `before` | `before` was captured at plan time |
  | `CARD_WORK` mutations | Clones; `CARD_WORK` is never locked on the send thread |
  | Readers of the compare's results (landing) | They wait for the fence, which is signalled after the recording and send |
  | Any other host-queue user | `wait_idle` |

## 4. Our tree: queue paths that would have to order behind a send thread

These are all of `ExecuteCommandLists`, `.Signal(`, `.Wait(`, `UpdateTileMappings`, `CopyTileMappings` and `Present` in `crates/victory-gpu/src` at `4d19562`. [V]

- `Host.queue` is the DIRECT queue made in `host.rs:1054`. The swap chain is created on it (`host.rs:9628`). `Host::queue()` (`host.rs:8921`) exposes it to `tiles.rs`.
- There is **no GPU-side `Wait`** and **no `CopyTileMappings`** in the tree. Title fences are emulated on the CPU through landing.

**Need `wait_idle()` (host queue):**

| # | Where | Thread / locks held | Call |
|---|---|---|---|
| 1 | `host.rs:4664`, `card_before`, sync list | submitting; submission lock + **`QUEUE_ORDER`** (taken at 4540) | `self.queue.ExecuteCommandLists(sync)`. This is a separate ECL ahead of the submission's lists. |
| 2 | `host.rs:5031-5036`, `relay_card_back` fetch on the host queue (default; `VICTORY_RELAY_COPY` is off) | relay worker; **`QUEUE_ORDER`** | ECL + `card_sent` + `Signal(f.fence)`. **Keep `ahead = line().target` (read at 5004) before the wait**, as tapin does. |
| 3 | `host.rs:5326-5329`, waited card fetch (`card_back`, non-relay) | submission lock | ECL + `card_sent` + `Signal(self.fence, *submitted+1)`. Fence values must stay monotonic on the queue. |
| 4 | `host.rs:6057-6064`, non-late `submit` group loop | submission lock | ECL(group) + compare ECL + `card_sent` + `Signal(self.fence)` |
| 5 | `host.rs:9472`, `ResizeBuffers` after `settle_now` | presenter lock | `ResizeBuffers`. settle_now already implies the fences completed, but `card_sent`'s Signal can still be in flight; El1xr waits here too. |
| 6 | `host.rs:9587`, `Present` | presenter lock | **The tapin crash.** `execute_own(copy)` at 9564 sends the present copy ahead, so it would sit on the send thread. |
| 7 | `tiles.rs:557` `give_locked` → `queue.UpdateTileMappings`, called from `defer_host` steps (`texture.rs:1007`, `texture.rs:1167` → `resource.rs:2805/2818` → `Tiled::uploaded` / `card_wrote` with `host.queue()`) | submitting thread (deferred steps); `Tiled.given` lock | Mappings must not overtake earlier submissions' lists. A tile freed by `Drop for Tiled` (`tiles.rs:630`) and given to another texture must be mapped after the old owner's lists. Wait only when a mapping will really be made (El1xr: `if !batches.is_empty()`). |
| 8 | `host/upcheck.rs:502`, `run()` (diagnostic up-copy check) | any | ECL + `Signal(own fence)` |

**Do not need it** (own queues, CPU waits on completion, or tests): [V]
- `host.rs:334`: `mapped()` Aside COPY queue.
- `host.rs:5020`: relay fetch on the copy queue (`VICTORY_RELAY_COPY=1`). It fetches only landed flights, and its `behind` value is completion-based.
- `descriptor/host.rs:409`: own COPY queue.
- `texture/ahead.rs:250`: own COPY queue.
- `inplace.rs:690`: probe rig.
- `indirect.rs`: 856, 1751, 1909, 2042, 3791, 3899 are own queues, rigs and bench.
- `host/awake.rs:211/258`: own queue.
- Test only: `host/stamps.rs:173`, `tiles.rs:924`.
- Not the host queue: `replay/*`.
- Fence waiters by completion that stay correct with a reserved-but-not-yet-queued value [V]:
  - `settle` (`host.rs:5555`, `SetEventOnCompletion(*submitted)`);
  - `relay_worker` (`host.rs:3697-3710`, `GetCompletedValue` + `landable`);
  - `card_clock_watch` (`host.rs:793`).

## 5. Proposed design for our tree

### 5.1 Step A: `VICTORY_SEND_THREAD` (the tail only; Kemerd/tapin shape with El1xr's generic `Sender`)

New file `crates/victory-gpu/src/host/send_thread.rs`. Port El1xr's `Sender<W>` and `Work` trait with its tests, because the generic `Fake` job makes the state machine unit-testable.

```rust
pub(super) struct Job {
    lists: Vec<Option<ID3D12CommandList>>, // the submission's lists, compare last
    cuts: Vec<usize>,                       // where another ECL starts (parts), and where the compare starts
    compare_at: Option<usize>,
    fence: u64,                             // reserved under the submission lock
    sent_as: u64,                           // CardPlan::sent_as, order check only
    signalled: bool,
    #[cfg(feature = "diagnostics")] timeline: (u64 /*sending*/, Option<usize> /*stamp*/),
}
impl Job {
    /// Exactly the calls host.rs:5991-6005 make today, in the same order.
    fn run(&mut self, host: &Host) -> windows::core::Result<()> {
        let (lists, compare) = self.lists.split_at(self.compare_at.unwrap_or(self.lists.len()));
        let r = unsafe {
            let mut from = 0;
            for to in self.cuts.iter().copied().chain([lists.len()]) { host.queue.ExecuteCommandLists(&lists[from..to]); from = to; }
            if !compare.is_empty() { host.queue.ExecuteCommandLists(compare); }
            host.queue.Signal(&host.fence, self.fence)
        };
        self.signalled = true;
        awake::sent(&host.device);
        #[cfg(feature = "diagnostics")] crate::timeline::sent(self.timeline.0, self.fence, self.timeline.1);
        host.card_sent();
        r
    }
    fn rescue(&mut self, host: &Host) { if !self.signalled { let _ = unsafe { host.queue.Signal(&host.fence, self.fence) }; } }
}
```

In `Host::submit`'s `late` branch (`host.rs:5976-6012`), replace the inline block with:

```rust
*submitted += 1;                          // reserved, as now
let job = send_thread::Job::new(lists.to_vec(), cuts, compare_at, *submitted, card.as_ref().map_or(0, |c| c.sent_as));
let signalled = if send_thread::on() {
    match send_thread::hand_over(job) { Ok(()) => Ok(()), Err(mut job) => job.run(self) }
} else { let mut job = job; job.run(self) };     // off: the very same code inline
// the flight goes into line() from send_late/execute_own as now, still under the submission lock
```

Then add `send_thread::wait_idle()` at the 8 places in section 4.

To make missing a place hard:
- Give `Host::queue()` a doc warning and add a `cargo xtask policy` check (or a unit test that greps the crate). The check fails if `queue.ExecuteCommandLists`, `.Signal(&self.fence`, `.Present(`, `ResizeBuffers` or `UpdateTileMappings` on the host queue has no `wait_idle` within the preceding ~10 lines, with an allow-list for the own-queue files in section 4.
- Alternatively, route every host-queue call through `fn queue_behind_sends(&self) -> &ID3D12CommandQueue { send_thread::wait_idle(); &self.queue }` and make `queue` private to that function.

Rules to keep:
- The send thread takes only its own state mutex and, inside `card_sent`, the card clock's state lock.
- It must never take the submission lock, `QUEUE_ORDER`, `line()`, `CARD_WORK`, any copy's `card.before` lock or `Tiled.given`. Callers of `wait_idle` hold several of these: #1 and #2 hold `QUEUE_ORDER`, #3 and #4 hold the submission lock, #7 holds `Tiled.given`.
- On our 8-core Ryzen 7 7700, with about 8.5 cores of thread time already used, start the thread with `crate::cores::keep_on_fast_cores("victory-send")` and above-normal priority. Otherwise `wait_idle` will measure scheduler latency. [I]
- The switch: our `toggled!` macro (`switch.rs`) is on-unless-0 and supports `VICTORY_AB`. Add an opt-in variant, or ship it on in `scripts/play-nvidia.ps1`, so that `VICTORY_AB=23,VICTORY_SEND_THREAD` can A/B it inside one run.
  - Live toggling is safe only because `wait_idle` is always called, and it returns at once with nothing handed over.
  - Read `on()` once per submission.
- Restrict the thread to `late` submissions, as all three forks do. The non-late path waits for the card anyway.

**What Step A removes** [I]:
- The 1.9-2.2 ms a frame of ECL + compare ECL + Signal + `card_sent` on the submitting thread, down to about 0.1-0.2 ms of hand-over (El1xr: 1.56 → 0.11 ms).
- The sync list's ECL in `card_before` (#1) stays on the submitting thread in Step A, as in tapin. It also adds a `wait_idle` there, which is usually free because the previous job is about 30 µs (2 ms / 64 flushes).

### 5.2 Step B: `VICTORY_CARD_RECORD_SEND` (record the sync and compare lists on the send thread)

Design for our `card_before` (`host.rs:4527-4790`). It splits the function into *plan* (stays on the submitting thread) and *record* (a pure function of captured data, used both inline and on the thread, so the bytes are identical when the switch is off).

**Stays on the submitting thread**, because each step mutates shared state in queue order or freezes bytes:
- `QUEUE_ORDER` and `sent_as`;
- `card_dirty(sent_as)`: about 3 ms;
- `card_make_before`;
- `send::take` (frozen bytes): 0.8-1.4 ms;
- `plan.ranges` with `work.taken` slot assignment;
- `work.out += 1`.

**Moves into `Pending`**:

```rust
struct SyncItem { shadow: Arc<Shadow>, staging: ID3D12Resource, before: Option<ID3D12Resource>,
                  hash_size: u64, ranges: Vec<(usize,usize)>, whole: bool }
struct SyncRec  { items: Vec<SyncItem>, own: Option<send::OwnRec>, root, pso, differs: ID3D12Resource, joins: bool }
struct CheckRec { ranges: Vec<(ID3D12Resource /*buffer*/, ID3D12Resource /*before*/, u64 /*hash size*/,
                               CardSpan, u32 /*at*/, u32 /*mode: flown&&!picked ? 2 : 1*/)>, root, pso, differs }
struct Pending  { sync: Option<(SyncRec, Prelude)>, check: Option<(CheckRec, Prelude)> }
```

Rules for building `Pending`:
1. Capture `before` from `card_sides()` at plan time. The send thread must not take a copy's `card.before` mutex (`shadow.rs:4441`).
2. Split `send::Own` (`host/send.rs:217`) into the record data (`copies`, which goes to the job) and `Memory`, which stays in `CardPlan.sends` until `card_done`.
   - Today `own.map(Own::memory)` consumes it after the recording.
   - If the memory travelled with the job and was dropped at job end, the chunk would be freed while the card still reads it.
   - El1xr keeps the chunks in the plan for the same reason.
3. Precompute the `pass(host)` root and PSO for the pairs dispatch.
4. Fall back to inline recording when `upcheck::on()`: `upcheck::record` and `looks.hold()` read live state.
5. Fall back to inline recording when `!send::own()` (`VICTORY_SEND_OWN=0`). The sync copies then read the live CPU side, and a later send would widen the window in which the next submission's refreshes overwrite it. [I]

Hand-over: our sync list is its *own* ECL ahead of the title lists, under `QUEUE_ORDER`. There are two ways to keep that queue order.

- **B1 (El1xr's choice):**
  - put the unrecorded sync list in the job as the first cut;
  - keep the `QUEUE_ORDER` guard from `card_before` until after `hand_over`, then drop it;
  - the relay fetch (#2) takes `QUEUE_ORDER`, then `wait_idle`, so it sees the sync on the queue.
  - Cost: `QUEUE_ORDER` is then held across `drop(heaps_synced)` (waiting for the heaps' records) and `make_waiting`, which can delay the relay thread's fetch.
- **B2 (smaller change for us, recommended):**
  - in `card_before`, still under `QUEUE_ORDER`, hand a *sync job* to the send thread: record the sync, then ECL it, with no fence;
  - release `QUEUE_ORDER` exactly where we do now;
  - the compare's recording rides in the submission's main job and is recorded first there.
  - The single FIFO thread keeps the queue order identical to today: sync ECL, then the title lists' ECLs, then the compare ECL, then the Signal.
  - A sync job's failure has no fence of its own. It is booked done, then `fail()`s; the main job still signals its reserved value.
- The compare list object is the same before and after recording, so `compare_at` placement (`host.rs:5944-5949`) is unchanged.

Things the recording must not race with, and why each is safe:

| Hazard | Why it is safe |
|---|---|
| Prelude lists and allocators | Exclusive to the plan: popped from `work.sync`/`work.check`, returned by `card_done` (`host.rs:4798`) only after the fence completes, which is after the recording. |
| `CARD_WORK` | Not locked on the thread: root, PSO and `differs` are cloned. |
| A copy's `before` twin replaced by a later plan | Captured clone. |
| Result slots | Assigned on the submitting thread; read by the relay or `card_back` only after the fence. |
| `CARD_PASSES` / `CARD_STATS` | Atomics. |
| The sends' bytes | Frozen chunks; `Memory` kept in the plan. |
| Other host-queue users | The 8 `wait_idle` points. They now also wait for recordings, so put the stats line on them, as El1xr does: "{ms} waited for it in {n} waits". |

**What Step B removes** [I]:
- Our own timeline breakdown (`CHANGES.md:539`, 2026-11-28, `VICTORY_TIMELINE`, five world frames) of the submitting thread's about 10 ms of "copies in the card's memory":
  - `card_dirty` about 3 ms;
  - **recording the sync and compare lists about 3 ms**;
  - taking the sends 0.8-1.4 ms;
  - `ExecuteCommandLists` 2.7 ms a frame alongside.
- Step B can take the about 3 ms of recording off. With B2 it can also take the sync's share of the 2.7 ms ECL.
- El1xr's same cut: card_before 2.13 → 0.57 ms (−1.56), but prep only −0.98 ms and +0.8 fps. Some of the saving came back as waits.

### 5.3 Expected total and how to measure

| Change | Submitting-thread ms removed (estimate) | Basis |
|---|---|---|
| A: send tail on a thread | 1.8-2.0 of 1.9-2.2 | El1xr exec_submit 1.56 → 0.11 (RTX 5090/9950X3D/Win11/4K) [V figure, I transfer] |
| B: sync and compare recording on the thread | 2-3 of the about 3 ms recording (+ the sync ECL with B2) | our timeline `CHANGES.md:539` [V]; El1xr card_before −1.56, prep −0.98 [V] |
| **A+B** | **about 4-5 ms of 42.6-43.9 ms** | [I] |

- Frame time will improve by less, because the remaining stages are serial. On our measured critical path (card idle 11.5 ms waiting on us), the estimate is 49 → about 45-46 ms, or 20.3 → about 22 fps. [I]
- Measure it per AGENTS.md:
  - `scripts/autotest.ps1` at the baseline (Series S 1080p, `-NoSmoothMotion`, warm cache);
  - `VICTORY_AB=23,VICTORY_SEND_THREAD,VICTORY_CARD_RECORD_SEND`, compared against draws a frame;
  - read the preparing breakdown's sending and card rows, the new "waited for it … in n waits" line, and the card-clock idle line;
  - accept only with 0 out-of-order jobs, 0 device removals, and identical captured PNGs;
  - run at least 10 cold starts with `VICTORY_SEND_THREAD=1`, because tapin's Present bug lost the device within 3-18 s in 5 of 5 starts.

## 6. Verified versus inferred

- **[V]**:
  - all El1xr, tapin, Kemerd and TheUnrealZaka code quotes and line numbers above;
  - the El1xr launcher defaults and figures;
  - the tapin README stability figures;
  - our tree's queue call inventory and locks (`host.rs`, `tiles.rs`, `texture.rs`, `resource.rs`, `host/send.rs`, `host/upcheck.rs`, `shadow.rs` at `4d19562`);
  - our panic strategy: `[profile.release]` sets no `panic=abort`, so `catch_unwind` works, and `fail()` reports or aborts (`host.rs:897-920`).
- **[I]**:
  - the ms transfer to our hardware and the fps estimate;
  - the B2 variant, which no fork has built;
  - the claim that tile mappings must wait. This is reasoned from `Drop for Tiled` returning tiles to a pool that another texture may be mapped onto, and El1xr does the same;
  - the need for `SEND_OWN` with Step B;
  - the thread-priority advice.
- **Not found**: any fork with an fps figure for the send thread *alone* except El1xr's launcher comment (exec_submit ms only; the +0.8 fps belongs to CARD_RECORD_SEND). The El1xr commit messages and issue #88 carry no figures.

## Memory notes for the main session

Nothing was read from or found in the user's memory. The memory index was empty.
