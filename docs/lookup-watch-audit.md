# Host-copy lookups and write-watch askings: an audit

Kelvaroq's 60 s sample across all the title's threads (round 6 brief) put three of our costs at the top:
`NtProtectVirtualMemory` at 160 ms a second (round 6 package BD), shadow lookups at 131 ms a second, and
`NtGetWriteWatch` at 128 ms a second. This page covers the second and the third. It was written by reading the code
at `4e80106`; nothing here was profiled or run in the title. The new switches are off by default and `VICTORY_AB`
can flip them.

## Shadow lookups (`shadow::find`, `shadow::find_any`)

### Who asks, and how often

Nearly all lookups run on the title's recording threads, inside its command-list calls (`docs/bind-audit.md`).

| Caller | When | Ask |
|---|---|---|
| `draw.rs` `root_view` | every root CBV and SRV of every stage, at every draw or dispatch that binds one | `find(address, 1)` (no length) |
| `draw.rs` root UAVs, `USER_VIEW_BIAS` | every root UAV; every user word that asks for a view's bias | `find(address, 1)` |
| `draw.rs` `prepare_for` | every vertex and index view of a draw | `find_any(address, size)` |
| `draw.rs` `execute_indirect` | every indirect execution: its arguments and its count | `find_any(arguments, len)` |
| `draw.rs` `readable` and `buffer_copy` | every buffer view of a table the draw reads | `find(address, len)` |
| `descriptor/host.rs` `buffer_srv`, `make_twinned` | a view not made yet in this recording | `find(address, len)` |
| `memory.rs`, `host/card_steps.rs`, `host/place.rs`, `host/direct.rs` | the memory directory, card steps, copies at their place | `find`, `peek`, `in_buffer` |

A world frame has 5,600 to 11,400 draws, and each draw asks some 5 to 15 times. That makes tens of thousands of
lookups a frame, from five threads at once.

### What a lookup costs

`lookup` (shadow.rs) works in steps:

1. **The quick answer** (`FOUND`, `VICTORY_QUICK_FIND`, on). A thread-local table of 1,024 asks, keyed by address
   *and* length. It is valid while the buffers' map has not changed at all (`BUFFERS_CHANGED`). A hit costs two
   atomic loads of a shared counter, a `Weak::upgrade` (an atomic on the copy, shared by every thread that asks for
   it), a full fence and a load. It misses:
   - when the address moves: a root view into a ring of constants advances at every draw, and indirect arguments
     walk their buffer record by record;
   - for every thread, at every buffer the title makes or releases anywhere (the count is global).
2. **The buffers' map.** Under its shared lock, a walk of up to 64 `BTreeMap` entries down from the address.
3. **Outside buffers** (memory from the title's own allocator). The walk finds nothing, so it walks all 64 entries.
   Then the windows' map is read under its own shared lock (ZigZagBoi1's change, already here), and the
   window is noted as used (4 relaxed atomics). This path was **never remembered**. Every root view into such memory
   paid two locks and a 64-entry walk, at every draw.
4. **The writer's lock**, only to make a copy for a buffer's first use.

Already done before, and not repeated here:
- `QUICK_FIND`.
- The windows' shared lock.
- `VICTORY_COPIED_SHARED`, `VICTORY_SEND_COPIED_FIND` and `NOTHING_NEW_BATCH`'s lookup caches. These are other
  lookups (`Shadow::copied`, card copies by start, refresh checks).

### What changed (off by default)

| Switch | What | Thread it saves on |
|---|---|---|
| `VICTORY_SHADOW_MEMO` | Each thread remembers eight answers **by the range they serve**. A buffer's copy serves every ask inside the buffer when no other buffer is nested in it. A window serves every ask that names that window. A hit is a scan of eight entries, the counts, an upgrade and a fence: no lock and no walk. Asks outside buffers are now remembered too | the title's recording threads |
| `VICTORY_SHADOW_RING` | Remembered answers (`FOUND`'s and the memo's) survive changes of the map that cannot change them. The last 64 changes are kept with the starts they touched (`memo::Ring`, a sequence lock per slot). An answer stands while none of them touched a start between its floor and its end | the same; it matters only if buffers are made and released while the title draws |

**Why the answers are the same:** see `shadow/memo.rs`. The walk from address `a` meets the entries from `a` down,
and takes the first that reaches the ask's end.
- **A buffer.** With nothing nested in it, the walk meets it first from any address inside it.
- **A window.** It answers an ask when no buffer starts in it and the 64 entries below it all end before it. The walk
  from any address in the window then meets exactly those 64, and none of them reaches the ask.
- **Changes.** A change at a start below the answer, or below the 64th entry, is never met before it. A change above
  the ask's address is never met at all.
- **Copies.** A copy made for an entry that had none changes no remembered answer: answers are remembered only of
  entries with a copy, and an entry without one, met first, would have been the answer. A copy taken out of entries
  (`in_place_let_go`) counts as a change at every start below its end.
- **The windows' map.** Any change of it (a window made or let go) drops what is remembered of windows.

**Never a replaced copy:**
- Every hit rechecks both counts after a full fence, as `FOUND` already did.
- `let_go_idle` moves the windows' count before it reads strong counts. A thread that took a window it remembered
  either holds it by then (so it is kept), or sees the count moved and drops it.
- With the memo on, `let_go_idle` first looks for idle windows under the shared lock. It takes the writer's lock only
  when it found one, so that the count does not move at every submission.

**Checked by model:** `memo::tests::a_region_that_stands_answers_as_the_walk`, run on Linux in a scratch copy.
- Random maps of nested buffers, with random inserts and removals.
- Asks clustered as draws ask them.
- With and without the ring.
- Every answer that stands equals a fresh walk: 26,000 of 180,000 asks, 14,000 of them through the ring.
- Two deliberate mistakes fail it: the window's floor taken as its start, and a buffer's region one byte too long.

The ring's sequence lock was also run with one writer and three readers for 200,000 changes.

**Counters:** a new line, "host copies looked up per frame". It gives, for the title's threads and for ours:
- lookups, and an estimate of their milliseconds (one lookup in 64 is timed);
- how each was answered: remembered by range, remembered by ask, from the buffers' map, outside buffers, or under the
  writer's lock;
- remembered answers found stale, and those kept through changes elsewhere.

With both switches off, the line still says what the memo would have to beat.

### Not done

- **Handing out a borrowed copy instead of an `Arc`.** The upgrade's atomic is on the copy, shared by every thread
  that asks for it. A borrow tied to the list's lifetime would avoid it, but it changes every caller.
- **Batching a bind's lookups.** A draw's root views mostly find the same window. With the memo, the second and later
  ones are memo hits already.
- **`in_buffer`, `small_buffer_in` and `peek`** (memory directory, copies at their place) still walk under the
  shared lock. They are not on the recording threads' per-draw path.

## Write-watch askings (`GetWriteWatch`)

### Where the kernel is asked

There is one call site, `watch::kernel_written`, always with `WRITE_WATCH_FLAG_RESET`. It is reached from these
places.

| Path | Thread | How often |
|---|---|---|
| `ask_once` (`VICTORY_ASK_ONCE`, on): `ask_ahead_marked` runs (refused runs asked again by halves), then `ask_rest` (each range that lies alone), or `ask_reservations` (`VICTORY_WATCH_RESERVATION`) | the submitting thread: with the launcher's settings, the title's own thread inside `ExecuteCommandLists` | once a submission |
| `ask_ahead` per flush | the same, while no asking stands | each flush after a step of ours ended the asking |
| `writes` / `with_writes` (a refresh's own) | the submitting thread and its helpers, the texture pass, `memory.rs` | every refresh of a range the standing asking does not hold |
| `ask_next`, `ask_wanted`, `warm_ask`, `ask_early` | threads of ours | only with their switches |

Already done before, and not repeated here:
- `ASK_ONCE`: one asking a submission, instead of one per flush and copy.
- `REFRESH_SKIP`: binary search of what is held.
- `PLACEHOLDER_LIST`: no call for ranges in placeholder reservations. Refusals went from 375 to 6 a frame.
- `LIGHT_REFRESH`: view memory known by its bits.
- `WATCH_HOT`: hot pages left out of askings.
- `WATCH_RESERVATION`: Kelvaroq 0045, from the same 128 ms a second.
- `ASK_SHARED` with `ASK_WANTED` and `WARM`: one asking serves the submissions queued before it.
- `ASK_AHEAD_NEXT`, `ASK_SERIAL`, `REFRESH_SCRATCH`.
- `MEMORY_COPY_STEP`: `CopyMemoryToMemoryX` as a buffer copy.

### What is still asked twice

- **After a step of ours.** The title's `CopyMemoryToMemoryX`, where it is neither placed on the card nor made a
  buffer copy, is a `Step::Run`. When it runs, it ended the submission's one asking. From then on:
  - every flush of the submission asked the kernel again (`ask_ahead`);
  - every refresh outside the flushes' runs asked for itself (`writes`).

  This happened on the title's submitting thread and its helpers. ReZOnGithub/VIctory-lap counted 49-50 such steps a
  frame in its run q2. Yet the step tells exactly what it wrote (`run_wrote`, `[dst, dst + len)`, or nothing if a
  side is not committed).
- **The same range at every submission.** VIctory-lap found a 45 MB range asked 7.9 times a frame and found clean
  every time. In this tree's synchronous preparing, nothing exact can skip it: the title may write it between two
  submissions, and only an asking after the submission's call sees that. `ASK_SHARED` covers submissions queued
  before an asking, with `VICTORY_ASYNC_SUBMIT=1`.

### What changed (off by default)

| Switch | What | Thread it saves on |
|---|---|---|
| `VICTORY_WATCH_RUN_TOLD` | A step of ours that told every range it wrote (at most 64) leaves the submission's asking standing. Each told range is noted with `watch::wrote`, as the title's buffer copies at submission are | the title's submitting thread and its helpers (the askings after such a step) |

**Why no write is missed:**
- **What a standing asking does.** A refresh copies every page the journal noted after the copy took it.
- **What `wrote` notes.** Every page of each told range, and the same blocks at the title's other views of them, at a
  new asking number taken after the bytes are in. It also moves the asking's number there. So a copy taken before the
  step copies those pages again, whole, and a copy taken after counts from after the write.
- **Nothing else is written.** The step's only writer is the told copy.
- **The title's own writes while the submission is prepared** are left to the next submission's asking. This is the
  same argument as for every step before the copy: what the submission's lists read was written before they were
  submitted.
- **The kernel's bits** for the step's pages stay set. The next asking finds them again: one copy more, never one less.
- **Guarded view memory** the step writes faults, and the guards note it as before.
- **A step that told nothing, or more than 64 ranges,** ends the asking as before.

**Test:** `watch::tests::a_step_that_told_where_it_wrote_keeps_the_asking_and_is_seen`, Windows only. It runs with the
switch on and off. In both, the page the step wrote reads as written after a copy taken before it, and a step that
told nothing ends the asking.

**Counters:** a new line, "kernel askings of the write watch per frame, by where". For the title's threads and for
ours, it gives three kinds of asking: a refresh's own, the submission's one asking, and a flush's asking ahead. For
each:
- calls;
- milliseconds;
- how many found nothing written.

It then gives the same for askings made while a step of ours had ended the submission's asking, and how many steps
ended it or left it standing.

With the switch off, those askings are what it can save. If "steps of ours that ended it" is near zero, the title's
copies are placed or made buffer copies, and the switch does nothing.

### Not done

- **A memo of refused ranges.** A refusal holds only while the reservations stay as they are, and not every
  allocation and free is told to us. Refusals are about 6 a frame since `PLACEHOLDER_LIST`.
- **Skipping a range found clean at the last asking.** This is not exact for kernel-watched memory, since the title
  writes it without telling us. The exact form is `ASK_SHARED` (asynchronous submissions). Another form is guarding
  such memory instead (a protection change and a fault per first write), which is round 6's `GUARD_*` territory.
- **Texture views asked twice** (`texture.rs` asks with `guarded` false, then true). A view outside placeholder
  reservations is refused twice per check. This is rare since `PLACEHOLDER_LIST`.

## What to check in the title

Use the baseline of [testing.md](testing.md): Series S 1080p, warm cache, `scripts/autotest.ps1` from the same save.

1. **With all switches off,** read the two new lines. They show:
   - how many lookups the title's threads make, and their estimated milliseconds;
   - how many were outside buffers or missed the quick answer;
   - how many kernel askings followed a step of ours.
2. **`VICTORY_AB=23,VICTORY_SHADOW_MEMO,VICTORY_SHADOW_RING`,** with captures. Check that:
   - "remembered by range" grows and "from the buffers' map" and "outside buffers" shrink;
   - the frames match at the same times;
   - `VICTORY_REFRESH_CHECK=1` finds no stale copies.
3. **`VICTORY_AB=23,VICTORY_WATCH_RUN_TOLD`,** with `VICTORY_REFRESH_CHECK=1` and captures. Check that:
   - "while a step of ours had ended the submission's asking" goes to about 0;
   - "left it standing" counts the steps;
   - no stale copies are found, and captures of the scenes where the line counts such steps look the same.

Compare against draws a frame, as for every switch, and the title's threads' line
(`VICTORY_PAD_TITLE_SUBMIT_US`). A saving on these threads reaches the frame only if they are the chain.
