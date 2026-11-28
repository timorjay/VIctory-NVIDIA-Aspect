# 16 — How other console emulators keep a card-side mirror of guest memory current cheaply

Topic: questions 1, 2 and 6 by analogy. The question is how Xenia, shadPS4, yuzu/Ryujinx, RPCS3, Cemu and Dolphin keep their card-side copies of guest memory up to date, and how they keep that work off the thread that submits.

Local tree read: `this repository` at `4d19562`.

**How to read the tags**
- **[V]** I read it in source code or on a page fetched in this session.
- **[M]** From my own memory. I could not re-check it here: the yuzu and Ryujinx sources are no longer on GitHub, and the mirror hosts are blocked from this session.
- **[I]** My inference for this codebase. Every ms figure in section 3 is [I] unless it names a measured source.

---

## 0. Our model in one paragraph (read in code, [V])

**Shadows.** Each title buffer has its own host copy, a `Shadow` (`crates/victory-gpu/src/shadow.rs:27`).
- Each shadow keeps a `copied: Mutex<Vec<u64>>`: for every 64 KiB page, the write-watch asking after which that page was last copied.
- Overlapping shadows share a global journal (`watch.rs`: `Journal`). It is a `BTreeMap` from page to last asking, behind an `RwLock`.

**A refresh** (`Shadow::update`, shadow.rs:3894) runs these steps:
1. `nothing_new` (shadow.rs:3938, watch.rs:913) takes the `copied` mutex, reads the `PUBLISHED`/`BESIDE` bitmaps and range-iterates the journal under its read lock.
2. If that cannot rule out a change, `watch::writes` (watch.rs:834) asks the kernel. That is `GetWriteWatch(RESET)`, which "costs 30-70 microseconds whatever the range" (watch.rs:448). View memory is guarded instead.
3. `copy_stale` (shadow.rs:4062) walks the pages, and `take_all` copies them with `copy_mapped` (host.rs:8624). `copy_mapped` is a `ReadProcessMemory`-style kernel read into the upload or staging mapping.

**Flushes.** Refreshes are queued per list (`defer_refresh`). They run in `flush_all` (host.rs:8540), and each flush runs these steps:
1. A `nothing_new` filter on the submitting thread if there are 256 refreshes or fewer.
2. One `ask_ahead` over the flush's ranges.
3. A fork/join `wide_each` (shadow.rs:1764) over 2–6 helpers. The submitting thread waits, spinning, until the last job is done.

This happens about 64 times a frame.

**Big copies on the card.** Big copies are card-resident. They have a CPU-side `staging` buffer and a card side.
- `card_dirty` gathers the dirty ranges.
- The submitting thread then records one `CopyBufferRegion` per range, plus one `card_pass` per run (host.rs:2327; it sets root SRV/UAV/constants and dispatches) for hashing. Compare passes come after the lists (host.rs:4549–4660).
- That is about 446 hash passes and 474 compare passes a frame.

**In-place memory.** `inplace.rs` can open private title memory as a D3D12 heap, so shaders read title bytes directly. While such a heap is open, the title cannot `VirtualProtect` those pages (error 87). Tile mappings into such a heap remove the device.

**What the other emulators all have and we lack.** In all of them:
- (a) The thread that sees the write (fault handler or guest call) clears a validity bit at once.
- (b) The thread that submits only scans bits; it never asks the kernel.
- (c) It records the actual uploads as one batch per submission.
- (d) The guest's "submit" returns before any of this runs, because a separate GPU thread does it.

---

## 1. Xenia / xenia-canary (Xbox 360), D3D12 backend — [V]

Sources:
- https://github.com/xenia-canary/xenia-canary/blob/HEAD/src/xenia/gpu/shared_memory.h
- https://github.com/xenia-canary/xenia-canary/blob/HEAD/src/xenia/gpu/shared_memory.cc
- https://github.com/xenia-canary/xenia-canary/blob/HEAD/src/xenia/gpu/d3d12/d3d12_shared_memory.cc
- https://github.com/xenia-canary/xenia-canary/blob/HEAD/src/xenia/memory.cc
- https://github.com/xenia-canary/xenia-canary/blob/HEAD/src/xenia/gpu/texture_cache.cc
- https://github.com/xenia-canary/xenia-canary/blob/HEAD/src/xenia/gpu/d3d12/d3d12_texture_cache.cc
- https://github.com/xenia-canary/xenia-canary/blob/HEAD/src/xenia/gpu/command_processor.cc
- https://github.com/xenia-canary/xenia-canary/blob/HEAD/src/xenia/base/memory.cc

### 1.1 One mirror, not one copy per buffer

`SharedMemory` is one 512 MB buffer, `kBufferSize = 1 << 29` (shared_memory.h:23). It mirrors all of guest physical memory.
- It is backed sparsely in 4 MB tiles (`kHostGpuMemoryOptimalSparseAllocationLog2 = 22`, shared_memory.h:120).
- Vertex and index fetch, memexport and the raw input to texture loading all read this one buffer.
- No buffer has a copy of its own. A page is uploaded once, whichever draws read it.

### 1.2 Validity is a flat bitmap, scanned with tzcnt

Validity is stored as `system_page_flags_valid_` and `system_page_flags_valid_and_gpu_written_`. Each is an array of `uint64_t`, one bit per 4 KB page, 64 pages per word (shared_memory.h, "so bit scan can be used to quickly extract ranges").

`RequestRange(start, len)` (shared_memory.cc:376–418):
1. Takes the global critical region.
2. Walks the words with `TryFindUploadRange`/`TryGetNextUploadRange`, which use `_tzcnt_u64` on `~valid`.
3. Emits `(first_page, count)` runs into a preallocated array of 65,536 entries.
4. Releases the lock and calls `UploadRanges`.

A range that is fully valid costs a few word loads and one lock.

**A cost they measured.** `IsRangeValid` carries the comment "an enormous amount of cpu time (1.34%) is spent here" (shared_memory.cc:375). Even a pure bit scan shows up when it is called per draw. Our per-refresh check holds a mutex, an RwLock, a `BTreeMap` range walk and a `Vec` allocation, so it is heavier.

### 1.3 Invalidation is eager, on the thread that writes

`MakeRangeValid` sets the valid bits and then arms write protection with `EnablePhysicalMemoryAccessCallbacks` (`PAGE_READONLY`).

The guest's first write to such a page faults. `PhysicalHeap::TriggerCallbacks` (memory.cc:2483) then calls `SharedMemory::MemoryInvalidationCallback` (shared_memory.cc:544) **on the faulting guest thread**. That callback:
- clears the valid bits, and
- fires the per-texture "watches" (`FireWatches`): a texture's `base_outdated_ = true` (texture_cache.cc:607–626).

So the GPU thread never asks anyone what changed. It reads bits that the writers have already cleared.

**Widening, with a measured result.** When it invalidates, Xenia widens the range to up to 64 pages (256 KB) on either side, stopping at GPU-written pages. The comment at shared_memory.cc:560–567 gives the numbers:

> "It's a lot cheaper to upload some excess data than to catch access violations - with 4 KB callbacks, 58410824 (being a software-rendered game) runs at 4 FPS on Intel Core i7-3770, with 64 KB, the CPU game code takes 3 ms to run per frame, but with 256 KB, it's 0.7 ms."

That is a 4x cut in fault cost from 64 KB to 256 KB, on the guest threads.

### 1.4 Ordering rule (protect before copy)

`UploadRanges` must call `MakeRangeValid` "for each successfully uploaded range as early as possible, **before the memcpy**, to make sure invalidation that happened during the CPU -> GPU memcpy isn't missed" (shared_memory.h comment on `UploadRanges`). It does so (d3d12_shared_memory.cc:314ff). We follow the same rule (we note the asking before copying); any redesign must keep it.

### 1.5 How uploads are batched

`D3D12SharedMemory::UploadRanges` (d3d12_shared_memory.cc:314) works like this:
- For each run it takes room in a per-submission upload pool: `upload_buffer_pool_->RequestPartial(GetCurrentSubmission(), …)`. The pool is reclaimed by completed submission number (line 152).
- It copies with `memory::vastcpy`, which uses non-temporal streaming stores: AVX `WriteLineNT`, `movdir64b`, or `rep movs` (base/memory.cc:105–205). Then it issues `swcache::WriteFence()`.
- It records **one `CopyBufferRegion` per run** into the same deferred command list as the draws. There is one transition of the buffer to `COPY_DEST` before the batch.

There is no copy queue. Uploads go on the graphics queue, ahead of the draws that need them.

### 1.6 Textures load on the card

`TextureCache::LoadTextureData` (texture_cache.cc:892) runs these steps:
1. A **lockless pre-check** of the two outdated flags (`base_outdated_lockless()`; "worst case is a false positive"). Most textures stop here, with no lock.
2. `RequestRange` on the raw tiled bytes, which uploads only the invalid pages into the mirror.
3. `LoadTextureDataFromResidentMemoryImpl` runs a compute shader (`texture_load_*`: 8/16/32/64/128 bpb, DXT/DXN/CTX1 decoders, depth; d3d12_texture_cache.cc:205ff, `D3DDispatch` at line 1725). The shader untiles from the shared-memory SRV into the host texture.

The CPU never untiles and never hashes texture bytes. Change detection is entirely the page bits.

### 1.7 Threads

The guest writes PM4 packets into a ring and bumps a write pointer. A separate thread named "GPU Commands" (`CommandProcessor::WorkerThreadMain`, command_processor.cc:224–233, 362) parses them, does every `RequestRange`/upload, and records and submits. The guest's equivalent of a submit costs it next to nothing. The guest threads pay only the faults.

---

## 2. shadPS4 (PS4), Vulkan backend — [V]

Sources:
- https://github.com/shadps4-emu/shadPS4/blob/HEAD/src/video_core/buffer_cache/buffer_cache.cpp
- `memory_tracker.h`, `region_manager.h`, `region_definitions.h`, `fault_manager.cpp` (same directory)
- https://github.com/shadps4-emu/shadPS4/blob/HEAD/src/video_core/page_manager.cpp

### 2.1 Tracker layout

- A two-level table: `top_tier[]` holds a `RegionManager` per 16 MB (`HIGHER_PAGE_BITS = 24`).
- Each `RegionManager` holds `RegionBits` (alignas(64), 64 pages per `u64` word, 4 KB pages) for the CPU-dirty and GPU-dirty states, plus a set/clear summary word.
- `IsRegionModified` is lockless word ANDs.
- State changes take a spinlock per region. PR #1973 measured that a spinlock is faster than a mutex.

### 2.2 Eager marking on the faulting thread

`SignalImpl::GuestFaultSignalHandler` (page_manager.cpp:434–442) calls `rasterizer->InvalidateMemory(addr, size, is_gpu_thread)` inside the fault handler. That marks the region CPU-modified (`ChangeRegionState<Set,…>`) and drops the page's write watchers, which unprotects it. On Linux, a `userfaultfd` thread (page_manager.cpp:282–410) can do this instead of a signal handler.

The GPU thread then runs `ForEachUploadRange` (`ForEachModifiedRange<CPU, Clear,…>`): it walks the bits with `countr_zero`/`countr_one`, clears them, and re-protects in the same pass. Re-protection is batched per 16 MB region through `UpdatePageWatchersForRegion`, and the `Protect` calls are merged (`potential_pages`).

### 2.3 Uploads batched per submission

PR #5100, "Rework memory tracker and implement batched uploads" (merged 2026-09-25, https://github.com/shadps4-emu/shadPS4/pull/5100), changes how uploads are sent:
- Requested ranges are collected into an **interval set**. They are flushed "before any label write/interrupt or before queue submits".
- They are recorded into an on-demand **upload command buffer** that is submitted **before** the primary one. Several such pairs can go in one `vkQueueSubmit`.
- The region manager grew to 16 MB "to allow more protection operations to be batched", and the bitset updates were vectorized.
- No fps figure is given.

Before #5100, `SynchronizeMemory` (buffer_cache.cpp:450) worked like this:
- It gathered all dirty runs of one request.
- It copied them into one staging allocation with `CopySparseMemory`.
- It issued one `CopyBuffer` with N regions.
- Small read-only buffers (no larger than `STREAM_THRESHOLD`) are copied inline into a stream buffer instead (lines 219–226).

### 2.4 One sparse mirror

PR #5047, "Refactor buffer manager with sparse arenas" (2026-09-22, https://github.com/shadps4-emu/shadPS4/pull/5047), replaces buffers that overlap and have to be joined with **VA arenas**: device-local sparse buffers that mirror the address space.
- Blocks are made resident on demand, and the residency binds are batched before the main submit.
- A Buffer Device Address page table (`bda_pagetable_buffer`) lets shaders reach any block.
- Stated reasons: join-overlap VRAM spikes, and two-pass binding. CPU time is not named, and there are no numbers.

This is structurally Xenia's `SharedMemory` for a 40-bit address space.

### 2.5 The GPU reports its own misses

`FaultManager::ProcessFaultBuffer` (fault_manager.cpp) runs one compute dispatch over a page bitmap that shaders wrote when they touched a block nobody had uploaded. The CPU then reads back a list of up to 1,024 pages and runs `ObtainBuffer` on them in a deferred operation. One dispatch replaces a per-buffer CPU scan. (Issue #4316 reports that in two games this path dispatched zero times: https://github.com/shadps4-emu/shadPS4/issues/4316.)

### 2.6 Readbacks of GPU-written memory

`gpu_modified_ranges` plus read protection: in "Precise" mode a CPU read faults and triggers an on-demand download. The GPU writes are not compared after every submission. PR #3204 makes downloads of linear images that the GPU modified asynchronous.

### 2.7 Measured figures

- PR #1973: switching the page-manager lock to a spinlock gave "about +1 fps in CPU-bottlenecked programs", per the author. A commenter on Windows 10 saw Bloodborne go from about 40 fps to 45–50 fps. One Linux commenter regressed to 17 fps until a follow-up fix.
- PR #3211 ("Bring back upload batching and temporary buffer", https://github.com/shadps4-emu/shadPS4/pull/3211) moved "buffer barriers and copy outside of lock range" (commit `faee44a`).
- PR #3186 fixed thread races between upload and invalidation.

---

## 3. yuzu / suyu (Switch)

### 3.1 Buffer Cache Rewrite blog, Jan 2021 — [V]

Source: https://raw.githubusercontent.com/yuzu-mirror/yuzu-mirror.github.io/HEAD/site/content/entry/yuzu-bcr/index.md

- Buffers are aligned to 4 KB pages. A flat array 32 MiB wide maps a CPU page to the buffer that lives there.
- Per-page modified bit arrays are scanned with `std::countr_zero`/`countr_one`.
- The old design (a stream buffer plus resolving which buffer is at an address) lost time to "cache management and upload copies".
- Immediate uploads beat a stream buffer on NVIDIA OpenGL. A stream buffer was kept for small uploads on other drivers.
- Results:
  - "up to 84% improved performance" on an RTX 3070 (OpenGL)
  - "up to 55%" on an RX 550 (Vulkan)
  - "up to 223%" on Vega iGPUs (Paper Mario)

### 3.2 Later design, from memory — [M]

I could not re-check any of this here: the GitHub repos are gone and the mirror hosts are blocked.

- **`MemoryTrackerBase`/`WordManager`.** Bits are kept per 4 KB page for CPU-modified, GPU-modified, and "cached CPU writes".
- **Cached CPU writes.** `CachedCpuWrite` marks pages and `FlushCachedWrites` applies them at a defined point. The write does not invalidate immediately: dirty marking is deferred and coalesced.
- **Uploads.** `UploadMemory` gathers all dirty runs of a buffer. It uses `ImmediateUpload` (a direct host-visible write) when the runtime can reorder uploads and the range is small. Otherwise it takes one staging allocation and records one copy command with N regions.
- **Threads.** All of this runs on the **GPU thread** ("asynchronous GPU emulation"), not on the guest thread that submits.
- **How writes are caught.** Switch emulators see guest writes through the JIT's page table (cached pages route stores to a slow path), not through host write-watch.

### 3.3 Ryujinx, from memory — [M]

- **Tracking.** `MemoryTracking`, with a `RegionHandle`/`MultiRegionHandle` per 4 KB and dirty bitmaps. Dirty flags are set by the thread that writes (JIT tracking bits, or signal/host-tracked modes).
- **Buffers.** `Buffer.SynchronizeMemory` uploads only the dirty handles. `BufferModifiedRangeList` tracks GPU writes for flushes.
- **Threading.** PR #2501, "Add a Multithreading layer for the GAL" by riperiperi (2021-08-27), adds a threaded renderer that queues commands to a backend thread. Its message says it is "about as fast as nvidia GL multithreading". I saw this only on mirror listings; the original PR page returns 404.

**Typical bytes uploaded per frame, with threads:** I found no public figure for yuzu or Ryujinx. I am not citing one.

---

## 4. RPCS3 (PS3) — [V]

Sources:
- https://github.com/RPCS3/rpcs3/blob/HEAD/rpcs3/Emu/RSX/RSXOffload.h and `.cpp`
- https://github.com/RPCS3/rpcs3/blob/HEAD/rpcs3/Emu/RSX/Host/MM.cpp and `.h`
- https://github.com/RPCS3/rpcs3/blob/HEAD/rpcs3/Emu/RSX/VK/VKGSRender.cpp
- https://github.com/RPCS3/rpcs3/blob/HEAD/rpcs3/Emu/RSX/VK/VKAsyncScheduler.cpp and `.h`
- https://github.com/RPCS3/rpcs3/blob/HEAD/rpcs3/Emu/RSX/VK/VKTexture.cpp
- https://github.com/RPCS3/rpcs3/blob/HEAD/rpcs3/Emu/RSX/VK/VKDMA.cpp
- https://github.com/RPCS3/rpcs3/blob/HEAD/rpcs3/Emu/RSX/Common/texture_cache_utils.h

### 4.1 A DMA offload thread, pipelined rather than fork/join

`rsx::dma_manager` owns one "RSX Offloader" thread fed by a lock-free queue (`lf_queue<transport_packet>`).
- `copy(dst, src, len)` does a plain `memcpy` inline when `len <= max_immediate_transfer_size = 3584`. That threshold was "determined by profiling on a Ryzen CPU" (RSXOffload.h:60).
- Larger copies are **enqueued, and the RSX thread carries on recording at once**.
- The RSX thread waits **once per submission**: `close_and_submit_command_buffer` calls `g_fxo->get<rsx::dma_manager>().sync()` before `vkQueueSubmit` (VKGSRender.cpp:2438–2447).
- The same queue carries index-buffer emulation and backend callbacks.
- A fault taken on the offloader is handed back to the RSX thread (VKGSRender.cpp:974–995), so the offloader never flushes.

**This is the main difference from our `wide_each`.** We fork and join at each of about 64 flushes a frame, and the submitting thread spins for the slowest job each time. RPCS3 joins once, after it has recorded everything else.

### 4.2 Batched, merged, deferred mprotect

`rsx::mm_protect` defers lock operations (no-access or read-only) into `g_deferred_mprotect_queue` and merges adjacent or overlapping blocks. The comment: "the time taken to run mprotect is very high in comparison".
- Unlocks (to read-write) run at once, after any conflicting queued prefix has been flushed.
- The queue is flushed before submit (`rsx::mm_flush()` at VKGSRender.cpp:2442).
- With multithreaded RSX it can instead be flushed lazily on the offloader thread (`mm_flush_lazy` → `backend_ctrl(cmd_mm_flush)`, MM.cpp:208).
- Setting: "disable_async_host_memory_manager".

### 4.3 Asynchronous texture streaming

`vk::AsyncTaskScheduler` records texture uploads into separate command buffers on the **transfer queue family** (`m_command_pool.create(..., get_transfer_queue_family())`). At submit it chains them ahead of the primary:
- **Safe mode** (`m_use_host_scheduler`): the secondary submit signals a semaphore, and the primary waits on it at `FRAGMENT_SHADER`. Queue-family release and acquire barriers apply.
- **Fast mode**: a GPU event, `vkCmdSetEvent2`-style, with no queue transfer. The source says this mode is "already violating spec".
- On NVIDIA, depth/stencil uploads cannot go to the transfer queue. RPCS3 falls back to inline uploads for those (VKTexture.cpp:1029–1045).

### 4.4 Zero-copy DMA from guest memory, plus deswizzle on the card

`create_dma_block` (VKDMA.cpp:303) makes a `dma_block_EXT` where the driver supports passthrough DMA. That is a `VK_EXT_external_memory_host` buffer imported over guest memory in 64 KB blocks (`vm::get_super_ptr`).
- On NVIDIA under Windows it first checks with `VirtualQuery` that the region is large enough (`test_host_pointer`).
- `flush`/`load` are no-ops for these blocks: the card reads guest memory directly.
- Texture upload marks `supports_zero_copy`/`supports_hw_deswizzle` when the image is 1 KB or larger (VKTexture.cpp:1172–1180). It then copies or deswizzles straight from the DMA buffer with `cs_deswizzle_3d` compute (VKTexture.cpp:913–1022, 1235–1255). The CPU touches no texel.

This is the Vulkan equivalent of our `inplace.rs` heap opened from an address, but used as a **copy source** rather than as the memory shaders read.

### 4.5 Two protection strategies for textures

`section_protection_strategy { lock, hash }` (texture_cache_utils.h:22–27):
- Sections on pages too hot to lock fall back to a sampled `fast_hash_internal`.
- Locked sections are invalidated by the fault.

---

## 5. Cemu (Wii U) and Dolphin (GC/Wii) — [V]

### 5.1 Cemu

Source: https://github.com/cemu-project/Cemu/blob/HEAD/src/Cafe/HW/Latte/Core/LatteBufferCache.cpp

- **The guest names its own writes.** Wii U software calls `DCFlushRange` before the GPU may read CPU-written data. `LatteBufferCache_notifyDCFlush` (line 1699) runs **on the PPC thread**. It sets one bit per 1 KB page in `s_DCFlushQueue` under a spinlock.
- **The GPU thread swaps buffers.** `LatteBufferCache_processDCFlushQueue` (line 1712) does a quick empty check, then **swaps** the bitset with an alternate one under the lock and processes it without the lock.
- Pages that hold streamout data are verified with a 4-lane multiply/rotate hash per 1 KB page (`hashPage`, line 1329). This is the same "hash to confirm" fallback as ours, done only where tracking cannot decide.

### 5.2 Dolphin

Source: https://github.com/dolphin-emu/dolphin/blob/HEAD/Source/Core/VideoCommon/TextureCacheBase.cpp

- Dolphin detects texture changes by hashing (`GetHash64`, with an optional sample count, "Texture Cache Accuracy"; lines 1464, 3142–3175). That costs CPU in proportion to bytes, which is why Fast mode samples.
- It offers "GPU Texture Decoding" (`DecodeTextureOnGPU`, line 2910), which moves decoding off the CPU.
- "Dual core" runs the GPU work on its own thread, behind a FIFO.

Lesson: the emulators that dropped hashing replaced it with tracking (Xenia, shadPS4, yuzu). Sampling (Dolphin Fast) gives up correctness, and that is out of scope for us.

---

## 6. The techniques that apply to our problem

Compared with our model, the emulators studied use eight techniques.

| # | Technique | Who does it | Measured effect they report |
|---|---|---|---|
| T1 | Validity as flat bit words; the thread that writes clears bits at fault time; the submit/GPU thread only scans words (tzcnt), with a lockless pre-check | Xenia (shared_memory.cc:376/544, texture_cache.cc:896), shadPS4 (page_manager.cpp:434, region_manager.h), yuzu/Ryujinx [M] | Xenia: `IsRangeValid` is 1.34% of CPU even as a pure bit test. shadPS4 #1973: lock type alone was worth about 1 fps |
| T2 | Widen invalidation so there are fewer faults | Xenia: 256 KB around the fault | Game CPU time 3 ms at 64 KB → 0.7 ms at 256 KB per frame (shared_memory.cc:560) |
| T3 | One batched upload per submission: an interval set flushed before submit into one upload command buffer submitted first | shadPS4 #5100; Xenia (one CopyBufferRegion per run, from a per-submission ring) | No fps figure published |
| T4 | A pipelined offload queue with one join per submission; small copies (3.5 KB or less) inline | RPCS3 dma_manager (RSXOffload.cpp, VKGSRender.cpp:2447) | Threshold measured on Ryzen; no fps figure |
| T5 | Deferred, merged re-protection, flushed at submit or on the offloader | RPCS3 Host/MM.cpp | "mprotect is very high in comparison" (no number) |
| T6 | Uploads recorded into a secondary command buffer on a transfer queue, with a semaphore or event before the primary | RPCS3 AsyncTaskScheduler; shadPS4 #5100 (upload CB submitted before the primary) | — |
| T7 | Card reads guest memory as a copy source (host-pointer import); deswizzle on the card | RPCS3 dma_block_EXT plus cs_deswizzle; Xenia texture_load_* from the mirror | — (naixue2233, for us: card copy 19.4 GB/s vs CPU writes to WC 4.1 GB/s) |
| T8 | The guest's submit is enqueue-only; a GPU thread does tracking, uploads and recording | Xenia "GPU Commands", yuzu GPU thread [M], Ryujinx threaded GAL #2501, RPCS3 RSX thread, Dolphin dual core | Ryujinx #2501: "about as fast as nvidia GL multithreading" |

---

## 7. Ranked designs for VIctory-NVIDIA-Aspect

Every ms figure here is an estimate for the **submitting thread**. All are [I] unless marked otherwise.

The baseline is:
- refreshes: 13.9 ms in about 64 flushes, about 5,900 refreshes, about 900 of which copy
- card-memory copies: 10.6 ms, with about 920 hash and compare passes recorded

The figures overlap: designs 1 and 3 both claim time from waiting on helpers.

### 1. Replace the 64 fork/joins with one pipelined join per submission (T4) — est. −4 to −8 ms

**Change.** Replace the 64 per-flush `wide_each` fork/joins with one join per submission, in RPCS3's `dma_manager` style:
- The submitting thread still decides what to copy. It runs `nothing_new` and `copy_stale`'s page walk, which needs the `copied` lock, and notes "copied as of asking N" before any byte moves (Xenia's rule).
- It **enqueues** the memcpy runs (the `take_all` bodies) to persistent workers and goes straight on to the next list's steps and the card list.
- Card `dirty` ranges are registered when the run is decided, not when it is copied. Recording `CopyBufferRegion` from staging therefore needs no bytes yet.
- One `sync()` comes right before `ExecuteCommandLists` (host.rs ~5740, `submit`).
- Runs of 3.5 KB or less are copied inline (RPCS3's measured threshold).

**Ordering.** Ordering between steps (a CPU `Step::Copy`/fill into title memory, followed by a refresh that reads it) becomes an epoch barrier **inside the worker queue**. The submitting thread does not wait there. The queue is FIFO by epoch, parallel within an epoch.

**Where.**
- `host.rs`: `flush_all` (8540), `flush` (8522), `refresh_ahead` (8433), `fill`.
- `shadow.rs`: `wide`/`wide_each` (1702/1764), `copy_stale`/`take_all` (4062/4129).

**Why the estimate.** The Blueyes finding was a submitting thread that spin-waits on 6 helpers that are idle half the time. With about 64 joins a frame, the cost is the straggler tail at each join, plus the wake latency for each flush, plus copies done at 4.1 GB/s into write-combined memory. The saving is bounded by how much work can overlap: the card-list recording (10.6 ms) and the snapshot steps.

**Risks.**
- Every queue path that reads a host copy must call `sync()` first: Present, fetches, copy-back fallback, defrag reads. This is the same audit as the send thread (BRIEF Q3).
- A panic in a worker must still complete the epoch.
- `pending`/`before` snapshots taken in `writing()` must not race a background copy into the same shadow. Mark the shadow "in flight", or take the snapshot on the worker.

**Picture.** Unchanged: the same bytes are copied before the card runs.

### 2. Card-memory passes and copies in one `ExecuteIndirect` per submission (T3, by analogy) — est. −3 to −6 ms of the 10.6 ms

**Change.**
- Today each of about 920 passes records `SetComputeRootShaderResourceView` + `SetComputeRootUnorderedAccessView` + `SetComputeRoot32BitConstants` + `Dispatch` (`card_pass`, host.rs:2327; the loops at 4549–4660).
- Build one `ID3D12CommandSignature` whose arguments are SRV root VA, UAV root VA, 6 constants, and a dispatch. D3D12 allows root-descriptor and constant changes in a command signature.
- Write the per-pass argument records (about 48 B each, about 44 KB a frame) into an upload ring with a memcpy.
- Record **one** `ExecuteIndirect` for the hash passes and one for the compare passes.
- The per-range `CopyBufferRegion` from staging to card can be replaced the same way by a small "copy N dwords" compute signature, or kept (one call per range).

**Emulator basis.** shadPS4 #5100 and Xenia both reduce upload recording to one batch per submission. shadPS4's fault buffer is processed by one dispatch over a whole bitmap. No emulator I read uses `ExecuteIndirect` for this; that part is [I].

**Risks.**
- Root bindings are undefined after `ExecuteIndirect` for the slots the signature changes, so they must be set again.
- The command signature needs the root signature (`work.root`).
- On NVIDIA, signatures that change root VAs cost a little card time per command. Measure card time per frame.
- Ordering is identical, so the shader writes that are lost are none.

**Picture.** Unchanged: the same hash and compare work on the same pieces.

**Measure first.** Split the 10.6 ms into `card_dirty` gathering, `CopyBufferRegion` calls and the pass loop (the timeline spans already exist: "copies in the card's memory: the list").

### 3. Bitmap validity read without locks; dirty bits set eagerly by the writer (T1, T2) — est. −1 to −3 ms now, more if write-watch asks go to a harvester

**Changes.**
- (a) Replace the per-check `copied` mutex, the journal `RwLock`/`BTreeMap` walk and the `Vec` collection with:
  - a global array of atomic `u32` write-epochs per 64 KiB page, set by the VEH guard handler and by whoever asks the kernel, and
  - a per-shadow array of atomic copy-epochs.

  `nothing_new` becomes a SIMD compare over the words of the range, with no lock and no allocation: Xenia's `TryFindUploadRange`/`IsRangeValid`, shadPS4's `IsRegionModified`, Xenia's lockless `base_outdated_lockless` pre-check. 5,026 of 5,900 refreshes a frame end there.
- (b) Write-watch harvester for private memory. Cemu's double-buffered DCFlush set is the pattern. A helper calls `GetWriteWatch(RESET)` over the hot watched ranges in a loop and ORs the results into the epochs. At submit, the submitting thread needs only "a harvest of these ranges that **started after** the title's submit call". It waits for at most one sweep, once per submission, instead of `ask_ahead` per flush at 30–70 µs per kernel call (watch.rs:448). That is also the fix direction for `VICTORY_ASK_EARLY`.
- (c) Alternatively, guard hot private pages the Xenia way and widen invalidation to 256 KB around a fault where no shader-written page is near. Xenia measured a 4x cut in fault cost.

**Risks.**
- (b) **Correctness.** A harvest that began before the title's last write must not count. It needs a monotonic "sweep started" stamp compared with the submit timestamp.
- (c) **Fault storms and blocked memory.**
  - Faults move onto title threads (BRIEF Q7: one of those could become the limit).
  - Guards cannot be used on in-place-opened memory (error 87, inplace.rs header).
  - Widening must stop at ranges shaders write (`pending`), as Xenia stops at `valid_and_gpu_written`.

### 4. Record the card-memory list on a helper thread (T6) — est. −3 to −8 ms overlapped, alone; small on top of #2

**Change.** This is the El1xr `VICTORY_CARD_RECORD_SEND` direction:
- The prelude list (copies plus hash passes) is recorded on a helper while the submitting thread prepares the rest.
- It is joined before `ExecuteCommandLists`, and goes in the same `ExecuteCommandLists` array, first.
- That matches the order of shadPS4 #5100 (upload CB before the primary in one submit) and RPCS3's secondary-first chaining.

**Risk.**
- `QUEUE_ORDER`/`sent_as` numbering (relay) must be taken in the same order as today.
- The list allocator must not be reset while in flight.

### 5. Let the card copy dirty pages straight from title memory (T7; also Q6) — est. −2 to −5 ms on the submitting thread, plus most of the helpers' memcpy time

**Change.** Use `inplace.rs`'s `OpenExistingHeapFromAddress1` for **private, write-watched** title memory (`private_whole`), but only as a **copy source**:
- Place a source buffer over it.
- For each dirty page run (from write watch), record `CopyBufferRegion(card_side, off, title_src, off, len)` instead of CPU copying into `staging`.
- Shaders keep reading card memory, so there is no PCIe traffic per access.

**Prior art.** This is RPCS3's `dma_block_EXT` path (VKDMA.cpp:253–330, which checks `VirtualQuery` on NVIDIA under Windows), and Kelvaroq's "card reads title memory" (>100 MB → <8 MB copied a frame, BRIEF). naixue2233 measured the card copying from shared memory at 19.4 GB/s, against 4.1 GB/s for CPU writes into write-combined memory.

**Risks** (all from the inplace.rs header).
- Opening locks the pages (256 MiB: 70 ms, plus working set).
- The title can no longer `VirtualProtect`/`VirtualFree` those pages: `title_memory_freeing` must close the heap first. Guards cannot be used there.
- View memory (`SEC_RESERVE` sections) is refused.
- Tile mappings into such heaps remove the device.
- The copy runs when the card executes, not at submit. A title write after the submit may land in the copy. That is legal on the console too (its GPU reads memory asynchronously), and the next ask copies it again. Keep "copied as of asking N" set before recording.

**Picture.** Unchanged.

### 6. Untile textures on the card from raw uploaded pages (T7; Xenia texture_load_*, RPCS3 cs_deswizzle_3d) — est. −1 to −4 ms (textures are the "longer pieces" in each flush)

**Change.** Today a write-watched texture with any page written is copied whole and detiled on the CPU (`texture.rs` `refresh_timed`, lines 1282–1296). Instead:
- Upload only the dirty raw pages into a per-texture raw buffer, by memcpy or by #5's card copy.
- Run a compute untile into the texture.

**Risks.**
- Shader work for each Series X|S swizzle mode in `victory-formats`. Validate against the CPU detiler, byte-exact, on a capture set.
- A texture whose bytes live in more than one view still needs the every-8th-frame hash fallback.

### 7. One sparse mirror of title GPU memory (Xenia SharedMemory; shadPS4 #5047 + #5100) — largest long-term saving; a rewrite

**Change.** A reserved buffer covering the title's GPU-visible VA range, with 64 KiB tiles mapped on demand into normal heaps (never into in-place heaps). One validity bit array. GPU VA = `mirror_base + (va − base)`.

**What it removes.**
- Per-shadow refresh calls, overlap handling (the journal exists because shadows overlap), and windows.
- Most of the per-copy bookkeeping in the card path.
- Uploads become one batch of copies per submission.

**Risks.**
- Very large refactor: descriptors, copy-back and land, relay.
- Reserved-resource size limits on NVIDIA.
- Tile-mapping cost on the queue.
- VRAM: 12 GB card against an 8–10 GB title.

### 8. An asynchronous submission thread (T8) — saves the title's own share of that thread; highest risk

**Change.** Every emulator studied returns from the guest's submit at once and does the rest on a GPU thread. Here, frame time would move from (title's own work + our 43 ms) toward max of the two.

This belongs to BRIEF Q3 (the send thread is the small version). It carries the same audit: every fence, Wait, Present, tile-mapping and fetch path must order behind the thread, and every reserved fence value must be signalled on error.

### Smaller items

- **(9) RPCS3-style deferred, merged re-protection (T5).** Only for lock operations that today happen apart from a copy. Re-protection that comes before a copy (`watch::guard`) must stay before the copy (Xenia's rule). This mostly saves title-thread time. [I]
- **(10) Streaming stores into upload or staging memory.** Use non-temporal stores (Xenia `vastcpy`: AVX NT, `movdir64b`, `rep movs`) for runs at least 16 KB long, where the source is known to be mapped. Keep the kernel read (`copy_mapped`) only as the fallback when unmapped. Helps the 4.1 GB/s write-combined ceiling. The effect on the submitting thread depends on #1. [I]

---

## 8. What to measure before choosing

1. **Split the 13.9 ms** into:
   - `nothing_new` on the submitting thread,
   - `ask_ahead` kernel calls (count × µs; `asks()` tallies 11/12 exist),
   - wake plus spin waiting in `wide_each` (time between the last job ending and the submitting thread resuming),
   - the submitting thread's own share of jobs,
   - texture refreshes (`REFRESH_WAITS[3]`).

   That decides whether #1, #3 or #6 comes first.
2. **Split the 10.6 ms** into `card_dirty` gathering, `CopyBufferRegion` calls, `card_pass` calls and `list.Close`/`ExecuteCommandLists`. That decides #2 against #4.
3. For #5, count the bytes copied a frame from private, write-watched memory. Only that memory qualifies.

Nothing above changes what is drawn. Each design copies the same bytes, in the same order with respect to the card, before the card reads them. Verify with `VICTORY_REFRESH_CHECK=1` and the autotest PNG captures at the baseline profile.

---

## 9. Verification log

- **Read in full or in the relevant part:**
  - Xenia-canary: `shared_memory.{h,cc}`, `d3d12_shared_memory.cc`, `memory.cc` (`EnableAccessCallbacks`/`TriggerCallbacks`), `texture_cache.cc`, `d3d12_texture_cache.cc` (load shaders), `command_processor.cc`, `base/memory.cc`.
  - shadPS4: `buffer_cache.cpp`, `memory_tracker.h`, `region_manager.h`, `region_definitions.h`, `fault_manager.{h,cpp}`, `page_manager.cpp`.
  - RPCS3: `RSXOffload.{h,cpp}`, `Host/MM.{h,cpp}`, `VKGSRender.cpp` (submit path), `VKAsyncScheduler.{h,cpp}`, `VKTexture.cpp`, `VKDMA.cpp`, `texture_cache_utils.h`.
  - Cemu: `LatteBufferCache.cpp`.
  - Dolphin: `TextureCacheBase.cpp`.
- **Fetched PR pages:** shadPS4 #5100, #5047, #3211, #1973, #3809, and the list of merged buffer_cache PRs.
- **Blog:** yuzu BCR markdown.
- **Not reachable from this session:**
  - Blocked hosts: yuzu-mirror.github.io, git.suyu.dev, git.openpunk.com, huggingface.co.
  - Repos no longer on GitHub: yuzu and Ryujinx. Those claims are [M].
- **Local code read:** `shadow.rs` (Shadow, update/nothing_new/copy_stale, wide_each), `watch.rs` (writes, nothing_new, kernel_written, ask_ahead), `host.rs` (flush_all, refresh_ahead, card prelude recording, card_pass, copy_mapped), `texture.rs` (refresh_timed), and the header of `inplace.rs`.
