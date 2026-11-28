# 11. Fork-join helpers for the submitting thread (questions 1 and 5, concurrency side)

Scope: why the submitting thread loses time inside "refreshes 13.9 ms" to its helper pool
(`crates/victory-gpu/src/shadow.rs` `wide` / `wide_each` / `wide_threads` / `workers` / `spin`,
`crates/victory-gpu/src/cores.rs`), what other forks changed there, what the literature says about
fork-join every ~0.2-0.7 ms on Windows, and a concrete replacement with a way to measure it.

Legend: **[V]** verified by reading code or a page; **[I]** inferred or estimated by me;
**[U]** stated from background knowledge, source not reachable from this session.

Network note: WebFetch could reach github.com, and curl could reach raw.githubusercontent.com. It could
not resolve `learn.microsoft.com`, `uops.info` or `jkunstwald.github.io`, so Microsoft documentation
and the microbenchmark pages were read only through search-result summaries. If exact Microsoft
wording is needed, those hosts have to be allowed in the session's network settings.

---

## 0. Summary, ranked by expected submitting-thread ms

| # | Change | Where it was measured | Expected ms off "refreshes 13.9" (this PC) | Picture |
|---|---|---|---|---|
| 1 | Run the helpers at least level with the title's job threads. On this title, `VICTORY_HELPER_PRIORITY=1` is **not enough**: use `=2`, and add a `3` = time-critical while running items. | Upstream trustno1-coder 80c70b7: refreshes **23.1 -> 17.6 ms/frame**, card idle behind the submitting thread 24.7 -> 13.2 ms, 8.6 -> 9.6 fps (i5-12400F, 540p) | **1.5-3.5 [I]** | unchanged (only scheduling) |
| 2 | Cut long refreshes and long takes into small pieces any thread takes. Blueyes `VICTORY_REFRESH_PIECES` (host.rs: 1 MiB pieces in the front-refresh pass) and `VICTORY_WIDE_PIECES` 105305a (`take_all`/`copy_changed`: from 128 KiB, in 64 KiB pieces; ours: from 1 MiB, in 256 KiB) | Blueyes run fm14: the submitting thread waited **7.6 ms/frame** for 6 helpers. Only about a tenth of that was wake-ups and tails; the rest was the longest refresh of a group (median 37 us, **p90 527 us**). | **1-3 [I]** | unchanged (same bytes, page-aligned pieces) |
| 3 | Replace the `Mutex<VecDeque>` + per-call `Mutex/Condvar` join with one atomic-range pass. The caller takes part and never sleeps on work nobody has started. The tail waits on an atomic. A top-level caller helps nested passes. Chunks are guided, longest first. Helpers are woken at the start of a flush, not after the queue is filled. | Upstream `wide_tests::pass_overhead`: a pass costs **18 us** beyond its work with the helpers asleep (idle PC) and **28 us** with 40 busy threads on 32. Kept awake it costs 3 us, but **119 us** oversubscribed. | **0.7-1.5 [I]** (64 passes x 12-25 us) | unchanged |
| 4 | Add counters for helper waiting (section 6), so that 1-3 are judged from the split, not from fps alone | n/a | 0 (diagnostic) | n/a |
| 5 | Keep helpers off the submitting thread's SMT sibling, and give 2 of them logical processors 14-15 (core 7, which the title leaves to the system) | not measured anywhere | 0-1 [I] | unchanged |

Realistic total if the refresh work is not limited by memory bandwidth: **about 3-6 ms of the 13.9 ms [I]**.
This does not double-count: #1 attacks preempted stragglers, #2 long items, and #3 the fixed per-pass cost.
One caveat could cap it. If the refresh copies write into write-combined, card-visible memory, naixue2233 found
the 4.1 GB/s ceiling does not scale with threads (BRIEF). Section 6 shows how to check this.

---

## 1. What our pool does today (verified by reading code)

`crates/victory-gpu/src/shadow.rs` (~1622-1790) **[V]**:

- `wide_threads()` = `available_parallelism()/4` clamped to 2..6. On the Ryzen 7 7700 (16 logical
  processors) that is **4 helpers**, plus the caller. Blueyes' "6 helpers" is its Ryzen 9 7900X
  (24 / 4 = 6, from Blueyes README).
- The jobs are `Box<dyn FnOnce>` in a global `Mutex<VecDeque<Job>>` with one `Condvar more`, plus an
  `AtomicUsize there` for the optional spin.
- `wide(jobs)`:
  1. allocates an `Arc<(Mutex<usize>, Condvar)>` "left", wraps each job in a second box that locks `left`,
     decrements it and `notify_all`s at zero;
  2. locks the queue and pushes;
  3. calls `notify_one` × min(jobs-1, helpers). This came from upstream 8c1fa5d "wake only as many as there
     are jobs";
  4. pops from the **global** queue until it is empty. That can include other calls' jobs, nested ones too;
  5. `spin(|| left.try_lock().is_ok_and(|n| *n == 0))` runs only if `VICTORY_WIDE_SPIN` > 0 (default 0);
  6. **sleeps on `left`'s Condvar** until every job a helper popped has finished.
- `wide_each(n, work)` turns `n` items into `helpers+1` boxed "loop" jobs over a shared
  `AtomicUsize next`, claiming **one item per `fetch_add`**, so load balancing is dynamic.
- Helpers: `spin` (off by default), then `Condvar::wait`. They have no affinity. Their priority stays
  normal unless `VICTORY_HELPER_PRIORITY` is set (`cores::raise_helper`, ours cf018a3, **off by default**).
  `keep_helper_on_fast_cores` does nothing on a 7700, because every core has the same efficiency class.
- Nested passes are real: `Self::update` -> `Shadow::take_all` (shadow.rs ~4129: runs of 1 MiB or more,
  in 256 KiB parts) calls `wide_each` **from inside a `wide_each` item**, often on a helper.

Callers on the submitting thread, `crates/victory-gpu/src/host.rs` **[V]**: the front refresh
(~8404, textures `due` first, then spans), `refresh_ahead` (~8462), `fill` (~8494), `refresh_textures`
(~8517) and `flush_all` (~8585). That makes about 64 flushes a frame (BRIEF), each with up to thousands of
items, most of them a `nothing_new` check (5,026 of 5,900 a frame copy nothing).

### 1.1 What the CPU priorities really are here (verified; this matters for #1)

- `crates/victory-hle/src/runtime.rs` `ahead_of_other_programs()` puts the **process in
  ABOVE_NORMAL_PRIORITY_CLASS** (base 10) **[V]**.
- In that class (Windows' table **[U]**): THREAD_PRIORITY_NORMAL = 10, ABOVE_NORMAL = 11, HIGHEST = 12,
  TIME_CRITICAL = 15.
- CHANGES.md "Found" on this PC (Ryzen 7 7700) **[V]**: the title runs "eight job threads at 'highest' on
  processors 0-7, five on 8-12, its main thread at time-critical on 8-12, another time-critical thread
  alone on 13 ... 14 and 15 are left to the system".
  `crates/victory-hle/src/modules/kernel.rs` `title_priority` passes "highest" through unchanged **[V]**.
- So the **13 title job threads run at 12**. Our helpers run at **10**, and at **11** with
  `VICTORY_HELPER_PRIORITY=1`. Both are below the job threads.
- The submitting thread is a title time-critical thread at **15** (cores.rs doc comment **[V]**).
- The title keeps about 8.5 cores busy (BRIEF: 420 ms thread time per 49 ms frame). A helper at 10 or 11
  that is preempted in the middle of an item stays off the processor until a priority-12 thread blocks.
  The caller then sleeps in step 6 for that whole time. This is the "6 helpers idle half the time"
  pattern Blueyes describes, plus preemption on top of it.
- Upstream's `VICTORY_HELPER_PRIORITY` (on by default since 80c70b7) also only raises helpers to
  ABOVE_NORMAL. Its doc says "ahead of the title's threads", which held on its i5-12400F run. **Here it
  would not put them ahead [I].** Level 2 (12) ties them with the job threads, which then share the
  processor round-robin. Only TIME_CRITICAL (15) puts helpers ahead of them.

### 1.2 Fixed costs per pass in our `wide` (from reading code; sizes are estimates)

| Step | On the submitting thread | Estimate |
|---|---|---|
| allocations: 2 `Arc`s + 2×(helpers+1) boxes + `Vec` | yes | ~0.5-1 us [I] |
| `notify_one` × 4: std's futex Condvar **always** calls `WakeByAddressSingle` (it does not count waiters, see `library/std/src/sys/sync/condvar/futex.rs` **[V]**); with a sleeping helper that is a kernel transition each | yes | ~1-3 us each, 4-12 us a pass [I] |
| helper wake latency (ready -> running) | caller keeps working meanwhile, but a short flush ends before any helper arrives | 5-50+ us (the code's own comment says "woken in 50 us and more" [V]); informal Windows measurements: about 20k cycles (Ryzen 9 7950X, semaphore) to about 90k cycles median (i7-8750H, event) [V, search summary] |
| join: the last helper's `notify_all` -> the caller's `WaitOnAddress` returns | yes, idle | 5-20 us if a processor is free, much more if it is not [I] |
| **straggler**: a helper in the middle of a long item, or preempted at priority 10 | yes, idle | 37 us median, 527 us p90 (Blueyes fm14) [V]; preemption: unbounded until a priority-12 thread blocks [I] |

Upstream measured the sum of the fixed part directly. In `wide_tests::pass_overhead`
(trustno1-coder/VIctory-NVIDIA HEAD `crates/victory-gpu/src/shadow.rs`) **[V]**, a pass costs **18 us** beyond
its work on an idle PC with the helpers asleep, and **28 us** with 40 threads busy on 32. Over 64 passes that is
**1.2-1.8 ms a frame** of pure fork/join on the submitting thread, before stragglers.

### 1.3 Two small defects found while reading (verified code, effect inferred)

- **The `VICTORY_WIDE_SPIN` join spins on `left.0.try_lock()`.** That is the same mutex every finishing
  job must lock to decrement. A helper that meets it held enters std's contended path: 100 `spin_loop`s,
  then `WaitOnAddress` (`library/std/src/sys/sync/mutex/futex.rs` `spin()` = 100 iterations **[V]**). The
  caller's unlock then has to wake it with a syscall. So spinning the caller can **delay** the last
  helper's decrement. That may be why CHANGES.md found "helpers' spin: no effect" **[I]**. Fix: an
  `AtomicUsize` count, not a mutex.
- **A waiting caller pops any job**, including other calls' and nested calls' jobs. Blueyes hit a
  `RefCell already borrowed` panic from this: a texture refresh ran inside another one's `with_read`
  (run `ow20-move`). They fixed it by tagging jobs by call, caada68, **[V]**. Our texture refresh does not
  call `wide_*` today (`grep` of texture.rs **[V]**), so I see no live panic. But `take_all` nests, and the
  comment in shadow.rs ~3790 already avoids `wide` for exactly this reason ("the thread that waits there
  takes whatever work comes"). It is a latent hazard **[I]**.

---

## 2. Windows wake and spin facts that bear on fork-join every ~0.2-0.7 ms

- **Rust std locks on Windows are futex-style over `WaitOnAddress`.** `library/std/src/sys/sync/mutex/mod.rs`
  selects `futex` for `all(target_os = "windows", not(target_vendor = "win7"))` **[V]**. PR
  rust-lang/rust#121956 "Windows: Implement condvar, mutex and rwlock using futex" **[V, PR title]**
  (https://github.com/rust-lang/rust/pull/121956). Our own timeline docs say "every contended lock,
  condition and park of the standard library is a `WaitOnAddress`" (`crates/victory-gpu/src/timeline.rs`
  header **[V]**). SRWLock and CONDITION_VARIABLE are no longer what std uses.
- **Mutex:** an uncontended lock is one CAS. When contended it spins 100× `spin_loop`, then
  `WaitOnAddress`. Unlock wakes a waiter only if the state was "contended" **[V]**.
  **Condvar:** `notify_*` = `fetch_add` + `WakeByAddress*` **unconditionally** **[V]**.
- **WaitOnAddress / WakeByAddress:** these do most of their work in user mode and enter the kernel only
  to block or to wake a blocked thread (Raymond Chen, Old New Thing 2016-08-23,
  https://devblogs.microsoft.com/oldnewthing/20160823-00/?p=94145, **[V, search summary]**). One informal
  Usenet benchmark gives about 249 ns per round trip versus about 10.3 us for `WaitForSingleObject`
  (https://groups.google.com/g/comp.programming.threads/c/KeQ5PgXAJc4) **[V, search summary; hardware unstated]**.
  The round trip that matters here, sleep -> woken -> running on a busy machine, is dominated by
  scheduling, not by the API.
- **Event or semaphore wake on Windows:** about 20,000 cycles per switch on a Ryzen 9 7950X / Windows 11
  (about 4-5 us) (https://groups.google.com/g/comp.lang.c++/c/85zGcuuTS80). About 90k cycles median
  (about 22 us) for SetEvent on an i7-8750H (jkunstwald "thread wakeup benchmark", 2020; page not
  reachable, figure from search summary) **[V, search summaries]**.
  Signalling makes a thread ready, not running. Which thread runs and when is up to the scheduler
  (Old New Thing 2017-04-07, https://devblogs.microsoft.com/oldnewthing/20170407-00/?p=95925).
- **Priority boost:** only threads with base priority 0-15 get dynamic boosts. A boost decays by one per
  quantum, and `SetThreadPriorityBoost` can disable it (Microsoft "Priority Boosts",
  https://learn.microsoft.com/en-us/windows/win32/procthread/priority-boosts, **[V, search summary]**).
  Helpers at 10-12 are boost-eligible. The title's job threads at 12 are too.
- **Timer resolution** (timeBeginPeriod or the MMCSS "Clock Rate") changes only **timed** waits and
  `Sleep`. Explicit wakes (WakeByAddress, SetEvent) do not depend on it **[U]**. So never build the join on
  a timeout (for example `WaitOnAddress(..., 1 ms)` as a safety net). At the default 15.6 ms tick that
  becomes a 15.6 ms stall.
- **C-states and core parking on Ryzen:** wake from a deep core idle state (CC6) is a known source of
  latency on Zen 3 (FreeBSD list, https://lists.freebsd.org/archives/cu/2021-December/001294.html,
  **[V, search summary]**). No Zen 4 exit latency in microseconds was found. With the title holding about
  8.5 of 16 logical processors busy, most wakes here land on an awake core. Idle-state exit matters for a
  helper woken onto core 7 (LPs 14-15) after a quiet spell **[I]**. Stock Windows 10 Balanced sends
  performance requests only every 15 ms, and core parking on Ryzen has been "overly aggressive"
  (TechPowerUp's review of the 1usmus plan, https://techpowerup.com/review/1usmus-custom-power-plan-for-ryzen-3000-zen-2-processors;
  GamersNexus, https://www.gamersnexus.net/news-pc/2870-ryzen-power-plan-update-min-frequency-90-pct)
  **[V, search summary, Zen 2 era]**. Check this during the run:
  `powercfg /getactivescheme`, and the `Parked` flag of `SYSTEM_CPU_SET_INFORMATION` (cores.rs already
  reads these records; logging the flag costs nothing).
- **PAUSE cost:** about 140 cycles on Skylake-class Intel, up from about 10 before
  (Intel, https://www.intel.cn/content/www/cn/zh/developer/articles/technical/a-common-construct-to-avoid-the-contention-of-threads-architecture-agnostic-spin-wait-loops.html)
  **[V, search summary]**. Agner Fog's tables (https://www.agner.org/optimize/instruction_tables.pdf) have
  PAUSE rows of about 65 clocks, but the summary did not say which microarchitecture **[V, partly]**. My
  background knowledge is Zen 2 and later at about 65 clocks and Zen 1 at a few **[U]**. Practical rule:
  bound spins by time (`Instant`/rdtsc), never by a PAUSE count, as Intel's article and enkiTS do.
  Our `spin()` already checks `Instant` every 16 `spin_loop`s, about 1,000 cycles or 0.2 us on Zen 4. Fine.

### 2.1 How hybrid spin-then-park designs bound the spin (verified from source)

| Library | Spin before parking | Source |
|---|---|---|
| Rust std Mutex | 100× `spin_loop`, then `WaitOnAddress` | rust-lang/rust `library/std/src/sys/sync/mutex/futex.rs` |
| parking_lot `SpinWait` | 3 rounds of 1, 2, 4 `cpu_relax`, then `thread_yield` up to counter 10, then park | Amanieu/parking_lot `core/src/spinwait.rs` |
| crossbeam `Backoff` | `SPIN_LIMIT = 6` (up to 2^6 pause), `YIELD_LIMIT = 10`, then `is_completed()` says park | crossbeam-rs/crossbeam `crossbeam-utils/src/backoff.rs` |
| WebKit `WTF::Lock` | `SpinBackoff::shouldParkAfterSpinOnce()`. The header argues that time-to-park, "niceness" (yield) and poll rate trade a semi-contended lock against a heavily contended one: "omitting thread_switch entirely can more than double the runtime" | WebKit `Source/WTF/wtf/SpinBackoff.h`, `LockAlgorithmInlines.h` |
| rayon workers | `ROUNDS_UNTIL_SLEEPY = 32` rounds of `yield_now`, then sleepy, then sleep | rayon-rs/rayon `rayon-core/src/sleep/mod.rs` |
| enkiTS | `gc_SpinCount = 10`, each `SpinWait(spinCount * 100)` **TSC ticks** with `_mm_pause`: 5,500 ticks in all, **about 1.5 us**, then `WaitForNewTasks` | dougbinks/enkiTS `src/TaskScheduler.cpp` |

All of these spin for microseconds, not tens of microseconds, because a spinning thread takes a
processor from someone else. Upstream's own measurement shows the same: helpers kept awake 2,000 us cut
the pass overhead 18 -> 3 us on an idle PC but raised it 28 -> **119 us** with more threads than cores
(`VICTORY_PASSES_HOT`, trustno1-coder HEAD shadow.rs doc and `wide_tests::pass_overhead` **[V]**). On this
PC the title keeps about 8.5 cores busy. Hot spinning helpers are only safe at a **low** priority, where
they give way, while the items themselves must run at a **high** one. Section 5 splits the two.

---

## 3. Fork-join designs for small, irregular items

- **rayon** (work stealing, Chase-Lev deques via crossbeam-deque). One `join` costs about **15 ns**, and the
  smallest piece of work should be about 1 us to keep overhead under 1%. That is Spice's benchmark against
  rayon (https://github.com/judofyr/spice/blob/main/bench) **[V, search summary]**.
  It does not fit our caller, though. The submitting thread is not a rayon worker, and a call from outside
  the pool goes through `Registry::in_worker_cold`, which injects the job and **blocks on a thread-local
  `LockLatch`** (rayon-core `registry.rs` **[V]**). The caller does not take part, and it still pays a
  wake and a sleep. `in_place_scope` runs the scope body on the caller, but the caller still blocks for
  the spawned jobs without stealing **[U]**. So rayon would replace the queue but not the waits that
  cost us.
- **enkiTS**: an `ITaskSet` over a range is split into `threads × (threads − 1)` partitions, and initially
  into at most `gc_MaxNumInitialPartitions = 8` (`TaskScheduler.cpp` ~379-392 **[V]**). Partitions are
  split again when stolen (`SplitTask`). `WaitforTask` **runs other tasks while it waits** and spins
  about 1.5 us before sleeping (~985-1015 **[V]**). This is the model to copy: the caller takes part,
  helps while waiting, and spins only briefly.
- **Naughty Dog fibers** (Christian Gyrling, GDC 2015, "Parallelizing the Naughty Dog Engine Using Fibers",
  https://gdcvault.com/play/1022187/Parallelizing-the-Naughty-Dog-Engin). Worker threads are locked one to
  a core, jobs sync on atomic counters, there are 3 priority queues, and there is no stealing (slides as
  summarised from a Scribd copy **[V, secondary]**). A job that waits on a counter is swapped out for
  other work instead of blocking the thread. The lesson for us is the same: **a waiter never idles while
  runnable work exists**.
- **Unreal TaskGraph / ParallelFor**: the calling thread works on the ParallelFor itself, and the waiting
  thread can run tasks while it waits **[U, no source fetched]**.
- **Granularity heuristics**:
  - Guided self-scheduling (Polychronopoulos and Kuck, 1987; OpenMP `schedule(guided)`) takes
    `remaining / (k × threads)` per claim. Chunks start big and shrink to 1. That cuts the claims on a
    shared index from n to about k·p·ln(n/p) while keeping the tail short **[U]**.
  - Longest-processing-time-first (LPT) puts the long items first so that the tail holds short ones.
    host.rs already orders textures first ("they are the longer pieces" **[V]**).
  - Neither helps when one item is much longer than the rest (p90 527 us against a median of 37 us).
    Only **splitting the long item** helps then, which is what Blueyes' pieces do.
- **Avoid the shared mutex queue**: per-worker deques (Chase-Lev, crossbeam-deque) or, for a flat
  `0..n` pass, **one atomic index range per pass**. Our `wide_each` already claims through an atomic.
  Only `wide`'s boxed jobs, global queue and Mutex/Condvar join are left.
- **"Caller participates and never blocks on stragglers"**: with an atomic index, the only work the
  caller can wait for is an item another thread **has already started**. Two things bound that: item
  length (pieces) and the chance that a started item's thread is off the processor (priority). The caller
  should never wait for an item nobody has claimed. The current code mostly avoids that: the caller pops
  the loop jobs left in the queue, and those find the index done. The real gaps are the following:
  - the caller **sleeps** (Condvar) instead of helping when a helper opens a nested `take_all` pass, so
    the nested 4 MB take runs on 1-2 threads while the submitting thread idles (shadow.rs ~4125: "the big
    heap's copy has some 4 MB of them in each of 14 refreshes a frame");
  - a helper preempted at priority 10 in the middle of an item holds the join for as long as the title's
    priority-12 threads keep its processor.

---

## 4. What the forks did (question 5, helper side)

| Fork / commit | What | Measured | In our tree? |
|---|---|---|---|
| trustno1-coder/VIctory-NVIDIA **80c70b719f** (2026-11-27) "perf(cores): run the submitting thread's helpers at its priority" | `VICTORY_HELPER_PRIORITY` **on** by default. Helpers get ABOVE_NORMAL. A `cores::Priority::keep()` before each job re-reads the switch, so `VICTORY_AB` can flip it while the title runs. Covers victory-wide, land pools, heap sync and the aside thread. | i5-12400F + RTX 3060, 540p, A/B in one run, off/on: 8.6 / 9.6 fps, **refreshes 23.1 / 17.6 ms**, heap-record wait 6.2 / 2.5 ms, card idle behind the submitting thread 24.7 / 13.2 ms **[V]** https://github.com/trustno1-coder/VIctory-NVIDIA/commit/80c70b7 | Partly. Ours is cf018a3: **off by default**, read once at thread start (not A/B-switchable), covers `victory-wide` and the heap sync only, and levels 1 and 2 only. **Level 1 (11) is below this title's 12.** |
| trustno1-coder HEAD `wide_threads()` | 3/8 of logical processors, 2..8: **6 on 16**. `VICTORY_WIDE_THREADS` overrides. | Opening cutscenes: 13 of 256 seconds at 40 ms or more instead of 28; streaming stretch 41.6 -> 38.9 ms/frame (runs v5q, v6q; gameplay not measured) **[V]** | No (we use /4 = 4) |
| trustno1-coder HEAD `VICTORY_PASSES_HOT` (`hot()` at submission start; helpers spin-and-yield until work or N us) | wake-ahead plus keep awake | 7950X3D + 4090: longest walking frame 525 -> 145 ms, 29.1 -> 29.3 fps. Bench: 18 -> 3 us a pass idle, but 28 -> 119 us oversubscribed. **Off by default.** **[V]** | No |
| trustno1-coder 8c1fa5d "Spread work wakes only as many kept threads as there are jobs" | `notify_one` × jobs | — | Yes (the `wake = (jobs-1).min(..)` code) |
| Vaximous/Victory-Blueyes **105305a4c8** (2026-11-27) `VICTORY_WIDE_PIECES` | `take_all`, `copy_changed` and a new `copy_wide` cut long copies **from 128 KiB into 64 KiB pieces** (was 1 MiB / 256 KiB). A buffer nothing watches is cut too. | "threads waited half of their time behind one long piece (p90 527 us against a median of 37)" **[V]** | **No** (ours: `take_all` LONG = 1 MiB, PART = 256 KiB, shadow.rs ~4130) |
| Blueyes host.rs `VICTORY_REFRESH_PIECES` / `in_pieces` (commit not identified; in Blueyes HEAD) | front-refresh spans longer than `REFRESH_PIECE = 16 × watch::PAGE` (16 × 64 KiB = 1 MiB) cut at page lines into jobs any thread takes; asked ahead whole | run fm14: "6 threads, **7.6 ms a frame** of the submitting thread's waiting for them, wake-ups and tails a tenth of it" **[V]** | **No** |
| Blueyes **caada68a1d** "a waiting caller runs only its own jobs; texture reads re-entrant" | jobs tagged `(call, Job)`; the waiter takes only its own; `with_read` takes its buffer out (`mem::take`) and drops buffers over 16 MiB | panic fix (run ow20-move); no timing **[V]** | No (latent here, see 1.3) |
| Blueyes 2b8934b "wake one per job; card copies' changes from a list of the touched ones" (`VICTORY_WAKE_FEW`, `VICTORY_TOUCHED_LIST`, the latter ported from upstream 441446d) | — | — | wake-few: yes. Touched list: no. Our `card_dirty` (shadow.rs ~653) still walks every carded copy under `CARDED`'s lock, checking a flag. That belongs to the card-copies 10.6 ms, not to refreshes. |
| Blueyes `VICTORY_WIDE_THREADS` (ddcb34b) | thread-count switch | — | No |

Blueyes README (bench9, 7900X): "Much of this time it spin-waits on 6 helper threads that sit idle about
half the time, because job sizes are uneven." **[V]** (https://github.com/Vaximous/Victory-Blueyes).
Their own breakdown shows that **load imbalance (long items) is about 90% of the helper wait and wake/tail
about 10%** (host.rs `refresh_pieces` doc **[V]**). That is why #2 ranks above #3.

---

## 5. Windows thread placement for the critical thread and its helpers

- **Priorities** (see 1.1). The submitting thread is the title's at 15. Our helpers should be **12
  (HIGHEST) at least, or 15 while running items**. Do not put them in the real-time band.
  - `AvSetMmThreadCharacteristics("Games")` (MMCSS) moves a thread into MMCSS priorities, which are real
    time: High category = 23-26 (Microsoft MMCSS page via search summary **[V]**). MMCSS also reserves CPU
    for others (SystemResponsiveness) and may change timer resolution (Clock Rate).
  - Tweak guides say the Games task defaults to the Medium category, priority 2 **[U]**. A community study
    saw no game threads using the Games task at all
    (https://djdallmann.github.io/GamingPCSetup/CONTENT/RESEARCH/WINSERVICES) **[V, search summary]**.
  - Real-time-band helpers would preempt system threads and audio. They are not recommended.
- **Running items at 15 is safe only if helpers never spin at 15.** The split (sketch below): spin at
  NORMAL (10) for at most a few microseconds, then park. Raise to TIME_CRITICAL when a pass is joined, and
  drop back after the pass. That is 2 `SetThreadPriority` syscalls per helper per pass, about 1 us each on
  the **helpers**, not on the submitting thread **[I]**.
  - Alternative with no syscalls: stay at 12 permanently (`VICTORY_HELPER_PRIORITY=2`). Spinning at 12
    must still be short, because it ties with the title's job threads.
- **SMT siblings.** On Windows the two logical processors of a core are adjacent: LP 2k and 2k+1 are core
  k **[U]**. Verify with `SYSTEM_CPU_SET_INFORMATION.CpuSet.CoreIndex`, which cores.rs already walks.
  - A memory-copying helper on the **submitting thread's sibling** takes L1/L2 and load ports from the
    critical thread.
  - The submitting thread floats over 0-13 under the title's mask, so this cannot be pinned statically. A
    cheap version: at pass start, `GetCurrentProcessorNumber()` on the caller gives a core. Publish it in
    the pass, and have a helper that finds itself on that core's other LP take no items. Measure before
    keeping it.
  - Microsoft's CPU-sets guidance for games is to keep heavy threads and the critical thread on different
    cores, and notes that without hyper-threading it is enough that the default sets do not include the
    critical thread's core (https://learn.microsoft.com/en-us/windows/win32/procthread/cpu-sets,
    "CPUSets for game development" https://msdn.microsoft.com/windows/uwp/xbox-apps/cpusets-games,
    **[V, search summary]**).
- **CPU sets** (`SetThreadSelectedCpuSets`) are **soft**. A hard affinity mask wins over them, and a
  thread typically runs on its set (Microsoft CPU Sets page via search summary **[V]**; cores.rs: "a
  preference the scheduler keeps unless nothing of it is free" **[V]**).
  - On the 7700 the title leaves LPs 14-15 (core 7) to the system, and its job threads have hard masks on
    0-12.
  - Giving **2 of the 4 helpers the CPU set {14, 15}** puts them on a core no title thread can take, so
    they are never preempted by the priority-12 job threads.
  - The cost: those two helpers share one core with each other, giving perhaps 1.2-1.4× one core for
    memory-bound copies **[I]**.
  - The other 2 float. Try it as `VICTORY_HELPER_CPUS=14,15` and A/B it.
- **SetThreadIdealProcessor**: setting it on the submitting thread would change a title thread, which we
  avoid. Setting it per helper (distinct cores) only helps the scheduler's first choice **[U]**. Low value.
- **Single CCD (7700)**: all 8 cores share one L3 (32 MB) and one CCD-to-IO-die link, so there is no
  cross-CCD placement problem. That differs from Blueyes' 7900X, which split the dies (bench7: "our
  threads on the second die") **[V, README]**. On this PC, memory-bound copying by 5 threads is limited by
  that link, so more helpers past 4-5 add little to memcpy-like refreshes **[I]**. That argues against
  upstream's 6 threads on 16 for refresh copies here. It is only a test.

---

## 6. How to measure the helper wait inside "refreshes 13.9 ms"

The existing per-frame line (`split_line`, host.rs ~7760) already has refreshes as `ms[6]`, with flush
counts. Add a counter block in `shadow.rs` and print it on the same line. Per pass, measured on the
**caller**:

```rust
/// Per frame (swapped by split_line): passes; ns forking (publish + wakes); ns the caller ran items;
/// ns the caller waited at the tail (no item left to claim, some still running); items run by the
/// caller; items run by helpers; sum of helper first-claim latency (ns from publish to a helper's
/// first claim) and how many helpers claimed; ns the caller helped nested passes while waiting.
#[cfg(feature = "diagnostics")]
pub(crate) static WIDE_STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
```

- `tail_ns / frame` **is** "the submitting thread waiting on helpers". Add a p95 per pass: a small
  log2-bucket histogram of tail_ns. That number tells #2 (long tails at p90/p95) apart from #3 (many
  small tails).
- `fork_ns` is the cost of waking.
- `caller_items / (caller_items + helper_items)` near 1 means the helpers arrive too late to matter.
  Then wake ahead (5.3) or run the pass serially.
- **Preemption check**: around each claimed chunk, read `QueryThreadCycleTime` on the helper. If
  cycles / (wall × TSC rate) is well below 1 for items that took long, the helper was off the processor.
  That is the signal for #1. Count "items whose wall time exceeded 4× their cycle time".
- **Bandwidth check**: count bytes copied by refresh items, and refresh-item busy ns per thread. If
  GB/s per thread × threads stays flat as threads change (`VICTORY_WIDE_THREADS=1/2/4/6`), the copies are
  bandwidth-bound and #1-#3 cannot help that part (compare naixue2233's write-combined 4.1 GB/s in BRIEF).
- **No code change needed for a first look**: `VICTORY_TIMELINE` already records every `WaitOnAddress`
  wait and its waker (timeline.rs header **[V]**). Sum the submitting thread's waits inside spans named
  "work spread over threads" whose waker is a `victory-wide-*` thread. That gives tail-wait time.
  The helper spans "a job for another thread" show their gaps.
- **ETW, definitive for priority**: WPR with the CPU-usage (precise) profile. In WPA's "CPU Usage
  (Precise)", the **Ready (us)** column of the `victory-wide-*` threads, with the **Readying/NewThread**
  of the switch-ins that follow, shows how long helpers were runnable but not running and which title
  threads held their processors **[U, WPA standard columns]**.
- **A/B protocol**: as AGENTS.md says, one run with `VICTORY_AB=23,VICTORY_HELPER_PRIORITY,...`
  (23 s phases), compared against draws per frame, not frame time alone. That needs the
  per-job `Priority::keep()` re-read from upstream 80c70b7, because ours reads the level once.
  Then `scripts/ab.ps1` across launches for the structural change (#3).

---

## 7. Concrete code changes

### 7.1 Cheap, now (no new design)

1. `cores.rs`:
   - Port 80c70b7's `Priority::keep()` (re-read per job, `VICTORY_AB`-switchable).
   - Add level **3 = TIME_CRITICAL**.
   - Make the **default 2** (HIGHEST = 12, level with the title's job threads) once one A/B confirms it.
   - Call `keep()` in the `victory-wide` loop and the land pools as upstream does.
2. `shadow.rs` `take_all`: Blueyes 105305a sizes (128 KiB threshold, 64 KiB parts). These are 64 KiB =
   `watch::PAGE`, so the existing "whole pages to a part" logic is unchanged. Also apply the pieces to
   `copy_changed`, if ours has the same function.
3. `host.rs` front refresh (~8404) and `flush_all` (~8585): port Blueyes' `in_pieces` (spans over 1 MiB
   cut at `watch::PAGE` lines, asked ahead whole as now). The same bytes are copied, in page-aligned
   pieces, so the picture is unchanged.
4. Replace `left: Arc<(Mutex<usize>, Condvar)>` with an `AtomicUsize`. Spin up to about 20 us with
   `spin_loop`, then `WaitOnAddress` on it, and have the last finisher call `WakeByAddressSingle`. This
   removes the try_lock contention in 1.3.
5. Tag jobs by call (Blueyes caada68), so that a nested waiter runs only its own jobs.

### 7.2 The structural change: one pass, atomic range, caller participates (sketch)

Design rules, from sections 2-3:
- The caller never blocks on unclaimed items.
- The join is on an atomic count of finished items, not on "jobs taken".
- A top-level caller helps any open pass while it waits (it holds no item-level borrows). A nested
  caller helps only its own (Blueyes' rule).
- Guided chunks, so the shared index sees about k·p·ln(n/p) claims, not n.
- Wake only helpers that sleep, and wake them **when a flush starts**, before `nothing_new` filtering
  and the `ask_ahead` syscalls, so wake latency overlaps work the caller does anyway.
- Helpers spin briefly at low priority, then park. They run items at high priority.
- There are no boxes and no `'static` bound: the work closure is borrowed for the pass, which also
  removes the `this as usize` casts in `take_all` and `copy_changed`.

```rust
// crates/victory-gpu/src/shadow.rs (sketch; Windows futex via windows-sys Win32_System_Threading)
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::System::Threading::{WaitOnAddress, WakeByAddressAll, WakeByAddressSingle, INFINITE};

/// One fork-join pass over items 0..n.
struct Pass {
    n: usize,
    next: AtomicUsize,  // first unclaimed item
    done: AtomicUsize,  // items finished; the caller returns at n
    parties: usize,     // threads that may take part, for guided chunks
    // Lifetime-erased `&(dyn Fn(usize) + Sync)`: dereferenced only after a claim below n, and
    // the caller does not return before `done == n`, so it is alive whenever it is used.
    work: *const (dyn Fn(usize) + Sync + 'static),
    caller_waiting: AtomicU32, // 1 while the caller is parked on `done`
    #[cfg(feature = "diagnostics")] born: std::time::Instant,
}
unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

impl Pass {
    /// Guided self-scheduling: a chunk of remaining/(2*parties), 1..=64 items.
    fn claim(&self) -> Option<std::ops::Range<usize>> {
        let mut at = self.next.load(Relaxed);
        loop {
            if at >= self.n {
                return None;
            }
            let take = ((self.n - at) / (2 * self.parties)).clamp(1, 64);
            match self.next.compare_exchange_weak(at, at + take, Relaxed, Relaxed) {
                Ok(_) => return Some(at..at + take),
                Err(now) => at = now,
            }
        }
    }
    /// Runs chunks until none is left; returns whether it ran any.
    fn help(&self) -> bool {
        let mut any = false;
        while let Some(r) = self.claim() {
            let len = r.len();
            // SAFETY: see `work`.
            let work = unsafe { &*self.work };
            DEPTH.set(DEPTH.get() + 1);
            r.for_each(work);
            DEPTH.set(DEPTH.get() - 1);
            any = true;
            // SeqCst on both sides (Dekker): the caller stores `caller_waiting` then loads `done`.
            if self.done.fetch_add(len, SeqCst) + len == self.n && self.caller_waiting.load(SeqCst) != 0 {
                unsafe { WakeByAddressSingle((&self.done as *const AtomicUsize).cast()) };
            }
        }
        any
    }
}

thread_local! {
    /// How many items this thread is inside (nested passes come from inside one).
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

struct Pool {
    open: Mutex<Vec<Arc<Pass>>>, // passes with work, newest last; locked once per join, not per item
    epoch: AtomicU32,            // bumped on every publish; parked helpers wait on it
    sleeping: AtomicU32,         // helpers parked on `epoch`
}

impl Pool {
    fn newest_with_work(&self) -> Option<Arc<Pass>> {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.iter().rev().find(|p| p.next.load(Relaxed) < p.n).cloned()
    }
    /// Wakes up to `k` parked helpers; nothing (no syscall) if none is parked.
    fn wake(&self, k: usize) {
        self.epoch.fetch_add(1, SeqCst);
        let sleeping = self.sleeping.load(SeqCst) as usize;
        let p = (&self.epoch as *const AtomicU32).cast();
        match k.min(sleeping) {
            0 => {}
            k if k >= sleeping => unsafe { WakeByAddressAll(p) },
            k => (0..k).for_each(|_| unsafe { WakeByAddressSingle(p) }),
        }
    }
}

fn helper_loop(pool: &'static Pool) {
    loop {
        let seen = pool.epoch.load(Acquire);
        if let Some(pass) = pool.newest_with_work() {
            crate::cores::running_items(); // raise (level 3: TIME_CRITICAL) once per pass
            while pass.help() {}
            crate::cores::idle_again(); // back to NORMAL before any spinning
            continue;
        }
        // Brief spin at normal priority, bounded by time (Zen PAUSE ~65 clk, Skylake ~140).
        let t = std::time::Instant::now();
        while pool.epoch.load(Acquire) == seen && t.elapsed().as_micros() < spin_us() {
            for _ in 0..16 {
                std::hint::spin_loop();
            }
        }
        if pool.epoch.load(Acquire) != seen {
            continue;
        }
        pool.sleeping.fetch_add(1, SeqCst);
        if pool.epoch.load(SeqCst) == seen {
            // SAFETY: a 4-byte atomic of a static; the compare value is `seen`.
            unsafe {
                WaitOnAddress(
                    (&pool.epoch as *const AtomicU32).cast(),
                    (&seen as *const u32).cast(),
                    4,
                    INFINITE,
                )
            };
        }
        pool.sleeping.fetch_sub(1, SeqCst);
    }
}

/// Wakes the helpers ahead of a flush: call where a flush begins (host.rs, before `nothing_new`
/// filtering and `ask_ahead`), so their wake-up overlaps the caller's own work.
pub(crate) fn wide_soon() {
    pool().wake(wide_threads());
}

pub(crate) fn wide_each(n: usize, work: impl Fn(usize) + Sync) {
    if n < 2 {
        (0..n).for_each(&work);
        return;
    }
    let pool = pool();
    let w: &(dyn Fn(usize) + Sync) = &work;
    // SAFETY: lifetime erased; see `Pass::work`.
    let w: *const (dyn Fn(usize) + Sync + 'static) = unsafe { std::mem::transmute(w) };
    let pass = Arc::new(Pass {
        n,
        next: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
        parties: wide_threads() + 1,
        work: w,
        caller_waiting: AtomicU32::new(0),
        #[cfg(feature = "diagnostics")] born: std::time::Instant::now(),
    });
    pool.open.lock().unwrap_or_else(|e| e.into_inner()).push(pass.clone());
    pool.wake(n - 1); // no syscall if they are awake (wide_soon) or spinning
    pass.help(); // the caller takes part from the first item
    // Tail: only items someone has claimed remain.
    let top = DEPTH.get() == 0;
    let t = std::time::Instant::now();
    while pass.done.load(Acquire) < n {
        // A top-level caller holds no item's borrows: it helps the nested passes helpers opened
        // (take_all's pieces). A nested caller helps only its own (Blueyes caada68's rule).
        if top {
            if let Some(other) = pool.newest_with_work() {
                if other.help() {
                    continue;
                }
            }
        }
        if t.elapsed().as_micros() < 30 {
            std::hint::spin_loop();
            continue;
        }
        // A long straggler (preempted helper): park; the last finisher wakes us.
        pass.caller_waiting.store(1, SeqCst);
        let seen = pass.done.load(SeqCst);
        if seen < n {
            unsafe {
                WaitOnAddress(
                    (&pass.done as *const AtomicUsize).cast(),
                    (&seen as *const usize).cast(),
                    8,
                    INFINITE,
                )
            };
        }
    }
    pool.open.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| !Arc::ptr_eq(p, &pass));
    // stats: tail_ns += t.elapsed(), etc. (section 6)
}
```

Notes on the sketch:
- **Waking the parked caller.** Any finisher whose `fetch_add` makes `done == n` wakes the caller. A
  caller that parked with `seen < n` sleeps only until then. `WaitOnAddress` returns at once if `done`
  already differs from `seen`. A spurious return just loops.
- **Lifetime.** A helper that still holds an `Arc<Pass>` after the caller returned can only fail to
  claim (`next >= n`), so it never calls `work`. Every claim below `n` is counted in `done` before the
  caller returns.
- **Panics.** Items "do not panic" today. If one does, `done` never reaches `n` and the caller hangs.
  Wrap `r.for_each` in `catch_unwind`, count the items as done, and re-raise on the caller.
- **`wide(jobs)` callers** (`copy_jobs`, `take_snapshots`, `find_all`, `wide_run`) become
  `wide_each(jobs.len(), |i| jobs[i].take()())`, with jobs in a `Vec<Mutex<Option<Job>>>` or `UnsafeCell`
  slots.
- **Where `wide_soon()` goes** in host.rs: at the top of the front-refresh function before
  `front_spans` (~8368), in `flush()` before `refresh_textures()` (~8505), and in `refresh_ahead` before
  `written_spans`.
- **Spin settings.** Keep `spin_us()` at about 5-20 us, active only between `wide_soon()` and the end of
  the submission (upstream's `hot()` window). Upstream's oversubscribed result (119 us) is the reason not
  to spin long. Spinning at NORMAL priority, below the title's 12, means title threads preempt the
  spinners rather than the other way round.
- **Ordering of items.** Keep "textures first". Also sort the spans by `to - from` descending before
  the pass (LPT), so that with guided chunks the last chunks are the cheapest `nothing_new` checks.

### 7.3 Expected submitting-thread savings (inferred; check with section 6)

- Fixed fork/join cost: from about 18-28 us a pass (upstream bench) to about 3-6 us. Over 64 passes that
  saves **~0.8-1.5 ms**.
- Tail behind long items: Blueyes' 7.6 ms wait on 6 helpers was about 90% imbalance. Our comparable share
  is unknown until 7.1 #4 and section 6 report it. If it is in proportion (13.9 of about 43 ms preparing
  here, against about 45-51 ms there), pieces and helping nested passes save **~1-3 ms**.
- Preempted helpers (priority 10 under 13 threads at 12): upstream's -5.5 ms on 23.1 ms (-24%) of
  refreshes was on a 6-core part. Here, with 8 cores, **~1.5-3.5 ms**.
- **Total ~3-6 ms**, less any part that is write-combined-bandwidth-bound. All three keep the same bytes
  copied in the same order relative to submission, so the picture is unchanged. Only who copies and when
  within the pass changes, and the pass still completes before the lists go to the card.

---

## 8. Sources

Repositories (code read with curl from raw.githubusercontent.com, or with WebFetch from github.com):
- This tree: `crates/victory-gpu/src/shadow.rs` (1622-1790, 4129-4160, 3790), `crates/victory-gpu/src/cores.rs`,
  `crates/victory-gpu/src/host.rs` (7720-7800, 8360-8600), `crates/victory-hle/src/runtime.rs` (`ahead_of_other_programs`),
  `crates/victory-hle/src/modules/kernel.rs` (`title_priority`), CHANGES.md (L-3, P2, "Found" on processor masks), docs/settings.md.
- trustno1-coder/VIctory-NVIDIA HEAD `crates/victory-gpu/src/shadow.rs` (`passes_hot_us`, `hot()`, `wide_threads`, `wide_tests::pass_overhead`),
  `crates/victory-gpu/src/cores.rs` (`helpers_raised`, `Priority`); commit 80c70b719f2cd0c21d7acbb2b19caccc469b43ba
  https://github.com/trustno1-coder/VIctory-NVIDIA/commit/80c70b7 ; commits list https://github.com/trustno1-coder/VIctory-NVIDIA/commits/HEAD/crates/victory-gpu/src/shadow.rs (8c1fa5d, 441446d).
- Vaximous/Victory-Blueyes HEAD `crates/victory-gpu/src/shadow.rs` (`wide_pieces`, call-tagged `wide`, `VICTORY_WIDE_THREADS`), `crates/victory-gpu/src/host.rs`
  (`refresh_pieces`, `REFRESH_PIECE`, `in_pieces`, fm14 numbers), README (bench table, "spin-waits on 6 helper threads");
  commits 105305a4c8f0ad39ea40f8e04264c4935351cc1e https://github.com/Vaximous/Victory-Blueyes/commit/105305a ,
  caada68a1d171ce09a84a0663c69e2d2e610358c https://github.com/Vaximous/Victory-Blueyes/commit/caada68 , 2b8934b, ddcb34b.
- rust-lang/rust `library/std/src/sys/sync/mutex/{mod,futex}.rs`, `library/std/src/sys/sync/condvar/futex.rs`; PR https://github.com/rust-lang/rust/pull/121956
- Amanieu/parking_lot `core/src/spinwait.rs`; crossbeam-rs/crossbeam `crossbeam-utils/src/backoff.rs`; rayon-rs/rayon `rayon-core/src/sleep/mod.rs`, `rayon-core/src/registry.rs`;
  dougbinks/enkiTS `src/TaskScheduler.cpp`; WebKit `Source/WTF/wtf/SpinBackoff.h`, `LockAlgorithmInlines.h`.

Pages (search-result summaries only; the hosts could not be fetched directly):
- Raymond Chen, WaitOnAddress: https://devblogs.microsoft.com/oldnewthing/20160823-00/?p=94145 ; signalling and fairness: https://devblogs.microsoft.com/oldnewthing/20170407-00/?p=95925
- Wake-latency figures: https://groups.google.com/g/comp.lang.c++/c/85zGcuuTS80 (7950X, ~20k cycles), https://groups.google.com/g/comp.programming.threads/c/KeQ5PgXAJc4 (WaitOnAddress ~249 ns round trip), jkunstwald 2020 thread wakeup benchmark (i7-8750H, ~90k cycles median).
- Priority boosts: https://learn.microsoft.com/en-us/windows/win32/procthread/priority-boosts ; MMCSS: https://learn.microsoft.com/en-us/windows/win32/procthread/multimedia-class-scheduler-service ; CPU sets: https://learn.microsoft.com/en-us/windows/win32/procthread/cpu-sets , https://msdn.microsoft.com/windows/uwp/xbox-apps/cpusets-games ; SetThreadSelectedCpuSets: https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setthreadselectedcpusets
- PAUSE: Intel spin-wait article (link above), Agner Fog tables https://www.agner.org/optimize/instruction_tables.pdf
- rayon overhead: https://github.com/judofyr/spice/blob/main/bench ; Naughty Dog: https://gdcvault.com/play/1022187/Parallelizing-the-Naughty-Dog-Engin
- Ryzen idle/parking: https://lists.freebsd.org/archives/cu/2021-December/001294.html , https://techpowerup.com/review/1usmus-custom-power-plan-for-ryzen-3000-zen-2-processors , https://www.gamersnexus.net/news-pc/2870-ryzen-power-plan-update-min-frequency-90-pct
