# 14 — Every host-queue path, the submit tail, and a send-thread design for this tree

Local code reading only, at `4d19562` (clone `this repository`). Every file:line below was
**verified by reading the code** unless it is marked *inferred*. No web sources: fork claims (El1xr
`VICTORY_SEND_THREAD` a8c53e9740, tapin d86d0ebb) come from BRIEF.md and were not re-checked here.

Note on names: the brief says `HostQueue`; in this tree the type is `Host` (`crates/victory-gpu/src/host.rs:39`),
and the submission lock is `Host::submitted: Mutex<u64>` (host.rs:44), taken in `Host::submit` at host.rs:5751.
`host/send.rs` already exists but has nothing to do with a send thread: it is `VICTORY_SEND_OWN` (each
submission's bytes for card copies taken into memory of their own).

---

## 0. What the Host owns, and the other queues in the process

`Host` (host.rs:39-60) owns **one** command queue: `queue: ID3D12CommandQueue`, created DIRECT, normal priority
(host.rs:1054-1057), **one** fence `fence` (host.rs:1058) and **one** auto-reset event `event` (host.rs:1059), which
is "only waited on under `submitted`" (host.rs:61-62). The swap chain is created on that same queue
(`CreateSwapChainForHwnd(&self.queue, …)`, host.rs:9628).

The other queues are each their own, with their own fence, so they do not order against the host queue:

| Queue | Where | Type | Production? |
|---|---|---|---|
| Relay fetch queue (`RelayFetch::queue`) | host.rs:4821-4873 (`make_relay_fetch`) | COPY, HIGH priority | yes, only with `VICTORY_RELAY_COPY=1` (the launcher sets it, play-nvidia.ps1:41) |
| `Aside` (residency "mapped" probe) | host.rs:265-343 (`mapped`) | COPY | yes, with `VICTORY_WAIT_RESIDENT` |
| Card-awake | host/awake.rs:150-211 | COMPUTE | yes, `VICTORY_CARD_AWAKE=1` (launcher sets it, play-nvidia.ps1:42) |
| Texture upload-ahead | texture/ahead.rs:159-253 | COPY | yes, `VICTORY_UPLOAD_AHEAD=1` (launcher, play-nvidia.ps1:47) |
| Neutral 1x1 texture | descriptor/host.rs:380-412 | COPY | once at start, waits for itself |
| In-place probe | inplace.rs:646-700 | DIRECT | diagnostics probe, own queue |
| Shader-crate harness | victory-shader/src/emit/host.rs:941-948, 1445-1450 | own | test harness |
| replay/, indirect/bench.rs, tiles.rs tests, indirect.rs tests, stamps.rs test | — | own | tests / `victory replay` tool |

`crates/victory-hle` and `apps/` contain no D3D12 queue use (grep: only `apps/victory/src/replay.rs`, the replay
tool). `dxgi.rs` is the *title-facing* fake DXGI (adapters, outputs, modes); it has no host `Present`. The host
`Present` is in host.rs:9587.

---

## 1. Every place that puts work on the host queue or touches the submission fence

"Lock" = whether `Host::submitted` (the submission lock) is held at that point.

### 1a. Work put on `Host::queue` (DIRECT)

| # | File:line | What | Thread(s) | Lock | Fence |
|---|---|---|---|---|---|
| Q1 | host.rs:5995, 5999, 6001 | **late path** of `submit`: `ExecuteCommandLists` per part (`cuts`), then the compare list, then `Signal(&self.fence, *submitted)` | the submitting thread (see "who submits" below) | **held** | host fence, value reserved at 5979 |
| Q2 | host.rs:6057, 6059, 6064 | **non-late path**: per group ECL, compare, `Signal` + `SetEventOnCompletion` + `WaitForSingleObject(INFINITE)` (6073) | submitting thread / any `execute()` caller | **held** | host fence, value at 6053 |
| Q3 | host.rs:4664 | `card_before`: the **sync list** of copies in the card's memory (sends of changed ranges + rehash passes) | submitting thread (inside `submit`, stage "copies in the card's memory") | **held**, and `QUEUE_ORDER` held (taken 4540, dropped after the ECL) | none (rides ahead of Q1/Q2 lists) |
| Q4 | host.rs:5326-5335 | `card_back` (non-relay copy-back of flagged pieces): ECL, `card_sent`, `*submitted += 1`, `Signal`, `SetEventOnCompletion`, wait | submitting thread (non-late `submit`, 6147) or whoever runs `settle` without the relay (5642) | **held** (`submitted: &mut u64`) | host fence, own value |
| Q5 | host.rs:5031-5036 | relay fetch **on the drawing queue** (`VICTORY_RELAY_COPY` off): ECL under `QUEUE_ORDER`, `card_sent`, `Signal(&fence /*relay's own*/, sent)` then wait | `victory-relay` thread (`relay_worker` → `relay_land` → `relay_card_back`) | **not held** ("the thread that lands flights never takes it", host.rs:3586) | relay's own fence |
| Q6 | host.rs:4431 | `card_sent`: `Signal(&clock.fence, n)` on the host queue, under `clock.state` | whoever just sent (Q1, Q2, Q4, Q5) | as caller | card-clock fence (host.rs:776-822) |
| Q7 | tiles.rs:557 | `UpdateTileMappings` on `host.queue()` (host.rs:8921) | submitting thread, inside `run_deferred` Step::Host (texture.rs:1006-1007, 1165-1167 → resource.rs:2805/2818 → tiles.rs:360/395) | **held** | — ; only with `VICTORY_LEVELS_ON_DEMAND=1` (off by default, tiles.rs:49) |
| Q8 | host/upcheck.rs:502-503 | up-copy check `run`: ECL + `Signal(own fence, 1)` + wait | submitting thread at rest (`upcheck::at_rest`, host.rs:5805/5815) | **held** | own fence; diagnostics (`upcheck::on()`) |
| Q9 | host.rs:9587 | `swap_chain.Present(0, 0)` (the swap chain is on the host queue) | the title's presenting thread (queue.rs `present` → `show` → `Host::present_over`), or `victory-submit` with `VICTORY_ASYNC_SUBMIT=1` | **not held** (holds `presenter` mutex) | — |
| Q10 | host.rs:9471 | `ResizeBuffers` (queue-affecting: needs nothing in flight) after `settle_now(WHY_SYNC)` | presenting thread | not held | — |
| T1 | host/stamps.rs:168-176 | test: ECL + Signal host fence + wait | test | held | host fence |

`CopyTileMappings`: **never called** in production (only listed as not-recorded in replay/record.rs:1013-1014).
`ID3D12CommandQueue::Wait`: **never called** on the host queue (title fence waits are CPU-side, `Late::Signal` /
`ValueWait`). No "defrag reads" exist in this tree (grep `defrag`: none).

Queue-adjacent calls with no ordering effect: `GetTimestampFrequency` (host.rs:6084, 6094), `GetClockCalibration`
(stamps.rs:87, 140), spans (host/spans.rs:140).

### 1b. Waits on / reads of the host fence (`Host::fence`)

| # | File:line | What | Thread | Lock |
|---|---|---|---|---|
| F1 | host.rs:5596-5606 | `settle` (non-relay): `SetEventOnCompletion(*submitted, self.event)` + wait | any settler | **held** |
| F2 | host.rs:3536-3540 | `late_helper`: `SetEventOnCompletion(line.target, own event)` + wait, then takes the lock and settles (3543-3549) | `victory-late-wait` | not held while waiting |
| F3 | host.rs:3706 | `relay_worker`: `GetCompletedValue()` → `landable(fences, completed)` | `victory-relay` | not held |
| F4 | host.rs:3735-3738 | `relay_worker`: `SetEventOnCompletion(target = first flight's fence, own event)` + wait | `victory-relay` | not held |
| F5 | host.rs:6065, 5330 | the non-late and `card_back` waits (with Q2/Q4) | submitting thread | held |

Other fences polled: card clock (host.rs:809), awake (awake.rs:203-215), aside (337-338), relay fetch fence
(5022-5023, 5038), upcheck (503), texture ahead (ahead.rs:251-253) — all their own.

### 1c. Readers of "submitted" counters

- `*submitted` (the lock's value): only `submit`, `card_back`, `settle`, `send_late` (`*target = *submitted`,
  host.rs:5464) and `execute_own` (5520), all under the lock. `host.submitted` is locked at host.rs:3437
  (`settle_now`), 3543 (`late_helper`), 5751 (`submit`), stamps.rs:168 (test).
- `Line::target` (host.rs:2879-2880): "the value signalled on the host's fence behind the last flight"; set by
  `send_late`/`execute_own`; read by `late_helper` (3528, 3546) and by the relay's direct-queue fetch as `ahead`
  (host.rs:5017-5020: *"those in the line by now have been given to the queue"* — an assumption a send thread
  breaks unless the fetch goes through the same FIFO, see §3).
- `Flight::fence` (2850-2855) per flight, read by `relay_worker` (3697-3707).
- `STARTED` / `FINISHED` (host.rs:102-103): STARTED is incremented during preparation (5825), FINISHED only after
  completion (6106, 5219 relay landing, 5680 settle). Readers: `retire`/`retire_resource` (492-525),
  `submissions()` (486) → pool.rs:101/559, descriptor/host.rs:294/342/2269/2455/2466, draw.rs:2623-2625,
  book.rs:601; present slot reuse `flown <= FINISHED` (host.rs:9507); card_steps.rs:1460 (test assert). All are
  conservative (completion-based): **a send thread changes none of them.**
- `QUEUE_ORDER` (host.rs:2721-2728): number of sends of changed ranges to card copies "on the queue"; held from
  taking until the list is on the queue (4540 → 4664) and while the relay's direct-queue fetch goes on (5031-5033).

### 1d. Who calls `submit` (and so Q1-Q4, Q7, Q8)

All through `Host::execute` (non-late, 5402), `execute_late`/`execute_parts`/`send_late` (late, 5414-5503) or
`execute_own` (late, the present copy, 5505):
- the title's thread that calls its queue's ExecuteCommandLists (queue.rs:578 → 165/171/246/639);
- `victory-late-wait` through `crate::queue::release_held` (host.rs:3532, 3552 → queue.rs:392/399);
- the presenting thread: `execute_own(copy)` / `execute(&[copy])` (host.rs:9565, 9570);
- `victory-submit` with `VICTORY_ASYNC_SUBMIT=1` (queue/behind.rs:544, 556) — off in the launcher
  (`VICTORY_THIN=0`, play-nvidia.ps1:46; behind.rs:638-648);
- synchronous helpers: pipeline/host.rs:1580, capture.rs:519, descriptor/host.rs:5554, card_steps.rs:1352,
  texture/ahead.rs:409 (some are tests).

All of them serialize on `submitted`, so **every host-fence value is reserved and its work queued under that one
lock, in increasing order** — the invariant a send thread must keep.

### Default configuration that matters (verified)
`VICTORY_RELAY` defaults on (shadow.rs:962-970) → `late_stage()` 3 (host.rs:2583-2598) → **the late path (Q1) is
the hot path**, with `late_free_present` (present copy as a flight) and `relay_exact`. The launcher sets
`VICTORY_RELAY=2`, `VICTORY_RELAY_COPY=1` (fetches on the copy queue, so Q5 is not taken), `VICTORY_CARD_STEPS=2`,
`VICTORY_CARD_AWAKE=1` (play-nvidia.ps1:39-42). `VICTORY_GPU_TIMING` forces stage 0 (host.rs:2586).

---

## 2. The tail of `submit` a send thread would take over

`prepared` is taken at 5962; `stage.next("submit: sending")` 5963. The frame line's "**sending the lists**" is
`SPLIT[5]` = from `split.part(15)` (5961) to `split.part(5)` (6012) (`split_line`, host.rs:7762+, `ms[5]`). That is
the brief's 1.9-2.2 ms/frame. Q3 (card_before's sync ECL) is inside `SPLIT[4]` ("copies in the card's memory").

### Common prologue (both paths), diagnostics only
- 5966 `stamp = stamps::take()` — slot in the timestamp ring (atomic `NEXT`, stamps.rs:49-55).
- 5968-5975 stamps' ahead/behind lists inserted around `lists`; `firsts` and `compare_at` shifted.
- 5977 `sending = crate::timeline::ticks()`.

### Late path (host.rs:5978-6034)
```
5979  *submitted += 1;                                 // reserves the value (under the lock)
5981-5988  span_lists() (diagnostics) inserted          // ring slot, host/spans.rs:77-102
5989  (lists, compare) = lists.split_at(compare_at)
5990  cuts = parts → firsts                            // each part its own ECL call
5992-6002 unsafe { for each cut: ECL(lists[from..to]); if compare: ECL(compare);
                   signalled = queue.Signal(&fence, *submitted) }
6003  awake::sent(&self.device)                        // timestamp for the card-awake thread (awake.rs:88-102)
6005  timeline::sent(sending, *submitted, stamp)       // diagnostics: Kind::Sent event
6006  self.card_sent()                                 // Q6: clock-fence Signal on the queue + idle bookkeeping
6007  stage.next("submit: noting what is in the air")
6008-6010 if signalled is Err → fail("a submission sent ahead could not be followed by a signal")
6012  split.part(5)
6013-6018 back = picked::with(declared, picked.written); texture_back_ranges; writes   // CPU state only
6019  SUBMISSION_US[0] += prepared - started - settled
6020-6022 submitting(0,0); copystat::submission_ends(lock)
6023-6030 Sent { number: this_submission, card, back, own, texture_back_ranges, writes }
6031-6033 batch.give_back(); working(was_working); return Some((submitted /*guard*/, sent))
```
Then `send_late` (5444-5503) / `execute_own` (5505-5543), **still under the lock**: pushes `Late::Run(Flight { fence:
*submitted, … })` and the bottom-of-pipe writes into `LINE`, sets `line.target = *submitted`, notifies
`RELAY_MOVED` (and `LINE_MOVED`), may settle / `relay_wait` (WHY_WRITES, WHY_READ, WHY_MOST), drops the lock, and
`land()`s.

**What the tail reads after sending:** only `*submitted` as a number (known before the ECL), and CPU-side
data (`declared`, `picked`, `runs[..].deferred()`, `card`, `own`, timings). Nothing reads queue or fence state.
`line()` is touched only by `send_late` afterwards, and it does not need the Signal to have been issued: the
relay and late-wait threads wait with `SetEventOnCompletion(value)`, which works for a value not yet signalled.

### Non-late path (host.rs:6035-6189)
```
6036  (lists, compare) = split; 6038-6051 groups (one per run with VICTORY_GPU_TIMING, else one)
6052  submitting(2, …)
6053-6094 for each group: *submitted += 1; ECL(group); last group: ECL(compare);
          card_sent(); waited = Signal(...).and_then(SetEventOnCompletion(*submitted, event));
          timeline::sent; Ok → WaitForSingleObject(event, INFINITE); Err → warn (no wait)
          + VICTORY_GPU_TIMING per-list reports
6106-6107 FINISHED.store(this_submission); bury(this_submission)
6108-6128 SUBMISSION_US, "slow host submission", GetDeviceRemovedReason → fail
6139-6150 card_back (Q4: sends and waits again), hand_back, card_done
6164-6171 read_backs + bottom-of-pipe writes; log_messages
6181-6185 relay: shadow::relay_fetched(*QUEUE_ORDER)  — "nothing is in the air now"
```
Everything after the wait depends on the card having finished, so the non-late path gains nothing from a send
thread; it only has to stay ordered with it.

### What has to move with the send, and what must not
Move to the send thread (queue calls and what has to stand *behind* them on the queue):
- the ECL calls (per part + compare), the `Signal` of the reserved value, `card_sent()` (it is itself a queue
  `Signal`, Q6, and must stand behind the lists), and `timeline::sent` (so the Sent event spans the real ECL);
- error handling: `fail(...)` on a failed Signal, from the send thread.

Keep on the submitting thread, under the lock, in push order: `*submitted += 1`, `stamps::take()`/`stamps::lists`
and `span_lists()` (ring slots; they must be taken in fence order), building the list vector, `awake::sent` (a
timestamp; either place is fine), all the `Sent`/stats/`return`, and `send_late`'s line push.

---

## 3. Who assumes the Signal (or the ECL) already happened when `submit` returns

Classified by verified reading. "OK" = works unchanged with a send thread *provided every host-queue op goes
through the same FIFO and every reserved value is eventually signalled*.

| Consumer | Assumption | With a send thread |
|---|---|---|
| `send_late` / `execute_own` → `Flight.fence`, `line.target` (5464-5476, 5520-5533) | value will be reached | OK: waits use `SetEventOnCompletion` |
| `relay_worker` (3697-3743) | fence monotone; `landable` by `GetCompletedValue` | OK if all host-fence Signals are issued in value order (FIFO + lock) |
| `late_helper` (3500-3555) | `line.target` will be reached | OK |
| `settle` relay branch → `relay_wait(line empty)` (5559-5569, 3587-3627) | landings follow completion | OK (transitively waits for the send) |
| `settle` non-relay (5596) | `*submitted` signalled | OK (event fires when signalled) — but would hang forever if a Signal failed and nobody `fail`ed |
| **`card_before` sync list (Q3, 4664)** | **its list is on the queue ahead of this submission's lists AND behind the previous submission's** (card_steps.rs:43 "they are all ahead of our list on the queue"; `QUEUE_ORDER` doc 2721-2727) | **must go through the FIFO**; issued directly it would run ahead of the previous submission still in the FIFO and overwrite card copies that submission reads |
| **relay fetch on the drawing queue (Q5, 5017-5036)** | `ahead = line().target`: "those in the line by now have been given to the queue"; `after = *QUEUE_ORDER` at ECL | **must go through the FIFO** (pushed under `QUEUE_ORDER`, as now). With `VICTORY_RELAY_COPY=1` (launcher) the fetch is on the copy queue after its flights *completed*: OK |
| **`card_back` (Q4)** | Signals the host fence itself (`*submitted += 1`) | **must go through the FIFO**, else the fence goes backwards on the queue (a direct `Signal(N+1)` ahead of a queued `Signal(N)`) |
| `card_sent` clock (Q6) | Signal behind the lists | part of each job |
| **Present (Q9)** | the present copy (`execute_own`, 9565) is on the queue before `Present` | **must wait** (or be a FIFO job). Brief: tapin d86d0ebb, without it device lost 5/5 starts, 0/46 with |
| ResizeBuffers (Q10) | nothing in flight | `settle_now` already implies landings; add a drain anyway |
| **UpdateTileMappings (Q7)** | the mapping is ahead of the list that writes the level, and behind earlier submissions (tiles.rs:18-27) | **must wait or go through the FIFO** (off by default) |
| upcheck::run (Q8) | at rest; its copy behind everything | FIFO job or drain (diagnostics) |
| card_steps (`Taken` list first in `runs`, 5786-5794) | ahead of the submission's lists on the queue | OK: it is in `lists` |
| retire / bury / pool / descriptor rings (STARTED/FINISHED) | completion-based | OK |
| `sweep` at "nothing flying" (5799-5821) | nothing runs | OK: flights stay in `LINE` until completed, and the FIFO can then hold no flight |
| present slot reuse (9506-9514) | `FINISHED` | OK |
| spans ring "long done" (spans.rs:91-92) | ring of `SPANS` submissions | OK (FIFO depth ≈ 1) |
| `crate::shadow::relay_fetched(*QUEUE_ORDER)` (6184, 4974-4983) | "nothing in the air" / next fetch behind | OK with the FIFO |
| replay recorder `VICTORY_RECORD` (replay/record.rs:1006-1007, 1913-1926) | hooks the host queue's ECL and snapshots at the call | *inferred* risk (snapshot taken later than prepared); keep the send thread off with it |
| timeline report (report.rs:286-295, 440-465, 549) | the idle chain walks back from the `Run.thread` that sent | `Kind::Sent` moves to the send thread; the chain then goes through its condvar wait and the wake from the submitting thread (*inferred*: std's Condvar uses `SleepConditionVariableSRW`/`WakeConditionVariable`, which timeline/hooks.rs wraps when imported). Check the first timeline |

So the points that need "**wait until the send thread has sent up to N**" are exactly: **Present** (and
ResizeBuffers), **UpdateTileMappings**, and anything that issues a host-queue op without going through the FIFO.
Everything else either goes through the FIFO or waits on fence values, which already works for values not yet
signalled.

---

## 4. Recommendation

### One FIFO for the host queue, not per-path waits
Make **every** operation on `Host::queue` a job in one FIFO, served by one thread. Reasons:
1. All of today's ordering reasoning is "pushed under lock L ⇒ ahead on the queue" (`submitted` for host-fence
   values, `QUEUE_ORDER` for card-copy sends vs. relay fetches, card_steps' "ahead of our list"). With a FIFO,
   *push order = queue order*, so every one of those arguments stays true unchanged.
2. Host-fence values stay monotone on the queue automatically (they are reserved and pushed under `submitted`).
3. A path that is forgotten in a per-path-wait design is a silent GPU-order bug (a device lost, like tapin's 5/5);
   in a FIFO design it can only be *slower* (a wait on a fence value).
4. Waits are only needed for calls that are not ours to defer: DXGI `Present` (kept on the presenting thread
   because `Present` can block on frame latency and `GetCurrentBackBufferIndex` must see the previous `Present`)
   and `UpdateTileMappings` (rare; a drain is simplest in v1).

### Guarantees "every reserved fence value is signalled"
- A value is reserved (`*submitted += 1`) and pushed in the same critical section under `submitted`; pushing into a
  `VecDeque` cannot fail.
- `ExecuteCommandLists` returns nothing; only `Signal` can fail, and the job then calls `fail(...)` (host.rs:897,
  `-> !`, ends the run via the crash report or `abort`). The non-late path today only *warns* on a failed Signal
  (6064-6078); with the FIFO it must `fail` too, or its waiter would hang. (Small behavior change: a failed Signal
  there means a removed device, which the next check fails on anyway.)
- The thread body runs under `catch_unwind` and `fail`s on a panic, as `victory-submit` does
  (queue/behind.rs:665-676).
- If the thread could not be spawned, the switch reads off and everything is sent inline.

### Gating and A/B
- `VICTORY_SEND_THREAD=1`, **off by default**. `crate::toggled!` (switch.rs:24) is default-*on*; `asked_for!`
  (default-off, `VICTORY_AB`-aware) is a private `macro_rules!` in titlewrite.rs:45-63. Either move `asked_for!` to
  switch.rs with `#[macro_export]` next to `toggled!`, or write the function by hand the way `sync_after_ask`
  (host.rs:3452-3460) and `behind::on` (behind.rs:638-648) do: `crate::ab::pick(name)` first (diagnostics), then the
  variable.
- `VICTORY_AB=<s>,<switch>,…` (ab.rs): phases change at the title's present (`ab::presented`, called from
  queue.rs:1006 `frame_ends`); `ab::pick` reads an atomic bit, so the switch can flip between two pushes. The
  design below is safe under a flip: **"off" means "run inline only if the FIFO is empty and the thread idle"**,
  so a job never overtakes one already queued (no `leave()` hook like behind.rs:653 needed).
- Off automatically with `VICTORY_RECORD` (recorder), and either drain in tiles.rs or refuse with
  `VICTORY_LEVELS_ON_DEMAND=1`. `VICTORY_GPU_TIMING` already turns late off.
- A/B: `.\scripts\autotest.ps1 -Exe $gameExe -More @{ VICTORY_AB = '23,VICTORY_SEND_THREAD' }` (23 s phases per
  AGENTS.md). Compare per phase: frame median/p95, the split line's "sending the lists" (`ms[5]`) and "copies in
  the card's memory" (`ms[4]`), draws per frame, and the new send-thread stats; plus starts without device lost
  (the tapin criterion, 0/46).

### `windows` 0.62.2 Send/Sync (verified in `~/.cargo/registry/.../windows-0.62.2`)
`Cargo.lock`: windows 0.62.2, windows-core 0.62.2, windows-sys 0.61.2. In
`src/Windows/Win32/Graphics/Direct3D12/mod.rs`: `ID3D12CommandQueue` Send+Sync (8283-8284), `ID3D12Fence`
Send+Sync (11728-11729), `ID3D12CommandList` Send+Sync (8183-8184), `ID3D12GraphicsCommandList` Send (12429),
`ID3D12CommandAllocator` Send (8144), `ID3D12Device` Send+Sync (9619-9620), `ID3D12Resource` Send (14885);
`IDXGISwapChain3` Send+Sync (Dxgi/mod.rs:5835-5836). `HANDLE` is `HANDLE(pub *mut c_void)` (Foundation/mod.rs:5291),
**not** Send — which is why `Host` has `unsafe impl Send/Sync` (host.rs:63-66). So a `Job` holding
`Vec<Option<ID3D12CommandList>>`, `ID3D12Fence` and `Box<dyn FnOnce + Send>` is `Send` with no `unsafe impl`;
events stay with the waiters. The relay thread already uses `host.queue`/`host.fence` from another thread through
`host()` (`&'static Host`, Sync by the unsafe impl) — host.rs:3706, 3735, 5031-5036 — so the send thread can too.
Private fields and methods of `Host` (`queue`, `fence`, `card_sent`) are visible from a child module
`host/sender.rs` (`use super::*;`), as `host/send.rs` and `host/stamps.rs` already do.

### Minimal first version (sketch, tailored to the tree)

`crates/victory-gpu/src/host/sender.rs` (new; `mod sender;` next to `mod send;` at host.rs:3959):

```rust
//! What goes on the host's drawing queue goes through one line, in order, and with
//! `VICTORY_SEND_THREAD=1` a thread of ours makes the calls (off by default).
//! Push order is queue order: whatever was put in under a lock (`submitted`,
//! `QUEUE_ORDER`) stands on the queue in that order, as before.
use super::*;
use std::collections::VecDeque;
use std::sync::{Condvar, MutexGuard};
use std::time::Instant;

pub(super) enum Job {
    /// One ExecuteCommandLists per call, in order; then `card_sent` (the clock's
    /// signal behind them) and the host fence's `signal`.
    Lists {
        calls: Vec<Vec<Option<ID3D12CommandList>>>,
        signal: Option<u64>,
        clock: bool,
        #[cfg(feature = "diagnostics")]
        stamp: Option<usize>,
        failed: &'static str,
    },
    /// The relay's fetch on the drawing queue: its list, then its own fence.
    Fetch { list: Option<ID3D12CommandList>, fence: ID3D12Fence, value: u64 },
    /// Anything else on the queue, in its place (tile mappings, the up-copy check).
    Call(Box<dyn FnOnce(&ID3D12CommandQueue) + Send>),
}
const _: fn() = || { fn send<T: Send>() {} send::<Job>(); };

struct State { jobs: VecDeque<(u64, Instant, Job)>, pushed: u64, busy: bool }
static STATE: Mutex<State> = Mutex::new(State { jobs: VecDeque::new(), pushed: 0, busy: false });
static MORE: Condvar = Condvar::new();
static DONE: Condvar = Condvar::new();
/// The last ticket whose calls were made.
static SENT: AtomicU64 = AtomicU64::new(0);
/// Since the last line: jobs the thread sent, µs sending there, µs jobs stood in
/// the line, waits for sends, µs of those waits.
pub(super) static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

thread_local! { static OURS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn lock() -> MutexGuard<'static, State> { STATE.lock().unwrap_or_else(|e| e.into_inner()) }

/// Not with the recorder (it looks at memory when the call is made), nor
/// without flights (nothing is gained: every submission is waited for).
fn allowed() -> bool {
    late() && std::env::var_os("VICTORY_RECORD").is_none()
}

pub(super) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SEND_THREAD") {
        return on && allowed() && started();
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_THREAD").is_some_and(|v| v == "1") && allowed() && started())
}

fn started() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = host() else { return false };
        let worker = move || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
            // SAFETY: this thread's own priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            crate::cores::keep_on_fast_cores("victory-send");
            OURS.set(true);
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| serve(host))).is_err() {
                // Values reserved and never signalled: every wait for them would stand for good.
                fail(format_args!("the thread that sends submissions to the card panicked"));
            }
        };
        match std::thread::Builder::new().name("victory-send".into()).spawn(worker) {
            Ok(_) => { tracing::info!("lists go to the card from a thread of their own (VICTORY_SEND_THREAD=1)"); true }
            Err(e) => { tracing::warn!(error = %e, "no thread to send lists: the submitting thread sends them"); false }
        }
    })
}

/// Puts `job` in the line; its ticket. Off (or with the thread not there) the
/// calls are made here, but only when nothing stands ahead of them, so a flip of
/// `VICTORY_AB` never lets a job overtake one in the line.
pub(super) fn send(host: &Host, job: Job) -> u64 {
    let threaded = on();
    let mut state = lock();
    state.pushed += 1;
    let ticket = state.pushed;
    if !threaded && state.jobs.is_empty() && !state.busy {
        // SAFETY: as the callers' own calls were (closed lists, our fences).
        unsafe { run(host, job) };
        SENT.store(ticket, Ordering::Release);
        return ticket;
    }
    state.jobs.push_back((ticket, Instant::now(), job));
    drop(state);
    MORE.notify_one();
    ticket
}

/// Waits until the calls of `ticket` and all before it were made.
pub(crate) fn wait_sent(ticket: u64) {
    if SENT.load(Ordering::Acquire) >= ticket || OURS.get() {
        return;
    }
    let began = Instant::now();
    let _waiting = crate::timeline::span("waiting for the thread that sends lists");
    let mut state = lock();
    while SENT.load(Ordering::Acquire) < ticket {
        state = DONE.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    drop(state);
    STATS[3].fetch_add(1, Ordering::Relaxed);
    STATS[4].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// Waits until everything put in so far is on the queue.
pub(crate) fn drain() {
    let ticket = lock().pushed;
    wait_sent(ticket);
}

fn serve(host: &'static Host) -> ! {
    loop {
        let (ticket, queued, job) = {
            let mut state = lock();
            loop {
                if let Some(next) = state.jobs.pop_front() { state.busy = true; break next; }
                state = MORE.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        STATS[2].fetch_add(queued.elapsed().as_micros() as u64, Ordering::Relaxed);
        let began = Instant::now();
        // SAFETY: closed lists the pusher keeps alive until the value behind them is
        // reached (they are reset only after landing); our fences.
        unsafe { run(host, job) };
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        let mut state = lock();
        state.busy = false;
        SENT.store(ticket, Ordering::Release);
        drop(state);
        DONE.notify_all();
    }
}

unsafe fn run(host: &Host, job: Job) {
    match job {
        Job::Lists { calls, signal, clock, #[cfg(feature = "diagnostics")] stamp, failed } => {
            #[cfg(feature = "diagnostics")]
            let t0 = crate::timeline::ticks();
            for call in &calls {
                if !call.is_empty() {
                    // SAFETY: the caller's.
                    unsafe { host.queue.ExecuteCommandLists(call) };
                }
            }
            if clock { host.card_sent(); }
            if let Some(value) = signal {
                // SAFETY: our fence; values come in order (reserved and pushed under `submitted`).
                if let Err(e) = unsafe { host.queue.Signal(&host.fence, value) } {
                    fail(format_args!("{failed} ({e})"));
                }
                #[cfg(feature = "diagnostics")]
                crate::timeline::sent(t0, value, stamp);
            }
        }
        Job::Fetch { list, fence, value } => {
            // SAFETY: the relay's list and fence.
            unsafe { host.queue.ExecuteCommandLists(&[list]) };
            host.card_sent();
            if let Err(e) = unsafe { host.queue.Signal(&fence, value) } {
                fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e}, VICTORY_RELAY=1)"));
            }
        }
        Job::Call(call) => call(&host.queue),
    }
}
```

Call sites (each replaces the direct queue calls; the surrounding logic is unchanged):

```rust
// host.rs:5978-6010 — late path
if late {
    *submitted += 1;
    /* span_lists as before (5981-5988) */
    let (lists, compare) = lists.split_at(compare_at.unwrap_or(lists.len()));
    let cuts: Vec<usize> = parts.iter().filter_map(|&n| firsts.get(n).copied()).collect();
    let mut calls = Vec::with_capacity(cuts.len() + 2);
    let mut from = 0;
    for to in cuts.into_iter().chain([lists.len()]) { calls.push(lists[from..to].to_vec()); from = to; }
    calls.push(compare.to_vec());
    sender::send(self, sender::Job::Lists {
        calls, signal: Some(*submitted), clock: true,
        #[cfg(feature = "diagnostics")] stamp,
        failed: "a submission sent ahead could not be followed by a signal",
    });
    awake::sent(&self.device);
    stage.next("submit: noting what is in the air");
    #[cfg(feature = "diagnostics")]
    split.part(5);
    /* 6013-6033 unchanged */
}

// host.rs:6053-6078 — non-late path, per group
*submitted += 1;
let mut calls = vec![group.to_vec()];
if i + 1 == groups.len() && !compare.is_empty() { calls.push(compare.to_vec()); }
sender::send(self, sender::Job::Lists { calls, signal: Some(*submitted), clock: true,
    #[cfg(feature = "diagnostics")] stamp, failed: "a host submission could not be followed by a signal" });
// SAFETY: our fence and event, under the submission lock (a value not signalled yet is fine).
let waited = unsafe { self.fence.SetEventOnCompletion(*submitted, self.event) };
/* match waited { … WaitForSingleObject … } as before */

// host.rs:4664 — card_before's sync list (QUEUE_ORDER still held: order kept)
list.Close()?;
sender::send(self, sender::Job::Lists { calls: vec![vec![Some(list.cast()?)]], signal: None, clock: false,
    #[cfg(feature = "diagnostics")] stamp: None, failed: "" });

// host.rs:5326-5330 — card_back
list.Close()?;
*submitted += 1;
sender::send(self, sender::Job::Lists { calls: vec![vec![Some(list.cast()?)]], signal: Some(*submitted), clock: true,
    #[cfg(feature = "diagnostics")] stamp: None, failed: "what shaders wrote to the card's memory could not be fetched" });
self.fence.SetEventOnCompletion(*submitted, self.event)?;
/* wait as before */

// host.rs:5031-5036 — relay fetch on the drawing queue (only without VICTORY_RELAY_COPY)
let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
sender::send(self, sender::Job::Fetch { list: lists[0].clone(), fence: fence.clone(), value: sent });
let after = *order;
drop(order);
meanwhile();
fence.SetEventOnCompletion(sent, event)?;
/* wait as before */

// host.rs:9585-9587 — the present copy is on the queue before the swap chain presents
sender::drain();
let mut showing = crate::timeline::span("the host's Present");
let _ = p.swap_chain.Present(0, DXGI_PRESENT(0));
// and host.rs:9468: settle_now(WHY_SYNC); sender::drain(); before ResizeBuffers

// tiles.rs:556 — before UpdateTileMappings (rare; off by default)
crate::host::send_drain();   // pub(crate) fn send_drain() { sender::drain() }

// host/upcheck.rs:502 — drain() first, or a Job::Call (diagnostics)
```

Frame-line stats: add one line from `sender::STATS` ("lists sent by a thread of their own (VICTORY_SEND_THREAD):
N jobs, X ms sending, Y ms in the line, Z waits for sends, W ms") next to `split_line`.

Unit-testable core (*suggested*): make the line generic (`Line<J>` with a runner function), as queue/behind.rs does
with its test `T` jobs (behind.rs:862-1048), so the ordering, ticket and "inline only when empty" rules are tested
without D3D12: pushes from two threads keep per-push order; an inline push never runs ahead of a queued one; a
flip from on to off with jobs queued keeps queueing until empty; `wait_sent(t)` returns only after `t` ran.

### What the first version deliberately does not do
- No Present on the send thread (Present may block on frame latency; the next present reads
  `GetCurrentBackBufferIndex`). The presenting thread waits for at most the jobs ahead of the copy.
- No spinning; a condvar wake. The card has 10.7-13.3 ms/frame of slack (brief), so a wake latency of some tens
  of µs per submission (*inferred*) delays when the card starts, not the submitting thread. Measure `STATS[2]`
  (time in the line) before adding a spin.
- No recording of card-copy hash/compare passes on the thread (that is El1xr's separate
  `VICTORY_CARD_RECORD_SEND`; the 10.6 ms of card copies).

### Expected gain (inferred)
The frame line's "sending the lists" (SPLIT[5], 1.9-2.2 ms/frame per the brief) leaves the submitting thread,
plus the ECL part of card_before's sync list (inside "copies in the card's memory", size not measured here), minus
~43-64 pushes (a lock and some AddRefs each, µs) and the Present's wait for at most a job or two (~0.05-0.2 ms).
Net ~1.7-2.0 ms/frame of the submitting thread, and so of the frame while that thread is the limit. Same picture by
construction: the queue sees the same calls in the same order; only their CPU-side moment changes.

### Validation checklist
1. `cargo xtask policy`, `cargo test -p xtask --locked`, `cargo test -p victory-gpu` (the line's unit tests).
2. In-game, Series S 1080p, warm cache, `-NoSmoothMotion`: `VICTORY_AB=23,VICTORY_SEND_THREAD` via autotest;
   compare frame median/p95 against draws per frame per phase; "sending the lists" should go to ~0 in "on" phases.
3. Device-lost check: ≥ 20-40 cold starts with `VICTORY_SEND_THREAD=1` (tapin's 46-start criterion); also with
   `-Quality` (relay stage 1) and with `VICTORY_RELAY_COPY=0` (exercises the relay's direct-queue fetch job).
4. A timeline (`VICTORY_TIMELINE=<file>`, `VICTORY_TIMELINE_AT`, record.rs:467-474): Kind::Sent events on `victory-send`; check the idle-chain
   attribution in the report still reaches the submitting thread.
