# CPU-WORK-2: what it adds and how to measure it

Branch `CPU-WORK-2` follows the six directions of "CPU-WORK in the title: results, merge notes and next directions"
(2026-11-29). Those measurements showed the submitting thread is no longer the whole limit. Only about 30% of a
saving there reaches the frame; the title's own threads are nearly as long. So this round aims at three things:
- the title's threads;
- total CPU;
- letting the two chains overlap.

**State:** `CPU-WORK-2` is `CPU-WORK` (504d059), plus six packages (AA to AF), plus `main` at 5ce2ca0 (the measured
merge), plus a second round of five packages (BA to BE) aimed at the calls the title's threads make, plus a third (CA to
CE) on the recording threads, task queues, lookups and our own spinning. `main`'s eight defaults are in force here.
Everything new is off by default. [cpu-switches.md](cpu-switches.md) sections 11 to 13 list every switch.

**Checked here, not in the title:**
- the Windows-target type-check, with and without diagnostics and tests: warnings 14 / 7 / 8, as before;
- clippy: 25 / 33, the same as `main`, which brought the 25th;
- `cargo xtask policy`;
- the `xtask`, `victory-formats` and `victory-shader` tests;
- each package's pure logic, in Linux scratch copies.

The Windows-only tests compile but did not run.

## By direction

| # | Direction | Done | Partial or not done |
|---|---|---|---|
| 1 | Async submission | Audit ([async-submit-audit.md](async-submit-audit.md)); `ASK_SHARED` finished (floors audit, `ASK_WANTED`, `WARM`); `ASYNC_PRESENT` reviewed (one leak fixed); `RELEASE_BESIDE`, `FENCE_WAIT_EXACT` | The sweep's 1.5 s settle: moved by `SWEEP_BESIDE` (second round) |
| 2 | Heap churn | `DEFERRED_ROOM` (and `=adapt`, second round), `SUBMIT_ROOM`, `tools/heap-churn/` | Buffers moved to other threads stay as they are. The fragmentation slowdown did not reproduce on Linux: run the tool on the PC |
| 3 | Near-misses | `REFRESH_STAMPS`' two causes fixed (model: 83 of 15,810 differing to 0); the flaky watch test's race closed | The profiler fix was not on GitHub when this was made: a review checklist is in the AC merge's report (below) |
| 4 | `WC_NO_BACK` risk | Every reader listed ([wc-no-back-reads.md](wc-no-back-reads.md)); `WC_READS` counts them; `WC_BACK_ON_READ` brings them back for our readers | A read guard for the title's own reads: not safe (faults on about 92,000 pages, waits for the card in the handler) |
| 5 | HLE calls | Audit ([hle-hot-calls.md](hle-hot-calls.md)); `HLE_FAST_WAIT`, `HLE_FAST_THREAD`; small unconditional cleanups; `PAD_TITLE_SUBMIT_US`, `PAD_HLE` | Most per-frame calls go straight to Windows and cost us nothing. The three bigger costs it named are cut in the second round: `IO_UNLOCKED`, `DSTORAGE_BATCH`, the `MAP_*` switches |
| 6 | Read-once checklists | [read-once-checklists.md](read-once-checklists.md), with lines added for six switches that logged nothing | |

## Findings to know before measuring

- **With the launcher's settings, the title's own thread prepares every submission** inside `ExecuteCommandLists`.
  `JOIN_PARTS=8` has no effect without `VICTORY_ASYNC_SUBMIT`. With async submit, start with `VICTORY_SUBMIT_DEPTH`
  at about 16-24. It once ran out of dynamic descriptor slots and cost about 574 MB.
- **`WC_NO_BACK`'s most likely black-cutscene cause is in our steps, not the title.** A GPU-made value, such as
  exposure, copied or filled into a constant buffer on the CPU reads old bytes. `VICTORY_WC_READS=1` shows at once
  whether any step reads a left range.
- **Leave a read-once shader switch unset, never `'0'`,** on the off side: `'0'` gets a cache of its own. Shader
  switches need a cold run (`autotest.ps1 -FreshCache`) to show they acted.
- **Two switches act only partly under the launcher,** because it sets `VICTORY_CARD_BUFFERS_MB=2048`:
  - `CARD_ROOM_AUTO` then sets only the windows;
  - `SIZE_FROM_PC` sets only the helper count, which on a 7700 is the same 4.

## Second round: the calls the title's threads make

Five packages, each a merge commit (`Merge cpu6/BA` to `Merge cpu6/BE`). They take the costs the first round's
audits named on the title's own threads, which is where a saving reaches the frame.

| Package | Switches | What it cuts | Thread |
|---|---|---|---|
| BA | `IO_UNLOCKED`, `DSTORAGE_BATCH` | The guards' lock twice per file read into unguarded memory; the scheduler's lock on each of up to 4,095 enqueues a batch | the title's I/O and streaming threads |
| BB | `MAP_SAME_SKIP`, `MAP_KEEP_SPLITS`, `MAP_LOOKUPS`, `MAP_BATCH` | Unmap and map of pages already shown (about 93 + 45 µs upstream), splits that fail, `VirtualQuery`, a lock and notice per page | the title's streaming thread; `CopyPageMappingsBatchX` on its submitting thread |
| BC | `SWEEP_BESIDE`, `DEFERRED_ROOM=adapt` | The 1.5 s sweep's settle inside the title's `ExecuteCommandLists`; the big list's table growing at each recording | the title's submitting and recording threads |
| BD | `GUARD_OPEN_KB`, `GUARD_ADAPT`, `GUARD_BATCH` | Write faults (8-10 µs each on the title's thread) by opening neighbours together; failed protection calls at re-guard | the title's (faults); the asking thread (batch) |
| BE | `BIND_DIRTY`, `BIND_SCRATCH`, `LISTED_KEEP` | Root arguments set again unchanged; vectors made per draw; views made again when a thread records two lists in turn | the title's recording threads |

**Findings of this round:**
- **One write fault, in full,** is audited in the doc comment of `watch::fault_line`: the kernel's fault and
  dispatch, our handler's lookups, one `VirtualProtect` (about 5 µs, one at a time per process), then a re-guard after
  the 3 ms rest on whichever thread asks next. The old counters counted blocks, not calls; the new line counts calls.
- **Binding** is audited in [bind-audit.md](bind-audit.md). A third of the recording threads' samples were in
  `State::bind`, and 14 % in making views.
- **Mapping:** remapping the same pages cost 2 kernel calls and 2 passes through the guards' lock. A view unmapped in
  part costs 2 more splits and 2 more maps. How often the title does either is what the new line will show.
- **Kept room alone does not help a pooled list:** the big recording mostly took a list that had kept little.
  `=adapt` gives a title list the idle host list that fits its last recording. In `tools/heap-churn/` that took the
  allocations per round from 522-556 to 263, with no growth and 1.5 MB kept instead of 28 MB.

**Checked here:** the merges' only conflicts were additive, except BD against BA in `watch.rs`: BD split the alias
guard into a look and a change, and BA's `KERNEL_NOW` look after the `PROTECTED` bit was put into both halves and
into the batched re-guard. Warnings 14 / 7 / 8, clippy 25 (one needless borrow from BE fixed), the policy and the
Linux tests pass. Each package also ran its pure logic on Linux: BA's slot handshake (200,000 rounds), BB's
placeholder book (199 random sequences, never more calls), BD's bit protocol (1,000,000 interleavings).

## Third round: recording threads, task queues, lookups, spinning

Five packages (`Merge cpu7/CA` to `Merge cpu7/CE`).

| Package | Switches | What it cuts | Thread |
|---|---|---|---|
| CA | `DYN_BLOCKS`, `REFRESH_MEMO`, `TABLE_COPY_ONE` | The heap's lock for each fresh table; the deferred lock for a range already refreshed; one or two driver calls a slot | the title's recording threads |
| CB | `VIEW_STAMPS` | Views made again when a thread comes back to a recording (`buffer_srv`, `make_listed`: 14 % of those threads' samples) | the title's recording threads |
| CC | `XASYNC_SHARDS`, `XTASK_TIMER`, `XTASK_MONITORS_ARC`, `XTASK_LEAN` | The process-wide async lock; a thread started per delayed callback; the monitor list copied per submit; the process queue's lock | the title's threads |
| CD | `SPIN_LESS`, `SPIN_US`, `INPUT_POLL_MS` | Our threads' spins and polls: the guards' lock, mapping-change waits, card-awake sends, GameInput's poll | total CPU |
| CE | `SHADOW_MEMO`, `SHADOW_RING`, `WATCH_RUN_TOLD` | Lookups the old memo missed (ring-advancing views, asks outside buffers); kernel askings repeated after one of our own copy steps | the title's recording and submitting threads |

**Findings of this round:**
- **Our threads mostly sleep** ([spin-audit.md](spin-audit.md)). The real spinners are the guards' lock (spins up to
  200 µs, estimated 1-5 ms a frame), mapping-change waits, the card-awake thread (about 500 sends a second) and
  GameInput's poll (about 244 key reads, 125 times a second). The XMA decoder's 2 ms wake is left: a longer park risks
  gaps in the sound.
- **The old lookup memo** matched only the exact address and length, and every thread's was wiped whenever any
  buffer was made or released. Asks outside buffers were never remembered: two shared locks and a 64-entry walk that
  finds nothing, each time ([lookup-watch-audit.md](lookup-watch-audit.md)).
- **Much of the write-watch cost was already cut** by earlier rounds (`ASK_ONCE`, `PLACEHOLDER_LIST`, `WATCH_HOT`,
  `WATCH_RESERVATION`, `ASK_SHARED`). What was left exact is our own `CopyMemoryToMemoryX` fallback step ending the
  submission's asking, 49-50 times a frame in VIctory-lap's count.
- **A view kept across recordings is exact** only with a stamp every change of its sources moves: a copy replaced,
  grown, evicted or remade (its serial), a window made or let go, copies of views' own bytes let go, and the first
  level a texture view may show. CB adds the missing counters; a texture with no host copy before its make stays on
  the old path.

**Checked here:** two conflicts, both resolved by keeping both sides. CB against CE in `shadow.rs`: both added
change counters to the map of windows, and every place that adds or removes a window moves both. CA against CB in
`split_line`; in `make_listed` CB writes the thread's own slots and CA gathers from them into the table, so they
compose. Warnings 14 / 7 / 8, clippy 25, the policy pass. The agents' Linux scratch runs:
- CA: 8 threads with the switch flipped while running, no slot handed out twice, about 66,000 refusals each with no
  run left;
- CB: a model of the stamp protocol;
- CC: the task-queue tests 40 of 40 with all switches on and off;
- CD: 200,000 learnt waits and the parking protocol with no lost wake;
- CE: random nested buffer maps, every remembered answer equal to a fresh walk.

## Review of rounds two and three

Three reviews read the second and third rounds' code for correctness, each against its own invariants, with Linux
models of the protocols. None found a bug in them. Two fixes came of it:
- **`VICTORY_XASYNC_WAIT_GONE`** (off): an older race. A waiting `XAsyncGetStatus` that looked between a failed
  call's release and its status answered `E_PENDING` without waiting. Worth making the default once a run shows it is
  harmless.
- **`SPIN_LESS`'s change wait:** a spin that ended on the next change's start returned as if no change were under
  way, which cost a retry. It now parks until the change is done.

What the models covered:
- **The write watch:** every interleaving of a wide open against a fault, an unguard, a re-guard and a settle (up to
  8,375 states), and the lock-free read slots against guards (up to 53,647 states). No writable block was ever clean,
  and the kernel never met a read-only block. Both models fail when a step is moved.
- **Binding:** root arguments left out against every way of clearing them, flipped mid-run. None was ever missing
  from the list.
- **Descriptor blocks:** 24 threads and about 186,000 tables. No slot was handed out twice.
- **The placeholder book:** 4,000,000 calls with its switch flipped mid-run. On and off always gave the same result.

**Concerns left open** (each needs the title to show whether it matters):
- **`MAP_KEEP_SPLITS` with soft views:** a wrong entry in the book would crash later, when a faulting thread makes
  the view real, rather than fail at the map. The model never made a wrong entry but did not cover soft views.
- **A range's old protection is read from its first page,** in the batched guards and the wide open's restore, as in
  the old whole-range change. A view the title protected in part could be left with the wrong protection.
- **Kept views hold memory windows alive longer** (`LISTED_KEEP`, `VIEW_STAMPS`). This costs RAM, not picture.
- **`MAP_BATCH` with `MAP_THREADS=1`:** a scatter goes on past an unknown page. The old page-by-page way stopped at
  the first failure. This matters for bad input only.

## Suggested order in the title

Use the baseline of [testing.md](testing.md), 600 s runs, three switches at most per `VICTORY_AB`, fitted against
draws a frame.

1. **Name the next limit** with the new delays:
   - `VICTORY_AB=23,VICTORY_PAD_TITLE_SUBMIT_US`, and the same with `VICTORY_ASYNC_SUBMIT=1`;
   - `VICTORY_PAD_HLE=<a hot call>:100` once the profile has named one.

   A delay that reaches the frame 1:1 marks the chain to cut.
2. **Correctness of what is on:**
   - with `VICTORY_WC_READS=1` in the world, see which readers are non-zero;
   - then `VICTORY_AB=23,VICTORY_WC_BACK_ON_READ` with captures.
3. **The title's threads:** `VICTORY_AB=23,VICTORY_RELEASE_BESIDE,VICTORY_FENCE_WAIT_EXACT,VICTORY_HLE_FAST_WAIT`,
   then `VICTORY_HLE_FAST_THREAD` alone.
4. **Heap churn:**
   - `VICTORY_AB=23,VICTORY_DEFERRED_ROOM,VICTORY_SUBMIT_ROOM`; watch the RAM line;
   - `cargo run --release --manifest-path tools/heap-churn/Cargo.toml` on the PC.
5. **Stamps:** `VICTORY_REFRESH_STAMPS=check`; the "still holding" count must be 0. Then
   `VICTORY_AB=23,VICTORY_REFRESH_STAMPS` with `VICTORY_REFRESH_CHECK=1`.
6. **Overlapping the chains:**
   - `VICTORY_ASYNC_SUBMIT=1 VICTORY_SUBMIT_DEPTH=24`, then `VICTORY_AB=23,VICTORY_ASYNC_PRESENT,VICTORY_ASK_SHARED,VICTORY_WARM`;
   - add `VICTORY_SEND_THREAD`; the review found the three can run together;
   - use `VICTORY_FRAMES_AHEAD=1` first if soft views are on.
7. **The read-once switches:** one at a time, by [read-once-checklists.md](read-once-checklists.md).
8. **The second round,** after 1 to 3 have named the chain:
   - `VICTORY_AB=23,VICTORY_IO_UNLOCKED,VICTORY_DSTORAGE_BATCH` while the world streams;
   - `VICTORY_AB=23,VICTORY_BIND_DIRTY,VICTORY_BIND_SCRATCH,VICTORY_LISTED_KEEP` with captures;
   - `VICTORY_DEFERRED_ROOM=adapt VICTORY_AB=23,VICTORY_SWEEP_BESIDE,VICTORY_DEFERRED_ROOM`: the A/B flips room
     between `adapt` and off. Watch the RAM line;
   - `VICTORY_AB=23,VICTORY_GUARD_OPEN_KB,VICTORY_GUARD_ADAPT`, then `VICTORY_AB=23,VICTORY_GUARD_BATCH`, with
     `VICTORY_REFRESH_CHECK=1` and captures: a stale copy means a neighbour was missed;
   - `VICTORY_AB=23,VICTORY_MAP_SAME_SKIP,VICTORY_MAP_KEEP_SPLITS,VICTORY_MAP_BATCH` through scene cuts and world
     loads, then `VICTORY_MAP_LOOKUPS` with `VICTORY_SOFT_VIEWS=copies`.

   Check the debug output for access violations nobody handled, and that no file read is cut short.
9. **The third round:**
   - first read the new lines with everything off: if a line's counts are near 0, its switches cannot matter here;
   - `VICTORY_AB=23,VICTORY_DYN_BLOCKS,VICTORY_REFRESH_MEMO,VICTORY_TABLE_COPY_ONE` with captures, then once with
     `VICTORY_D3D12_DEBUG=1`;
   - `VICTORY_AB=23,VICTORY_VIEW_STAMPS`, and once with `VICTORY_LEVELS_ON_DEMAND=1`;
   - `VICTORY_AB=23,VICTORY_SHADOW_MEMO,VICTORY_SHADOW_RING`, then `VICTORY_AB=23,VICTORY_WATCH_RUN_TOLD`, both with
     `VICTORY_REFRESH_CHECK=1`;
   - `VICTORY_AB=23,VICTORY_XASYNC_SHARDS,VICTORY_XTASK_TIMER,VICTORY_XTASK_MONITORS_ARC`, then `VICTORY_XTASK_LEAN`;
     saves, sign-in and exit must still work;
   - `VICTORY_AB=23,VICTORY_SPIN_LESS`, then with `VICTORY_SPIN_LESS=1` `VICTORY_AB=23,VICTORY_SPIN_LESS,VICTORY_SPIN_US`:
     total CPU should fall and frame time must not rise.
10. **The flaky test:** the watch module's tests 100 times on Windows. The fix should bring failures to 0.

## Profiler unwind: what the fix in `stacks.rs` must guarantee

This review was written against the description, since the fix was not on GitHub when it was made.

- **The copy:**
  - Copy `[rsp, min(high, rsp + N))` while the thread is suspended, into a buffer allocated beforehand.
  - Read it fault-safely.
  - Handle a stack pointer outside the TEB's range, as on fibers or stacks the runtime made: find the region with
    `VirtualQuery`, or stop.
- **Alignment:** keep the copy congruent to the live RSP mod 16, and the `CONTEXT` 16-byte aligned.
- **Rebasing:**
  - Rebase RSP, and the frame register the function's `UNWIND_INFO.FrameRegister` names, before each
    `RtlVirtualUnwind`.
  - Apply "frame register outside the copy" only past `UWOP_SET_FPREG`, so mid-prologue frames don't stop falsely.
  - Follow chained unwind info.
- **Machine frames:** `UWOP_PUSH_MACHFRAME` frames (`KiUserExceptionDispatcher`, common here because of guard
  faults) load RSP from the stack. Translate that value, or stop.
- **Bounds:**
  - Check that each step's reads fit in copy plus guard: frames of 15 KiB and more need a larger copy, not a
    larger guard.
  - Clear the guard on every sample.
  - Stop when RSP fails to grow, when RIP is 0, or at the frame limit.
- **Lock:** `RtlLookupFunctionEntry` can take a lock the suspended thread holds. That hazard is already there today.
- **Tests to extend:**
  - `crash.rs` `unwinds_like_the_system_walk`;
  - `stacks.rs` `another_threads_stack_unwinds_to_its_start`, with these parked threads: one with a frame of
    15 KiB or more, one in a vectored handler, one on a fiber, and one mid-prologue in code registered with
    `RtlAddFunctionTable`.

## Merging

`CPU-WORK-2` contains `main` at 5ce2ca0, so it merges into `main` as a fast-forward if `main` has not moved. Each
package is a merge commit (`Merge cpu5/AA` to `Merge cpu5/AF`, `Merge cpu6/BA` to `Merge cpu6/BE`, `Merge cpu7/CA` to
`Merge cpu7/CE`) with its own commits under it, so one can be taken alone with `git cherry-pick -m 1 <merge>`. BD's merge holds the resolution
against BA in `watch.rs`: take BA before BD. Likewise take CE before CB (`shadow.rs`).

## Credit

- **Direction 1:** VIctory-lap (ReZOnGithub, commits c403372 and 3dc581c) for `ask_wanted` and the warming thread.
- **Second round:** Xenia's `shared_memory.cc` (`MemoryInvalidationCallback`) for opening neighbours at a write
  fault; DXVK's dirty flags and vkd3d-proton's per-bind-point root parameter tracking for `BIND_DIRTY`.
- **Third round:** glibc's adaptive mutex for `SPIN_LESS`'s learnt spin; VIctory-lap's count of
  `CopyMemoryToMemoryX` fallback steps for `WATCH_RUN_TOLD`.
- **Direction 2:** the RAM pass's capped texture tables (979b7be) for `DEFERRED_ROOM`'s pattern.
- **The directions themselves** come from the results page above.
