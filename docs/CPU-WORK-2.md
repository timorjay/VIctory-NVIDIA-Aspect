# CPU-WORK-2: what it adds and how to measure it

Branch `CPU-WORK-2` follows the six directions of "CPU-WORK in the title: results, merge notes and next directions"
(2026-11-29). Those measurements showed the submitting thread is no longer the whole limit. Only about 30% of a
saving there reaches the frame; the title's own threads are nearly as long. So this round aims at three things:
- the title's threads;
- total CPU;
- letting the two chains overlap.

**State:** `CPU-WORK-2` is `CPU-WORK` (504d059), plus six packages (AA to AF), plus `main` at 5ce2ca0 (the measured
merge), merged without conflicts. `main`'s eight defaults are in force here. Everything new is off by default.
[cpu-switches.md](cpu-switches.md) section 11 lists every switch.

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
| 1 | Async submission | Audit ([async-submit-audit.md](async-submit-audit.md)); `ASK_SHARED` finished (floors audit, `ASK_WANTED`, `WARM`); `ASYNC_PRESENT` reviewed (one leak fixed); `RELEASE_BESIDE`, `FENCE_WAIT_EXACT` | The sweep's 1.5 s settle stays on the title's thread (noted) |
| 2 | Heap churn | `DEFERRED_ROOM`, `SUBMIT_ROOM`, `tools/heap-churn/` | Buffers moved to other threads stay as they are. The fragmentation slowdown did not reproduce on Linux: run the tool on the PC |
| 3 | Near-misses | `REFRESH_STAMPS`' two causes fixed (model: 83 of 15,810 differing to 0); the flaky watch test's race closed | The profiler fix was not on GitHub when this was made: a review checklist is in the AC merge's report (below) |
| 4 | `WC_NO_BACK` risk | Every reader listed ([wc-no-back-reads.md](wc-no-back-reads.md)); `WC_READS` counts them; `WC_BACK_ON_READ` brings them back for our readers | A read guard for the title's own reads: not safe (faults on about 92,000 pages, waits for the card in the handler) |
| 5 | HLE calls | Audit ([hle-hot-calls.md](hle-hot-calls.md)); `HLE_FAST_WAIT`, `HLE_FAST_THREAD`; small unconditional cleanups; `PAD_TITLE_SUBMIT_US`, `PAD_HLE` | Most per-frame calls go straight to Windows and cost us nothing. The bigger costs are listed for after the profile: `ReadFile` under the guards' lock, DirectStorage's per-request lock, `XMemMapPhysicalPages` |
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
8. **The flaky test:** the watch module's tests 100 times on Windows. The fix should bring failures to 0.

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
package is a merge commit (`Merge cpu5/AA` to `Merge cpu5/AF`) with its own commits under it, so one can be taken
alone with `git cherry-pick -m 1 <merge>`.

## Credit

- **Direction 1:** VIctory-lap (ReZOnGithub, commits c403372 and 3dc581c) for `ask_wanted` and the warming thread.
- **Direction 2:** the RAM pass's capped texture tables (979b7be) for `DEFERRED_ROOM`'s pattern.
- **The directions themselves** come from the results page above.
