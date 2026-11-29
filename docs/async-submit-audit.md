# Asynchronous submission: audit

Branch `cpu5/AA` (from `504d059`). This page answers four questions:

1. Which thread prepares a submission with the launcher's settings?
2. What does the title's thread still wait for, and which of those waits are
   needed?
3. Is `VICTORY_ASK_SHARED` safe, now that it is finished?
4. Can `VICTORY_ASYNC_SUBMIT`, `VICTORY_ASYNC_PRESENT` and `VICTORY_SEND_THREAD`
   be tried together?

Line numbers are those of this branch. Nothing here was run in the title. The
checks were a Windows type-check and unit tests (see the end).

Why this matters now (round 5, from the user's results page): a 3.41 ms delay on
the submitting thread made the frame only 0.99 ms longer. A second chain, most
likely the title's own threads, is nearly as long. Two chains of about equal
length gain more from running side by side than from shortening either one.

## 1. Who prepares a submission

`scripts/play-nvidia.ps1` first clears every `VICTORY_*` variable except the
four path variables (line 140). It then sets these, among others:

- `VICTORY_RELAY=2`, which also turns on `late` at stage 3 and so
  `late_free_present`;
- `VICTORY_CARD_STEPS=2`;
- `VICTORY_THIN=0`;
- `VICTORY_JOIN_PARTS=8`;
- `VICTORY_RELAY_COPY=1`;
- `VICTORY_JOIN_COPIES=1`;
- `VICTORY_UPLOAD_AHEAD=1`;
- `VICTORY_CARD_BUFFERS_MIN_KB=64`;
- `VICTORY_CARD_AWAKE=1`;
- `VICTORY_TITLE_PRIORITIES=0`.

It does not set `VICTORY_ASYNC_SUBMIT`, `VICTORY_ASYNC_PRESENT`,
`VICTORY_SEND_THREAD` or `VICTORY_ASK_SHARED`.

`behind::on()` (`queue/behind.rs:1049`) is true only with
`VICTORY_ASYNC_SUBMIT=1` or `crate::list::thin::wanted()`, and `VICTORY_THIN=0`
makes the second false. So in play:

- **The title's own thread prepares.** The title calls `ExecuteCommandLists`
  (`queue.rs` `execute`, line 644). That runs `submit_cut` (line 660, then 133),
  then `Host::execute_late` (line 165) and `Host::submit` (`host.rs:6258`). All
  of that runs on the title's thread inside its call: the submission lock, the
  card steps, the write-watch asking, the refreshes, the snapshots, the card
  copies and the sending. The 2026-11-28 notes name that thread: time-critical
  on processors 0-13, about 0.8 cores.
- **`VICTORY_JOIN_PARTS=8` does nothing here.** It is read only by the line's
  `Job::take_along` (`behind.rs:619`). Without the line, every part of a
  submission is prepared on its own.
- **The title's recording threads record the lists themselves.** With
  `VICTORY_THIN=0` the translation happens inside the title's command-list
  calls, on its recording threads.

With `VICTORY_ASYNC_SUBMIT=1` the work moves:

- The title's call only detaches the lists, puts them in the line and returns
  (`behind::submit`, `behind.rs:1137`).
- `victory-submit` prepares them, at above-normal priority (`behind.rs:1080`),
  through `Lane::serve`, `Job::go` and then `execute_late` or `execute_parts`
  (lines 747 and 759).
- `VICTORY_HELPER_PRIORITY`'s comment in `cores.rs` still says the preparing
  thread is time-critical. With the line it is not.

## 2. What the title's thread waits for

### a. `VICTORY_ASYNC_SUBMIT` off (the launcher)

Every wait inside `Host::submit` is a wait on the title's thread, because that
thread prepares.

| # | Wait | Where | Needed? |
|---|---|---|---|
| 1 | The submission lock: one submission at a time, from preparing to sending | `host.rs:6271` | Yes. Snapshots and declared ranges belong to each host copy, not to each submission. It is held by the title's other submitting thread or by the helper's `release_held` |
| 2 | Flights it reads from (`late_blocked`), with `RELAY=2`: only until the flights that write what it reads have landed | `host.rs:6306` (else `settle` at 6310) | Yes, and it is already exact. The card steps (`VICTORY_CARD_STEPS=2`) move most of these reads to the card (`host.rs:6293`) |
| 3 | The sweep: once every 1.5 s, everything in the air (`WHY_SYNC`) | `host.rs:6372` | No, not on this thread. The sweep needs a moment with nothing in the air, but nothing says the title must wait for it. It could be a task for the helper (not done) |
| 4 | Title bytes under flights' writes: the flights that declared them, up to three times (`settle_stale` → `relay_wait(WHY_STALE)`) | `host.rs:6434`, `6236` | Yes, and already exact |
| 5 | Card-result room low: everything (`WHY_MOST`) | `host.rs:6515` | Yes. The results ring is bounded |
| 6 | Helpers: waits for the joins (`batch.hand_last`, `batch.flush`); its write-watch asking waits for ranges others hold (`Asking::hold_all`) | `host.rs:6475`, `6486`, `6414` | Yes, as a whole. Their size is on the "helpers" frame line |
| 7 | The heaps' records round, at the end of preparing | `host.rs:6551` (`drop(heaps_synced)`) | Yes. The lists must not go before their descriptors are copied |
| 8 | `VICTORY_PAD_US` (diagnostics) | `host.rs:6561` | Not for play |
| 9 | After sending: everything, if the title asked for structure sizes (`WHY_READ`, `memory::asked_sizes`); until fewer than `late_most` (256) lists are in the air (`WHY_MOST`) | `host.rs:6007`, `6010` | Yes. The title polls the sizes; the bound caps the memory and slots held |
| 10 | What queues hold: after each submit, queue wait and CPU signal, `release_held` prepares and sends every part of any queue whose wait is now met, on the title's thread | `queue.rs:206`, `294`, `713`, `828`; `fence.rs:155` | **No.** Any thread may send those parts, as long as each queue's order is kept. Now behind `VICTORY_RELEASE_BESIDE` (section 5) |
| 11 | Memory-value waits inside 10 that no flight is known to meet (`value_met` → `late_met` → `settle_now(WHY_VALUE)`) | `queue.rs:346`, `559`; `host.rs:3753` | Yes, wherever they run. With item 10 moved, they run on the helper |
| 12 | Fences: `Signal` on a queue goes behind the flights (`late_signal`, no wait). A queue `Wait` goes into what it holds (no wait). A blocking `SetEventOnCompletion` with no event waits for **everything** in the air (`settle_for_fence`), and takes the submission lock first (`settle_now`) | `queue.rs:766`; `fence.rs:113-119`; `host.rs:3890` | The wait is needed, but only up to that fence's value. Now behind `VICTORY_FENCE_WAIT_EXACT` (section 5) |
| 13 | `before_sync` | `queue.rs:507` | Without the line it does nothing |
| 14 | Present: `release_held(false)` and `release_held(forces())` (forced waits), then `show`, then `present_over`. That path takes the presenter lock, prepares the copy as a submission of its own (`execute_own` → `Host::submit`, so items 1-9 again), waits for the send thread (`sender::drain`) and calls `swap_chain.Present`, which DXGI may block at its frame latency | `queue.rs:964`, `970`, `1066`; `host.rs:11027`, `11138`, `11162`, `11164` | The releases and the drain are needed: everything before the present must reach the card first, and without the drain the device was lost (tapin d86d0ebb). The swap chain's wait is DXGI's |
| 15 | Our synchronous submissions on a title thread (`Host::execute`: uploads, clears, texture read-backs and maps; `resource.rs`, `indirect.rs`, `descriptor/host.rs`, `texture/ahead.rs`): `before_sync`, then the submission lock, then everything in the air (`WHY_SYNC`) | `host.rs:5929`, `6298` | Yes, as they are built now. They read what earlier lists wrote |
| 16 | Thin lists | none: `THIN=0` | — |

### b. `VICTORY_ASYNC_SUBMIT=1`

The title's thread does not prepare any more. It still waits for these:

| # | Wait | Where | Needed? |
|---|---|---|---|
| 1 | The line's lock, at every call | `behind.rs` `Lane::push`, `push_behind` | Yes (short) |
| 2 | Room: more than `VICTORY_SUBMIT_DEPTH` (64) submissions in the line | `behind.rs:1166` | Yes. It is what bounds memory (see the measurements) |
| 3 | Present: without `ASYNC_PRESENT`, until the present before it has been done by our thread (`VICTORY_SUBMIT_FRAMES`, 1). With it, until at most `VICTORY_FRAMES_AHEAD` frames are not done | `behind.rs:1249`; `1234` | Yes: the bound on frames in flight |
| 4 | Drains (`before_sync` → `behind::drain`): everything in the line that is free to run must have been done | `behind.rs:1126`, from `fence.rs:113`, `host.rs:5929` (item 15 above) and `queue.rs:1011` (captures) | Yes for 15: our own submission must go behind the title's. A drain from a blocking fence wait could stop at the fence's signal, but it is rare |
| 5 | Blocking fence waits: the drain, then item a-12 | `fence.rs:113-119` | As a-12 |
| 6 | `release_held` and the queues' `Signal`/`Wait`: only a wake of the line (`queue.rs:321`, `behind.rs:1207`, `1218`) | — | No wait |
| 7 | With `VICTORY_THIN=1`: drains wait for recordings to be translated (`Lane::drain` → `Recording::wait`) | `behind.rs` `drain`, `list/thin.rs:219` | Yes |

### c. Measurements found in CHANGES.md

From "Measured" in CHANGES.md: RTX 5070, Series S 1080p, `scripts\ab.ps1`, four
pairs of runs, same build.

- Frame rate: `VICTORY_ASYNC_SUBMIT=1` against off gave **0.0 fps**
  (-0.6 to 0.7).
- Preparing time: **-3.3 ms** (-3.9 to -2.6).
- Private memory: **708 to 1,282 MB, that is +574 MB**. The text says "about
  1 GB more".
- Draws: only with it, "no free dynamic descriptor slots" appeared, and draws
  were dropped for it.
- Status: list item K2, rejected as a default.
- In-run phases are not a fair test. Switched on inside one run
  (`VICTORY_AB=10,...`), it looked 2-10 ms a frame faster, but it found the
  descriptor heap and the lines in flight as the run without it had left them.
- Research report 05 cites the same A/B as "+1 GB".

Read together with round 5: moving 3.3 ms off the title's thread changed
nothing. So that thread was not the only long chain. The new chain became
`victory-submit` plus the card.

What the line holds is what costs memory. Up to 64 submissions are detached:
their host lists, their upload memory and their dynamic descriptor slots stay
held until our thread prepares them and the relay lands them. A try of the
combination should start with `VICTORY_SUBMIT_DEPTH` at about 16-24, a frame's
submissions rather than two frames'. Watch "in the line when one was added" on
the line's frame line, and "tables asked, N refused".

## 3. `VICTORY_ASK_SHARED`: finished

Before this branch it was partial (see `docs/cpu-switches.md`): `ask_wanted`,
the warming thread and the audit of our writes were missing. They are done here.
It still acts only with `VICTORY_ASYNC_SUBMIT=1`: only the line gives a
submission a mark (`behind.rs` `set_ask_mark`).

### Our CPU writes into title memory after a list ran

A submission with mark M skips the kernel for a range only if some asking with
a number above M, and above the floors there, covered it (`stamps::serves`).
Any write of ours that the journal is not told of must therefore raise a floor
after its bytes are in. Every such writer:

| Writer | Path | Floor | Before this branch |
|---|---|---|---|
| Relay copy-back of card copies' pieces | `land.rs:625` (`piece_at`), and `landed_beside` notes the journal | `we_write` | yes |
| Shaders' bytes put back (waited copy-back, `card_back`, card merges) | `shadow.rs` `put_changed` (via `card_merge`, `card_merge_relay`, `copy_back`) → `host::write_mapped` | `we_write` at `put_changed` and `write_mapped` (`host.rs:10435`) | yes |
| Texture read-backs (`texback`) | `texback.rs` `write` → `host::copy_mapped(.., true)` | `we_write` in `copy_mapped` (`host.rs:10170`) | yes |
| Buffer read-backs (`HostList::defer_read_back`) | `host.rs` `read_backs` | `we_write` (`host.rs:4603`) | **no, added** |
| Bottom-of-pipe writes and value writes: a landing (`host.rs:5706`), a settle (`6193`), a waited submission (`6793`), a list without a host (`list.rs:2387`) | `queue::Written::write` | `we_wrote` (`queue.rs:886`) | **no, added** |
| `Step::Run` (its one kind: `CopyMemoryToMemoryX` when not made a buffer copy) | `list.rs` `copy_memory` closure | `run_wrote` (the floors of its destination). A step that does not tell still raises every floor (`wrote_unnoted`) | the floor of everything, at every step (lap: 49-50 a frame) |
| Title buffer copies (`Step::Copy`) at submission | `copy_mapped(.., true)`, and the journal through `watch::wrote` when an asking stands | `we_write`, or a journal note | yes |
| `bury` | drops objects only; writes no title memory | — | — |
| Fence values | not title memory | — | — |
| The card writing title memory in place (`crate::inplace`, UMA) | not a CPU write; outside the kernel's watch whatever the floors | — | unchanged, out of scope |

### Ported from ReZOnGithub/VIctory-lap 3dc581c (on c403372)

- **`VICTORY_ASK_WANTED`**: lap's `want`, `ask_wanted` and `ask_wanted_run`,
  on a thread of its own, `victory-ask-wanted`, every 2 ms. It runs only with
  `VICTORY_ASK_SHARED` on.
- **`VICTORY_WARM`**, the warming thread `victory-warm`: lap's `warm`,
  `warm_ask`, `warm_holds`, `warm_done` and `Work::warm` (3 submissions ahead).
  It differs from lap in three ways:
  - By default it only asks (`VICTORY_WARM_PARTS=1`).
  - Its refreshes (`=3`) run only while no submission holds the submission lock
    (`try_lock`). This tree keeps refreshes outside a submission under that
    lock (`host/warm.rs`).
  - It never touches view memory.
- **`run_wrote`**: lap's `run_begins`, `run_wrote` and `run_ends`.

Tests:

- `watch/stamps.rs`:
  - `our_own_writes_keep_older_askings_from_serving`;
  - `floors_too_many_are_kept_as_one`;
  - `wanted_pieces_are_asked_for_a_while_in_runs`.
  
  All six tests in the file pass on Linux in a scratch crate.
- `queue/behind.rs`: `the_next_submissions_are_told_of_once_while_one_is_done`.
- `host/warming.rs`: `spans_are_joined_by_copy`.

In the title, check with `VICTORY_REFRESH_CHECK=1` in an A/B. Compare these
frame lines:

- the ASK_SHARED line ("askings shared by submissions queued before them");
- "pieces wanted ...";
- "warming per frame ...".

## 4. `VICTORY_ASYNC_PRESENT` with the send thread, soft views and `PAD_US`

The question: can `VICTORY_ASYNC_SUBMIT` + `VICTORY_ASYNC_PRESENT` +
`VICTORY_SEND_THREAD` be tried together? Yes, with the one fix below.

**Order with the send thread.** With the line, the present is done by
`victory-submit` (`Job::Present` → `show` → `present_over`). In order:

1. The copy is sent as a flight (`execute_own`). Its sending is handed to
   `victory-send` like any other submission's.
2. `present_flown` records its number on the same thread. `Job::go` reads it
   (`FLOWN`, `behind.rs:786`).
3. `sender::drain()` (`host.rs:11162`) runs before `swap_chain.Present`.

So the copy is on the queue before the present, which is tapin's rule.

`ResizeBuffers` first settles everything and drains (`host.rs:11040`), on the
same thread, with no submission lock held. `Ahead` waits on `FINISHED`, which
only the landing thread moves (`host.rs:5716`). Nothing that moves it waits for
the title's thread or for the line, so neither can deadlock.

A frame whose present is forced past an unmet wait has everything before it
sent (`Lane::step`), so its landing needs only the card. The 2 s give-up is a
backstop, not part of the design.

**Found, fixed (no change in behaviour).** `Ahead::gone` kept every frame in
`sent`: only `Ahead::wait` let frames go, and only `ASYNC_PRESENT` calls it. So
with `VICTORY_ASYNC_SUBMIT=1` and `ASYNC_PRESENT` off, the queue grew by one
entry a frame for the whole run. `gone` now lets done frames go too
(`behind.rs:786`, test updated).

**Soft views (`VICTORY_SOFT_VIEWS=copies`).** A soft view's bytes are copied
from its section's pages when the submission is prepared (`xmem.rs`
`soft_read`). That read cannot crash: the section stays held while it copies,
whatever the title unmaps. But it reads the mapping of that moment. With the
line, and more so with frames ahead, that moment is up to n frames after the
title's call. The same holds for every byte the line refreshes, and for page
mappings in general (`behind.rs`'s header: "Map pages ... at once").

It is safe for memory the title reuses behind its fences: those are told when
the card has run the lists, never earlier. It is not safe for memory the title
reuses because a present has returned. With `FRAMES_AHEAD=2`, present N returns
once frames N and N-1 may still be not done. A title that keeps two frames of
memory paced by its presents would then write N-1's memory before N-1 was
prepared. Nothing in the code shows the title does that (Kelvaroq ran it on by
default), but it cannot be proved here.

Recommendations:

- Try `VICTORY_FRAMES_AHEAD=1` first. It is as safe as the line without
  `ASYNC_PRESENT`.
- With soft views, compare captures of scene cuts.
- In-place views (`UMA`, `CARD_MERGE`) refuse soft memory already.

**`VICTORY_PAD_US`** pads the thread that prepares (`host.rs:6561`). With the
line that is `victory-submit`, not the title's. A pad there reaches the title
only through the present's wait, which the "presents that returned early" line
shows as "waited for our thread". So a PAD_US run with the line measures our
chain, not the title's. Nothing to fix: compare its runs only with runs of the
same line setting.

**What a try of the combination should hold equal:** `VICTORY_SUBMIT_DEPTH`
(memory, see 2c), `VICTORY_FRAMES_AHEAD`, the cache state. Phases inside one
run do not work here (2c); use `ab.ps1` across launches.

## 5. Waits made shorter (switches, off by default)

- **`VICTORY_RELEASE_BESIDE`** (`queue.rs` `release_beside`,
  `release_after_call`; `host.rs` `release_beside`): item a-10.
  - After a title thread's submit, queue wait or CPU fence signal, the
    `victory-late-wait` helper looks at what queues hold, not the title's
    thread. With the relay that helper is otherwise idle.
  - Each queue's order holds as before: parts are taken out and sent under
    the queue's `held` lock, and a submit to a queue that holds anything goes
    behind it.
  - A present and a blocking fence wait still look first, on the title's
    thread.
  - Expected: the time the title's threads spend preparing other queues'
    parts moves to the helper. That is overlap, not less work. The frame line
    "what queues hold, looked at after the title's calls" says how many
    milliseconds that is.
- **`VICTORY_FENCE_WAIT_EXACT`** (`host/warming.rs` `fence_exact`,
  `fence_waits`): item a-12.
  - A title thread blocked on a fence with no event waits until the fence has
    its value, not until every flight has landed. It also no longer waits for
    the submission lock.
  - The signal lands in order behind the flights before it (`landable`), so
    everything the title can expect is in memory by then.
  - Relay only.
  - Frame line: "blocking fence waits of the title".

Not done: the sweep's wait (a-3, once every 1.5 s) and a drain that stops at a
fence's signal (b-4). Both are small or rare. Measure first.

## Checks

- `cargo check --locked --target x86_64-pc-windows-msvc -p victory-gpu`:
  14 warnings before, 14 after.
- With diagnostics: 7 and 7.
- Lib test with diagnostics: 8 and 8.
- Clippy: no new warnings.
- `cargo xtask policy`: passes.
- `watch/stamps.rs` tests: run on Linux.
- Not run in the title.
