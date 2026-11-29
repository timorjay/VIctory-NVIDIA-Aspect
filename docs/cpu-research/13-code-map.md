# 13: Code map of the submitting thread's refresh and card-copy work

Source: local clone `this repository` at `4d19562` ("CHANGES.md, docs: the CPU list's second round").
I only read code here. No web, no runs. Every file:line below was checked by reading the file.
**[V]** = verified in code. **[I]** = my inference (not measured). Cost numbers in quotes are copied from code comments,
with the run they name.

Paths are relative to `crates/victory-gpu/src/` unless they say otherwise.

---

## 0. Findings, ranked (short form)

1. **[V] The helpers' job queue is shared with the relay thread's copy-back work, and the submitting thread runs whatever
   is in it.** `wide()` (shadow.rs:1702-1753) pushes onto one global FIFO (`Workers.jobs`, shadow.rs:1627). The
   submitting thread then drains *every* queued job, not only its own (shadow.rs:1738-1746), and sleeps on a condvar
   until its own last job is done (1748-1752). The relay thread's landing (`find_all` → `wide`, shadow.rs:1842/1931;
   `card_back` merges → `wide_run`, host.rs:5375) uses the same queue and the same 4 helpers. So the 12.6 ms/frame
   copy-back competes with the refreshes for those helpers. While the submitting thread drains, it can pick up the
   relay thread's 1 MiB compare jobs (`WIDE_JOB`, shadow.rs:1786). [I] Likely a large part of "waiting for helpers"
   inside the 13.9 ms. No counter measures it today.
2. **[V] On this CPU the helpers run at normal priority against the title's 13 "highest" threads.**
   `wide_threads()` = logical/4 clamped 2..6 (shadow.rs:1660), so 4 helpers on a Ryzen 7 7700 (16 logical).
   `raise_helper` does nothing unless `VICTORY_HELPER_PRIORITY` is set (cores.rs:67-90, default 0, "Unmeasured" in
   docs/settings.md:294). CHANGES.md:675-677 says the title pins 8 "highest" job threads to 0-7 and 5 to 8-12. A
   helper taken off its core mid-item holds up the join. Also `VICTORY_WIDE_SPIN` defaults to 0 (shadow.rs:1637-1657):
   "asleep, a thread is woken in 50 us and more, 95 times a frame". That is wake latency on every wide call. A spin of
   50 us showed "no effect" in one A/B (CHANGES.md:653-700).
3. **[V] With the launcher, textures are refreshed inside the 13.9 ms.** `play-nvidia.ps1` sets `VICTORY_JOIN_PARTS=8`
   (scripts/play-nvidia.ps1:46), which turns on `refresh_front()` (host.rs:7959-7962 via `joins_asked().0 > 1`,
   host.rs:3295). `refresh_front` puts the submission's due textures into the same `wide_each` as the copies' refreshes
   ("The textures first: they are the longer pieces", host.rs:8404-8408). That whole `wide_each` is timed into
   `SPLIT[6]`, the line's "refreshes" (host.rs:8424). The tail of a front flush is therefore the largest texture's
   hash + detile into write-combined upload memory (texture.rs:1432-1440; staging comes from `upload_buffer`,
   texture.rs:1951-1953, host.rs:8971 `D3D12_HEAP_TYPE_UPLOAD`).
4. **[V] VICTORY_ASK_EARLY = 0 most likely means the variable never reached the process.** The switch is off unless
   set (watch.rs:550-559). `play-nvidia.ps1` deletes every `VICTORY_*` except the four path variables before it sets
   its own table (scripts/play-nvidia.ps1:139-141). `autotest.ps1` and `ab.ps1` go through that launcher. `VICTORY_AB`
   cannot toggle it, because `early()` never calls `ab::pick`. The frame log prints the count even when the switch is
   off (host.rs:7775). Fix: `-More @{VICTORY_ASK_EARLY='2'}`. Also, the early thread targets the submission's one
   asking (`SPLIT[0]`, "asking the write watch"), not the 13.9 ms of refreshes. Details in §4.
5. **[V] The card copies (SPLIT[4], 10.6 ms) are mostly serial D3D12 recording plus CPU writes into write-combined
   memory, all under `QUEUE_ORDER` and `CARD_WORK`.** host.rs:4527-4776. The recording parts (both lists, ~920
   dispatch groups) need only immutable root/PSO/addresses and the plan's resources. They could go to a send thread
   if queue order is kept. `card_dirty` and `send::take` must stay ahead of the next submission's refreshes. Details
   in §2.
6. **[V] The 12.6 ms copy-back runs on the `victory-relay` thread with default and launcher settings.** The exception
   is synchronous `Host::execute` submissions, which copy back on the calling thread. Details in §3.

---

## 1. (a) The refresh path

### 1.1 Where it sits in `HostQueue::submit` (host.rs:5740-)

| line | step | split counter |
|---|---|---|
| 5788 | `late_sync = once() && sync_after_ask()` | |
| 5846-5855 | `batch.copy_spans(runs)` (walk over all steps, per-copy span in a `ByCopy` map), `ranges` = spans with `asked_ahead()`, **`watch::ask_once(&batch.ranges)`**: the submission's one write-watch asking | `SPLIT[8]` (finding what to ask), `SPLIT[0]` ("asking the write watch") |
| 5862-5872 | behind flights: `stale_under_flights`, `settle_stale` (re-asks, waits for flights) | `SPLIT[1]` |
| 5887-5891 | **`refresh_front()` ? `batch.refresh_front(runs, &parts)` : `ahead_of_writes()` ? `batch.refresh_ahead(...)`** | inside `SPLIT[2]`; their own time also into `SPLIT[6]` |
| 5893-5900 | `list.run_deferred(&mut batch, ...)` per list (host.rs:7553-7700) | `SPLIT[2]` |
| 5902 | `batch.fill()` | `SPLIT[7]` |
| 5904 | `batch.flush()` ("the last refreshes") | `SPLIT[6]` |
| 5905 | `watch::ask_once_end()` | |
| 5907 | `split.part(2)` | end of "lists' steps" |
| 5911-5920 | `take_snapshots()` | `SPLIT[3]` |
| 5921-5954 | card-memory copies (§2) | `SPLIT[4]` |

The frame log line is `split_line` (host.rs:7762-7798). It prints `"... {ms[2]} in the lists' steps (refreshes {ms[6]} in
{f[0]} flushes of {f[1]}, {f[2]} of them known to copy nothing, {f[3]} on several threads, {ms[9]} one at a time in
{ms[10]} before shader writes; copies and fills {ms[7]}, the refreshes before copies among them) ..."`. So the brief's
"refreshes 13.9 ms, 64 flushes, ~5,900, 5,026 nothing, 4,914 on threads" are `SPLIT[6]`, `FLUSHES[0..3]`.

**[V] What `SPLIT[6]` adds up (watch for double counting):**
- `refresh_front`: from `started` (host.rs:8381, *after* the serial walk over steps, `front_spans`, Arc clones and
  `ahead` inserts) to the end, **textures included** (8424).
- `refresh_ahead`: the `wide_each` (8465-8476). It also goes into `SPLIT[9]`.
- `flush()` (8522-8538): `flush_all` only. `began` is taken *after* `refresh_textures()`, so `flush()`'s textures are
  not in `SPLIT[6]`.
- `flush_one` (8249-8275): each serial refresh before a shader write. Also into `SPLIT[9]`/`SPLIT[10]`.
- `flush()` called from `title_written_at` at a `Step::Copy` (7571-7575) is also inside that copy's time, `SPLIT[7]`.
  `SPLIT[6]` and `SPLIT[7]` overlap.

The submission's one kernel asking (`ask_once`) is **not** in the 13.9 ms. It is `SPLIT[0]`.

### 1.2 `Batch` (host.rs:7892-7926) and its methods

- `Batch` holds `refreshes: Vec<(Arc<Shadow>, from, to)>`, `index: ByCopy<usize>`, `textures: HashMap<usize,(from,to)>`,
  `due: Vec<Arc<Staging>>`, `fills`, `ahead: ByCopy<(from,to)>`, `front`, `spans`, `spans_at`, `ranges`, `touches`.
  It is reused per thread (`SPARE_BATCH`, 7931). The comment there: "some 28 submissions a frame each made them anew
  ... about 2% of the submitting thread in profile-y-prof60".
- `index`: "the list that makes the heap's buffers ready adds some 4,100 copies, and searching them for every refresh
  of a submission was tens of millions of comparisons a frame" (7895-7898).
- `ByCopy` / `AddressHash` (host.rs:7703-7728): "The tables it serves are asked 40,000 times a frame".

**`refresh_front` (host.rs:8341-8430). The default with the launcher (`JOIN_PARTS=8`).**
1. 8344-8346: `copy_spans(runs)` if `spans` is empty (normally already filled by the ask at 5848).
2. 8347-8367: **serial walk over every deferred step of every list.** It pushes a `Touch` per `Refresh` and `GpuWrite`
   and calls `texture_due` (a HashMap insert) for each `Texture` step. A new texture means `staging.clone()` (Arc) into
   `due`.
3. 8368: `front_spans(touches)` (7970-8012): a `ByCopy` entry per refresh step, with a fast path for consecutive
   steps on the same copy.
4. 8369-8376: `filter_map` with `spans_at` lookup and Arc clone per span. `front = true`. `ahead.insert` per span.
5. 8381: `started`. **What follows is the 13.9 ms part.**
6. 8385-8396: `FEW = 256`, `many = spans.len() > 256`.
   - **Not many:** `spans.retain(!nothing_new)` runs **serially on the submitting thread**, counted in `FLUSHES[2]`.
   - **Many** (the heap's buffer views: "some 4,100"/"4,400" copies once a frame): **no pre-filter**. Every span goes
     to the threads, and `nothing_new` is asked *on the threads* (8411-8415, counted into `FLUSHES[2]` there).
     That is why `FLUSHES[3]` (4,914 "on several threads") overlaps `FLUSHES[2]` (5,026 "known to copy nothing").
     About 5,900 − 5,026 ≈ **874 real `Shadow::update` calls a frame**. [I] Inferred from how the counters are counted.
7. 8397-8401: if more than one span, it builds `ranges` (a serial collect over all spans) and calls `ask_ahead`. Right
   after `ask_once`, `KEPT` is true, so `ask_ahead` returns at once (watch.rs:463-465). This costs a Vec allocation,
   with no kernel asking.
8. 8404-8417: **`wide_each(spans + due)`.** Textures first (`due[i].refresh()`), then `nothing_new` (if many) and
   `Self::update`.
9. 8418-8420: `ask_ahead_done()`, which returns at once if `KEPT` is set.
10. 8421-8429: `PREPARING` bookkeeping. `SPLIT[6] += elapsed`.

**`flush_one` (8249-8275).** Called at every `Step::GpuWrite` (7650-7664). It removes the copy's pending refresh and,
on the submitting thread, does `light && nothing_new` → else `update`. **This is serial.** With `front` set,
`ahead` is not removed, so this mostly finds nothing until a title write clears `ahead`.

**`title_written` / `title_written_at` (8299-8337).** Before `Step::Copy` / `Step::Run` / free `Step::Placed`: `flush()`,
`ahead.clear()`, `textures.clear()`. `VICTORY_COPY_OVERLAP` is off, so every texture is due again after each title
copy (8157-8160: "+0.1 fps, 95% interval -1.1 to 1.2, three pairs").

**`fill` (8480-8504).** Upload fills. Fewer than 96 are done serially. Otherwise `wide_each` in parts of 64.
`copy_mapped(dst, src, len, false)` writes **into upload (write-combined) memory**. `SPLIT[7]`. The comment at
8121-8128: "7,000 to 12,000 a frame, some 500 bytes each, 5 ms of the submitting thread".

**`refresh_textures` (8507-8519).** Fewer than 2 due, or `!wide_textures`: serial `staging.refresh()`. Else
`wide_each(due, refresh)`. The comment at 8136-8146: "read, hashed and, if they changed, detiled into their staging
buffers: 5 ms a frame of the submitting thread, for some 16 MB".

**`flush` / `flush_all` (8522-8614).**
- 8549: `retain(!in_place())`. Serial, cheap.
- 8551-8559: `light && len <= 256`: **serial `nothing_new` per refresh on the submitting thread.**
- 8562-8573: if more than one refresh: build `ranges` (filter `asked_ahead`) and call `watch::ask_ahead`. **If `KEPT`
  is false, this is a real kernel asking, on the submitting thread, holding `Asking::hold_all()` (watch.rs:482).**
  `KEPT` becomes false after any `Step::Run` (host.rs:7631 `ask_once_end`) and after `settle_stale` re-asks. So every
  flush behind a step of ours asks the kernel again.
- 8574-8605: `wide_refresh && len >= 4`: `wide_each(refreshes)`, with `nothing_new` on the threads only if `len > 256`
  (8587). Otherwise (`!light`): one boxed job per copy (`wide_run`).
- 8606-8610: fewer than 4: serial `update` on the submitting thread.
- 8611-8613: `ask_ahead_done()`. If not `KEPT`, it takes the journal write lock and clears `ahead`.

**`Batch::update` (8278-8288)**: `shadow.update(from, len)`, plus a timeline span and `PREPARING[0..1]` atomics.

**`refresh_ahead` (8433-8477).** Only when `refresh_front()` is off (no `JOIN_PARTS`, no `REFRESH_FRONT`). A walk over
steps up to the first title write. `written_spans`, `ahead.insert`, `wide_each(due)` with `nothing_new` → `update`.
The comment at 7932-7935: "580 copies a frame, one after the other on the submitting thread, 3.4 to 6.5 ms (session
play-1125-0203)".

**`refresh_front`'s own comment (7943-7958)**: "Measured on its own at nothing (run submit-1: refreshes 17.1 ms a
frame without, 18.3 with)".

### 1.3 `Shadow` (shadow.rs)

- `asked_ahead()` (3119-3122): watched and not (GUARDED with light). **Guarded view-memory copies are left out of the
  submission's one asking.** Each of their refreshes asks for itself through `writes(.., true)`.
- `in_place()` (3130): title memory in place, never copies.
- `writes_pending()` (3639-3641): an atomic, plus a `pending` Mutex if any are pending.
- **`nothing_new(addr, len)` (3938-3961)**. It asks the kernel for nothing. Per call: the range clamp; the `watched`
  atomic; `pending` Mutex (if `pending_any`); **`copied` Mutex**; `ranged()` takes the **`ranged` Mutex**
  (3967-3970); `watch::nothing_new` (watch.rs:913-930), which checks `published()` (PUBLISHED/BESIDE bit words), the
  **journal `RwLock` read**, `Ahead::holds` (binary search), a slice of `copied`, and **`j.written.range(first..last)`
  (BTreeMap)**. Diagnostics builds add `copystat::add` atomics. [I] Per item this is a few hundred ns to ~2 µs. On the
  many-path that runs on 5 threads that all hit the same `JOURNAL` RwLock and the `FLUSHES` atomics.
- **`update(addr, len)` (3894-3933)**: in place → 0. If `pending_any`: `pending` Mutex, collect busy ranges, sort,
  `update_free` per gap. "copying the gaps whole cost ~1 s per frame".
- **`update_free` (3974-3999)**: `watch::writes(from, to, true)` (§1.4), `watch::guarded()`, `copy_stale`,
  `refresh_check` (off by default). If not watched: `copy(from, to)` whole.
- **`copy_stale` (4062-4122)**: `copied` Mutex; `ranged()` (Mutex); **a serial loop over every 64 KiB page of the
  range** (4074-4108); `by_parts` + `watch::parts_written(&again_at)` (journal read); `take_all`; `ranged` Mutex to
  note. The comment: "of the heap's buffer views alone two ends for each of 4,400 copies, every frame".
- **`take_all` (4129-4155)**: 1 MiB or more of changed runs (and light) → **nested `wide_each`** in 256 KiB parts.
  This can be called from a helper, which then joins the same global queue. "the big heap's copy has some 4 MB of
  them in each of 14 refreshes a frame".
- **`take` (4272-4318)**, the **memcpy of changed pages**:
  - Copies in the card's memory with `changes_only` or `SEND_CHANGED` work page by page (64 KiB). Per page:
    `copy_mapped` into a thread-local buffer (fault-safe memcpy, `safecopy` on by default, host.rs:8818-8825),
    `dword_runs` compare against the CPU side, copy runs into the CPU side, then `changed()` and
    `card_changed_runs()`, which takes the **`card.dirty` Mutex** once per page (4366-4382). That is three passes over
    the bytes.
  - With `land_echo` (on): `take_landed` (4179-), a one-pass compare per 4 KiB page (`safecopy::changed`).
  - Otherwise `copy()` (4321-4340): `copy_mapped` straight into the CPU side. That is shared memory, `CUSTOM`
    `WRITE_BACK` `L0` (host.rs:9784-9790), so cached, not write-combined. Then `changed`, `card_changed`.
- `copy_wide` comment (1569-1571): "one thread copies some 8 GB/s".

### 1.4 The write watch (watch.rs)

- `PAGE` = 64 KiB (36). `KERNEL_PAGE` = 4 KiB (38).
- `refresh_skip()` (140-150): on. The comment (122-139): "RTX 4090 runs r46-r48 ...: 7-10 ms a frame of the submitting
  thread in 40-50 flushes of 7,000-11,000 refreshes, 90 % of them copying nothing".
- `JOURNAL: RwLock<Journal>` (235-265). Its comment: "22 of 96 looks at the submitting thread, and one in six of those
  at the six threads beside it, found it waiting for that lock (run pooloff1)".
- `KEPT: AtomicBool` (272).
- `ASKING` / `Asking::hold` (337-372): a global Mutex + Condvar over held page ranges. `hold_all()` = `[0, MAX)`.
  **The submission's `ask_ahead` / `ask_rest` hold everything, so any other asker (helpers, title threads' texture
  refreshes, the ask-early thread) waits, and the submitting thread waits for them too.**
- **`kernel_written` (383-444)**: `GetWriteWatch(WRITE_WATCH_FLAG_RESET, ...)`. "a call that resets written pages costs
  30-70 microseconds whatever the range" (447-449). "An asking walks page tables, some ten microseconds for most
  ranges; in run 75 the 2,644 askings of a frame took 219 ms in the lines where the pass over the heap's views ran
  long, 25-50 ms in the others" (509-514). Per page found: "some 1.4 microseconds each" (539-541).
- **`ask_ahead` (460-507)**: returns early if `refresh_skip && KEPT` (463-465). Filters out `published()` ranges
  (470). Sorts. Returns again if `KEPT`. `hold_all`. Merges runs within `AHEAD_GAP` = 8 MiB, up to `AHEAD_MAX` = 1 GiB
  (450-452). `ask_run` (800-814) does the kernel call, halving on failure. `note_hot(&written)` (499). Journal write
  lock to note the pages. The doc (454-459): "6,664 askings a frame, 456 ms, in run 14".
- `ask_once` (683-690) = `ask_once_end` + `ask_ahead` + `ask_rest`. `once()` (672-678) is on: "375-450 ms a frame
  against 573-647".
- **`ask_rest` (694-745)**: `hold_all`. For each range not held: `kernel_written` (one call per lone range).
  `note_hot(&written)` (729). Sets `kept`/`KEPT` (742-743).
- **`writes(start, end, guarded)` (834-905)**. Called from every `update_free` and every texture refresh.
  1. The journal read lock: if the standing asking holds the range, it answers from the journal, with a
     **`BTreeMap::range` collected into a fresh `Vec`** (allocation per call).
  2. If guarded and `published()`: answered from the bits plus the journal.
  3. Otherwise `Asking::hold(range)` (may wait), then `kernel_written` (a kernel asking). Or, for view memory,
     **`guard()` (2222-2340)**: `guards_timed()` lock (the guards' Mutex, contended with the title's write faults),
     `is_view`/`uncommitted_end` (VirtualQuery for unsure holes), a scan of block bit words, and **`protect()` →
     VirtualProtect per run of written blocks**, dropping and retaking the guards' lock between runs (2296-2303).
  4. Journal write lock to note what it found. `publish()` (1500-1513, the guards' lock again).
- `light()` (997-1000): on. The doc (986-996): "A frame asked about view memory some 1,500 times ... 94 ms a frame of
  all threads' time (run record-1), most of it waiting."

### 1.5 Texture refresh: `Staging::refresh` (texture.rs:1255-1572)

`refresh` (1255-1264) → `refresh_now` (1266-1271, `REFRESH_WAITS[3]` = all) → `refresh_timed` (1273-1444):
1. 1276: **`self.last` Mutex**, timed as `REFRESH_WAITS[0]` ("waiting for a texture another thread is refreshing").
   The title's own threads refresh textures too.
2. 1279-1281: `once` textures (picked by index, already hashed) return at once.
3. 1282-1296: **write-watched memory.** `watch::writes(start, end, false)` (`REFRESH_WAITS[1]`). If nothing was
   written since `last.asked` → 0. Otherwise `with_read` → `copy_mapped` into a buffer → `detile` (no hash).
   Textures are not in the submission's one asking's ranges (only copies' spans are). They are answered from the
   journal only if they fall inside a merged run (8 MiB gap). Otherwise **each is its own kernel asking**, and it is
   checked again in every submission that names it and after every title copy (`Batch::textures` is per submission).
4. 1304-1350: **view memory with a guard.** `writes(.., true)` (published bits, or `guard()`). If unwritten and not its
   turn and not hot → 0. `HASH_EVERY = 8` (1318): each texture is hashed whole every 8th frame by address turn, and
   every check while "hot" (`VICTORY_VIDEO_HOT_FRAMES` 1,024 after a blind change). The doc (1297-1305): "229 MB and
   51 ms a frame in a gameplay view where two textures change (run 58)".
5. 1361-1372: **`waited(2, watch::title_memory_reading)`**: the `MAPPING` RwLock read (watch.rs:3017-3019).
   `REFRESH_WAITS[2]` ("waiting for title memory to hold still"). The launcher sets `TEXTURE_NO_WAIT=0` (wait).
6. 1373-1409: partly mapped: read through `copy_mapped`, `digest`, `detile`, at most every 30 frames.
7. 1428-1443: **`digest(tiled)` over the whole texture** (texture.rs:759-804, 4-lane 128-bit folded multiply; "a
   cryptographic one, which took 0.27 ms a megabyte, four times the detiling"). If changed: **`detile`**
   (1519-1572): per subresource `layout.detile(...)` **into the mapped staging buffer**, which comes from
   `crate::pool::staging` or `host.upload_buffer` (texture.rs:1951-1960 → host.rs:8967-8971, `D3D12_HEAP_TYPE_UPLOAD`,
   **write-combined**). The brief's naixue2233 figure (~4.1 GB/s for CPU writes into WC) applies to the detile writes.
   [I] A 16 MB texture is ~4 ms of detile alone, and it is the tail of its `wide_each`.

Log lines that split texture time: host.rs:9185-9213: `"texture refreshes per frame, all threads: {all} ms, of them
{own} waiting for a texture another thread is refreshing, {asking} asking the write watch and the guards, {still}
waiting for title memory to hold still ...; the rest is reading, hashing and detiling"` and `"textures hashed per
frame, by why: ..."`.

### 1.6 The helpers: `wide` / `wide_each` (shadow.rs:1627-1783)

- `Workers` (1627-1633): **one global** `Mutex<VecDeque<Job>>` + `Condvar` + `there` atomic.
- `wide_threads()` (1660-1662): `available_parallelism / 4`, clamped 2..6. **4 on a 7700** (Blueyes' "6 helpers"
  applies to bigger CPUs).
- Helper loop (1673-1695): `spin` (0 µs by default), then lock the queue, pop or `Condvar::wait`. Each helper is
  `keep_helper_on_fast_cores` → `raise_helper` (cores.rs:62-90), which does nothing unless `VICTORY_HELPER_PRIORITY`.
- **`wide(jobs)` (1702-1753)**:
  - 1703-1708: fewer than 2 jobs run inline.
  - 1716: `wake = min(jobs-1, threads)`.
  - 1717-1731: **under the queue lock, each job is boxed again with an `Arc<(Mutex<usize>, Condvar)>` counter clone**
    (one allocation and one Arc clone per job; one more Mutex lock per job at its end).
  - 1732-1736: `notify_all` or `notify_one` × wake.
  - 1737-1746: **the submitting thread pops and runs any job in the global queue until it is empty. That includes
    jobs other callers queued** (the relay thread's `find_all` compares, `card_back` merges, a helper's nested
    `take_all`, `copy_all` >4 MB from `send::take`, `take_snapshots`).
  - 1748: `spin(...)`: nothing by default.
  - 1749-1752: **`Condvar::wait` until its own counter reaches 0.** This is "waiting in `wide`". Its length is the
    longest job still running on a helper, plus the helper's preemption, plus this thread's wake-up ("woken in 50 us
    and more", 1634-1636).
- `wide_each(n, f)` (1764-1783): `threads = min(wide_threads()+1, n)` jobs (5 here), each looping on a shared
  `AtomicUsize`. Dynamic, so the tail is one item in flight per thread.

### 1.7 What the 13.9 ms is likely made of [I]

The code doesn't split the 13.9 ms by these five causes. The ranking comes from the code structure plus the counters
the brief quotes:

| part | where | likely share | why |
|---|---|---|---|
| (4) waiting for helpers' last job | `wide()` 1748-1752, ~64 flushes + textures | **largest** | Every flush with 4 or more refreshes goes through `wide_each`. Each has wake latency (spin 0) and a condvar wake of the submitting thread at the end. Helpers are normal priority against 13 "highest" title threads. The queue is shared with the relay thread's copy-back (12.6 ms/frame of its work, in 1 MiB jobs). At ~62 small flushes × (≥50-100 µs of wake/tail) that is ≈3-6 ms, before any preemption. |
| (3) texture hashing / detiling | `refresh_front`'s `due` in the same `wide_each` | **large** | Whole-texture `digest` on dirty, turn (1/8 per frame) and hot textures, plus detile into WC upload memory. The longest texture is the tail of the front flush. "5 ms ... for some 16 MB" (older run). |
| (5) per-item overhead | serial walks in `refresh_front` (8347-8376), the ≤256 serial `nothing_new` filter (8391-8395, 8551-8559), `flush_one`, `Arc` clones, `ByCopy`/HashMap/BTreeMap, `Vec` from `writes()` | medium (~1-3 ms) | ~20,000 refresh steps a frame are walked (host.rs:7557 comment). ~1,000 `nothing_new` calls run serially in small flushes. Allocation is visible: `VICTORY_ALLOCATOR=mimalloc` gave "2.5 ms less on the submitting thread" (docs/settings.md:288-290). |
| (1) kernel askings | `flush_all` → `ask_ahead` after `ask_once_end` (Run steps), `writes()` for guarded copies (`guard()` + VirtualProtect), textures' own `writes()` | small to medium, bursty | The standing asking answers most copies from the journal. Askings in the 13.9 come from flushes after a `Step::Run` (serial, `hold_all`), guarded copies with written blocks, and textures outside the merged runs. The "asking about title memory per frame, all threads" line (host.rs:7800-7820) and `lock_waits` ("ranges held", "journal read") tell the size. |
| (2) memcpy of changed pages | `take`/`copy`/`take_landed`, `take_all` | small to medium | ~874 real updates a frame. Bytes = the frame line's "copies X MB" (`PREPARING[1]`). Cached memory at ~8 GB/s/thread. Carded copies are read, compared and written in 64 KiB pages with a `dirty` lock per page. Large refreshes (≥1 MiB) split onto helpers again. |

**What to add to measure it (cheap, diagnostics):**
- In `wide()`: time from the end of the drain loop (1746) to return, and the count of jobs the caller ran that were
  not its own.
- In `refresh_front`: time spent on `due` (textures) against spans.

Those two counters would turn this table into numbers.

### 1.8 Serial loops over thousands of items on the submitting thread [V]

- `copy_spans` (8191-8220) and `declared_writes` (4073-4095): every step of every list, every submission.
- `refresh_front` touches walk (8350-8366): every step. `front_spans` (7970-8012). The `filter_map` / `ahead.insert`
  loop (8369-8376) over all spans (~4,400 once a frame).
- `ranges` collect for `ask_ahead` (8398, 8564-8570): all spans, even when `KEPT` makes the call a no-op.
- The `nothing_new` pre-filter for flushes of 256 or fewer (8391-8395, 8551-8559).
- `run_deferred` (7553-7700): `batch.add` per Refresh step (an `ahead` lookup, then `index` lookup or `Arc` clone).
- `card_dirty` (shadow.rs:653-687): walks all `CARDED` copies ("some 3,700 copies a submission", shadow.rs:345-347)
  per submission.
- Inside `copy_stale`: a loop per 64 KiB page of each range (4074-4108).

---

## 2. (b) Card-memory copies: `SPLIT[4]` "for copies in the card's memory" (10.6 ms)

`SPLIT[4]` = host.rs:5921 (after `split.part(3)`) to 5954 (`split.part(4)`). It covers:

1. 5924-5929: if `flown && card_results_low()`, a `settle` (a relay wait; the result area is half full).
2. 5932: `crate::picked::declare(runs)`, and `shadow.writing(..)` for each picked range (5933-5935, snapshot notes).
3. 5936: `declared_writes(runs)` (host.rs:4073-4095, a walk over all steps with a `HashSet` per GpuWrite).
4. 5937: **`self.card_before(&declared, &picked, flown)`** (host.rs:4527-4776).
5. 5940-5943: `shadow.placed_copy(..)` per placed copy.
6. 5947-5951: the compare list pushed into `lists`.

### 2.1 `card_before`, step by step (host.rs:4527-4776)

| lines | what | needs | thread-movable? |
|---|---|---|---|
| 4529-4538 | filter declared to `carded()`, `picked::with`, `looked` | the plan | trivially |
| 4541-4548 | **`QUEUE_ORDER` Mutex** (with relay), held until `drop(order)` at 4673, i.e. **across the sync list's ExecuteCommandLists**. `sent_as = ++order`. | the relay's fetch also takes it (host.rs:2709-2716 doc) | the lock must be held on whichever thread puts the sync list on the queue |
| 4549-4551 | `shadow::card_dirty(sent_as)` (shadow.rs:653-687): `CARDED` lock; per carded copy (~3,700): `touched` flag; if touched, `dirty` lock, `joined()` sort ("stretches of tens of thousands in order"), `sent.note_joined` | ordered with the refreshes that wrote `dirty` | **no**: must drain at this point in submission order |
| 4555-4556 | **`CARD_WORK` Mutex**, held for the rest of `card_before` | the relay thread takes it in `relay_card_back` (host.rs:4879) and `card_done` (4805) | |
| 4560-4570 | `card_make_before`: a `uav_buffer` for copies declared for the first time | device | rare |
| 4575-4576 | **`send::take(self, &dirty)`** (host/send.rs:226-286): `memory()` (spare or new **UPLOAD** buffer, send.rs:140-166). Pairs (offset, word) are written by `land::each_under` (the "victory-under" pool, 6 threads, land.rs:371-378). `copy_all(moves)` (shadow.rs:750-760) does a memcpy into upload memory, on the wide pool only if over 4 MB. **CPU writes into write-combined memory.** | must run before the next submission's refreshes write the CPU sides (send.rs:1-20 doc) | the writes into WC are parallel already; the take must finish before the next refreshes |
| 4577-4660 | **sync list recording**: `allocator.Reset`, `list.Reset`; `own.record` (send.rs:296-357: `CopyBufferRegion` per run, barriers, scatter `Dispatch` per copy with pairs); `ResourceBarrier`; `SetComputeRootSignature`/`SetPipelineState`/UAV; **per dirty copy with a hash buffer: SRV + UAV, `card_run` per range, join, `joined_piece_runs` (shadow.rs:806); `CARD_PASSES[0] += runs.len()` (4657); `card_pass` per run** (host.rs:2327-2340: `SetComputeRoot32BitConstants` + `Dispatch`) | the list objects (from `work.sync`), immutable `work.root`/`work.pso`/`work.differs` address, the plan's `Arc<Shadow>` buffers | **yes** |
| 4663-4664 | `list.Close()`, **`self.queue.ExecuteCommandLists(&[sync])`**: the sync list goes to the queue *here*, ahead of the submission's own lists | queue order: sync, then lists, then compare | yes, if the same thread then sends the submission's lists |
| 4673-4737 | plan ranges: per declared copy, sort + merge, `card_span`, result slots `at` from `work.taken` (1 MB results, "262,144 pieces") | `CARD_WORK` | cheap. Keep on the submitting thread (allocation of `at`) |
| 4738-4773 | **compare list recording**: Reset, UAV barrier, root/PSO/UAV; **per compared range: SRV + UAV + `card_pass(.., mode 2 if flown)`; `CARD_PASSES[2] += 1`** (4767); Close | as for sync | **yes**, and independent of the sync list, so it could be recorded in parallel |
| 4774-4776 | `work.out += 1` | | |

**Where the ~446 hash and ~474 compare passes are recorded:** host.rs:4655-4660 (hash passes after sends,
`CARD_PASSES[0]`, with `CARD_PASSES[1]` pieces) and host.rs:4763-4767 (compare passes, `CARD_PASSES[2]`). The log line
is host.rs:9175-9183: `"our passes over copies in the card's memory per frame: {passes} hash passes over {pieces}
pieces after ranges were sent up (VICTORY_CARD_REHASH_RUNS=1 joins them: now ...), {compares} compare passes"`.

- Each pass is about 3-5 D3D12 calls (SRV, UAV, root constants, Dispatch; more if over 65,535 groups).
- `VICTORY_CARD_REHASH_RUNS=1` is set by the launcher (play-nvidia.ps1:40). The doc at host.rs:2342-2355: "Run 102
  sent up 514 ranges a frame: 514 such passes".
- The SEND_BAR comment gives the cost of filling send memory on the submitting thread: "filling it takes the
  submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against card-1)" (send.rs:129-134). So
  `send::take` was **about 3 ms/frame** into upload memory in run card-1.
- Log line host.rs:3906-3915 prints `"... {:.2} ms taking them out of the CPU sides"` (`send::STATS[3]`).

[I] Split of the 10.6 ms: ~3 ms `send::take` (WC writes), ~1 ms `card_dirty` + `declared_writes` + `picked::declare`
walks, and the rest is recording ~920 passes plus the copies' `CopyBufferRegion`s and two `ExecuteCommandLists`
(the sync one inside, the compare one later in `submit`), plus waits on `QUEUE_ORDER`/`CARD_WORK` held by the relay
thread. Timeline spans exist for each part: "copies in the card's memory: what changed / taken / the list" (4549,
4574, 4581). A timeline capture splits it exactly.

**What can go to another thread (El1xr's `VICTORY_CARD_RECORD_SEND` shape):**
- Keep on the submitting thread: `card_dirty`, `send::take` (or at least its completion before the next refreshes),
  the result-slot allocation (`work.taken`), and `sent_as` numbering.
- Move: recording of the sync list (copies, scatters, hash passes), recording of the compare list, and
  `ExecuteCommandLists` of [sync, submission lists, compare] + Signal.
- Ordering rules this code relies on:
  1. `QUEUE_ORDER` must be held from `sent_as` until the sync list is on the queue, so that a relay fetch sent with
     count N runs behind sends 1..N (host.rs:2704-2716).
  2. The sync list must precede the submission's lists, and the compare must follow them, on the same queue
     (5944-5951).
  3. `card_done` returns lists to `work.sync`/`work.check` only after the plan ran (4806-4818). A send thread must not
     let a plan's lists be reused before they are executed.
  4. `card_results_low` (4780-4787) reads `work.taken`. It stays consistent if allocation stays on the submitting
     thread.

---

## 3. (c) The 12.6 ms/frame copy-back

- The frame line: host.rs:9344-9346 `"... {gpu:.1} on the GPU; {back_ms:.1} copying back {back_mb:.1} MB)"`, from
  `COPY_BACK[0..1]`, swapped at host.rs:9153-9155.
- **With the relay (the default: `shadow::relay()` is on unless `VICTORY_RELAY` says otherwise, shadow.rs:962-970; the
  launcher sets `VICTORY_RELAY='2'`, play-nvidia.ps1:39), late submissions are landed by the `victory-relay` thread.**
  It is spawned at host.rs:3572, runs `relay_worker` (3679-3745) and `relay_land` (5126-), and adds `COPY_BACK[0]` at
  **host.rs:5180**.
- The relay log line says so explicitly (host.rs:3893-3902): `"the relay per frame (VICTORY_RELAY=1): {} flights
  landed in {} landings by the thread that copies back, beside the submitting thread; that thread waited {} ms for
  the card with nothing to land and {} ms for fetches of card copies' pieces, and was {} ms landing in all (the frame
  line's "copying back" is its time; "settles" above are waits of other threads for it)"`.
- `late_stage()` (host.rs:2583-2598): unset `VICTORY_LATE_WAIT` with relay → stage 3. `relay_exact()` (2672-2678):
  stage 2 unless `VICTORY_RELAY=1` (`-Quality` sets 1).
- `Host::settle` (5555-5566) with relay lands nothing. It `relay_wait`s until the line is empty. Those waits are the
  "of the waiting for the card in settles, per frame, by what settled" line (host.rs:3876-3892). The brief: the
  submitting thread waited 0.0 ms for the card.
- **Exceptions, where copy-back is on the calling thread:**
  - Synchronous `Host::execute` (host.rs:5402) → `submit(.., late=false)` → host.rs:6138-6167 (`card_back` +
    `hand_back`, `COPY_BACK[0]` at 6167), under the submission lock. Callers include queue.rs:171/246/399/639 (non-late
    runs), indirect.rs, descriptor/host.rs:5554, texture/ahead.rs:409, pipeline/host.rs:1580, host/card_steps.rs:1352.
  - The non-relay late settle path (host.rs:5634-5658).
- **[V] Indirect cost to the submitting thread:** the relay thread's landing uses the same `wide` pool:
  `RelayBack::look` → `find_all` (host.rs:3788 → shadow.rs:1842 → `wide`, 1931), and merges via `wide_run`
  (host.rs:5375). That is the shared-queue effect of finding #1.

---

## 4. (d) Why VICTORY_ASK_EARLY asked 0 pieces

### 4.1 The code [V]

- `early()` (watch.rs:550-559): `VICTORY_ASK_EARLY` unset → 0 → `None` (off). A value that doesn't parse → 2 ms.
  `0` → off. **It doesn't consult `crate::ab::pick`.**
- `note_hot(written)` (581-596): returns if `early()` is `None`. Otherwise it adds 1 per written 64 KiB page to its
  2 MiB piece in `HOT` (capped at 1,024), `notify_one`, and **starts the `victory-ask-early` thread on the first call
  (592-595).**
- `note_hot` is called only from `ask_ahead` (499, after the `refresh_skip && KEPT` early return at 463, the
  `pieces.len() < 2` return at 473-475 and the second `KEPT` return at 479-481) and from `ask_rest` (729,
  unconditionally).
- With `ASK_ONCE` on (the default), every submission calls `ask_once` → `ask_once_end` (`KEPT` = false) →
  `ask_ahead` → `ask_rest` (host.rs:5855). **So with the switch set, the thread does start on the first submission**,
  and `HOT` gets the pages the submission's askings found. The "thread only starts in note_hot" and "ask_ahead returns
  early when KEPT" points don't block it under defaults, because `ask_once` clears `KEPT` first and `ask_rest` always
  calls `note_hot`.
- `ask_early` (598-643): `sleep(every)`. Wait on `HOT_MOVED` after more than 100 idle rounds (no new `ASKED`). Halve
  all counts every 64 rounds (616-621). **Pick pieces with 16 or more hits, top 24 (624-626).** For each piece: skip if
  `published(piece range)` (633). Otherwise `asked += 1` and `writes(piece, false)` (637). `EARLY[0] += asked` (639).
- The log: host.rs:7775 prints `"asked early by a thread of its own {e[0]:.0} pieces of 2 MiB, {e[1]:.1} ms
  (VICTORY_ASK_EARLY)"` **every time, switch on or off**, rounded to whole pieces per frame.
- The code's own record when it was on (watch.rs:535-537): "in run cpu-2 the submissions' own askings were none the
  cheaper for its 650 a frame, 12 to 18 ms where 9 were". **When the variable reaches it, it asks.**

### 4.2 Most likely reason: the switch was not on in that process

1. **`scripts/play-nvidia.ps1:139-141`**:
   `Get-ChildItem Env:VICTORY_* | Where-Object { $_.Name -notin $paths } | ForEach-Object { Remove-Item ... }`, then
   it sets only `$settings` (its table plus `-More`). A `$env:VICTORY_ASK_EARLY = '2'` typed before launching is
   deleted. `autotest.ps1` (line 58) and `ab.ps1` (line 164) start the same launcher.
2. Put in `VICTORY_AB=<s>,VICTORY_ASK_EARLY`, it does nothing, because `early()` doesn't read `ab`.
3. The log line always prints a count, so "0 pieces" is just what an off switch prints.

**Fix (setup):** `.\scripts\play-nvidia.ps1 -Exe $gameExe -NoSmoothMotion -More @{VICTORY_ASK_EARLY='2'}` (or
`autotest.ps1 ... -More @{...}`). Check that the line reports more than 0 pieces and a non-zero ms.

### 4.3 If it was on and still showed 0 (less likely), and the design issues either way [V] code, [I] effect

- **Threshold:** a 2 MiB piece needs 16 page-findings by the *submission's* askings within ~64 rounds (~128 ms at
  2 ms). The early thread's own `writes()` resets the kernel's bits and doesn't feed `note_hot`. Once it asks a piece,
  the submissions find less there and the piece decays under 16. That limits itself, but it isn't zero. Memory the
  title writes mostly in guarded view memory never reaches `HOT`: guarded copies are not in the submission's asking
  (`asked_ahead`, shadow.rs:3119-3122), and their writes are found by `guard()`, not `kernel_written`.
- **`published()` skip doesn't do what its comment says.** The comment at 631-632 says "A submission's asking stands:
  what it holds is answered from the journal". But `published()` (1687-1693) checks the view-memory PUBLISHED bits,
  which are never set for write-watched pieces. Pieces the standing asking holds are still counted as asked, and
  answered from the journal inside `writes()` at no kernel cost. So when on, the count can overstate the real kernel
  askings. Correct check: `asked(start, end).is_some()` (821-832).
- **Contention:** `writes()` takes `Asking::hold(piece)`. While it is held, the submission's `ask_ahead`/`ask_rest`
  `hold_all()` waits on `ASKING`, so the submitting thread waits for the early thread. That shows as "ranges held" in
  the `lock_waits` line (watch.rs:311-336). [I] This likely explains cpu-2's "none the cheaper".
- **What it can save at best:** the per-page part of the asking (~1.4 µs × pages found), not the per-call part
  (10-70 µs). It saves nothing in the 13.9 ms of refreshes, because the asking it shortens is `SPLIT[0]`.

**Fix (code), if it is to be kept:**
- (a) Log the parsed value once when the thread starts.
- (b) Wire `crate::ab::pick("VICTORY_ASK_EARLY")` in `ask_early`'s loop (start the thread regardless, skip rounds
  when off) so a same-run A/B works.
- (c) Replace the `published()` skip with `asked(..).is_some()` and don't count those.
- (d) Never block: skip a piece if `ASKING` is non-empty (a `try_lock` plus an overlap check) instead of
  `Asking::hold`.

---

## 5. (e) Switch defaults as they stand, and what the launcher changes

Runtime default first, then `scripts/play-nvidia.ps1` (baseline, no `-Quality`) where it sets one.

| switch | where read | runtime default | launcher | effect on these paths |
|---|---|---|---|---|
| `VICTORY_WIDE_REFRESH` | host.rs:7849-7865 | auto: on if ≥4 logical CPUs | – | refreshes on helpers. `WIDE_FILLS`, `WIDE_TEXTURES`, `REFRESH_AHEAD` need it |
| `VICTORY_REFRESH_AHEAD` | host.rs:7940-7943 | on (unless `0`), needs wide + light | – | `ahead_of_writes()` |
| `VICTORY_REFRESH_FRONT` | host.rs:7959-7962 | off (`switch::on`) | – | but `JOIN_PARTS>1` forces `refresh_front()` |
| `VICTORY_JOIN_PARTS` | host.rs:3295-3304 | 1 | **8** (play-nvidia.ps1:46) | **turns `refresh_front` on**. A/B-able (`ab::pick`) |
| `VICTORY_JOIN_LISTS` | host.rs:3298 | 48 | – | |
| `VICTORY_LIGHT_REFRESH` | watch.rs:997-1000 | on | – | `nothing_new` shortcuts, published bits |
| `VICTORY_REFRESH_SKIP` | watch.rs:140-150 | on | – | binary-search `Ahead`, `ask_ahead` `KEPT` early return |
| `VICTORY_ASK_ONCE` | watch.rs:672-678 | on | – | one asking per submission (`SPLIT[0]`) |
| `VICTORY_ASK_EARLY` | watch.rs:550-559 | **off** (unset → 0) | – (and **stripped** if set outside `-More`) | §4 |
| `VICTORY_WIDE_TEXTURES` | host.rs:8147-8150 | on (needs wide) | – | textures in `refresh_front`'s `wide_each` |
| `VICTORY_WIDE_FILLS` | host.rs:8129-8132 | on (needs wide) | – | `Batch::fill` |
| `VICTORY_COPY_OVERLAP` | host.rs:8157-8160 | off | – | every texture due again after each title copy |
| `VICTORY_WIDE_SPIN` | shadow.rs:1637-1657 | 0 µs | – | helpers and the submitting thread sleep. A/B-able |
| `VICTORY_HELPER_PRIORITY` | cores.rs:75-90 | 0 (normal) | – | helpers at normal priority. "Unmeasured" |
| `VICTORY_FAST_CORES` | cores.rs:46-49 | 2 | – | |
| `VICTORY_WIDE_BACK` | shadow.rs:1617-1621 | on | 1 | snapshots/compares wide |
| `VICTORY_RELAY` | shadow.rs:962-970, host.rs:2672-2678 | on (stage 2) | **2** (`-Quality`: 1) | copy-back on `victory-relay` |
| `VICTORY_LATE_WAIT` | host.rs:2583-2598 | unset → 3 with relay | – | |
| `VICTORY_RELAY_COPY` | host.rs:2697-2700 | off | **1** | fetch over the copy queue |
| `VICTORY_CARD_STEPS` | host/card_steps.rs:77-84 | 0 | **2** (`-Quality`: 0) | |
| `VICTORY_CARD_BUFFERS` | shadow.rs:171-174 | on | (`MIN_KB=64`, `MB=2048`) | copies in the card's memory |
| `VICTORY_CARD_REHASH_RUNS` | host.rs:2352-2355 | off | **1** | fewer hash passes |
| `VICTORY_CARD_DIRTY_FLAGS` | shadow.rs:348-351 | on | – | `card_dirty` skips untouched copies |
| `VICTORY_SEND_OWN` | host/send.rs:25-28 | on | – | `send::take` copies into upload memory |
| `VICTORY_SEND_BAR` | host/send.rs:135-138 | off | – | |
| `VICTORY_UNDER_WORDS` | host/send.rs:58-61 | on | – | |
| `VICTORY_UNDER_THREADS` | land.rs:374 | 6 | – | pairs pool |
| `VICTORY_SEND_CHANGED` | shadow.rs:2240-2249 | off | – | |
| `VICTORY_LAND_ECHO` / `VICTORY_ECHO_ONE_PASS` | shadow.rs:2203, 333-341 | on / on | – | `take_landed` |
| `VICTORY_WIDE_MERGE` | host.rs:2371-2374 | off | – | |
| `VICTORY_KEEP_SNAPSHOTS` | shadow.rs:2734-2737 | off | – | relay needs it off |
| `VICTORY_SAFE_COPY` | safecopy.rs:380-389 | on | – | user-space fault-safe copies, not `ReadProcessMemory` |
| `VICTORY_COPY_ASK` | host.rs:8644-8647 | off | – | |
| `VICTORY_TEXTURE_GUARD` / `VICTORY_TEXTURE_HOT` / `VICTORY_TURN_ONCE` | texture.rs:1306-1316, 162-165, 123-130 | on / on / on | – | 1/8 hash turns, hot textures |
| `VICTORY_TEXTURE_NO_WAIT` | texture.rs:405-408 | off | **0** (explicit) | textures wait for remaps (`REFRESH_WAITS[2]`) |
| `VICTORY_TEXTURE_ONCE` | texture.rs:750-753 | on | – | |
| `VICTORY_FAULT_UNLOCKED` / `VICTORY_PAGE_PARTS` / `VICTORY_TAKE_PARTS` | watch.rs:1254-1267, 52-55, 960 | on / on / on | – | |
| `VICTORY_GUARD_SPIN` / `VICTORY_GUARD_REST` | watch.rs:1986-1999, 1849-1862 | 200 µs / 3,000 µs | – | |
| `VICTORY_HEAP_PASS_ASIDE` | host/aside.rs:47 | on | – | |
| `VICTORY_TITLE_PRIORITIES` | victory-hle kernel.rs:417-431 | (runtime maps) | **0** (title's own) | title job threads at "highest" |
| `VICTORY_ALLOCATOR` | docs/settings.md:288-290 | process heap | – | mimalloc: "2.5 ms less on the submitting thread", +1.1 GB |

Not in this tree (El1xr names from the brief): `VICTORY_SEND_THREAD`, `VICTORY_CARD_RECORD_SEND`,
`VICTORY_FLUSH_BESIDE`, `VICTORY_TEXTURE_HASH_BEHIND`, `RESET_ASIDE`, `COPIED_SHARED`, `RESULT_RING`. A grep finds
none of them.

---

## 6. Changes this map suggests (each [I] until measured)

1. **Separate the submission's helper work from the relay thread's.** Give `find_all`/merges their own pool, as
   `land::each_under` and `each_view` already have. Or make `wide()`'s caller pop only its own jobs (a per-call
   queue or a tag). Measure the drain/tail split first (§1.7). The picture is unchanged: same jobs, same joins.
2. **A/B `VICTORY_HELPER_PRIORITY=1/2` across launches** (read once per helper at start). It exists and is unmeasured.
   Helpers preempted by the title's 13 "highest" threads hold the join.
3. **Take texture hashing/detiling off the front flush's critical path.** Hash behind on a helper with the guard
   bits, as El1xr's TEXTURE_HASH_BEHIND does. Or at least start the textures ahead of the spans' `nothing_new` sweep
   (already "textures first") and split large textures into per-subresource items so no single texture is the tail.
4. **Make the many-path cheaper:** while `ask_rest` notes pages in the journal, mark per span whether anything was
   written in its range. The ~4,400 heap-view spans then need no `nothing_new` sweep (no journal/`copied`/`ranged`
   locks on 5 threads).
5. **Card copies:** move recording of the sync and compare lists plus their execution to a send thread under the
   ordering rules in §2.1. Keep `card_dirty` and `send::take` on the submitting thread.
6. **ASK_EARLY:** run it once via `-More` to get a real number. Fix the `published()` skip and the blocking hold
   (§4.3). Don't expect it to touch the 13.9 ms.
