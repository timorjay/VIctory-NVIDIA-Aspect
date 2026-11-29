# 03: The helper threads, from the side of the helpers (Blueyes, victory-4gb, our `wide`)

Research questions 1 and 5 of the brief: what inside the submitting thread's 13.9 ms of refreshes is waiting on the helpers, and which of the forks' helper-pool and refresh moves we do not have yet.

Legend: **[code]** means verified by reading source (theirs fetched read-only from raw.githubusercontent.com, ours in the local clone). **[page]** means a commit message, README or PR page read through WebFetch. **[inferred]** means my reasoning or estimate, not measured anywhere.

---

## 0. Summary of findings, ranked by expected submitting-thread ms

| # | Change | Where it comes from | What they measured | Do we have it? | My estimate for us |
|---|---|---|---|---|---|
| 1 | **Helpers at raised priority** (`VICTORY_HELPER_PRIORITY`, on by default there, VICTORY_AB-switchable, includes `victory-aside`) | trustno1-coder/VIctory-NVIDIA `80c70b719f2c`, carried into Dathinel/victory-4gb `ebe110baf1de` | i5-12400F + RTX 3060, run10, 540p, same-run A/B off/on: **refreshes 23.1 -> 17.6 ms a frame**, heap-record wait 6.2 -> 2.5 ms, card idle behind the submitting thread 24.7 -> 13.2 ms, 8.6 -> 9.6 fps [page] | **Partly.** Our `cf018a3` has the switch, **off**, documented "Unmeasured" (docs/settings.md:294). It cannot be flipped by VICTORY_AB, and it does not raise `victory-aside` [code] | **1-5 ms** off refreshes and the record wait [inferred]. This is the cheapest test there is: `ab.ps1` with `-More @{VICTORY_HELPER_PRIORITY='1'}` and `'2'` |
| 2 | **Split long jobs into pieces** (refresh spans over 1 MiB; take_all from 128 KiB in 64 KiB parts; whole copies of unwatched buffers; big textures read in 1 MiB pieces and detiled per subresource) | Vaximous/Victory-Blueyes `32b536f3f25c` (`VICTORY_REFRESH_PIECES`), `105305a4c8f0` (`VICTORY_WIDE_PIECES`) | Run fm14 on a 7900X with 6 helpers: helpers busy **half** the time they were given work; **7.6 ms a frame of the submitting thread waiting for them**, of which wake-ups and tails were about a tenth; longest job in a group 37 us median, **527 us p90**. **No after-figure was published.** [page][code] | **No** [code] | **2-4 ms**, if our split is like theirs (half of 13.9 ms is waiting) [inferred]. Read the caveat on the `copied` lock first (section 3.3) |
| 3 | **Longest-first ordering** within a group (LPT), from the stale pages the submission's one asking already knows | not in any fork; Blueyes only puts textures first, as we do | n/a | No: buffer spans run in step order [code] | **0.5-2 ms**, the same waiting as #2 [inferred] |
| 4 | **Refreshes start beside the card-steps choice** (`VICTORY_STEPS_BESIDE_REFRESH`) | Blueyes `754b14f` | fm14: card idle 11.4 ms a frame across 11.3 submissions; the card steps cost about 3 ms before the refreshes in front [page/code comment] | No. Our order is the same: `card_steps` first, then `refresh_front` (host.rs:5763, :5888) [code] | **1-3 ms**, at most the card-steps time [inferred]. Use the pool, not Blueyes' `thread::scope` spawn per submission |
| 5 | **A waiting caller runs only its own jobs**, and the submitting thread's jobs go ahead of other callers' | Blueyes `caada68a1d17` (motivated by a RefCell panic); the priority lane is my proposal | none published | **No.** Our `wide` is one global FIFO. The relay thread's `find_all` compares and the card merges use it too [code] | **0.3-2 ms** [inferred]. Port it before #2's texture pieces in any case |
| 6 | **Fewer wake syscalls on the submitting thread** (chain wakes, or wake helpers in proportion to the work) | trustno1 `8c1fa5d57` (wake-few, which we have) found wakes at 2.4 % of the submitting thread's samples | profile-y-prof60 [page] | wake-few yes. `wide_each` still wakes all 4 helpers whenever n >= 5 [code] | **0.3-1 ms** [inferred] |
| 7 | **The caller spins briefly (<= 30 us) before it sleeps at the end of `wide`**, with an atomic count instead of Mutex+Condvar | ours (`VICTORY_WIDE_SPIN` exists, but it spins the helpers too) | our A/B: "no effect" (CHANGES.md:700) for helpers plus caller | caller-only spin is untested | **0.2-0.8 ms** (Blueyes: tails about 0.76 ms of 7.6) [inferred] |
| 8 | **Cheaper or parallel "nothing new" looks** (`VICTORY_WIDE_NOTHING_NEW`) | Blueyes host.rs (`wide_nothing_new`) | none published; comment: "some 8,000 of 9,000 refreshes a frame copy nothing ... they held the submission back" | No. Up to 256 per flush are looked at one by one on the submitting thread [code] | **0.5-1.5 ms** [inferred]. Measure first |
| 9 | `VICTORY_HEAP_WORKER` (the index-picked texture pass and its detiling on a thread of its own) | fxceless PR #1007, in victory-4gb main `f6a09d3` | boat: 6.2-6.7 -> 8.65-9.53 fps (3 launches each way); its gain was on the title's recording thread [page] | No [code] | unknown for our submitting thread; mostly a recording-thread gain |
| 10 | `VICTORY_ABSENT_ONCE` (stop asking Windows about known holes at every asking) | fxceless, in victory-4gb main | fxceless run 249: 5.7 ms a frame of the submitting thread in `VirtualQuery` under the guard lock; Dathinel: asks 890,000 -> 50 per 20 s, no frame gain on his card-bound 4 GB card [code comment/README] | No. We ask outside the lock, once per region, at every asking (watch.rs:2245-2268) [code] | 0-2 ms. Check watch tally 9 first |

**Already in our tree** [code]: `WAKE_FEW` (our `wide` has the same wake count, from trustno1 `8c1fa5d57`; Blueyes credits that commit too), `PIPELINE_WAIT_ONCE` (pipeline/make.rs, on), `LIGHT_REFRESH` (watch::light, on), `PARALLEL_REFRESH`, which is the same idea as our `VICTORY_WIDE_TEXTURES` (on), `STEP_INDEX` (our `ByCopy` indexes in `copy_spans`, `stale_under_flights` and `declared_writes`), `FILLS_PLAIN` (our `safecopy`, on, copies everything in place with `rep movsb`, fills included), and `SETTLE_ROOM`'s merge cap (ours is 4096 with card steps, which equals their 512 x 8).

**Tried here and dropped:** `TOUCHED_LIST`. A queue of touched card copies for `card_dirty` (review CC-2) measured -0.05 ms and was not kept (CHANGES.md:597). Our `VICTORY_CARD_DIRTY_FLAGS` covers most of it.

**Does not apply to us:** `SETTLE_ROOM`'s "waiting for the card 17.7 -> 4.6 ms". Our submitting thread waits 0.0 ms for the card (brief; CHANGES.md:692). `LOOKUP_CACHE` (fork PR #1237) saves time on the title's recording threads, not on the submitting thread.

---

## 1. Our helper pool as it stands [code]

`crates/victory-gpu/src/shadow.rs`

- `wide_threads()` (l.1660): `available_parallelism / 4`, clamped to 2..6. On the Ryzen 7 7700 (16 logical processors) that is **4 helpers**. Blueyes' 7900X gets 6. There is no `VICTORY_WIDE_THREADS` (trustno1 `64d4931b` added one; Dathinel ports it).
- `workers()` (l.1664): one global `Mutex<VecDeque<Job>>`, a `Condvar more` and an atomic `there`. Each helper calls `keep_helper_on_fast_cores` (a no-op on a 7700, where all cores are one class), then `raise_helper()` (a no-op unless `VICTORY_HELPER_PRIORITY`). Then it loops: `spin` (0 us by default, so none), lock, `pop_front`, or wait on the condvar.
- `wide(jobs)` (l.1702):
  1. It pushes every job, each wrapped to decrement `left: Arc<(Mutex<usize>, Condvar)>`.
  2. It wakes `min(jobs-1, threads)` helpers with `notify_one`. Each is a system call on the submitting thread when a helper is asleep (`NtAlertThreadByThreadIdEx`, per trustno1 `8c1fa5d57`).
  3. **It pops and runs jobs from the front of the shared queue until the queue is empty. Any job: its own, a nested call's, or another thread's.**
  4. `spin(|| left == 0)` is a no-op by default, so **`left.1.wait(n)`: the submitting thread sleeps on a condvar until the last helper finishes its last job and calls `notify_all`.** This is where the submitting thread waits for helpers.
- `wide_each(n, f)` (l.1764): `min(threads+1, n)` loop jobs, each claiming the next index from an `AtomicUsize`. Granularity is **one item**: one copy's whole span, one texture, or 64 fills. The submitting thread takes the first loop job and keeps claiming items until the counter runs out. It then drains the loop jobs no helper took (they exit at once) and waits only for helpers that are mid-item. **The submitting thread's wait is therefore the remainder of the longest item a helper claimed last.**

`crates/victory-gpu/src/host.rs`, the `Batch` (l.7892 on)

- `refresh_front` (l.8341). This is the path in use, since the launcher sets `VICTORY_JOIN_PARTS=8` and that turns `refresh_front()` on.
  1. `front_spans` yields **one span per copy** (min..max of all its refreshes). Textures due are collected (`wide_textures`).
  2. With 256 spans or fewer, `spans.retain(!nothing_new)` runs **on the submitting thread**, one span at a time.
  3. `ask_ahead`.
  4. `wide_each(spans + textures)`: "the textures first: they are the longer pieces", then spans **in step order**, not by size.
- `flush()` -> `refresh_textures()` (its own `wide_each` over textures), then `flush_all()`. That is another group: the same serial `nothing_new` retain when there are 256 or fewer, then `ask_ahead`, then `wide_each` with one item per copy. With 64 groups a frame (brief), each group ends with its own tail.
- `fill()` (l.8480): `wide_each` in parts of 64 fills, used when there are 96 or more fills.
- `refresh_ahead` (l.8433): `wide_each`, one item per copy.
- Inside an item: `Batch::update` -> `Shadow::update` (shadow.rs l.3894) -> `update_free`:
  - `watch::writes`: answered from the journal when the submission's one asking holds the range. Otherwise it goes to the kernel (GetWriteWatch, 30-70 us per call) or to `guard()`, which takes the **guards' lock** that the title's fault handlers also take.
  - Then `copy_stale` (l.4040), which **holds `self.copied` across `take_all`**.
  - `take_all` (l.4128) nests a `wide_each` only when the changed bytes are **1 MiB or more** (`LONG = 1 << 20`, `PART = 256 << 10`). Below that, the copy is one thread's job.
  - A buffer nothing watches is copied whole in one go: `self.copy(from, to)` at l.3997, counted as `copystat::C::WholeBytes`.
- A texture item (`Staging::refresh`, texture.rs l.1255):
  1. It asks the guard or the watch.
  2. It waits for the remap lock `title_memory_reading`. The launcher sets `VICTORY_TEXTURE_NO_WAIT=0`, so it waits. `REFRESH_WAITS[2]` times this.
  3. It hashes **the whole texture** with `digest` (scalar, 4 lanes of 64x64 multiplies per 64 B), on its turn (every 8th frame), when hot, or when written.
  4. It detiles the texture when it changed. All of this happens on **one** thread.

### 1.1 Where the submitting thread can end up waiting on one long job [code + inferred]

1. **Big changed buffer spans under 1 MiB of changed bytes** are one item: 64 KiB to 1 MiB copied by `rep movsb` from title memory, about 10-130 us. Spans of 1 MiB or more nest a `wide_each`. Those nested parts are picked up only by helpers that are already **idle and asleep**, because the other helpers' outer loop jobs never go back to the queue while the outer counter has items. So the nested parallelism starts only after a 50 us or longer wake.
2. **Whole copies of unwatched buffers** (the `WholeBytes` counter) are one item of any size. Blueyes: "a whole copy of a buffer nothing watches was one job of up to milliseconds while the other threads waited" (comment on its `copy_wide`).
3. **A big texture**: its whole-texture hash (16-21 MB for a 4K BC7 with mips, about 1.5-3 ms at a few GB/s [inferred]) and its detile both run on one thread.
4. **Lock waits inside an item**: the guards' lock (title faults hold it; brief: guard-lock waits 5.7 ms a frame on the title's side), the texture remap lock (`TEXTURE_NO_WAIT=0`), and `copied`. The item is long because it waits, not because it copies, so splitting does not help here. Priority and ordering do.
5. **Helpers preempted.** The title pins 13 threads at "highest" on processors 0-12, with its submitting thread time-critical (CHANGES.md "Found"). Our helpers run at normal priority. A helper taken off its processor mid-item holds the join. This is exactly what trustno1 `80c70b71` measured on a 6-core CPU ("often not running while it waited").
6. **Other callers in the same FIFO**:
   - The relay thread calls `find_all` from `RelayBack::look` (host.rs:3788, from `relay_land` on `victory-relay`). That is about 1 MiB compare jobs.
   - The relay thread also runs `wide_run` card merges (host.rs:5375, `card_back` from `relay_card_back`).
   - `send.rs` `copy_all` copies more than 4 MB.

   While those jobs are queued: (a) the submitting thread's loop jobs sit **behind** them, so helpers do not help the submission; (b) the submitting thread's own pop loop (step 3 above) **runs the relay's jobs** before it returns. Both put another thread's work on the critical path. The size depends on how often a relay landing overlaps a preparing. The brief's "12.6 ms of copying back, which thread carries it is open" is relevant here: part of it can land on the submitting thread through `wide`.
7. **The tail itself.** When the submitting thread finishes its items before the helpers do, it sleeps on `left`'s condvar and pays a wake-up when the last helper calls `notify_all`.

---

## 2. Vaximous/Victory-Blueyes

Repo: https://github.com/Vaximous/Victory-Blueyes. README: https://raw.githubusercontent.com/Vaximous/Victory-Blueyes/HEAD/README.md. Test PC: RTX 4070 Ti 12 GB, driver 617.42, Ryzen 9 7900X (12 cores), 64 GB, Windows 11, Series S [page].

### 2.1 The finding [page]
The README's "Where a frame goes (bench9, moving)": "Preparing (CPU) ~45-51 ms ... Much of this time it spin-waits on 6 helper threads that sit idle about half the time, because job sizes are uneven."

The numbers behind it are in the doc comment of `refresh_pieces()` (host.rs, HEAD; commit 32b536f) [code]:

> Run fm14: the threads that refresh were busy half the time they were given (6 threads, 7.6 ms a frame of the submitting thread's waiting for them, wake-ups and tails a tenth of it): the longest refresh of a group is 37 us at the median and 527 us at the 90th percentile, and the others stand while it runs.

Their benchmark table: bench8 62.5 ms (16.0 fps, p99 162 ms) -> **bench9 60.4 ms (16.6 fps, p99 135 ms)**, which is "early depth, copies split across threads, no-freeze pipelines" together. **No separate figure exists for the pieces** [page]. The README does not say "spin-wait" in the code sense: their `VICTORY_WIDE_SPIN` also defaults to 0 [code]. The wait is the same condvar wait as ours.

### 2.2 The commits (all 27 Nov 2026)

| Commit | Title | What changed [code] |
|---|---|---|
| `2b8934b` (shadow.rs +80 -10) | "Kept threads: wake one per job; card copies' changes from a list of the touched ones" | `VICTORY_WAKE_FEW`, "Ported from VIctory-NVIDIA 8c1fa5d57 (GPL-3.0)", the same code we have but behind a switch. `VICTORY_TOUCHED_LIST` is a `static TOUCHED: Mutex<Vec<Weak<Shadow>>>` pushed when `card.touched` flips. Comment: "Without it each submission looked at every copy (some 3,900 in the first gameplay area, about 28 submissions a frame)". No ms published. |
| `32b536f3f25c248fb873427a60508a23cb633a0a` (host.rs +100 -3, texture.rs +71 -5; parent `dfadcae`) | "Refreshes: long ones in pieces any thread takes, big textures read and detiled on the threads beside (VICTORY_REFRESH_PIECES, on)" | See 2.3. |
| `105305a4c8f0ad39ea40f8e04264c4935351cc1e` (shadow.rs +44 -10) | "Refreshes: long copies cut into small pieces for the kept threads (VICTORY_WIDE_PIECES)" | `wide_pieces()` returns (128 KiB, 64 KiB) when on, (1 MiB, 256 KiB) when off, used in `take_all`, `copy_changed` and a new `copy_wide` for unwatched whole copies. Message: "median job 37 us, p90 527 us". |
| `caada68a1d171ce09a84a0663c69e2d2e610358c` (shadow.rs +15 -5, texture.rs +22 -7; parent `b6f6136`) | "Kept threads: a waiting caller runs only its own jobs; texture reads re-entrant" | Jobs are tagged `(call_id, Job)`. The waiting caller does `queue.iter().position(\|j\| j.0 == call)`; helpers still take any. `with_read` takes the buffer out (`mem::take`) and drops buffers over 16 MiB. Cause: the "RefCell already borrowed" panic in run ow20-move (a texture refresh inside a texture refresh's read). |
| `b6f6136` | "Pipelines: each waited for one budget over the run (VICTORY_PIPELINE_WAIT_ONCE)" | We have this (pipeline/make.rs; the launcher's comment says on by default). |
| `754b14f` | "Submissions: refreshes in front made beside the choosing of the steps on the card (VICTORY_STEPS_BESIDE_REFRESH...)" | See 2.4. |

### 2.3 REFRESH_PIECES and WIDE_PIECES: the code [code]

The span splitter (host.rs HEAD):
```rust
const REFRESH_PIECE: usize = 16 * crate::watch::PAGE;   // PAGE = 64 KiB, so 1 MiB
fn in_pieces(spans: Vec<(Arc<Shadow>, usize, usize)>) -> Vec<(Arc<Shadow>, usize, usize)> {
    if spans.iter().all(|s| s.2 - s.1 <= REFRESH_PIECE) { return spans; }
    let mut out = Vec::with_capacity(spans.len());
    for (shadow, from, to) in spans {
        let mut at = from;
        while to - at > REFRESH_PIECE {
            let cut = (at + REFRESH_PIECE) / REFRESH_PIECE * REFRESH_PIECE;
            out.push((shadow.clone(), at, cut));
            at = cut;
        }
        out.push((shadow, at, to));
    }
    out
}
// in refresh_spans (their refresh_front), after nothing_new and ask_ahead on the WHOLE spans:
let spans = if refresh_pieces() && spans.len() + due.len() > 1 { in_pieces(spans) } else { spans };
crate::shadow::wide_each(spans.len() + due.len(), ...)
```

Big textures (texture.rs HEAD):
- `BIG_TEXTURE = 2 MiB`.
- `copy_in_pieces` reads the texture's memory in 1 MiB pieces with a nested `wide_each`.
- `Staging::detile` runs `wide_each(self.footprints.len(), |i| me.detile_part(tiled, i, held))` when there is more than one subresource and the texture is at least 2 MiB. Each subresource writes its own part of the staging buffer.
- **The hash stays whole on one thread.**

The unwatched whole copy (shadow.rs HEAD, `copy_wide`): when on and at least 128 KiB, it is cut into 64 KiB parts on `wide_each`.

### 2.4 STEPS_BESIDE_REFRESH [code]
`warm_spans(runs, parts)` keeps the front spans that nothing can change while the card steps are chosen: no `writes_pending()`, and not on a 64 KiB page of `line().written` or of the lists' own `Copy`/`Placed` destinations. Then:
```rust
std::thread::scope(|scope| {
    let beside = scope.spawn(move || warm_up(warm));   // own ask_once + wide_each of updates
    let own = self.card_steps(runs);
    let _ = beside.join();
    own
})
```
The refreshes in front then find those copies up to date. The comment is from run fm14: "the card idle 11.4 ms a frame between 11.3 submissions ... the steps on the card some 3 ms, then the refreshes in front". No after-figure was published. **Note: it spawns an OS thread per submission.** [inferred: on Windows that costs about 30-60 us each, 11-28 times a frame.]

### 2.5 VICTORY_THIN [page]
"`VICTORY_THIN=0`: slower (198 ms) and white, blotchy skin. Keep `THIN=1`." Our launcher sets `VICTORY_THIN='0'` because "deferred list recording can wash out the whole 3D scene on NVIDIA (7900XTX fork issues #112 and #62)" (scripts/play-nvidia.ps1:45-46). This is a recording-thread matter, not the submitting thread's. With THIN=1, 8 more translator threads (`VICTORY_THIN_THREADS` default 8) would compete with our 4 helpers for the same processors, which makes #1 (helper priority) matter more. [inferred]

---

## 3. Dathinel/victory-4gb

Repo: https://github.com/Dathinel/victory-4gb. Branches `main` (fxceless/victory-fork plus ports) and `coolfox-4gb`. HEAD = `main`. The switches named in the task are on `main` and came in through **fxceless/victory-fork** commits merged there (the author shown on those commits is fxceless) [page/code]. Dathinel's own machine (RTX 3050 Laptop 4 GB, Ryzen 7 7435HS) is **card-bound**: "the card is the limit ... cutting 10 ms of CPU time did not shorten the frame" [page].

| Switch | Origin | Measured | Code [code] | Ours |
|---|---|---|---|---|
| `VICTORY_PARALLEL_REFRESH=1` | fxceless `ceb9e1f7a018` (merged as `0ee394b`) | "-8.7 / -9.4 ms of the preparing thread's work at equal draws", 2 launches, switched every 20 s; checks run 3.6-3.8 at a time side by side; about 20 ms together with SETTLE_ROOM. `VICTORY_WIDE_REFRESH`, `VICTORY_VIEW_KNOWN` and `VICTORY_CARD_HASH_WIDE` measured no gain in that tree [page] | host.rs `parallel_refresh()`: texture checks gathered between our writes and run on the helper pool. Doc: "textures N ms is 11-12 ms of a boat frame's preparing (runs 319-321, 28-30 MB hashed a frame)" | **Have it** as `VICTORY_WIDE_TEXTURES` (on), in `refresh_front` and `refresh_textures` |
| `VICTORY_SETTLE_ROOM=1` | fxceless `06702fe` | "waits for the card 4.6 ms a frame instead of 17.7 at the first boat mission, and its work is 11.5 ms less a frame at equal draws (one launch, switched on and off every 20 s)" [page]. Doc: settles 4.9-6.6 ms a frame (runs 311, 316), the merge gave up 0.55 times a frame for more than 512 runs | `late_most()` x2 and the merge-runs cap x8 | Not applicable: we wait 0.0 ms for the card. Our caps are `VICTORY_LATE_WAIT_LISTS` 256 and 4096 runs with card steps |
| `VICTORY_LOOKUP_CACHE=1` | fork PR #1237 | doc: the title's six recording threads spent 54 ms a frame in buffer lookups (prologue) | per-thread cache of buffer lookups, valid while `TABLES_CHANGED` is unchanged | Recording threads, not the submitting thread |
| `VICTORY_STEP_INDEX=1` | fxceless | none | `declared_by_index` / `grouped` replace a per-step search | Have the equivalent (`ByCopy`) |
| `VICTORY_FILLS_PLAIN=1` | fxceless, with `VICTORY_COPY_PLAIN` | plaincopy.rs doc: "run 225's profile has the submitting thread 35 ms a frame inside ZwReadVirtualMemory for about 100 MB" | fills under 256 B by `rep movsb` with a fault handler | Have: `safecopy` (on) covers all title reads |
| `VICTORY_LIGHT_REFRESH` | fxceless | | | Have (watch::light, on) |
| `VICTORY_ABSENT_ONCE=1` (+`VICTORY_ABSENT_MS=told`) | fxceless | doc: "run 249 has 5.7 ms a frame of the submitting thread in VirtualQuery under guard, with the guards' lock held". Dathinel: "questions to Windows fall from about 890,000 to about 50 per 20 s; no frame gain seen" (card-bound) [page] | blocks noted absent are not asked again until the runtime says it mapped them | **No.** We ask once per region per asking, outside the lock (watch.rs:2245-2268). Check watch tally 9 (uncommitted questions) on the frame line |
| `VICTORY_HEAP_WORKER=1` | fxceless PR #1007, merged in `f6a09d3` (needs `VICTORY_LATE_WAIT`) | "+40 % world frames at the boat": 6.2-6.7 -> 8.65, 9.50, 9.53 fps, 3 launches each way; the preparing thread was the limit at about 70 ms [page] | heap_worker.rs: the index-picked texture pass (which runs on a title recording thread "up to 250 ms of every frame while a backlog waits") moves to its own thread; its detiling, which then ran on the submitting thread, runs there too; uploads go in host lists run ahead of the next submission | No. Our `heap_textures` (draw.rs:2211) runs on the recording thread. Gain for our submitting thread unknown |
| `VICTORY_HELPER_PRIORITY` (on) | trustno1 `80c70b719f2cd0c21d7acbb2b19caccc469b43ba`, Dathinel `ebe110baf1de282b223388bba65a09aa514a95b7` (PR #29) | i5-12400F + RTX 3060, run10, Series S 540p, off/on in one run: **8.6/9.6 fps, refreshes 23.1/17.6 ms a frame, waiting for heap records 6.2/2.5 ms, card idle behind the submitting thread 24.7/13.2 ms** [page] | ABOVE_NORMAL for `victory-wide-N`, `Pool::help` (land), `victory-heap-sync`, `victory-aside`; a `Priority` type re-applies on change, so VICTORY_AB can flip it | Off and unmeasured here; no AB; aside not raised |
| `VICTORY_WIDE_THREADS=<n>` | trustno1 `64d4931b` | none | override of `n/4` | No |

Dathinel PR #38 (https://github.com/Dathinel/victory-4gb/pull/38) is a cautionary measurement. A batch of CPU ports cut copying back by 7.6 ms and preparing by 2.5 ms, yet the frame stayed at 112.3 against 112.0 ms, because the card was the limit (runs 125-126) [page]. Brief question 7 applies: shortening our submitting thread pays only while the card waits on us. It does here: the card is idle 10.7-13.3 ms a frame waiting on us.

---

## 4. Proposals for our tree, with mechanism and estimates

All ms figures are **[inferred]** unless a measurement is cited. "Same picture" means the set of bytes refreshed, hashed and compared, and the order relative to title writes, stay unchanged.

### P0. Measure the waiting first (diagnostics only, about 40 lines in `wide`)
Add to the frame line, per frame:
- (a) the caller's own job time inside `wide`;
- (b) time from "queue empty" to return (the tail);
- (c) the count and microseconds of jobs the caller ran that belong to **another `wide` call** (needs a call tag, which P2 adds anyway);
- (d) the longest single job per call, as a p50/p90 histogram;
- (e) `notify_one` calls made by the caller.

Also time the serial `nothing_new` retains in `flush_all`/`refresh_front` on their own.

This answers question 1's "waiting on helpers" share directly. The existing timeline spans ("work spread over threads", "a job for another thread", "a copy's refresh", "a texture's refresh") can also give it from a timeline capture, without new code.

### P1. Helper priority on, made switchable inside a run (`cores.rs`, `host/aside.rs`)
- Port trustno1 `80c70b71`'s `Priority` type, so `VICTORY_AB=23,VICTORY_HELPER_PRIORITY` works.
- Raise `victory-aside` as well (we call only `keep_on_fast_cores` there, aside.rs:69).
- Test both levels. ABOVE_NORMAL is still below the title's 13 "highest" threads; HIGHEST ties with them.
- Picture: unchanged, since only scheduling changes.
- Estimate **1-5 ms** off refreshes plus the heap-record wait. trustno1 measured -5.5 ms of refreshes and -3.7 ms of record wait on a 6-core CPU; our 8 cores are less oversubscribed, but the title's pinning to 0-12 leaves helpers mostly on 13-15.

### P2. Per-call job tags, and a lane for the submitting thread (`shadow.rs` `Workers`, `wide`)
- Port Blueyes `caada68`: `(call, Job)`, and the waiting caller takes only its own call's jobs. This stops the submitting thread running the relay's `find_all` and merge jobs.
- Add a second deque (or a flag per call): calls made from the submitting thread (a thread-local set in `HostQueue::submit`) go to an **urgent** deque, and helpers pop urgent first. The relay's compares then use only helpers that have nothing urgent.
- Either way, lock-free per-call state (the `wide_each` atomic counter is already per call) makes the shared Mutex a minor cost. The point is ordering, not lock cost.
- Same picture: yes; only who runs what changes.
- Prerequisite for P3c: texture pieces nest `wide` inside `with_read`'s RefCell borrow. Without it, the same panic Blueyes hit in run ow20-move.
- Estimate **0.3-2 ms**, depending on how often a relay landing overlaps a preparing (P0c says).

### P3. Pieces (`host.rs` refresh_front/flush_all, `shadow.rs` take_all/update_free, `texture.rs`)
- **a. take_all threshold.**
  - `LONG` 1 MiB -> about 512 KiB and `PART` 256 KiB -> about 128 KiB.
  - Blueyes uses 128 KiB/64 KiB. A 64 KiB part is about 8 us of copying, well under one wake (50 us or more), so pieces that small pay only in the tail.
  - Same change for the unwatched whole copy (`self.copy(from, to)` at shadow.rs:3997), as Blueyes' `copy_wide`. First check `copystat` "whole" MB a frame to see whether it matters.
- **b. Span pieces.** `in_pieces` at 1 MiB, after `nothing_new` and `ask_ahead` on the whole span, as Blueyes does.
  - **Caveat [code]:** in both trees `copy_stale` holds `Shadow::copied` across `take_all`. Pieces of **one** copy on several threads therefore serialize on that mutex for their whole copy. Blueyes' REFRESH_PIECES parallelizes only the askings and different copies, and blocks helpers in a mutex (sleep and wake) otherwise.
  - To get real parallelism inside the 174 MB heap's copy, note the pages under the lock, release it, then copy. Pieces are disjoint pages, so that is safe among themselves. The relay's `merge_under_writes` also writes `copied` (shadow.rs ~l.3830), so the order against it needs review before this goes in. Until then, prefer (a), whose nested parts run under the one lock.
- **c. Big textures** (2 MiB or more).
  - Detile per subresource on `wide_each` (Blueyes `32b536f`).
  - Also **hash in 1 MiB pieces**: a digest of the pieces' digests, on `wide_each`. Blueyes left the hash whole. Our `digest` is scalar, so a 16-21 MB texture's hash is an estimated 1.5-3 ms on one thread.
  - The digest value changes, but it is compared only with its own previous value, so the picture is the same. Count `HASHED_WHY` bytes a frame to size this.
- Estimate for P3 together: **2-4 ms**. Blueyes measured 7.6 ms waiting a frame, of which about 6.8 was behind long pieces. They published no after-figure.

### P4. Longest-first order (LPT) in each group (`refresh_front`, `flush_all`)
- After the submission's one asking (`ask_once`), the journal already tells how many pages of each span are written since they were taken. Turn `Shadow::nothing_new` into `stale_pages(from, to) -> Option<usize>` (None: would have to ask, so treat it as long), and use one pass to drop the zeros and give a cost to the others.
- Sort the spans by cost, descending. Put textures due first by `size` (as now), then the spans.
- Same picture: yes, because refreshes in one group are independent (that is what makes `wide_each` legal now).
- Estimate **0.5-2 ms**, overlapping with P3. LPT alone typically halves the tail of a greedy list schedule.

### P5. Fewer wake syscalls on the submitting thread (`wide`)
- Today `wide_each` with n >= 5 calls `notify_one` 4 times before it starts its own work.
- Option 1, chain wakes: wake one helper, and have every helper that takes a job wake one more while `there > 1`.
- Option 2, size the wake by the work (for example one helper per expected 100 us of work, from P4's cost).
- Same picture: yes.
- Estimate **0.3-1 ms** (trustno1: wakes were 2.4 % of the submitting thread's samples before wake-few).

### P6. End-of-`wide`: spin the caller only, on an atomic (`wide`)
- Replace `left: Arc<(Mutex<usize>, Condvar)>` with an `AtomicUsize`.
- The caller spins up to about 20-30 us (`spin_loop`) once the queue is empty, then sleeps with `WaitOnAddress`. The helpers do not spin.
- Our earlier `VICTORY_WIDE_SPIN` A/B spun the helpers too, at 50 us after every job, on processors the title wants. It showed no effect (CHANGES.md:653-700), so this caller-only form is untested.
- Same picture: yes.
- Estimate **0.2-0.8 ms** (Blueyes: wake-ups and tails about a tenth of 7.6 ms).

### P7. Let the submitting thread work while helpers refresh
- **a. Blueyes `754b14f` (STEPS_BESIDE_REFRESH):**
  - Start `warm_spans`' refreshes (copies no flight writes and no list step or flight touches) on the pool, while the submitting thread runs `card_steps(runs)`. Use an asynchronous `wide` that returns a join handle, not `thread::scope` + `spawn` per submission.
  - Our order at host.rs:5763 -> 5888 is the same as theirs before the change, and the launcher runs `VICTORY_CARD_STEPS=2`.
  - Same picture: their `warm_filter` rule. The refreshes in front run afterwards as before and find the warm copies up to date.
  - Estimate **1-3 ms**, at most the card-steps time a frame (their fm14: about 3 ms).
- **b. Further overlap with the same handle:**
  - Pure walks over the steps can run before the join, with no join first: `declared_writes(runs)`, `picked::declare(runs)`, and building the `lists` vector in `run_deferred` up to the first step that writes title memory or flushes.
  - Same picture: these read no host copies the pool is writing. Verify per function.
  - Estimate 0.5-1.5 ms.

### P8. The serial "nothing new" looks (`flush_all`, `refresh_front`)
- With 256 spans or fewer, each look locks `pending` (if any), `copied` and `ranged`, and reads the journal, **on the submitting thread**. That is about 900 of the brief's 5,026 known-nothing refreshes a frame, if the heap's 4,100 views are the "many" group [inferred].
- Options:
  - Take the journal's read guard once for the whole retain, and skip the `ranged` mutex when the per-page notes already answer.
  - Or Blueyes' `VICTORY_WIDE_NOTHING_NEW` (spread the looks when there are 24 or more), which pays a wake per group.
- Measure first (P0).
- Estimate **0.5-1.5 ms**.

### P9. Lower priority
- `VICTORY_WIDE_THREADS`, for trying 5-6 helpers once P1 is on. With 4 helpers on 16 logical processors and the title on 0-12, more helpers help only if they actually run.
- `ABSENT_ONCE`, only if tally 9 shows many uncommitted questions a frame.
- `HEAP_WORKER`, only if the timeline shows the submitting thread detiling heap-picked textures.

### A rough total
If our refresh groups waste about half of 5 threads x 13.9 ms, as Blueyes' did, the waiting is about 5-7 ms of the 13.9. P1 + P2 + P3 + P4 could recover about 3-5 ms of it, and P5-P8 about 1-3 ms more of the submitting thread. All of this is **inferred** until P0 measures the tail. Compare with `ab.ps1` (cold or warm cache the same, about 23 s VICTORY_AB phases), using median and p95 frame ms, preparing ms and card-idle ms. A run with missing draws fails the comparison.

---

## 5. Sources
- Blueyes README: https://raw.githubusercontent.com/Vaximous/Victory-Blueyes/HEAD/README.md
- Blueyes code: https://raw.githubusercontent.com/Vaximous/Victory-Blueyes/HEAD/crates/victory-gpu/src/{shadow,host,texture,watch}.rs
- Blueyes commits: https://github.com/Vaximous/Victory-Blueyes/commit/2b8934b, /commit/32b536f, /commit/105305a, /commit/caada68, /commit/b6f6136, /commit/754b14f; list: https://github.com/Vaximous/Victory-Blueyes/commits/HEAD
- victory-4gb README: https://raw.githubusercontent.com/Dathinel/victory-4gb/HEAD/README.md
- victory-4gb code (main): https://raw.githubusercontent.com/Dathinel/victory-4gb/main/crates/victory-gpu/src/{host,shadow,watch,texture,plaincopy,heap_worker}.rs
- victory-4gb commits: https://github.com/Dathinel/victory-4gb/commit/ceb9e1f, /commit/06702fe, /commit/f6a09d3, /commit/ebe110b; PRs https://github.com/Dathinel/victory-4gb/pull/29, /pull/38
- trustno1: https://github.com/trustno1-coder/VIctory-NVIDIA/commit/80c70b71, /commit/8c1fa5d57
- Ours: crates/victory-gpu/src/shadow.rs l.1560-1800 (pool), 1842-1990 (find_all), 3894-3997 (update), 4040-4160 (copy_stale/take_all); host.rs 3788 and 5375 (relay users of the pool), 5755-5965 (submit order), 7849-8615 (Batch); texture.rs 380-500 and 1255-1520; cores.rs; land.rs 255-300; CHANGES.md 579, 597, 653-700; docs/settings.md 294; scripts/play-nvidia.ps1 36-70.
