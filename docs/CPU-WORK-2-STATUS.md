# CPU-WORK-2 on the PC: findings so far and status (2026-11-29)

**Status: paused, not merged into `main`.** CPU-WORK-2 was tested on Windows and in the title for the first time.
This branch now also holds `main` (through `be95ffd`) merged in, one test fix and one diagnostics fix.
Measuring stopped after 4 of 10 planned in-title A/B runs, because the comparison of the defaults against `main` was
inconclusive. Read [CPU-WORK-2.md](CPU-WORK-2.md) first for what the branch adds.

PC: RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044, Agility SDK 620. The title ran at the baseline, Series S 1080p,
from a copy of the same save, with `VICTORY_PIPELINE_BOOK=0`.

## What this branch holds now

| Commit | What |
|---|---|
| `181c550` | CPU-WORK-2 as the other agent pushed it |
| `c44e6a0` | Test fix: the three tests of the write watch's wider open wait for the census of views in tests |
| `4c2b0d3` | `main` at `be95ffd` merged in (conflicts below) |
| `9b1fdd1` | Diagnostics fix: views made again in a frame are counted only with `VICTORY_LISTED_AGAIN=1` |

`main`'s commits since `5ce2ca0` that came in with the merge (none pushed to `origin/main` yet):
- the profiler's copied-stack unwind and chained unwind data (`bacb00c`, `3d83073`);
- `VICTORY_PAD_CLOSE_US`, a delay in the title's list closes (`956c847`);
- diagnostics of lists' table views (`2fcaf09`); the merge removed them in favour of this branch's;
- the pool of emptied deferred sets, `VICTORY_DEFERRED_POOL`, on by default (`cdf6873`, `b92288d`);
- `VICTORY_LIST_HOLDS`, off by default (`be95ffd`).

Merging this branch into `main` is a fast-forward while `main` stays at `be95ffd`.

### Conflicts of the merge with `main`

- **`host.rs`, `HostList::reset`:** `VICTORY_DEFERRED_ROOM` (this branch) empties the deferred set in place when given.
  Otherwise `VICTORY_DEFERRED_POOL` (`main`, on) takes a spare set's room. The refresh memo's generation moves under the
  lock before either, as `REFRESH_MEMO` requires.
- **`descriptor/host.rs`, `make_listed`:** this branch's `ListViews::of` (`LISTED_KEEP`) and `make_stamped`
  (`VIEW_STAMPS`) are taken. `main`'s counters of the same thing (`VICTORY_LISTED_REPEATS`, `2fcaf09`) are removed.
  `VICTORY_LIST_HOLDS` stays after this branch's table copy gathering (`TABLE_COPY_ONE`).

## Tests on Windows

These are the first Windows runs of the branch's Windows-only tests.

- **Build:** the diag build gives 7 warnings and the build without diagnostics 14, both as before. `cargo xtask policy`
  and the `xtask` tests pass.
- **`cargo test --workspace`:** the same failures as on `main`, environment only, everything else passes. The failures:
  - 36 `victory-shader` tests that run on the card;
  - `depth_bounds_pipeline_loads_and_filters_draws`.

  Both find no SM 6.6 device in a test process here: Windows 10's test executables do not get the app-local SDK.
- **The old flaky test** (`what_the_kernel_writes_through_is_not_guarded_for_another_view`) is fixed: 0 failures in
  100 parallel runs of the watch tests.
- **Fixed here (`c44e6a0`):** three new tests of the wider open failed in 27 of 100 parallel runs, never on one
  thread.
  - The three tests: `a_wider_open_opens_the_group_and_tells_it_written`,
    `a_wider_open_stops_at_an_open_block_and_a_view_end`, `faults_in_order_widen_the_open`.
  - Cause: a fault only tries the census of views (`inplace::view_at` with `now`) and opens one block while it is
    busy. That is right for a fault. In the tests, other tests mapping views held the census.
  - Test builds now wait for it: 0 failures in 100 runs since.
- **Still open:** `nothing_is_guarded_between_our_forgetting_it_and_its_unmapping` and
  `a_view_in_the_books_alone_is_guarded_there` failed once each in 140 parallel runs on the branch. They failed 0 times
  in 100 on `main`, and they did not repeat in 40 more runs.

## In the title

### A setup trap

A worktree built before `target\diag\D3D12` was in place runs on the system D3D12 runtime, with no shader model 6.6.
The title then crashed about 3 s in: a read of address 0x68 in its own code, and 489 root signatures refused with
flags 0xc01. The cause is that `apps/victory/build.rs` decides at build time whether to export the SDK, and it does not
watch for the folder while the folder is absent.

To fix it:
1. Copy `target\diag\D3D12`.
2. Touch `apps/victory/build.rs`.
3. Rebuild.

`victory.exe config` must say `app-local SDK 620`. The first failed A/B (`merge2-…`) was this, not the branch.

### The merge at its defaults against `main` (`ab.ps1`, 300 s runs)

Every switch of the branch is off here, so the merge should match `main`.

| Run | Pairs | fps, new - old (95%) | Notes |
|---|---|---|---|
| `4c2b0d3` vs `be95ffd` | 3 | **-0.5 (-0.8 to -0.1)** | new 21.1 / 20.8 / 20.5, old 21.6 / 21.1 / 21.1 |
| `9b1fdd1` vs `be95ffd` | 4 | -1.8 (-5.1 to 1.6) | new 21.2, 17.4, 18.6, 21.3; old 21.3, 21.5, 21.6, 21.1. Private MB/min +75 (33 to 118) |

- **The first loss had a cause.**
  - Profiles of both builds in the same scene: 60 s of the world, 2 ms samples, `VICTORY_PROFILE`.
  - The merge's five recording threads spent 2,041 samples (2 % of theirs) in `HashSet<[u32; 3]>::insert` under
    `make_listed`.
  - That is `listed_made`'s set of every view made in the frame, which runs for about 21,000 views a frame on the
    threads that set the frame.
  - Fixed by `9b1fdd1`.
  - Nothing else stood out: the other differences between the profiles are inlining (`srv_copies` is `buffer_srv`'s
    own lookups, moved into a function).
- **The second comparison is undecided.**
  - Two of its runs matched `main`, and two were 3-4 fps slower.
  - In those two, more of the scene's loop ran at 17-19 fps instead of 22.
  - The Claude desktop app used about one core during the runs.
  - The memory growth figure is within what `main` itself has shown (515 MB/min in one earlier run).
- **Next:** another 5 or more pairs with the PC otherwise idle. If the merge is still slower, profile again. Look first
  at code the branch runs whatever its switches say:
  - diagnostics counters on the recording and submitting threads;
  - `watch.rs`'s fault path;
  - `shadow.rs`'s new change counters.

### `main`'s own measurements of the same ideas

These were measured before the merge, on `main`, by `VICTORY_AB=23,...`, 900 s runs.
- **Batching a fresh table's descriptor copies into one call** (`main`'s version of `TABLE_COPY_ONE`, not committed):
  frame -1.21 ± 0.54 and -0.68 ± 0.45 ms in two runs. Card idle behind the submitting thread -0.43 ms. This is why
  `main`'s version was dropped for this branch's.
- **`VICTORY_LIST_HOLDS`** (the list, not the slot, holds what its listed views show): frame -0.53 ± 0.44 and
  -0.34 ± 0.54 ms. In the series below: +0.09 ± 0.61. Not a default.
- **`VICTORY_CARD_AWAKE`** (on in the launchers): +0.30 ± 0.24 and +0.01 ± 0.27 ms. No effect; the launchers are left
  as they are.

### In-run A/B on the merge (4 of 10 runs done)

Each run is 600 s with `VICTORY_AB=23,<three switches>`, fitted against draws a frame from phase 8 on. Phases with a
median frame over 115 % of the run's are left out. Values are ms of frame with the switch on.

Three switches give eight combinations, and 14-18 phases were used per run, so each effect rests on few phases and
assumes the effects add. **Treat these as a first pass.**

| Run | Switch | Frame | Preparing (submitting thread) | CPU ms a frame |
|---|---|---|---|---|
| 1 | `TABLE_COPY_ONE` | **-2.61 ± 0.53** | -0.23 ± 0.40 | **-49 ± 11** |
| 1 | `REFRESH_MEMO` | **-2.62 ± 0.50** | -0.52 ± 0.38 | **-61 ± 10** |
| 1 | `DYN_BLOCKS` | +1.06 ± 0.50 | -0.07 ± 0.38 | +5 ± 10 |
| 2 | `LIST_HOLDS` | +0.09 ± 0.61 | +0.81 ± 0.43 | +12 ± 11 |
| 2 | `VIEW_STAMPS` | +1.07 ± 0.61 | +0.49 ± 0.43 | +16 ± 11 |
| 2 | `LISTED_KEEP` | +0.33 ± 0.66 | -0.97 ± 0.47 | -22 ± 12 |
| 3 | `BIND_DIRTY` | +2.19 ± 0.81 | +1.16 ± 0.58 | +62 ± 14 |
| 3 | `BIND_SCRATCH` | -3.45 ± 1.42 | -2.28 ± 1.01 | -66 ± 24 |
| 3 | `SHADOW_MEMO` | +3.24 ± 1.31 | +2.17 ± 0.93 | +78 ± 23 |
| 4 | `SHADOW_RING` | -2.41 ± 1.82 | +0.18 ± 0.58 | +8 ± 17 |
| 4 | `WATCH_RUN_TOLD` | +2.62 ± 1.68 | +0.93 ± 0.53 | +11 ± 16 |
| 4 | `SPIN_LESS` | **+13.72 ± 2.05** | -1.20 ± 0.65 | +4 ± 19 |

What they say so far:
- **`REFRESH_MEMO` and `TABLE_COPY_ONE` are the clearest gains** of the round: both cut frame and CPU. They are the
  first candidates for defaults. Next, confirm each alone (`VICTORY_AB=23,<one switch>`), with captures and once with
  `VICTORY_D3D12_DEBUG=1`.
- **`SPIN_LESS` costs the frame heavily** (the run's mean frame was 57 ms against about 47 in the others). Its
  learnt spins and parks probably delay a wake the title's chain waits for. Check this before any other work on it.
- **`DYN_BLOCKS`, `BIND_DIRTY`, `SHADOW_MEMO` and `VIEW_STAMPS` lean worse.** `BIND_SCRATCH` and `SHADOW_RING` lean
  better, with wide intervals. Run 3's three are entangled: re-run them one or two at a time.

Not measured yet:
- `RELEASE_BESIDE`, `FENCE_WAIT_EXACT`, `HLE_FAST_WAIT`;
- `XASYNC_SHARDS`, `XTASK_TIMER`, `XTASK_MONITORS_ARC`, `XTASK_LEAN`, `HLE_FAST_THREAD`, `XASYNC_WAIT_GONE`;
- `IO_UNLOCKED`, `DSTORAGE_BATCH`, `SWEEP_BESIDE`;
- `DEFERRED_ROOM` (with `=adapt`) and `SUBMIT_ROOM`;
- `GUARD_OPEN_KB`, `GUARD_ADAPT`, `GUARD_BATCH`;
- the `MAP_*` switches;
- `ASYNC_SUBMIT` and the switches that go with it;
- the read-once switches;
- the delays `PAD_TITLE_SUBMIT_US` and `PAD_HLE`.

## When this is picked up again

1. Settle the defaults comparison against `main`: 5 or more pairs, the PC otherwise idle. Profile again if the merge
   is still slower.
2. Confirm `REFRESH_MEMO` and `TABLE_COPY_ONE` one at a time, with captures, and make them the defaults if they hold.
3. Find why `SPIN_LESS` slows the frame.
4. Measure the rest, at most two switches a run, and fewer runs than planned here: the busiest threads first.
5. Merge into `main` (a fast-forward from here), with one commit for each default made and a `CHANGES.md` section.
