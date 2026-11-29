# 07: CPU-write tracking for GPU mirrors. Write watch, emulator designs, and cutting submitting-thread ms

Research questions 1 and 4 of the brief, approached through the literature and other emulators' code.
Author: research agent 07, 2026-11-28. Local clone: `this repository` at `4d19562`.

**How to read the tags.**
- **[code]**: I read it in source, either this tree or the emulator file linked.
- **[doc]**: read in the official docs, fetched through their GitHub sources.
- **[PR]**: read on a GitHub PR or issue page, as its author reported it. I could not check it.
- **[inferred]**: my reasoning. It is not measured.

**Hosts this session could not reach.** git.dawidpotocki.com and bytes.keithhacks.cyou (the Ryujinx mirrors), learn.microsoft.com, lwn.net and rainers.github.io would not resolve. Where they would have been the source, I used the GitHub copies instead: `MicrosoftDocs/sdk-api`, `torvalds/linux` Documentation, and `eden-emulator/mirror`, which carries yuzu's code. Ryujinx's GitHub repository has been taken down. Its design below is therefore marked as from search-result snippets and my memory.

---

## 0. Summary: what to do, ranked by expected submitting-thread ms

| # | Change | Expected cut on the submitting thread | Confidence | Keeps the picture because |
|---|---|---|---|---|
| A | **Pipelined asking.** The submission's one asking (`ask_once`) for submission k+1 runs on a helper while k is prepared. The Lane already queues k+1 when the title submits it. | Most of the split line's "asking the write watch" ms (about 4-5 ms a frame in earlier runs; read the current figure from the frame line) | medium: an ordering design, needs care | The asking still comes after the title's submit call of k+1, which is all `ask_once`'s own argument needs. Later writes are caught by k+2's asking. |
| B | **Lock-free "nothing new" summary**, so every clean refresh is decided on the submitting thread in about 20 ns, and no helper is woken for a flush whose refreshes are all clean | The wake and join of each `wide_each` that turns out all-clean: about 50-150 µs each. With 64 flushes a frame, 1.5-7 ms if half are all-clean (to measure) | medium | It answers exactly what `nothing_new` answers. It is a cache invalidated by the same notes. |
| C | **Push the written set to the copies.** After `ask_once`, intersect the sorted written pages with the sorted spans once (O(S+W)) and flag dirty spans. The 5,026 clean refreshes are then known by a flag, not asked one by one. | Same pot as B, plus the 4,914-item helper pass shrinks to about 900 real copies (fewer items, shorter tail) | medium | The same journal and the same stamps. Only the order of the lookup changes. |
| D | **Hash instead of ask for small lone ranges.** RPCS3 hashes sections under 4 KiB rather than locking them. Our lone ranges cost one kernel call each, 30-70 µs, in `ask_rest`. | (number of lone ranges a submission) × (30-70 µs − 2-4 µs). Count them first. | low-medium | A 64-bit hash of the title bytes taken at copy time decides as exactly as a dirty bit, without false negatives short of a collision. |
| E | **Peek, then reset.** A `GetWriteWatch(0)` peek without reset, then `GetWriteWatch(RESET)` only over the runs found dirty. | Only if clean resetting calls are the expensive ones (per-call 30-70 µs). It may cut most of the per-call cost of the clean 85% of ranges. | low: needs a microbenchmark on Windows 10 19044 | The reset call still reports and resets atomically. What is written between the two calls is reported by the second, or stays dirty for the next asking. |
| F | **Fix why ASK_EARLY asked 0** (section 2): it is off unless the variable is set; its hotness filter needs 16 written 64 KiB pages per 2 MiB piece per about 128 ms; and it asks on the wrong side of the submission. **Replace it with A rather than tune it.** | It never cut anything (run cpu-2: 650 pieces a frame, submissions' askings no cheaper) | high that it should be dropped | |

**Correctness hazard for anything that asks on another thread** [PR, unverified]: in trustno1-coder/VIctory-NVIDIA PR #38, reviewer exotiquee reports a stress test (on the PR author's tree, which shares `watch.rs`'s `ASKING` design with ours). Two concurrent `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` calls over **disjoint** ranges of one reservation can make one of them report a page one asking late: 744 of 16,342 checked writes were late. With a process-wide lock on all write-watch kernel calls, plus making the standing asking wait for in-flight askings, the count was 0 of 16,801. They put the calls at only 3-8 ms a frame.

Our `ASKING` (`watch.rs` ~234-274) serialises only overlapping ranges. So helpers' per-range `writes()` can already reset disjoint ranges of one reservation at once, and an early or pipelined asker would add more of that. **Before A or ASK_EARLY: serialise `kernel_written` per reservation, and port the stress test.** https://github.com/trustno1-coder/VIctory-NVIDIA/pull/38 (fix commits `7893689` and `e08725e` in that PR).

---

## 1. Windows write watch: what it is, what it costs, its limits

### 1.1 API contract [doc]
- `MEM_WRITE_WATCH` can only be given at `VirtualAlloc` reserve or commit time. The system then "keeps track of the pages that are written to in the committed memory region". `GetWriteWatch` returns the pages written since the region was allocated or last reset.
- `WRITE_WATCH_FLAG_RESET` makes report and reset one call. Calling `GetWriteWatch` and then `ResetWriteWatch` is racy: "you must ensure that no threads write to the region during the interval ... Otherwise, there may be written pages that you do not detect."
- Sources: [GetWriteWatch](https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/memoryapi/nf-memoryapi-getwritewatch.md), [ResetWriteWatch](https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/memoryapi/nf-memoryapi-resetwritewatch.md).
- The granularity is the system page, 4 KiB (`lpdwGranularity`). Section views and placeholder reservations cannot be watched, which is why this tree guards views with `PAGE_READONLY` plus a VEH (`watch.rs` header, `kernel_written` ~383).
- A call must stay within one allocation (VAD). Our `ask_run` halves a failed run for that reason (`watch.rs` ~800).

### 1.2 Cost model [inferred, with this tree's measurements]
- This tree's comments put a resetting call at **30-70 µs whatever the range** (`watch.rs` `AHEAD_GAP` comment, ~447-451) and **about 1.4 µs per written page reset** (`early()` doc, ~535-545). The author's earlier runs measured 2,644 askings, 219 ms in bad lines and 25-50 ms otherwise (`slow` doc).
- My reading of these numbers [inferred, not verifiable from public Microsoft sources]:
  - Write watch on x64 rides on the PTE dirty bit, captured into a per-VAD bitmap when a dirty bit would otherwise be lost (Windows Internals calls this "write watch" VADs).
  - A reset must clear dirty bits and flush the TLB of every processor running the process; otherwise the CPU keeps using a cached dirty translation and never sets the bit again.
  - The per-call floor (tens of µs) then looks like an IPI-based TLB shootdown across the cores running the title's threads. The per-page cost is the PTE edit plus walk.
  - This predicts that a call that resets **nothing** should be much cheaper than 30 µs. That is testable with the existing diagnostics (tallies 0/11/12: askings, ns, pages found). See design E.
- The .NET GC treats hardware write-watch reset as slow [code]:
  - `background.cpp` resets in pieces and calls `Sleep(1)` after every 128 MB (`ww_reset_quantum`, `switch_on_reset`).
  - Its comment says: "Resetting write watch for software write watch is pretty fast, much faster than for hardware write watch."
  - https://github.com/dotnet/runtime/blob/main/src/coreclr/gc/background.cpp (lines ~66-130, ~1733) and https://github.com/dotnet/runtime/blob/main/src/coreclr/gc/gc.cpp (`ww_reset_quantum = 128*1024*1024`).
- .NET moved to **software write watch** on x64, ARM64 and ARM32: the JIT write barrier sets one byte per 4 KiB page in a table (`g_gc_sw_ww_table`) [code].
  - The source says: "Dirtiness is tracked per byte of the table so that synchronization is not required when changing the dirty state" (https://github.com/dotnet/runtime/blob/main/src/coreclr/gc/softwarewritewatch.h).
  - Issue #133799 proposes removing OS write watch on Windows x86 too: https://github.com/dotnet/runtime/issues/133799. PR #113017 did ARM32: https://github.com/dotnet/runtime/pull/113017.
  - Lesson for us: the consumer never makes a kernel call. Producers set bytes or bits, and the consumer reads bits. Our `PUBLISHED` and `BESIDE` bits are the same idea for view memory.

### 1.3 Page-protection faults (our guards) [code/PR]
- Each first write to a guarded block costs: a #PF, kernel exception dispatch, the VEH, the guards' lock (now avoided by `VICTORY_FAULT_UNLOCKED`), `VirtualProtect(PAGE_READWRITE)`, and a TLB flush.
- Marvisak/VIctory PR #3615 (Texbirds, open) [PR]:
  - 8 writer threads over 512 hot pages: title CPU writes went from 3.79 to 0.17 ms a frame when hot `MEM_WRITE_WATCH` buffer pages stop being guarded and are polled in 4 MiB batches of `GetWriteWatch(RESET)`.
  - Single-thread tracking: 0.88 to 0.19 ms a frame.
  - Promotion after 3 consecutive guard faults, demotion after 2 quiet takes.
  - Reviewers found three races: a missed write during cool-down, arm against promotion, and interaction with PR #3585.
  - https://github.com/Marvisak/VIctory/pull/3615
  - This mainly saves **title-thread** time, which does not move our frame (brief). It is relevant only if it also removes asking work from the submitting thread.
- Xenia's measured trade-off [code comment]: "with 4 KB callbacks, [a title] runs at 4 FPS ... with 64 KB, the CPU game code takes 3 ms to run per frame, but with 256 KB, it's 0.7 ms."
  - So on a fault, Xenia widens the invalidated range up to 256 KB, short of GPU-written pages. It unwatches up to 4 MB around the fault.
  - Source: `SharedMemory::MemoryInvalidationCallback` and `PhysicalHeap::TriggerCallbacks`. https://github.com/xenia-project/xenia/blob/master/src/xenia/gpu/shared_memory.cc, https://github.com/xenia-project/xenia/blob/master/src/xenia/memory.cc
- `QueryWorkingSetEx` returns per-page attributes (valid, protection, shared, large page) and **no dirty bit** [doc] (https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/psapi/nf-psapi-queryworkingsetex.md). It is useful only as the cheap "is this page writable now" question that `97a97be` (`VICTORY_PAGE_ASK`) already uses.

### 1.4 Alternatives elsewhere [doc/code]
- **Linux soft-dirty**: write `4` to `/proc/PID/clear_refs` (which write-protects every PTE), then read bit 55 of `/proc/PID/pagemap`. It is per-process and coarse. https://github.com/torvalds/linux/blob/master/Documentation/admin-guide/mm/soft-dirty.rst
- **userfaultfd WP_ASYNC + PAGEMAP_SCAN** (Linux 6.7, written to emulate `GetWriteWatch`): a write resolves its own protection in the kernel without a message. `PAGEMAP_SCAN` with `PM_SCAN_WP_MATCHING` and `PAGE_IS_WRITTEN` lists and re-protects in one ioctl.
  - Docs: https://github.com/torvalds/linux/blob/master/Documentation/admin-guide/mm/pagemap.rst (~234-290) and https://github.com/torvalds/linux/blob/master/Documentation/admin-guide/mm/userfaultfd.rst (~260-293).
  - Wine now implements `NtGetWriteWatch` this way when available (`USE_UFFD_WRITEWATCH`, `use_kernel_writewatch`): https://github.com/wine-mirror/wine/blob/master/dlls/ntdll/unix/virtual.c (~79, 398-510).
  - Relevance: if the title runs under Wine/Proton, our `GetWriteWatch` calls are these ioctls. Their per-call cost differs, so timings from Windows do not carry over.
- **shadPS4** on Linux uses synchronous userfaultfd write-protect: a dedicated `shadPS4:Uffd` thread receives write faults and calls `rasterizer->InvalidateMemory`. Elsewhere it uses signals or VEH. https://github.com/shadps4-emu/shadPS4/blob/main/src/video_core/page_manager.cpp

---

## 2. Question 4: why `VICTORY_ASK_EARLY` asked 0 pieces

Code: `crates/victory-gpu/src/watch.rs` `early` ~550, `HOT`/`note_hot` ~563-597, `ask_early` ~598-643, `published` ~1687. Log: `host.rs` `split_line` ~7765.

1. **Most likely: it was off** [code]. `early()` returns `None` unless `VICTORY_ASK_EARLY` is set (`Err(_) => 0.0`, then filtered by `!d.is_zero()`). `note_hot` returns at once without it, and the thread is never spawned.
   - Neither `scripts/play-nvidia.ps1` nor `scripts/autotest.ps1` sets it (grep finds the name only in `host.rs` and `watch.rs`).
   - The frame line still prints "asked early by a thread of its own 0 pieces ... (VICTORY_ASK_EARLY)". **A 0 there means nothing unless the run set the variable.** Check the run's environment, or the absence of a `victory-ask-early` thread in the timeline.
2. **If it was on: the hotness filter rarely passes now** [code + inferred].
   - A 2 MiB piece is asked only if `n >= 16`, where `n` counts 64 KiB pages found written by **submissions' kernel askings**, halved every 64 rounds (about 128 ms at 2 ms rounds).
   - Since `ask_once` (one asking per submission, on since run 81), a page written all the time counts once per submission, not once per flush.
   - Since `c6cb3f1` (`VICTORY_PLACEHOLDER_LIST`) and the guarding of view memory, title memory that is views never reaches `note_hot` at all: `kernel_written` returns `None` for placeholders, and guarded views are known by faults and bits.
   - The heap the doc comment was written for (a 174 MB write-watched heap, session play-1125-0203) may now be view memory, where the writes are taken by faults (this run's 4.5 ms of faults).
   - Test it: log `HOT.len()` and the largest `n` each frame line, and compare with tally 12 ("4 KiB pages they found written").
3. **It also starves itself** [code + inferred].
   - The early thread's own `writes()` notes pages in the journal but not in `HOT`. The submission's asking then finds fewer pages in the pieces it took, `n` decays below 16, and the thread stops asking them.
   - The pieces only climb back when the submission finds them dirty again. In the best case this is an oscillation, never a steady state.
4. **Even when it asked (run cpu-2, 650 pieces a frame) it cut nothing**, as its own doc says [code + inferred].
   - It attacks only the **per-written-page** part (about 1.4 µs/page). The submission's `ask_once` still makes **all** its calls, and each pays the per-call floor (30-70 µs).
   - The early thread's own calls add more shootdowns against the same address space (and, per item 1.2, plausibly contend with the submitting thread's calls in the kernel).
   - The design comment "A page the title writes again after such a round faults once more" assumes a fault. With hardware dirty bits there is no fault, only a reset and TLB flush. Early resets of hot pages are pure extra work.
5. **Concurrency hazard**: see the box in section 0. The early thread calls `writes(.., false)` beside the helpers' `writes()` on disjoint ranges of the same reservation, which the PR #38 stress test says can lose a page for one asking.

**Conclusion:** do not tune ASK_EARLY. Asking "a little at a time while the title records" cannot cut the per-call part of the submission's own asking. The thing to move is **the submission's asking itself** (design A).

---

## 3. How other emulators answer "what changed since the GPU copy"

The common pattern: **the write-detection path (fault handler, JIT slow path, or explicit cache-flush call) sets bits on the writer's thread. The GPU thread reads bitmaps with word operations, makes no kernel call for a clean range, and batches protection changes.**

| Emulator | Who notes a write | What the GPU thread reads | Granularity | Not asking twice | Off the GPU thread |
|---|---|---|---|---|---|
| **yuzu / suyu / Eden** (`WordManager`, `MemoryTracker`, `GPUDirtyMemoryManager`) | The JIT's slow path for pages marked `RasterizerCachedMemory` calls `HandleRasterizerWrite` → `GPUDirtyMemoryManager::Collect` (lock-free CAS of page and a 32-bit mask of 64-byte chunks, one manager per core) | `cpu`/`gpu`/`cached_cpu`/`untracked` u64 words per 4 KiB page. `IsRegionModified` is a masked word test | 4 KiB pages, 64 per word; 64 B in the collector | `untracked` bits: a page whose CPU bit is set stops being tracked (`UpdatePagesCachedCount` −1), so later writes cost nothing until it is uploaded and re-tracked | Writes collected per core and drained by `GPU::InvalidateGPUCache` → `Gather` (swap of front and back buffers) at the guest's own cache-invalidate point. `CachedCpuWrite` defers marking to `FlushCachedWrites` |
| **shadPS4** (`RegionManager`, `MemoryTracker`, `PageManager`) | VEH/SIGSEGV or userfaultfd thread → `InvalidateMemory` | `RegionBits` per 16 MiB region, with **`set_summary`/`clear_summary` words** (one bit per 64-page word). `HasEffect()` decides from the end words plus summary without walking | 4 KiB pages; regions 16 MiB (PR #5100) | `HasEffect` returns before locking. PR #5277: "lock free bypass check when no state update is required" | Protection changes batched into runs (`UpdatePageWatchersForRegion`). Uploads gathered into an interval set and flushed before label, interrupt or submit (PR #5100) |
| **Xenia** (`SharedMemory`) | Physical write watch: the first write to a read-only system page → `TriggerCallbacks` → `MemoryInvalidationCallback` widens to 256 KB, clears `valid` bits, fires watches | `valid` and `valid_and_gpu_written` u64 blocks. `RequestRange` scans with `bit_scan_forward` to build upload ranges | System page (4 KiB); invalidation widened to 256 KB, unwatch up to 4 MB | A page stays valid (no question asked) until its next fault | Invalidation runs on the faulting guest thread under a global critical region. The GPU thread only scans bits. `MakeRangeValid` re-arms protection in batched runs |
| **RPCS3** (`buffered_section`, texture cache) | Access violation → texture cache `invalidate_range_impl_base` | `locked` sections. Sections under 4 KiB use `section_protection_strategy::hash` (`fast_hash_internal`, FNV over 8-byte words) instead of a page lock | Page (lock) or bytes (hash) | `confirmed_range` grows. A hashed section is checked by `sync()` | Flushes deferred. "Strict texture flushing" is a user option for exactness |
| **Ryujinx** (`MemoryTracking`, `RegionHandle`, `MultiRegionHandle`, `SmartMultiRegionHandle`) [snippets/memory] | Host-mapped memory protection plus the exception handler (`MemoryEhMeilleure`), or the software MMU, → `SignalMemoryTracking` → handle `Dirty` | Handle flags. Granular handles per 4 KiB for big buffers. `SmartMultiRegionHandle` splits lazily. A dirty **bitmap** lets "nothing dirty" be one word test | Granularity per buffer (4 KiB granular for large ones) | **Sequence numbers**: `QueryModified(..., sequenceNumber)` skips a handle already checked in this pass. **Volatile handles**: after `VolatileThreshold = 5` rounds of frequent dirty-and-consume (`CheckCountForInfrequent = 3`), a handle is not reprotected and is treated as always dirty | Reprotect only on consume |
| **Cemu** (`LatteBufferCache`) | No protection. The guest's `DCFlushRange` → `LatteBufferCache_notifyDCFlush` sets bits in a `SparseBitset` under a spinlock | Per-1 KiB page **hashes**. Each node keeps one continuous invalidation range | 1 KiB | **Chronon**: a global counter bumped at swap. A node re-hashes all its pages only when its `m_lastModifyCheckCronon != g_currentCacheChronon`; otherwise only its invalidation range | `processDCFlushQueue` swaps the double-buffered bitset (one lock) and invalidates on the GPU thread |
| **Dolphin** (`TextureCacheBase`) | None | Hash of texture data at bind (`GetHash64` with `textureCacheSafetyColorSampleSize`: sampled or full) | Whole texture | Entry hash compared | No |

Sources (all [code] unless marked):
- **yuzu-derived (Eden mirror)**, the yuzu 2022-23 design with yuzu copyright headers:
  - https://github.com/eden-emulator/mirror/blob/master/src/video_core/buffer_cache/word_manager.h (`Type {CPU, GPU, CachedCPU, Untracked, Preflushable}`, `FlushCachedWrites`, `ApplyCollectedRanges` → `UpdatePagesCachedBatch`)
  - https://github.com/eden-emulator/mirror/blob/master/src/video_core/buffer_cache/memory_tracker_base.h (`CachedCpuWrite`, `cached_pages`)
  - https://github.com/eden-emulator/mirror/blob/master/src/core/gpu_dirty_memory_manager.h (`Collect`/`Gather`)
  - https://github.com/eden-emulator/mirror/blob/master/src/core/memory.cpp (`HandleRasterizerWrite` ~699)
  - https://github.com/eden-emulator/mirror/blob/master/src/video_core/gpu.cpp (`InvalidateGPUCache` ~113)
  - https://github.com/eden-emulator/mirror/blob/master/src/video_core/renderer_vulkan/vk_rasterizer.cpp (`OnCacheInvalidation` ~919)
- **shadPS4**:
  - https://github.com/shadps4-emu/shadPS4/blob/main/src/video_core/buffer_cache/region_manager.h (`HasEffect`, summaries)
  - https://github.com/shadps4-emu/shadPS4/blob/main/src/video_core/buffer_cache/region_definitions.h (16 MiB regions, `set_summary`)
  - https://github.com/shadps4-emu/shadPS4/blob/main/src/video_core/buffer_cache/memory_tracker.h
  - https://github.com/shadps4-emu/shadPS4/blob/main/src/video_core/page_manager.cpp
  - PRs [PR]: #3070 (batched protects plus an AVX bit array; no numbers), #5100 (memory tracker rework with 16 MiB regions and batched uploads; no numbers), #5277 (lock-free bypass, merged 2026-10-05; "the lock takes a non insignificant part of CPU time"; a summary-bits commit was dropped before merge). https://github.com/shadps4-emu/shadPS4/pull/3070, https://github.com/shadps4-emu/shadPS4/pull/5100, https://github.com/shadps4-emu/shadPS4/pull/5277
- **Xenia**: links in 1.3.
- **RPCS3**:
  - https://github.com/RPCS3/rpcs3/blob/master/rpcs3/Emu/RSX/Common/texture_cache.cpp (`min_lockable_data_size = 4096`, `buffered_section::reset` picks `hash`, `fast_hash_internal`)
  - https://github.com/RPCS3/rpcs3/blob/master/rpcs3/Emu/RSX/Common/texture_cache_utils.h
  - https://github.com/RPCS3/rpcs3/blob/master/rpcs3/Emu/RSX/Common/texture_cache.h (`strict_texture_flushing` ~1197)
- **Cemu**: https://github.com/cemu-project/Cemu/blob/main/src/Cafe/HW/Latte/Core/LatteBufferCache.cpp (`CACHE_PAGE_SIZE 0x400`, `checkAndSyncModificationsIfChrononChanged` ~1066, `notifyDCFlush` ~1699)
- **Dolphin**: https://github.com/dolphin-emu/dolphin/blob/master/Source/Core/VideoCommon/TextureCacheBase.cpp (~1428-1472)
- **Ryujinx**: not fetchable here; the GitHub repository was taken down 2024-10-01. The constants `VolatileThreshold = 5` and `CheckCountForInfrequent = 3`, `BeginGranularTracking` building a `MultiRegionHandle`, `BeginSmartGranularTracking`, and the commit "Simple 'volatile' region handle mode" come from search-result snippets of mirror copies of `Ryujinx.Memory/Tracking/RegionHandle.cs`, `MemoryTracking.cs` and `Ryujinx.Graphics.Gpu/Image/TextureGroup.cs`. The sequence-number and dirty-bitmap details are from my memory of the code and are **unverified**.
- **A Xenon-emulator fork that moved asking off the draw thread**: mobdon/RustXenon PR #167 (merged 2026-11-26, `de6f475`, `d6f77b9`, merge `2c202d3`) [PR].
  - The guest write watch is now taken on the GPU command thread **per ring span when the span is queued**, and sent with it to the draw thread.
  - Author's figures: the write watch is about 2.3 ms a frame on that thread. 53.0/54.3 → 56.6/57.6 fps together with three other branches.
  - Accepted trade-off: a write made while a span waits in the queue is seen by the next replay. A review bot flagged it.
  - https://github.com/mobdon/RustXenon/pull/167
  - This is the published precedent for design A. Our version does not need their trade-off, for the reason given there.

### What they do that we do not
1. **The consumer never makes a kernel call for a clean range.** In all of them, "clean" is a bit or word test. Here, write-watched memory still needs the journal (BTreeMap under an RwLock) plus two per-copy mutexes. Only view memory has lock-free bits (`PUBLISHED`).
2. **Summaries.** shadPS4's `set_summary`/`clear_summary` (one bit per 64 pages) and Ryujinx's dirty bitmap answer "anything in this 16 MiB region" in one load. We answer per range by walking.
3. **Push, not pull.** yuzu, Xenia and Cemu turn the *written set* into invalidations (cost ∝ writes). We ask every copy whether it changed (cost ∝ refreshes: 5,900 a frame, 5,026 of them clean).
4. **Epoch or "chronon" short-cut** (Cemu): a node that has not been touched since the last global epoch is not looked at.
5. **Hash small things** (RPCS3, under 4 KiB) rather than tracking them by page.
6. **Hot pages leave the protection scheme** (Ryujinx volatile; Marvisak #3615 for faults).

---

## 4. Designs, concretely, for this tree

### A. Pipelined asking: `ask_once` for k+1 on a helper while k is prepared
- **Where:**
  - `host.rs` `submit` ~5843-5856 (`batch.copy_spans(runs)` → `ask_once(&batch.ranges)`).
  - `queue/behind.rs` `Lane::serve` / `Job::go` ~520-560, which takes jobs in order, so the next job's lists are already detached and in the line when k starts.
  - `watch.rs` `Journal { ahead, ahead_asked, kept }` ~236-266 and `KEPT`.
- **Why it is allowed** (the tree's own argument, `once()` doc ~657-672): "What this submission's lists read was written before they were submitted, so before the asking."
  - With `VICTORY_ASYNC_SUBMIT`/thin lists (`behind.rs` header ~24-42), the title's submit call for k+1 happens before our thread reaches k+1. An asking made **after the title's submit of k+1** (on a helper, or at enqueue) is as early as correctness needs.
  - Later title writes are found by k+2's asking, or by our own `wrote()`.
- **What must change:**
  1. A *standing asking per submission*: replace the single `ahead`/`ahead_asked`/`kept` with a small ring keyed by submission number, `{ranges(sorted), asked_no}`. `writes()`, `asked()` and `nothing_new()` use the entry of the submission being prepared.
  2. The helper asks for k+1 after `copy_spans(runs_{k+1})`, which needs the next job's runs. It is a pure read of the lists, so it can run on the helper too.
  3. While k's asking stands, the helper's asking for k+1 notes pages under a **higher** number. k's refreshes then still copy them (`copy_stale` copies pages with write > copied, and stamps `copied = k.asked_no`). That is correct and costs a few redundant copies.
  4. At k+1's start, if anything wrote title memory without telling the journal (the cases that call `ask_once_end` today: `host.rs` ~7631, ~10384, ~10763), or `settle_stale` landed flights, drop the pipelined answer and ask inline as now.
  5. Kernel calls serialised per reservation (box in section 0). The helper must not take `Asking::hold_all()`; per-reservation holds only. Today `ask_ahead` holds everything, which would serialise against k's helpers.
- **Expected saving:** the split line's "asking the write watch" figure (`split.part(0)`). It was 5 ms a frame on the AMD run (`docs/findings.md`) and "kernel askings 4.4 ms" after `c6cb3f1` (`CHANGES.md`). Read the current number before starting.
- **Risk:** an ordering design on a single shared journal. It needs the per-reservation lock and a stress test like exotiquee's, with writes landing between the enqueue and the preparation.

### B. Lock-free "nothing new" summary (cheaper than `Shadow::nothing_new` today)
- **Today** (`shadow.rs` ~3938, `watch.rs` ~913), per call: `published()` (lock-free), `pending_any` (atomic), the `copied` Mutex, the `ranged` Mutex, the journal RwLock read, then a BTreeMap range walk.
  - In `flush_all` (`host.rs` ~8540-8600), a flush of more than `FEW = 256` refreshes sends **all** of them to `wide_each`, clean ones included.
  - So a flush whose refreshes are all clean still wakes up to 6 helpers (`spin` is 0 by default, "a thread is woken in 50 us and more", `shadow.rs` ~1632) and waits for the slowest.
- **The design** (shadPS4 summary plus Cemu chronon):
  - `NOTED: [AtomicU64; regions]`, one per 2 MiB of title address space (or reuse the `Bits` piece layout): `fetch_max` of the asking number on every `Journal::note`, and on every view block opened (`open`, `open_unlocked`, `BESIDE` set).
  - Per `Shadow`, an `AtomicU64 clean_as_of`: the asking number at which its whole range was last known up to date (set when `copy_stale` leaves nothing stale, or when `nothing_new` returns true for the whole copy).
  - Fast path: the copy is clean if `pending_any` is false and `max(NOTED[r] for r in its regions) <= clean_as_of`. That is a few relaxed loads, no lock, about 20 ns. Otherwise take today's path.
- **Use it in `flush_all` and `refresh_front`:**
  - Filter every refresh on the submitting thread first: 5,900 × 20 ns ≈ 0.12 ms a frame.
  - Call `wide_each` only for what is left, and only if 4 or more are left; run fewer inline.
- **Expected saving:** the wake and join of flushes that had nothing to do, plus the shorter tail of those that had. Add a counter for "flushes whose refreshes were all clean" and their wall time, then A/B with `VICTORY_AB=23,<switch>` against the scene's load.
- **Why the picture stays the same:** it is a strictly conservative cache of what `nothing_new` would say. Any note in the region invalidates it.

### C. Push the written set (one pass per submission)
- After `ask_once`, the written pages are known in page order (`kernel_written` returns them sorted), and `batch.spans` is known.
- Merge the two sorted lists once (O(S+W)) into `dirty: BitVec` by span index. Add spans overlapping guarded blocks opened since (`BESIDE`/`PROTECTED` changes), spans written by `wrote()`, and spans with `pending_any`.
- A refresh whose span is not dirty and whose `clean_as_of >= previous standing asking` is known clean, and is never handed to a helper.
- This is how yuzu (`Gather` → `OnCacheInvalidation`), Xenia (`MemoryInvalidationCallback`) and Cemu (`processDCFlushQueue`) work: work ∝ writes, not ∝ copies.
- It combines with B, which handles the cases C cannot see cheaply (view memory, writes after the asking).

### D. Hash small lone ranges instead of a kernel call each
- `ask_rest` (`watch.rs` ~694-750) asks each range `ask_ahead` left alone with its own `kernel_written`, at 30-70 µs each.
- For lone ranges up to about 64 KiB: keep a 64-bit hash of the bytes as copied, as RPCS3 does with `min_lockable_data_size = 4096`, and compare by re-hashing the **title** bytes (cached memory, not the write-combined copy). A hash runs at about 10-30 GB/s, so 2-4 µs for 64 KiB, on helpers.
- Such ranges are simply never asked. Their dirty bits accumulate harmlessly until a merged asking takes them.
- **Count first:** how many kernel askings per submission are lone ones (tally 0 against the number of runs `ask_ahead` made). If there are tens per submission, this is milliseconds.

### E. Peek before reset (microbenchmark first)
- Hypothesis [inferred]: a resetting call's 30-70 µs floor is the TLB shootdown, paid only when something is reset.
- Measure `GetWriteWatch(0)` against `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` on clean and dirty 8 MiB ranges, with 8 title-like writer threads, on Windows 10 19044.
- If the peek is much cheaper:
  - Peek all ranges of `ask_once`.
  - Reset-ask only the dirty runs (a second call over sub-ranges keeps the report-and-reset atomic, so no write is lost).
  - Leave the clean ones untouched.
- If not, the opposite is true, and the lever is to widen `AHEAD_GAP` (8 MiB now, `watch.rs` ~451) up to a whole reservation per submission. That is kibagami-nc/VIctory-Kibagami-NVIDIA issue #34, "One GetWriteWatch per reservation and submission, its answer reused", which is no longer fetchable (404).

### F. Retire `VICTORY_ASK_EARLY`
Remove it, or keep it as an off switch that is documented as superseded by A. Reasons are in section 2.

---

## 5. Question 1 (refreshes, 13.9 ms) from the tracking side [code + inferred]
- `PREPARING[0]` counts each flush's **wall time** (`host.rs` ~8440-8448 and ~8578-8600: "The time counted is the time it took, not the threads' sum"). The 13.9 ms is therefore 64 flushes × (gathering + `nothing_new` filter + `ask_ahead` + `wide_each` dispatch, wake, run and join). It is not the copy work alone.
- The fixed part of each flush:
  - `wide_each` builds jobs, locks the queue, notifies up to 6 helpers that sleep (spin 0), then spins and Condvar-waits for the last.
  - At about 50-100 µs of wake latency plus the tail of the longest item (texture detiles are put first but are the long ones), a flush costs 0.1-0.3 ms even when it copies almost nothing. Over 64 flushes that is about 6-19 ms of exposure, which is the right order for 13.9 ms.
- The clean ones (5,026) are mostly decided **on the helpers**: flushes over 256 refreshes include them in the `wide_each` items. They lengthen every such pass by about 5,000 × (lock-taking `nothing_new`) / 7 threads.
- What other emulators avoid: none of them dispatch a parallel pass to decide cleanliness. Bits make that decision before any thread is woken (designs B and C).
- Which forks moved it: El1xr (FLUSH_BESIDE and others) and Blueyes (the helper wait) are other agents' topics. From the literature, the matching move is B+C here.

---

## 6. What still needs a Windows run
- Every saving above is an estimate. None was measured; this session has no Windows or GPU.
- To decide among A to E, read from one existing diagnostics run:
  1. the split line's "asking the write watch" ms;
  2. the `asks()` tallies: kernel askings a frame, ns, 4 KiB pages found, refused;
  3. `FLUSHES[0..3]`: flushes, refreshes, known clean, sent to helpers;
  4. new: flushes that were all clean and their wall time;
  5. new: kernel-call time split by found == 0 and found > 0, which tests E's hypothesis.
- Correctness tests before A, or before any second asking thread:
  - a concurrent disjoint-range RESET stress test as in trustno1 PR #38;
  - a per-reservation lock on `kernel_written`;
  - the watch tests 60 times in a row (as `CHANGES.md` did for `d4de863`).
- Picture checks: the baseline (Series S 1080p, `-NoSmoothMotion`, warm cache), `scripts/autotest.ps1` captures, and `scripts/ab.ps1` for build pairs. A faster run with missing draws fails the comparison.
