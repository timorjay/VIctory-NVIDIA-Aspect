# 04: VIctory-lap, naixue2233, TRIDENT, victory-perf (questions 1 and 4)

Researched 2026-11-28. Sources: raw.githubusercontent.com (HEAD of each fork), GitHub commit pages and `.patch` via WebFetch, and our tree at `this repository` (HEAD 4d19562).
Labels: **[code]** means I read the code. **[msg]** means a commit message or README states it (numbers are the fork's own, on its own machine). **[inferred]** is my reasoning, not measured.

Downloaded copies of the fork files are under `scratchpad/research/dl04/{lap,yuk,tri,perf}/`.

---

## 0. Summary ranked by expected submitting-thread ms

| # | Change (source) | What it removes from the submitting thread | Their number | Expected here | Picture risk |
|---|---|---|---|---|---|
| 1 | **`VICTORY_WIDE_TWO_ENDS`**, plus textures sorted largest first (lap 6a3fef3) | The submitting thread takes index 0 of `wide_each` itself, and that is the first (longest) texture refresh. The join then waits for it | "refreshes in front took 11.3 and 8.9 ms a frame on submit (bop3, bop4)" [msg]. The after-figure is not in the message | **2-5 ms** of the 13.9 ms [inferred] | none (same items, other order) |
| 2 | **`VICTORY_NOTE_CHUNKS`**: `nothing_new` skips 1 MiB chunks by a per-chunk max note (lap 6a3fef3) | Walks of 9.5-16 GB a frame of page notes to find about 25 MB written | `nothing_new` 9.2 ms/frame on helpers, **1.8-1.9 ms on submit** (bop3/bop4) [msg] | **1-2 ms** [inferred] | none (`=check` mode verifies) |
| 3 | **`VICTORY_TITLE_RANGE`**: a title copy flushes and clears only what it overlaps (lap 6a3fef3) | Our `title_written*` flushes all pending refreshes at every `Step::Copy` (64 flushes a frame) | "41 flushes of 8,999 refreshes, 7,693 known clean (fg2); **1.66 ms** of submit in those flushes (bop4)" [msg] | **1-1.5 ms**, fewer flushes [inferred] | low. It falls back to a full reset when views alias |
| 4 | **`VICTORY_TEXTURE_HASH_EVERY=64`** (lap run.rs default) | Guarded textures' turn hashes drop 8x | "37 MB a frame hashed at the boat, none such found; 4 MB with this, 21.0 to 21.9 fps" vs 20.7 (runs p0, t1, t3) [code comment] | **0.5-2.5 ms**, depending on what our "MB their turn" counter says after `turn_once` [inferred] | a change the guard cannot see shows up to 64 frames late (about 3 s at 20 fps). Ring and video textures are covered by `hot`/`blind_hot_frames` |
| 5 | **`VICTORY_ASK_SHARED`** with asking marks (lap c403372 + 3dc581c) | A submission skips ranges that were asked about after the title queued it, mainly "alone" ranges that find nothing | "submitting thread's asking 7.4 ms, 5.1 ms of it 113 alone ranges that found nothing (q2)" [msg]. No after-figure given | **2-4 ms** only if our asking ms is of that size and submissions are queued well before they are prepared [inferred] | none if done right (marks, floors and stamps). Large port: about 470 lines |
| 6 | **`VICTORY_LAND_NOT_KB=1024`** + `LAND_NOT_COMPARE` (lap) | The compare passes recorded in `card_before` for copies ≥1 MB, plus the relay's fetch and merge of them | 17.5 → 20.7 fps (1 MB); "frame 5 ms shorter of 57" at 16 MB (runs h7/h9/h11) [code comment] | 1-3 ms of the 10.6 ms card copies [inferred] | **real**: the title's CPU never sees shader writes to big buffers. In lap, 64 KB broke ray tracing; with nothing landed the picture went white. Prefer #7 |
| 7 | **Write-combined no-copy-back** (`VICTORY_WC_NO_BACK` in naixue2233/TRIDENT; El1xr `SKIP_WC_BACK`) | Shader writes to title memory the title asked for write-combined (0x400), which its CPU does not read | naixue2233: "whole pieces are dropped". El1xr: 7.3 ms CPU (from the brief) | mostly relay-thread ms. On submit, compares of those copies [inferred] | low (by the console's memory contract). **Our tree drops bit 0x400 entirely** (`HOST_PROTECTION = 0x1ff` in xmem.rs) |
| 8 | `VICTORY_PRELUDE_BESIDE` + `EARLY_RUNS` + `ASK_RUNS_APART` (lap ca02594) | Preludes recorded on the send thread; early askings in runs | "submitting thread worked 41.6 ms a frame without them and 37.2 with them (runs n5 and n4)" [msg] | needs the send thread (other agents' topic) | none (captures of run n10) |
| 9 | `VICTORY_ASK_SPREAD=1` (lap f36a0fc, run.rs default) | `ask_ahead` runs asked on the landing threads | "5.6 ms a frame of the preparing thread at the boat, run bop3" [code comment] (it is unclear whether that is the saving or the cost moved) | 0-3 ms. The kernel may serialize the calls [inferred] | none |

Already in our tree, so not a gain: the 64-thread coalesced card compare with an LDS reduction (victory-perf's rewrite; ours is at `host.rs:2232`). D3D12 breadcrumbs off (our launcher sets `VICTORY_D3D12_DRED='faults'`). A heap pass spread over 16 (`VICTORY_HEAP_SPREAD`, `draw.rs:501`), which corresponds to TRIDENT's `HEAP_INCREMENTAL`.

---

## 1. ReZOnGithub/VIctory-lap

Repo: https://github.com/ReZOnGithub/VIctory-lap (branch `main`, 867 commits). Machine: Ryzen 7 3700X, RTX 5070, Windows 10, Series S 1080p, boat mission, release build. Its tree shares ancestry with ours: `watch.rs` `early`/`note_hot`/`ask_early` are nearly identical line for line.

### 1.1 Texture rehash every 64th frame [code + README]
- README table: "Guarded textures hashed again every 64th frame, not every 8th | 21.5 to 22.3". Status table: "Textures hashed again only every 64th frame | 20.7 | about 22". https://github.com/ReZOnGithub/VIctory-lap/blob/main/README.md
- Code, `crates/victory-gpu/src/texture.rs` ~1305 (lap):
  ```rust
  // (`VICTORY_TEXTURE_HASH_EVERY=<frames>`, 8 unless set; 0: never.
  // At the title's boat mission the turns hashed 35 MB a frame and
  // found no change the guard had not seen, run h7.)
  let hash_every = ...unwrap_or(8);
  let turn = hash_every != 0 && frame.wrapping_add((start >> 16) as u64).is_multiple_of(hash_every);
  ```
- Default set in `apps/victory/src/run.rs` `nv_defaults()`: `("VICTORY_TEXTURE_HASH_EVERY", "64")` with the comment "37 MB a frame hashed at the boat, none such found; 4 MB with this, 21.0 to 21.9 fps (runs p0, t1, t3). A texture changed that way shows up to two seconds later than before." https://raw.githubusercontent.com/ReZOnGithub/VIctory-lap/HEAD/apps/victory/src/run.rs
- **Our tree**: `crates/victory-gpu/src/texture.rs:1318` has `const HASH_EVERY: u64 = 8;` inside `refresh_timed`. Our tree already has `turn_once()` (`texture.rs:123`), which lap lacks: a texture is hashed on its turn only once per frame, not at each of its several refreshes that frame. Lap's 37 → 4 MB therefore overstates what remains for us. Our diagnostics line (`host.rs:9195`) "textures hashed per frame, by why: … MB their turn (every 8th frame)" gives the exact remaining bytes.
- **Port**: make `HASH_EVERY` an env value (`VICTORY_TEXTURE_HASH_EVERY`, default 8, A/B-able via `crate::ab::pick`), then A/B 8 against 64. Saved hash bytes ≈ 7/8 of "MB their turn". At about 5-8 GB/s for `digest` plus cold title-memory reads [inferred], each 8 MB/frame removed is about 1 ms of helper time. The submitting thread gains only as far as the join waits on those textures, which item 1.3 also changes.

### 1.2 Large shader results stay on the card: `VICTORY_LAND_NOT_KB` [code]
- `host.rs` (lap) `land_not_least()` ~3252: `VICTORY_LAND_NOT_KB` (KB) or `VICTORY_LAND_NOT_MB`. In `relay_card_back` ~6392: `pieces.retain(|p| p.0.span().1 < least)`. The comment: "one buffer of 20 MB came down whole every frame, 31 MB a frame in all … without it 8 MB come down, the frame is 5 ms shorter of 57 and the picture the same (runs h7, h9, h11). What it risks: a scene where the title's CPU reads such a buffer sees it as it was before the shaders wrote."
- `land_not_compare()` (on by default) at ~5875 in `card_before`: `declared.retain(|(shadow, _)| shadow.span().1 < land_not_least())`. For those copies no hash and no compare is recorded, which is where the **submitting-thread** share is. "the hashes before and the compare after the lists, of 20 MB a submission at the title's boat mission, find pieces for nobody."
- run.rs default 1024 with the history: "17.4 fps without, 19.3 with 16 MB, 20.7 with 1 MB, 21.6 with 64 KB (runs h7, h11, h14, s2) … With nothing brought down the picture goes white (h17) … with 64 KB the title's ray tracing ends the title as the world comes up, run rt1, and fewer textures arrive while moving". README: "Lowering it further gains nothing on the current build … 24.1 fps, as with the default (2026-11-28)."
- **Our tree**: the same `relay_card_back` at `host.rs:4875` and `card_before` at `host.rs:4527`. The port points are line 4534 (filter `declared`) and before `if land::on()` at about line 4930 (filter `pieces`). We have no `LAND_NOT`.
- **Assessment**: this is a correctness shortcut, not a speed-only change. It changes what the title's CPU sees, so the brief's "keep the picture the same" holds only scene by scene. The correct form is lap's `VICTORY_LAND_LAZY` (`crates/victory-gpu/src/lazy.rs`, 1,784 lines, off, "not yet verified"): pieces are armed with guards and land when the title first touches them. Commits 5a07213, 9ac96ae, 0200523, 1bab978, f8f1efa (reverted in 7d12087), 3934f66. The ceiling lap measured with nothing landed and the title told at once is 26.3 fps (picture wrong).

### 1.3 Refresh path (lap 6a3fef3, directly question 1) [msg + code]
Commit https://github.com/ReZOnGithub/VIctory-lap/commit/6a3fef398e6bd1ea527d283ca494f897fff7d567, "Refresh path: wide_each from both ends, title copies clear only what they overlap, nothing-new by chunks" (+530/−28; host.rs, shadow.rs, watch.rs, inplace.rs, texture.rs, copystat.rs). It has three parts, all on by default.

1. **`VICTORY_WIDE_TWO_ENDS`**
   - Lap `shadow.rs` ~1841 doc: "With one cursor the calling thread took the first number itself, and the first items are the long ones (a submission's refreshes in front put the textures first): the submitting thread started a texture of several ms and the others waited for it at the join, while the many short items went to the kept threads (refreshes in front 11.3 and 8.9 ms a frame of the submitting thread, runs bop3 and bop4)."
   - Mechanism: one `AtomicU64` holds (front, back). Kept threads CAS-claim from the front; the caller runs its own loop at once, outside the queue, and claims from the back. `refresh_spans` sorts `due` textures by `Staging::bytes()`, largest first. A `SPANS_CALLER` counter records the caller's own ns and its help-and-wait ns.
   - **Our tree has the old shape** [code]. `shadow.rs:1764` `wide_each` builds `threads` identical loop jobs on one `AtomicUsize next`. `wide()` (`shadow.rs:1702`) enqueues them, wakes helpers, then pops a job itself, and that job's first `fetch_add` gets i=0. In `refresh_ahead` (`host.rs:~8404`) items `0..due.len()` are the textures ("The textures first: they are the longer pieces"). So the submitting thread usually starts the first texture while helpers are still waking. The texture `due` list is not sorted. This is the most likely single cause of "why does the remainder cost 13.9 ms" with 4,914 of 5,900 refreshes on helpers: the submitting thread holds the longest item and then the join.
2. **`VICTORY_NOTE_CHUNKS`**: the journal's shards keep the highest note per 16-page (1 MiB) chunk, and a copy keeps a lower bound of its takes per chunk. `nothing_new` skips chunks with `most <= least.max(ranged)`. Measured "9,472 MB a frame checked to find 26 MB written (fg2) … `Shadow::nothing_new` took 9.2 ms a frame on wide threads and 1.8-1.9 ms on submit (bop3, bop4)". `=check` walks anyway and counts disagreements. Ours: `watch.rs:913` `nothing_new` walks `j.written.range(first..last)` and the copy's `copied` per page. We have no chunk summary.
3. **`VICTORY_TITLE_RANGE`**: `Batch::title_wrote(dst, len)` flushes only the pending refreshes that overlap the copy and drops only the overlapping `ahead`/`current` entries. It falls back to a full reset when views are not guarded together or a page is shown twice. Measured "41 flushes of 8,999 refreshes … 1.66 ms a frame of submit spent in those flushes (bop4)". Ours: `host.rs:8322` `title_written_over` always calls `self.flush()` and `self.ahead.clear()`. `VICTORY_COPY_OVERLAP=1` only narrows the textures, and on our RTX 5070 it measured +0.1 fps (−1.1..1.2), per the comment at `host.rs:8152`. Lap's version also keeps the pending refreshes, which is the part that cuts the flush count.

### 1.4 Write watch: early, spread, marks, shared [code + msg]
- `VICTORY_ASK_EARLY=2` is a lap default. run.rs: "The write watch asked a little at a time while the title records (with the breadcrumbs of scripts/play.ps1 off: 15.3 to 15.9 fps at the boat, runs h4 and h5)."
- Its own doc keeps the warning (identical in ours, `watch.rs:532`): "off unless given: in run cpu-2 the submissions' own askings were none the cheaper for its 650 a frame, 12 to 18 ms where 9 were." **naixue2233's README misreads this as "a parallel ask was measured slower upstream (watch.rs:654)". It is the early thread itself that made the submissions' askings slower.** naixue2233's `README.md`
- Early thread throughput in lap (commit 27d92a6, `VICTORY_EARLY_RUNS`): "283 pieces in 5.2 ms a frame in run fg2, 355 in 8.8 ms in rt6, 278 in 7.7 ms in bop4, each call 30-70 microseconds whatever its range. … in run ag1 a bigger gap halved the calls and doubled the kernel time". https://github.com/ReZOnGithub/VIctory-lap/commit/27d92a6e8f334224bfa34f1910e9402e9266777d. So lap's thread does ask 280-355 pieces a frame. Ours asks 0 (section 5).
- `VICTORY_ASK_SPREAD=1` (lap default; f36a0fc, 122d354). It spreads `ask_ahead` runs (≥4) over the landing threads (`land::each_under`) with everything held. run.rs: "A submission's write-watch askings on the landing threads too (5.6 ms a frame of the preparing thread at the boat, run bop3)." Commit f36a0fc itself: "about 50 askings a frame, 3 ms on the lane", not measured at that point.
- `VICTORY_ASK_MARKS` (c40337295c7d7b943915c415bd6092a22efc62b3, off). A submission carries the asking number at queue time, packed in `queue/behind.rs` `Job::mark_now()/mark_later()` with the port-7 round in the top bits. Its asking leaves out runs asked after the mark. Result in run am1: "166 of 219 runs per frame were left out, but the preparing thread took as long as it did without", so it was kept off.
- **`VICTORY_ASK_SHARED`** (3dc581ca238f8d877a8d98106e9c88f6e43dedad, **on by default**). This is the "one write-watch ask shared by submissions queued together" in the README. It extends marks to ranges asked alone. Stamps are kept by page range (`Stamps`, a BTreeMap of first → (last, stamp)) and published by every asking thread. Our own writes raise per-2 MiB-piece floors (`we_wrote`, `run_wrote`); unlocated writes raise `ASK_FLOOR` (`wrote_unnoted`). Measured before (q2): "470 kernel askings a frame over 2.2 GB of all threads, 18.6 ms; of the submitting thread's 7.4 ms asking, 5.1 ms were 113 ranges asked alone, nearly all of which found nothing (0x960710000 + 45 MB asked 7.9 times a frame, 0.0 pages found, 0.98 ms …)". The commit message has no after-figure. The README row "…one asking of the write watch shared by submissions queued together | 23 | 24.1" is shared with `TABLE_CBV_APART`, which run.rs alone credits with 22.9 → 24.1. **So ASK_SHARED's own fps is not isolated.** https://github.com/ReZOnGithub/VIctory-lap/commit/3dc581ca238f8d877a8d98106e9c88f6e43dedad
- **Our tree**: none of `ASK_MARKS`, `ASK_SHARED`, `ASK_SPREAD`, `EARLY_RUNS`, `ASK_RUNS_APART`, `Stamps`, `we_wrote` or `set_ask_mark` exists (grep). `queue/behind.rs` exists (ASYNC_SUBMIT) but carries no mark.

### 1.5 Other lap items [code]
- `VICTORY_WATCH_TITLE_HEAP` (lap `crates/victory-hle/src/modules/xmem.rs`, on): `XMemAllocDefault` blocks ≥1 MiB get their own `VirtualAlloc(MEM_WRITE_WATCH)` pages. "From the heap they were not watched and each refresh of a copy of one copied it whole: a 20 MB buffer twice a frame, 42 MB and 9 ms a frame (run bl32, RTX 5070)." README: 8.05 → 8.66 fps in the prison.
  - Ours, `xmem.rs:~330` `XMemAllocDefault`, uses `std::alloc::alloc`, so the memory is not write-watched.
  - In our tree such memory falls to `guard()`: `writes(…, true)` → kernel refuses → guards. So it becomes `GUARDED`, not copied whole as in lap. The cost moves to the title's write faults, and `asked_ahead()` excludes it from the submission's one asking [code, `shadow.rs:3119`].
  - Check `copystat` `C::WholeBytes` in our log. If it is large, this port is worth it.
- DRED: lap's "D3D12 breadcrumbs off" is the same as ours. `scripts/play-nvidia.ps1:44` sets `VICTORY_D3D12_DRED = 'faults'` ("only the faulting address (cheapest; breadcrumbs cost time on every submission)"). There is nothing to port.
- `VICTORY_PRELUDE_BESIDE` + `EARLY_RUNS` + `ASK_RUNS_APART` default (ca025943add0d797a66e7862ceb8a8149e3920b3): "submitting thread 41.6 ms a frame without them and 37.2 with them (runs n5 and n4)". `PRELUDE_BESIDE` requires `send_beside` (the send thread). https://github.com/ReZOnGithub/VIctory-lap/commit/ca025943add0d797a66e7862ceb8a8149e3920b3
- `VICTORY_SYNC_RECORD_BESIDE` (27d92a6, off): the sync list and the submission's compare are recorded on the sending thread. "Sync list recording on victory-submit 2.4 ms/frame (about 1 ms already moved by SEND_SYNC_BESIDE); compare recording 0.5-0.65 ms (bop4)." This is relevant to question 2.

---

## 2. naixue2233

Repo: naixue2233. Machine (its README): RTX 3080 10 GB, 24 threads, Windows 10 19045. Docs read: `RESEARCH-cpu-copies.md` (root, Chinese), `README.md`, `docs/findings.md` (an upstream 7900XTX doc), `tools/docs/pc-like-memory.md`, `tools/docs/fox-merge-hooks.md`, `crates/victory-gpu/src/copystep.rs`, and the relevant parts of `host.rs`.

### 2.1 The CPU copy numbers [its README / RESEARCH-cpu-copies.md]
- "the CPU writes write-combined memory at about **4.1 GB/s** (66–90 MB a frame → 15–40 ms) while the card copies the same bytes out of a shared buffer at **19.4 GB/s** (measured by `VICTORY_INPLACE_PROBE=1`: 64 MB in 3.3 ms). More threads do nothing — the same 66 MB took 16.3 ms on 7 threads as it did in one serial pass". "splitting one copy into 1 MiB pieces across the pool measured 4.06 GB/s against 4.09 GB/s serial … Reverted."
- RESEARCH-cpu-copies.md §1 (log `runs\3070-20261127-213722.log`, RTX 3080): preparing 30-32 ms; of it `copies` 15.6 ms / 66 MB (submitting thread + 7 `wide_each`); copying back 9-11 ms / 22 MB beside it. §3: the 66 MB is 10-13 `Step::Copy` of 5-6 MB a frame, all ≥64 KiB, so all are card buffers.
- **Correction [code]**: naixue2233's explanation says the staging is write-combined. In naixue2233's own `host.rs:11003` `shared_buffer`, and in ours (`host.rs:9787`), the heap is `D3D12_HEAP_TYPE_CUSTOM` + `CPU_PAGE_PROPERTY_WRITE_BACK` + `MEMORY_POOL_L0`, which is cached system memory, not WC. So the 4.1 GB/s ceiling that does not scale with threads is **probably not a WC-bandwidth wall** [inferred]. The likelier causes are something serialized (page faults on first touch of fresh staging or snapshot memory, the `watch::writing` guard opening for `title_dst` copies, or the source being guarded or view memory) or naixue2233's measurement including other work. Before building anything on "the card copies at 19.4 GB/s", measure our own `copystat` `MoveUs` against the bytes for `Step::Copy`, and a microbench of `safecopy::copy` into a `shared_buffer` versus plain heap memory.
- Two structural tries lost there. `VICTORY_INPLACE=2` (the card reads title memory) gave "341–366 ms a frame (2.4 fps)". `VICTORY_WC_BAR=1` needs `GPUUploadHeapSupported`, which was false on Windows 10 19045; the hand-built CUSTOM L1 heap failed with `E_INVALIDARG` 3,385 times.

### 2.2 FEW 256 → 8 regression [its README + code]
- "`FEW` 256 → 8 in `flush_all` (push the 'known to copy nothing' filter onto the workers): refreshes went from 18.1 to 25.8–38.5 ms and `one at a time … before shader writes` from 0.7 to 4.3–4.9 ms. Reverted". Code comment in naixue2233 `host.rs:9216`: "(Tried 8: the filter on the kept threads with it, measured 26-38 ms a frame against 18 here … The work is `update`'s, not this walk's.)"
- Ours has the same `FEW = 256` (`host.rs:8387`, `8545`). Lesson: do not move the `nothing_new` filter to helpers. Make the filter cheaper instead (lap NOTE_CHUNKS, §1.3).

### 2.3 JOIN_COPIES [its README]
- "`VICTORY_JOIN_COPIES=1`: 0 of 10 copies continue the one before, so joining has nothing to join." On by default in our launcher and in lap's; no gain.

### 2.4 Other naixue2233 submitting-thread items [code]
- **Flush split meter** (`crates/victory-gpu/src/copystep.rs:528` `FlushSplit`): per flush ns in "refresh-once notes, final chunks, known clean (few), ask ahead, on the workers, one by one here, asking's end". **This is exactly the instrument question 1 needs**; porting it is about 50 lines.
- `VICTORY_REFRESH_ONCE` (port of upstream VIctory 6d021fe, off; naixue2233 `host.rs:8551`). "Fox … clears it at every title copy (4,700 a frame in run-103) … there 19,922 refresh steps a frame (22 GB of ranges) became 7,593 refreshes in 64 flushes, 6,480 of them finding nothing new, and 461 write-watch askings (8.3 ms, 8.5 GB checked, 8.4 GB unchanged). With this: a title copy trims only the ranges it overlaps." This is the same idea as lap's TITLE_RANGE/`current`, and has a `=verify` mode.
- `VICTORY_REFRESH_PAGES` (off; `host.rs:8421`): refresh the union of the steps' ranges, not their hull. "run-222: 10,396 steps, 11 GB asked a frame for 2.3 GB of distinct pages".
- `VICTORY_CLEAN_STAMP` (copystep.rs:133): memoises a `nothing_new` "clean" answer keyed by a journal change counter (`watch::write_gen`), with a verify mode. No measured gain stated.
- `-Hooks` and `VICTORY_GPU_ONLY` (`tools/docs/pc-like-memory.md`): engine hooks at fixed image addresses (1.0.2.1). Run-138 "copies all on GPU-only pages ~5,300 (1.6 GB) of 16,400 (7.0 GB)". Writes on those pages are answered from the journal (no ask, guard or hash turn). README: "-Hooks … about 10-15 ms a frame less in the opening scenes … can show a few small textures with old contents". This is title-specific and has picture risk, so it is a last resort.

---

## 3. ECHOZwei/TRIDENT

Repo: https://github.com/ECHOZwei/TRIDENT (v10.0.0, f5d9b851aa88eac64bf0e88b95b22e5c743de349; the commit bodies are empty). Machine: Windows 11, 7800X3D, RTX 4080 SUPER, 4K Series X.

- README table: "Copy-Back Fetch Selection (`land.rs`) 5.1–12.8 ms → 0.4–0.8 ms"; "Heap Sweep Wait (`passes_ahead`) 24.8 → 9.6 ms"; median 12.6 → 18.8 fps (many changes together). https://raw.githubusercontent.com/ECHOZwei/TRIDENT/HEAD/README.md
- **Fetch selection** [code diff of `land.rs` against ours]: `Notes::flush` (`taken()` path) sorts `landed` and uses `partition_point` per block. Ours, at `land.rs:566`, does `self.landed.iter().filter(|l| l.0 == block)` for every block, which is O(blocks × landed). `ordered()` sorts in place (`chunk_by_mut`) and does not allocate a `to_vec` per group. TRIDENT `relay_card_back` (`host.rs:6997`) uses `PtrSet`/`PtrMap` for `fetched`/`seen`/`last`. **All of this runs on the relay/landing threads, not the submitting thread.** It is worth having if our "which pieces to fetch" (`land.rs:172`, stat GATHER) or NOTES ms is large, but it does not address the submitting-thread wall.
- **Copy-back skipped for GPU-read-only memory** [code]: TRIDENT `xmem.rs:174` records `PAGE_GRAPHICS_READONLY (0x1000)` reservations. In `shadow.rs:4721`, `Shadow::gpu_writes` returns early when `is_graphics_readonly(start, len)` (no `defer_gpu_write`, no snapshot, compare or copy-back). The same function has the WC rule: `card.is_some() && wc_no_back() && len >= 1 MiB && write_combined()` → `WC_LEFT += len; return`. **Ours** (`shadow.rs:3225`) has only the `place.is_some()` early return, and our xmem masks protections with `HOST_PROTECTION = 0x1ff`, so neither bit is ever recorded. The 0x1000 meaning is TRIDENT's claim and I have not checked it.
- **Write watch skipped for CPU-only/read-only allocations** [code], TRIDENT `xmem.rs:141`: `let cpu_only = (flags & 3) == 1 || (asked & PAGE_GRAPHICS_NOACCESS) != 0 || protect == PAGE_READONLY; if !placeholder && !cpu_only { kind |= MEM_WRITE_WATCH }`. This saves the kernel's dirty-bitmap upkeep. Since the GPU side never refreshes CPU-only memory, it does not ask about it, so **≈0 submitting-thread ms** [inferred].
- **`VICTORY_HEAP_INCREMENTAL`** (TRIDENT `draw.rs:246`, default on): an O(dirty + rolling slice) BufferSweep instead of a full rebuild of 83k slots every `VICTORY_HEAP_FULL_REBUILD=64` passes. **Ours already spreads the heap pass** (`draw.rs:501` `VICTORY_HEAP_SPREAD`, each slot every 16th pass, `HEAP_ROUND`). Compare our "the heaps' records and what is swept" ms before porting.

## 4. Proudnoob4/victory-perf

Repo: https://github.com/Proudnoob4/victory-perf (base fxceless). README: "Coalesced `CARD_COMPARE` + 128 MiB inline L0 readback ring: Rewrote GPU-side buffer diffing to 64 coalesced threads per 64 KiB chunk with LDS hash reduction and inline readback slots, dropping relay fetch stalls from ~200 ms/frame to ~0 ms."
- Code, `host.rs:1705` [code]: `[numthreads(64,1,1)]`, `groupshared uint4 s_hash[64]`, and a tree reduction. With `compare == 3|4`, a changed piece takes a ticket (`InterlockedAdd` on dword 0 of `inline_buf`, 2048 slots of 65,600 B ≈ 128 MiB, `CARD_INLINE_SLOTS`). The 64 lanes copy the piece into the L0 ring, and `differs` = ticket + 2 (1 means fall back to a normal fetch). `VICTORY_CARD_INLINE_FETCH=0` disables it.
- **Ours already has the coalesced 64-thread compare with an LDS reduction and 8 loads in flight** (`host.rs:2232`, `CARD_COMPARE`, `card_pass` at `host.rs:2327`). What we lack is the **inline ring**, which removes the relay's separate fetch list and its wait. That is relay-thread and card time, not submitting-thread time. It needs care with our `torn`/`QUEUE_ORDER` rules: the inline copy is taken at compare time, which is what our relay "fetch behind" logic assumes anyway.
- Submitting-thread note [inferred]: our ~446 hash + ~474 compare passes are each a `SetComputeRoot32BitConstants` + `Dispatch` (plus a root SRV/UAV per copy) recorded by `card_pass`. Folding every range of a submission into **one** dispatch over a span table (a StructuredBuffer of {first, skew, size, pieces, out_at, mode, buffer index} with bindless `now`) would replace about 900 recorded passes with a few. No fork has this; it is my suggestion.

---

## 5. Question 4: why `VICTORY_ASK_EARLY` asked 0 pieces (our tree)

Code: `crates/victory-gpu/src/watch.rs` 532-631 (`early`, `HOT`, `note_hot`, `ask_early`), `ask_ahead` 459-506, `ask_once` 683-691, `ask_rest` 695-745, `writes` 834-905, `published` 1687; `shadow.rs:3119` `asked_ahead`; `host.rs:5848-5855` (the submission's one asking).

How it works [code]:
1. `note_hot(written)` is called **only** from `ask_ahead` (line 499) and `ask_rest` (line 729), with the pages the **kernel** asking found written. `writes()`, which serves texture refreshes, `Tracked::take`, guards and view memory, never calls it.
2. The submission's one asking (`ask_once(&batch.ranges)`, `host.rs:5855`) covers only copies with `asked_ahead()`: `watched != NOT_WATCHED && (watched != GUARDED || !light())`. With `VICTORY_LIGHT_REFRESH` on (the default), **guarded (view or placeholder) memory is excluded**. So `HOT` sees only kernel-write-watched memory.
3. The thread is started lazily inside `note_hot` (`STARTED.call_once`) and only if `early()` is `Some`. `early()` reads `VICTORY_ASK_EARLY` once through a `OnceLock` and does **not** consult `crate::ab::pick`.
4. Each round sleeps `every` (2 ms by default). Every 64 rounds, all counts halve. Only pieces (2 MiB) with count **≥ 16** are taken, at most 24 (`EARLY_MOST`). Counts rise by 1 per 64 KiB page found written per asking. With `ASK_ONCE` that is one asking per submission, and a page is found once and then reset.
5. Before asking, `published(piece)` is checked (`light() && PUBLISHED.all && !BESIDE.any`). `PUBLISHED` bits are only set by `publish()` after a **guard** answer, so this skip hardly ever applies to kernel-watched pieces. `EARLY[0]` (the printed "pieces") counts only pieces actually asked.

Why 0, most likely first:
- **(a) No piece reaches 16 [code + inferred].** With rounds that ask nothing, a round is about 2 ms, so the halving window is about 128 ms (about 2.6 frames at 49 ms). A piece needs about 3 or more distinct 64 KiB pages found written per frame, in kernel-watched memory, by the submissions' own askings. In this tree the hot GPU-visible memory of the title is largely placeholder or physical-page **views** (xmem.rs: "placeholders cannot be watched"). Those are `GUARDED` and never reach `note_hot`. Lap reaches 278-355 pieces a frame. One concrete difference is that lap write-watches big `XMemAllocDefault` blocks (`VICTORY_WATCH_TITLE_HEAP`, §1.5), which puts the title's 20 MB per-frame heap buffer under the kernel watch. In ours that memory is guarded.
- **(b) An A/B run cannot switch it.** If the run used `VICTORY_AB=…,VICTORY_ASK_EARLY`, `early()` ignores `ab::pick` and stays as the environment said, so the line prints 0 pieces. Check the command line.
- **(c) `published()` skips.** This applies only if the hot pieces are guarded view memory, which (a) says they cannot be in `HOT`. Unlikely.
- **(d) The thread starts late.** It starts at the first `note_hot`, which happens at the first submission, so this is not a cause in a steady run.

How to confirm (about 15 lines): on the frame line, also print `HOT.len()`, the max count, the sum of `written.len()` passed to `note_hot` per frame, and the count of `asked_ahead()` copies against `GUARDED` ones in `batch.copy_spans`. The existing line "asking about title memory per frame, all threads" (`host.rs:7801`) already splits kernel askings from view ranges answered by bits or guards. If most refreshed bytes are guard-answered, ASK_EARLY can never help: guard costs are fault-driven and cannot be asked ahead.

Should we fix it? Lap's own record says ASK_EARLY alone made the submissions' askings *slower*: "12 to 18 ms where 9 were" (run cpu-2). The kernel asking holds `Asking::hold(range)` and the submissions still ask for themselves. Its value in lap came with `ASK_SHARED`, where a submission *skips* a range that any thread asked after the submission's mark. My recommendation is therefore:
1. Port the 15-line diagnostic and `ab::pick` support for `VICTORY_ASK_EARLY` (and the threshold as an env value, e.g. `VICTORY_ASK_EARLY_MIN`, default 16).
2. Port `ASK_SHARED` (lap 3dc581c + c403372) **only if** our "ms asking the write watch" on the submitting thread is ≥3 ms and is mostly ranges that find nothing. Expected saving: up to about 70 % of that figure (lap: 5.1 of 7.4 ms), and only when submissions are prepared well after they were queued (`ASYNC_SUBMIT` or a deep relay line).

---

## 6. Question 1: what inside the 13.9 ms of refreshes costs, and who moved it [code + inferred]

Our refresh flush (`host.rs:8340-8430` `refresh_ahead` front path; `host.rs:8540` `flush_all`) does the following per flush, 64 times a frame:
1. If there are ≤256 spans, `nothing_new` runs on the **submitting thread** for each (the 5,026 known clean). Each walk covers the journal's `written` BTreeMap range and the copy's per-page `copied` list. Lap: 1.8-1.9 ms on submit, 9.2 ms on helpers. Fix: NOTE_CHUNKS.
2. `ask_ahead(ranges)` makes one kernel asking per run (`Asking::hold_all`). With `KEPT`/`refresh_skip` it returns at once when the submission's one asking stands.
3. `wide_each(spans + due)` puts the textures first. **The submitting thread takes item 0, a texture** (hash or detile, often milliseconds), then joins on the slowest. Fix: WIDE_TWO_ENDS + sort (lap: 11.3/8.9 ms "in front" before).
4. Join wait: Condvar wake latency of the helpers, 64 times. Blueyes' helper-wait finding (another agent) belongs here.
5. Every `Step::Copy` → `title_written*` → `flush()` + `ahead.clear()`, so the flush count is about the number of title copies. Fix: TITLE_RANGE / REFRESH_ONCE (lap 1.66 ms; naixue2233 19,922 → 7,593 refreshes).
6. Texture turn hashes. Fix: HASH_EVERY=64 (lap 35-37 → 4 MB/frame).

First step: port naixue2233's `FlushSplit` and lap's `SPANS_CALLER` counters, so the 13.9 ms splits into "known clean (few) / ask ahead / own items / helping+waiting / one by one". Then apply 1.3.1 → 1.3.2 → 1.3.3 → 1.1 in that order, one A/B at a time (`VICTORY_AB` phases of about 23 s, judged against the scene's load).

Expected total from §1.3 + §1.1 on the submitting thread: **about 4-9 ms of the 13.9 ms** [inferred from lap's before-figures; lap gives no after-figure for 6a3fef3]. This is consistent with lap's whole-thread move from 41.6 to 37.2 ms (ca02594) and its README's "31 to 35 ms" preparing thread on a slower CPU.

---

## 7. Things to remember (for the main session)
- From lap's code: our `watch.rs` early, ahead and once code is the common ancestor of lap's. Lap patches usually apply almost line for line to `watch.rs`, `host.rs` (`relay_card_back`, `card_before`, `Batch`) and `shadow.rs` (`wide_each`).
- From the code of both trees: naixue2233's "write-combined staging" explanation does not match its code or ours (both `shared_buffer`s are CUSTOM WRITE_BACK L0).
- From naixue2233's README: it quotes our `ASK_EARLY` comment as "a parallel ask was measured slower", which is a misreading.
