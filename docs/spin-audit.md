# Where our threads spin or poll

About 8.7 of the Ryzen 7 7700's 8 cores are busy, and the title's own threads are nearly as long as our submitting
thread. So CPU that a thread of ours burns while it waits is taken from the title. This page lists every place in
the workspace where a thread of ours, or a title thread inside our code, waits awake or polls. Audited on
`CPU-WORK-2` at 4e80106 (branch `cpu7/CD`). Nothing here has run in the title.

**Estimates.** They assume a 44 ms frame (23 fps) and the launcher's settings. Where no run has measured a site, the
estimate is a range. The new frame line measures the sites marked **counted**:

```text
waiting awake per frame (VICTORY_SPIN_LESS is ..., VICTORY_SPIN_US ...): the guards' lock N spins X us (N got what they waited for), N parks X ms, N wakes; changes of mapping ...; faults waiting for another thread's open ...; the card kept awake: N sends of N dispatches; GameInput: N polls, X ms of them (every N ms, VICTORY_INPUT_POLL_MS)
```

## Sites that run by default

| Site | Where | Waits for | Spins | How often | CPU a frame (estimate) | Cut |
|---|---|---|---|---|---|---|
| **Guards' lock** (counted) | `watch.rs` `take_guards` | The guards' mutex. It is held a few µs at a time, about 6 ms of a frame in all | Up to 200 µs (`VICTORY_GUARD_SPIN`), then sleeps | Every contended take. Callers: the title's write faults, our asking and refreshes, the relay's and landings' notes. About 775 lock rounds a frame (CHANGES.md) | 1-5 ms, mostly on the title's threads. The faults' wait was 10.6 ms a frame with the spin; part of that is the spin | `VICTORY_SPIN_LESS`: an adaptive spin, then sleep |
| **Mapping change** (counted) | `watch.rs` `change_over`, `change_done` | The end of a change of mapping (unmap + map, about 93 + 45 µs) | `change_over`: up to 2 ms awake. `change_done`: about 100 pauses, then 100 `Sleep(0)` (a busy loop when a core is free), then `Sleep(1)` up to 1 s | Texture fills, landings, puts and title faults that meet a change; mostly while the world streams | 0 to about 1 ms while streaming, about 0 otherwise | `VICTORY_SPIN_LESS`: an adaptive spin (up to 150 µs), then `WaitOnAddress`, woken by the change's end |
| **Open wait** (counted) | `watch.rs` `install` handler (`VICTORY_FAULT_UNLOCKED`, on) | Another thread's unlocked open of the same block (one `VirtualProtect`, about 5 µs) | Up to 100 µs, with a page query each round | Two threads faulting one block at once: rare | Under 0.1 ms | `VICTORY_SPIN_LESS`: an adaptive spin, then the lock path |
| **Card awake** (counted) | `host/awake.rs` (`VICTORY_CARD_AWAKE=1`, the launcher's) | Its own sends (2 ms each); at most two in flight | No spin. Each send is `ExecuteCommandLists`, `Signal`, `SetEventOnCompletion`, a wait and a wake. While quiet: `Sleep(2)` | About 500 a second, 22 a frame | 0.4-0.9 ms, plus 22 wakes a frame that preempt a busy core | `VICTORY_SPIN_LESS`: lists of 4 dispatches, so about 125 sends a second |
| **GameInput poll** (counted) | victory-hle `gameinput.rs` `Hub::start` | 8 ms sleep | About 244 `GetAsyncKeyState` calls and the pads each poll | 125 a second, 5.5 a frame | About 0.4 ms: 1% of a core (`hle-hot-calls.md`) | `VICTORY_INPUT_POLL_MS=<ms>` (8 if unset; A/B gives 16) |
| XMA decoder | victory-hle `audio.rs` `wake_decoder` | `park_timeout(2 ms)`, or an unpark when a voice is enabled or read | No spin. One pass over the voices each wake | 500 a second | Under 0.2 ms for the idle passes; decoding is real work | Not cut. The title moves its read blocks in memory, with no call of ours, so a longer park risks gaps in the sound |
| Heap-record early rounds | `descriptor.rs` `victory-heap-sync` | `wait_timeout(4 ms)` while submissions come | No spin. Each round asks the write watch about the heaps and reads the pages written | About 11 a frame | Real work, measured to cut the first submission's 8 ms wait | Not cut. `VICTORY_HEAP_SYNC_EARLY=<ms>` exists (read once; compare two launches) |
| std `Mutex` and `Condvar` | everywhere | Any of our locks | Rust's lock spins about 100 pauses before `WaitOnAddress` | Every contended lock | Small | — |

## Sites that do not spin by default

| Site | Where | Default | Notes |
|---|---|---|---|
| Helper pool spins | `shadow.rs` `spin`, `passes_hot_us`, `wait_spin` | All 0 | `VICTORY_PASSES_HOT` (+0.79 ms) and `VICTORY_WIDE_PROBE_US` (+1.02) were rejected for this reason. Helpers sleep on a condition variable |
| `victory-late-wait`, `victory-relay`, `victory-card-clock` | `host.rs` | event | `SetEventOnCompletion` and `WaitForSingleObject(INFINITE)`; one wake for each flight. The relay's `Sleep(1)` only runs if setting the event fails |
| Send thread, landing and `under` pools, texture hashing, read-back writer, upload workers, mapping threads, DirectStorage workers, `ask-next` | `host/sender.rs`, `land.rs`, `texture/`, `texback.rs`, victory-hle `xmem.rs`, `dstorage.rs`, `watch.rs` | condition variable | No timeouts, except `ahead::listed`'s 50 ms rounds (up to 1 s) and the DirectStorage workers' 2 s scratch release |
| `victory-submit` | `queue/behind.rs` `serve` | `VICTORY_ASYNC_SUBMIT` off | With it on: a 1 ms poll while the line stands at a value the CPU may write. Up to 1,000 looks a second |
| `victory-ask-wanted` | `watch.rs` | `VICTORY_ASK_WANTED` off | With it on: a round every 2 ms while anything is wanted, so 500 kernel-asking rounds a second. If `VICTORY_AB` turns it off, it keeps waking every 2 ms and does nothing |
| `victory-ask-early`, `victory-warm`, `victory-sweep` | `watch.rs`, `host/warming.rs`, `host/sweep_beside.rs` | off | Sleeps, or a timeout of a few ms, while on |
| Fence waits | `host.rs`, `host/uma.rs`, `fence.rs` | event | `uma.rs` yields in a loop only if it has no event |
| DirectStorage retries, page lists | victory-hle `dstorage.rs` | on failure | `Sleep(1 << tries)`, and `Sleep(1)` up to 1.5 s for a page list the title has not filled yet |
| AMD-only waits on Intel | victory-loader `crash.rs` | — | A title `mwaitx` faults and yields. On a Zen 4 it runs natively, so it is the title's own spin |
| Diagnostics only | `titlecalls.rs`, victory-hle `pad.rs`, `host.rs` `pad`, `timeline/`, `popwatch.rs`, apps/victory `run.rs` | off | Deliberate delays and debugging aids |

The title's own waits are the title's: its `Sleep(1)` loop on DirectStorage's `IsComplete`, its fence polls, and its
waits on events and locks. They call the system directly (`hle-hot-calls.md`).

## The switches

All are off by default. `VICTORY_AB` can flip each while the title runs, in diagnostics builds.

- **`VICTORY_SPIN_LESS`** (`crates/victory-gpu/src/spins.rs`). A site's spin lasts what its waits take, learnt
  per site (`Adapt`):
  - twice the recent mean of the spins that ended their wait, plus 5 µs;
  - 5 µs once three spins in four run out;
  - the whole spin until one has ended a wait, and every 16th wait, so the mean can grow again.

  Then the waiter parks. The spin stays short where the wake usually comes within microseconds: the guards' lock
  (a hold is a few µs, and a sleeper on a busy machine is woken milliseconds late) and an open's wait (one
  protection change). It parks early where the holder is not running. The 13 ms waits in `guard_spin`'s note are
  where 200 µs went for nothing. A mapping change lasts about 140 µs, so its spin is capped at 150 µs. After that
  the waiter sleeps on `WaitOnAddress` and is woken at the change's end. That replaces 2 ms awake, or rounds of
  `Sleep(0)` and `Sleep(1)`. On the card-awake thread the switch sends lists of 4 dispatches.
- **`VICTORY_SPIN_US=<µs>`**. With `VICTORY_SPIN_LESS`, the most any site spins. Unset, each site uses its own:
  `VICTORY_GUARD_SPIN` (200), 150, 100. With `VICTORY_AB`, it alternates between its value (20 if none) and unset.
- **`VICTORY_INPUT_POLL_MS=<ms>`**. The GameInput poll interval, 1 to 100. A longer interval adds half of itself,
  on average, to input latency.

## What saves where, and what to check in the title

| Switch | Saves on | Check |
|---|---|---|
| `VICTORY_SPIN_LESS` (guards, open) | The title's faulting threads, our submitting thread, the relay and landing threads | "µs spun" falls and "got what they waited for" stays high. The faults' wait ("ms waiting for the guards") must not rise |
| `VICTORY_SPIN_LESS` (changes) | Texture fills on the submitting thread, title faults that meet a change, landings | While the world streams: "µs spun" falls, and parks and wakes appear. No texture fill is cut short. No stale copy with `VICTORY_REFRESH_CHECK=1` |
| `VICTORY_SPIN_LESS` (card awake) | Total CPU (`victory-card-awake`) | Sends fall from about 22 to about 5.5 a frame. The card's clock line must stay as busy, and the frame no slower |
| `VICTORY_INPUT_POLL_MS` | Total CPU (the poll thread) | Polls fall by half at 16. Input still feels the same |

Run `VICTORY_AB=23,VICTORY_SPIN_LESS`, then `VICTORY_AB=23,VICTORY_SPIN_LESS,VICTORY_SPIN_US` with
`VICTORY_SPIN_LESS=1` set, then `VICTORY_AB=23,VICTORY_INPUT_POLL_MS`. Use 600 s runs fitted against draws a frame.
Two things must hold:

- **The frame time must not rise.** A parked waiter on the title's chain adds its wake latency.
- **Total CPU should fall:** the "the process ran X ms user + Y ms kernel" part of the frame account line.

The thread meter (every sixth memory line) shows the cycles of `victory-card-awake` and of the GameInput thread.
The GameInput thread is unnamed and starts in our own executable.
