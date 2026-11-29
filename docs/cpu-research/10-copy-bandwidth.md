# 10 — Card-memory copies and the copy loop: the bandwidth side

Topic: research question 2 from the bandwidth side (the 10.6 ms/frame "card copies" on the submitting thread, and
the copy loop), write-combined (WC) memory, DMA alternatives, readback.

Legend: **[V-code]** verified by reading code (path given); **[V-doc]** verified by reading the source document
(URL given, fetched this session); **[K]** from general knowledge, the source host could not be reached from this
session (developer.nvidia.com, gpuopen.com, learn.microsoft.com, devblogs.microsoft.com, therealmjp.github.io,
intel.com and amd.com fail to resolve here; GitHub and raw.githubusercontent.com work); **[I]** inferred.

---

## 0. Summary

1. **naixue2233's "4.1 GB/s write-combined wall" is mislabelled.** In naixue2233's own tree the staging that `copy_mapped`
   writes into is `shared_buffer`, a `D3D12_HEAP_TYPE_CUSTOM` heap with `WRITE_BACK` pages in `L0`
   (system memory). It is not write-combined **[V-code: naixue2233 `crates/victory-gpu/src/host.rs:11000-11008`]**. The
   README calls it write-combined **[V-doc: naixue2233 README.md "staging — … it is write-combined"]**, but that is
   wrong. Their 4.1 GB/s is the throughput of `copy_mapped` on title buffer copies (`Step::Copy`, 10 to 13 copies
   of 5–6 MB a frame) **[V-doc: naixue2233 RESEARCH-cpu-copies.md §3]**, not of a WC store stream. We cannot take it as
   the speed at which our CPU writes WC memory. I think the flat result on 7 threads comes from kernel or
   page-table work that runs one thread at a time: opening guards (`VirtualProtect`), and faults in title
   destinations (`watch::writing`, `again_after_change`). Bus bandwidth would not explain it **[I]**.
2. **This tree's own measurement shows CPU writes into WC system memory at about 25–30 GB/s.** `host/send.rs`
   (the doc comment of `on_card`) says filling the per-submission send memory took the submitting thread about
   3 ms a frame for 73–93 MB when that memory is an `UPLOAD` heap (WC, L0). With `VICTORY_SEND_BAR=1`, which puts
   it in GPU_UPLOAD (WC, VRAM over the BAR), it took 8–9 ms, about 9–10 GB/s **[V-code: crates/victory-gpu/src/host/send.rs:127-138]**.
   So at the ~66–90 MB/frame these forks report, the pure byte-moving part of "card copies" is **about
   2.5–3.5 ms**. Most of the 10.6 ms is per-range and per-call work, not bandwidth **[I, from the numbers above]**.
3. **GPU upload heaps (ReBAR from D3D12) are not available on the user's PC.** On the RTX 5070, Windows 10 19044
   and SDK 620, GPU upload heaps report **no** **[V-doc: CHANGES.md:679-680 in this repo]**. Microsoft's spec keeps
   the WC+L1 custom heap blocked unless GPU upload heaps are supported **[V-doc: DirectX-Specs D3D12GPUUploadHeaps.md]**,
   which matches naixue2233's 3,385 `E_INVALIDARG`. Every CPU write meant for the card on this PC goes to system memory.
   Even where the BAR is available, CPU writes through it were slower than WC system memory here (8–9 vs 3 ms).
4. **Ranked concrete moves (submitting-thread ms, estimated):**
   - (a) **Measure the split first** (0 ms by itself; this decides everything below). Read the existing
     `bytes of submissions' own sent up per frame (VICTORY_SEND_OWN): X MB in N runs, W words …; T ms taking`
     line (relay is on by default, so it is logged) and the timeline spans `copies in the card's memory: what
     changed / taken / the list`.
   - (b) **Fuse the send copy into the refresh**, so the changed runs go straight from `Shadow::take` into the
     submission's send memory on the helper threads that already run the refreshes. Expected: **−2 to −3 ms** on
     the submitting thread (`send::take`'s memcpy and its re-read of the CPU side), and the same work on helpers.
   - (c) **Copy the send bytes with the copy engine** (DMA from the WRITE_BACK CPU side into a per-submission card
     buffer, on a copy queue, right away; the next refresh of those bytes waits on that fence). Expected: the same
     **−2 to −3 ms** with no CPU byte moves at all. It is more complex and adds a fence rule.
   - (d) **A non-temporal (streaming-store) copy for WC destinations** (`send::take`'s `copy_all`, texture staging
     detile, `place.rs` list upload memory). Expected: **0 to −1 ms**. It only pays if memcpy is not already
     writing full lines; measure with the existing ignored test `safecopy::tests::copy_costs`, extended to an
     `upload_buffer` destination.
   - (e) Keep away from GPU_UPLOAD for anything the submitting thread fills (measured to be 3× slower here, and
     not supported on the user's Windows 10).
   - (f) Longer term: the card copies changed pages **straight out of title memory** (`OpenExistingHeapFromAddress1`
     placed buffers used **only as copy sources**, not as shader-read buffers). That removes both CPU passes
     (title→CPU side and CPU side→send memory). The probe already measures the copy-out speed. There are risks
     around ordering and guards (§5.4).

---

## 1. Where our card copies go: heaps, page properties, threads

| Step | Source → destination | Heap / page property | Thread | Code |
|---|---|---|---|---|
| Refresh of a card copy's CPU side | title memory (WB, `XMemVirtualAlloc` with WC/uncached bits **dropped**: `HOST_PROTECTION = 0x1ff`) → thread-local page buffer → dword diff → `held` | CPU side = `shared_buffer`: `CUSTOM`, `CPU_PAGE_PROPERTY_WRITE_BACK`, `MEMORY_POOL_L0` | submitting thread, or helpers via `wide_each` in the flush (≥4 refreshes) | `shadow.rs` `Shadow::take` (~4270-4310), `host.rs:9784-9790` `shared_buffer`, `victory-hle/src/modules/xmem.rs:61-63,105` |
| "Send own" snapshot of the changed runs | `held` (WB) → send memory | `upload_buffer`: `D3D12_HEAP_TYPE_UPLOAD` = **WRITE_COMBINE, L0** on a discrete adapter (or GPU_UPLOAD with `VICTORY_SEND_BAR=1` where supported) | **submitting thread** (`card_before` → `send::take`). Moves >4 MB in total go to `wide` helpers in 1 MiB jobs and the submitting thread waits for them. Word pairs go to the `victory-under` pool (6 threads) and it waits for those too | `host/send.rs:140-160, 227-286`, `shadow.rs:750-760` (`copy_all`), `shadow.rs:1786` (`WIDE_JOB = 1 MiB`) |
| Card copy of the sends | send memory (sysmem WC) → card side (DEFAULT, VRAM), via `CopyBufferRegion` per run plus one scatter dispatch per copy for runs ≤256 B | — (GPU over PCIe) | recorded on the submitting thread, run on the direct queue (`self.queue`) | `host/send.rs:288-362`, `host.rs:4575-4665` |
| Hash passes after the sends, compare passes after the lists | VRAM | — | recorded on the submitting thread (~446 hash + ~474 compare passes a frame per the brief) | `host.rs:4620-4655, 4733-4775`, `card_pass` `host.rs:2327` |
| Fetch of differing pieces (copy-back) | card side → `shared_buffer` (WB, L0) | WRITE_BACK, so the CPU reads it at cache speed | relay landing thread | `host.rs:4991, 5309` |
| Texture refresh | title memory → thread-local buffer (`copy_mapped`) → **detile into staging** | staging = `upload_buffer` / `pool::staging` = **UPLOAD (WC, L0)** | wherever the texture refresh runs (helpers or submitting thread) | `texture.rs:1288-1292, 1518-1570, 1949`, `pool.rs:386` |
| Title buffer copies at their place (`VICTORY_COPIES_IN_PLACE`, on) | title source → list upload memory | `HostList::upload`: `shared_buffer` (WB) when `card_steps::stage() > 1` (the launcher sets `VICTORY_CARD_STEPS=2`), else `upload_buffer` (WC) | submitting thread at submission | `host.rs:7200-7206`, `host/place.rs` |

Points verified in this tree:
- No hot path reads WC memory from the CPU. Fetches land in `shared_buffer` (WB). The send path reads `held`
  (WB). Detile writes rows in order (`victory-formats/src/texture.rs` `walk`/`copy_runs`: row by row, contiguous
  8/16/32-byte chunks), which is the pattern WC wants **[V-code]**.
- Title memory is never WC on the host: `xmem.rs` masks the console's 0x200/0x400 bits **[V-code]**. This differs
  from what naixue2233's README suggests for the title side. naixue2233 keeps a `title_memory_write_combined` registry
  instead **[V-doc: naixue2233 RESEARCH-cpu-copies.md §2.2]**.
- `shared_buffer` (WB L0, UAV-capable) is used heavily and works on NVIDIA. A WRITE_BACK + L0 custom heap is
  legal on a NUMA (discrete) adapter. It has the same properties `GetCustomHeapProperties` returns for READBACK
  (`WRITE_BACK, L0`) **[V-doc: DirectX-Specs D3D12GPUUploadHeaps.md, the table for UMA = FALSE]**.

## 2. Write-combined memory: what the sources say

### 2.1 D3D12 heap types and page properties [V-doc]
- `D3D12_HEAP_TYPE_UPLOAD`: "CPU access optimized for uploading … best for CPU-write-once, GPU-read-once data …
  The CPU address for such heaps is commonly not efficient for CPU reads." Listed as **not** a good usage:
  "Re-initializing the contents of a resource every frame." Source: MicrosoftDocs sdk-api
  `ne-d3d12-d3d12_heap_type.md` (https://raw.githubusercontent.com/MicrosoftDocs/sdk-api/docs/sdk-api-src/content/d3d12/ne-d3d12-d3d12_heap_type.md).
- `D3D12_HEAP_TYPE_READBACK`: "The CPU cache behavior is write-back, which is conducive for multiple
  sub-cache-line CPU reads." (same file)
- `ID3D12Resource::Map`: "Applications should avoid CPU reads from pointers to resources on UPLOAD heaps, even
  accidently. CPU reads will work, but are prohibitively slow … Don't make the CPU read from resources associated
  with heaps that are D3D12_HEAP_TYPE_UPLOAD or have D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE … the memory … can be
  allocated with PAGE_WRITECOMBINE". It also warns that `*p = 0` can compile to `AND DWORD PTR [EAX],0`, which is a
  read (https://raw.githubusercontent.com/MicrosoftDocs/sdk-api/docs/sdk-api-src/content/d3d12/nf-d3d12-id3d12resource-map.md).
- `D3D12_MEMORY_POOL_L0`: "the physical system memory pool. When the adapter is discrete/NUMA, this pool has
  greater bandwidth for the CPU and less bandwidth for the GPU." (`ne-d3d12-d3d12_memory_pool.md`, same repo)
- `GetCustomHeapProperties` on a discrete adapter: UPLOAD → WRITE_COMBINE/L0, DEFAULT → NOT_AVAILABLE/L1,
  READBACK → WRITE_BACK/L0, GPU_UPLOAD → WRITE_COMBINE/L1. "Currently we don't plan to support WRITE_BACK with L1."
  "We currently have runtime validations that do not allow COMBINE with L1, this validation still exists unless
  current device supports GPU upload heaps."
  (https://raw.githubusercontent.com/microsoft/DirectX-Specs/master/d3d/D3D12GPUUploadHeaps.md)

### 2.2 GPU upload heaps (D3D12 ReBAR)
- Created with `D3D12_HEAP_TYPE_GPU_UPLOAD` (`CPUPageProperty`/`MemoryPoolPreference` UNKNOWN), and only if
  `D3D12_OPTIONS16.GPUUploadHeapSupported`. On discrete GPUs it requires the whole VRAM to be CPU-visible
  (`L1MemoryFullyCpuAccessible`). It falls back to system memory when over budget. Write-watch does not see writes
  to it **[V-doc: DirectX-Specs D3D12GPUUploadHeaps.md]**.
- Shipping state: preview in Agility SDK 1.710.0 (Developer Mode). Retail in Agility SDK 1.613.0, "where the target
  machine is Windows 11 Insider Preview Build 26080 or later", which means Windows 11 24H2 / WDDM 3.2 **[from search
  snippets of https://devblogs.microsoft.com/directx/agility-sdk-1-613-0/ and
  https://devblogs.microsoft.com/directx/preview-agility-sdk-1-710-0/; the page itself could not be fetched]**.
  Windows 10 does not get it. That matches the user's log **[V-doc: CHANGES.md:679]**.
- D3D12MA: "The mapped memory is uncached and write-combined, so it should be only written sequentially … It
  shouldn't be accessed randomly or read, because it is extremely slow for uncached memory." And: "writes from the
  CPU code through a mapped pointer can be slower, because they need to go through PCIe. For maximum performance of
  copy operations from this heap, a graphics or compute queue should be used, not a copy queue."
  **[V-doc: D3D12MemoryAllocator `include/D3D12MemAlloc.h`, section `optimal_allocation_gpu_upload_heap`,
  https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/D3D12MemoryAllocator/master/include/D3D12MemAlloc.h]**
- VMA (`VMA_ALLOCATION_CREATE_HOST_ACCESS_SEQUENTIAL_WRITE_BIT`): "only be written sequentially, e.g. using
  `memcpy()` … never read … Watch out for implicit reads introduced by doing e.g. `pMappedData[i] += x;` Better
  prepare your data in a local variable and `memcpy()` it to the mapped pointer all at once."
  **[V-doc: https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator/master/include/vk_mem_alloc.h:704-711]**
- Other WC/ReBAR guidance I could not fetch: NVIDIA's "Optimizing DX12 resource uploads to the GPU using
  CPU-visible VRAM" (https://developer.nvidia.com/blog/optimizing-dx12-resource-uploads-to-the-gpu-using-cpu-visible-vram),
  GPUOpen's "Effective use of the new D3D12_HEAP_TYPE_GPU_UPLOAD" (https://gpuopen.com/learn/using-d3d12-heap-type-gpu-upload/),
  AMD "Get the most out of Smart Access Memory" (https://gpuopen.com/learn/get-the-most-out-of-smart-access-memory/),
  and MJP's "GPU Memory Pools in D3D12" (https://therealmjp.github.io/posts/gpu-memory-pool/). The search snippet
  for the AMD SAM guide says CPU reads from these regions are slow and that writes should be sequential with good
  locality. The hosts need to be allowed in this session's network settings to quote them directly.

### 2.3 Why WC writes have a ceiling, and why it is per core [K]
- WC memory has no cache. Stores collect in the core's write-combining / fill buffers (Intel: the same 10–12 line
  fill buffers that serve L1 misses; Zen 4 has a comparable count). A buffer goes to the bus as one 64-byte burst
  when the line is full, and as several partial transactions when it is evicted partly filled. Per-core throughput
  is roughly *buffers × 64 B / latency*. For system DRAM that is on the order of 10–30 GB/s per core with
  full-line writes. For VRAM through the BAR, every line is a PCIe posted write of ≤64 B (the root complex rarely
  merges further), which limits it to well below link bandwidth. Partial lines are much slower in both cases
  (Intel SDM Vol. 3 §11.3.1 "Buffering of Write Combining Memory Locations"; Intel Optimization Reference Manual,
  "Write Combining" and "Non-temporal stores"; AMD Software Optimization Guide for Family 19h, "Write-combining").
- Several cores do scale WC writes to DRAM until the memory controller saturates (DDR5-6000 two-channel ≈
  60–70 GB/s of writes). A flat result with more threads points to a shared limit: a single PCIe link, a lock,
  or kernel page-table work. **[I]**
- On a WC page, ordinary stores and `MOVNT*` stores behave the same: the memory type makes every store
  weakly ordered and write-combined. Explicit `_mm256_stream_si256` gains only by guaranteeing aligned, full-line,
  in-order coverage. A tuned memcpy, or `rep movsb` on ERMS parts, can issue overlapping or unaligned head and
  tail stores and smaller microcode chunks to non-WB memory. `sfence` (or a serializing or locked instruction)
  drains the WC buffers before the GPU is told to read. **[K]**
- Reading WC memory: every load is an uncached bus read with no prefetch, often 0.1–1 GB/s. `MOVNTDQA`
  (`_mm_stream_load_si128`) reads a whole line into a streaming-load buffer, so later loads of the same line hit
  it. Intel's SSE4.1 streaming-load paper reports several times the throughput of plain loads on WC memory. On WB
  memory `MOVNTDQA` acts as an ordinary load **[K: Intel, "Increasing Memory Throughput With Intel SSE4 Streaming
  Load"]**. This tree does not need it: nothing in the hot paths reads WC (§1).
- Older public data point: about 3.8 GB/s for regular memory against about 5.7 GB/s for WC memory, on a ~32 MB
  array in 2013. This comes from a search snippet only, and it is old hardware
  (https://www.codedivine.org/2013/11/28/testing-write-bandwidth-to-regular-write-combined-and-uncached-memory/).

### 2.4 DMA numbers
- **Card copies out of a WB L0 "shared buffer": 19.4 GB/s** (64 MB in 3.3 ms, RTX 3080, PCIe 4.0, the
  `VICTORY_INPLACE_PROBE=1` "cost, for comparison" line) **[V-doc: naixue2233 README.md; V-code: this tree's
  `inplace.rs:1070-1094` builds exactly that WB/L0 heap for the comparison]**. Snooped reads of WB system memory
  over PCIe therefore run near the link rate. WB staging does not make the GPU's copy slower in any way that
  matters.
- CUDA pinned host→device (`bandwidthTest`): about 24–26 GB/s on PCIe 4.0 x16 and about 50–55 GB/s on PCIe 5.0 x16;
  pageable memory is much lower **[K]**. The RTX 5070 is a PCIe 5.0 x16 card. A Ryzen 7 7700 gives it 5.0 only on
  B650E/X670E boards; otherwise 4.0 **[K]**. A ~20–25 GB/s DMA rate is a safe planning figure for the user's PC.
- Copy queue vs direct queue: NVIDIA's DX12 guidance is to use the copy queue for PCIe uploads (copy engines run
  beside graphics and saturate PCIe), and graphics/compute for VRAM→VRAM. D3D12MA says the same for a GPU_UPLOAD
  source (above) **[K for NVIDIA's "DX12 Do's and Don'ts"; V-doc for D3D12MA]**.

## 3. What the 10.6 ms is made of (the bandwidth bound)

The stage `submit: copies in the card's memory` (`host.rs:5921-5953`) contains:
1. a possible `settle(.., WHY_MOST)` if the compare result area is half full (`card_results_low`);
2. `picked::declare`, `declared_writes`, and `shadow.writing` for picked ranges;
3. `card_before` (`host.rs:4527`):
   - `card_dirty` walks `CARDED` (some 3,700 copies; `VICTORY_CARD_DIRTY_FLAGS` skips the clean ones);
   - `send::take`: plans the offsets, makes the word pairs on 6 threads, then `copy_all` (memcpy WB → UPLOAD/WC);
   - records one `CopyBufferRegion` per run, plus barriers, scatter dispatches, and hash passes (`card_pass`: 2
     calls a pass, plus 2 root-view calls per copy);
   - `ExecuteCommandLists` of the sync list;
   - records the compare list;
4. `placed_copy` for the placed title copies.

Bound from bandwidth: 66–90 MB/frame (naixue2233, same title and similar paths) at the ≥25 GB/s measured for the WC
system-memory fill in this tree (`send.rs:127-138`) gives **2.6–3.6 ms**. Even at a pessimistic 10 GB/s it is
6.6–9 ms, but then the `VICTORY_SEND_BAR` comparison in that comment would have come out the other way. **[I]**
The remaining ~7 ms is per-item cost: tens of thousands of runs (`send.rs` mentions "80,000 runs of some words a
frame"), `Vec` building per copy and range, about 900 passes plus CopyBufferRegion calls recorded, and the
dirty walk. The existing line `bytes of submissions' own sent up per frame (VICTORY_SEND_OWN): X MB in N runs,
W words in scatters; T ms taking them out of the CPU sides` (`host.rs:3905-3916`) gives X and T directly.
**X/T is the GB/s to compare against 25.** If T is well under 10.6 ms, bandwidth work belongs to the other
research topics (recording and the dirty walk).

## 4. naixue2233's measurement, read closely

- Machine: RTX 3080 10 GB, Windows 10 19045, Agility 1.620.2, 13.8–15.6 fps. "`copies` 15.6 ms / 66 MB,
  submitting thread + `wide_each` 7 ways". "66 MB/frame is exactly 10–13 `Step::Copy` of 5–6 MB". The
  conclusion: "4.06 GB/s is the PCIe BAR write wall" **[V-doc: naixue2233's `RESEARCH-cpu-copies.md` §1, §3]**.
- But: (1) GPU upload heaps were **not** available there either ("needs `GPUUploadHeapSupported`, which this driver
  reports false"; the custom WC+L1 heap was refused 3,385 times), so no CPU write went through the BAR;
  (2) their staging is WRITE_BACK/L0 (`host.rs:11000-11008` in their tree); (3) the 4.1 GB/s is `copy_mapped`
  time ("`copy_mapped` bytes 62–93 MB, time 15–40 ms (≈4.1 GB/s)") **[V-doc: README.md tables; V-code:
  naixue2233 host.rs]**. Their own facts rule out the WC/BAR explanation **[I]**.
- `copy_mapped` with a title destination (a `Step::Copy`) calls `watch::writing(dst, len)`, which opens the
  destination's guards: `VirtualProtect`, a kernel call that serializes on the process address-space lock. The
  copy itself is `rep movsb` (`safecopy::copy`), and a guarded page faults into the vectored handler
  (`watch::on_write`), which opens the block and resumes **[V-code: this tree `host.rs:8624-8690`,
  `safecopy.rs:1-12`]**. Page-table and VAD work like this does not scale with threads; bus bandwidth would.
  Without a profile this is the best explanation for "16.3 ms on 7 threads as on one" **[I]**. In our tree these
  copies run "at their place" on the card (`place.rs`). The CPU still copies the source into list upload memory
  (WB here, because `VICTORY_CARD_STEPS=2`) and into title memory.
- Practical reading: the lesson "copy fewer bytes, more threads do not help" holds for **title-destination copies
  that go through guards**. It does not hold for WB→WC memcpy into send memory, which this tree measured at
  ~25–30 GB/s.

## 5. Recommendations

### 5.1 First: measure the split (no code, or one line)
- Read the existing `VICTORY_SEND_OWN` per-frame line (relay is on by default: `shadow.rs:962-966`,
  `host.rs:2673-2676`). Compute X/T.
- Read the timeline spans `copies in the card's memory: what changed` / `: taken` / `: the list`
  (`host.rs:4547, 4576, 4583`).
- Run the ignored measurement `safecopy::tests::copy_costs` (`safecopy.rs:737-785`). It already compares kernel,
  `rep movsb` and memcpy into a WB "buffer the card reads" against plain memory. Add a third destination,
  `host.upload_buffer(N)` (WC), and an NT-store variant (5.3). That gives the real WC rate on the Ryzen 7 7700
  for 256 B, 4 KiB and 64 KiB pieces.

### 5.2 Fuse the send copy into the refresh (−2 to −3 ms on the submitting thread, est.)
`Shadow::take` already holds each changed run in L1 right after `copy_mapped` and `dword_runs`
(`shadow.rs:~4285-4300`: `held[a..a+len].copy_from_slice(&title[a..a+len])`). `send::take` later re-reads the same
bytes from `held`, which is cold by then, and memcpys them into WC send memory on the submitting thread
(`send.rs:227-286`). Proposal:
- Give each submission a send arena (`send::memory`) at the start of its batch, with an atomic bump offset.
- In `Shadow::take` (on whichever helper runs it), also write each changed run into the arena, sequentially with
  full-line stores. Record `(copy, offset in copy, arena offset, len)` with the run. Runs ≤256 B can go straight
  out as (offset, word) pairs.
- `send::take` keeps only ranges dirtied by other paths (`send_copied`, `merge_under_writes`, first-time whole
  copies) and skips the moves the refresh already made.
- What keeps the picture the same: the bytes in the arena are the bytes of `held` at that instant, the very
  snapshot `send::take` takes today. The rule is unchanged: each submission reads its own bytes, taken while it
  is prepared (the reason for `VICTORY_SEND_OWN`, `send.rs:1-19`).
- Saving on the submitting thread: `send::take`'s memcpy and its read of `held` (≈ 66–90 MB at ~25 GB/s, 2.6–3.6 ms),
  minus nothing, because the WC writes move to the helpers that run the refreshes (Blueyes finds them idle half
  the time). Risk: the arena must exist before refreshes run, and a refresh that runs for a later submission must
  write that submission's arena.

### 5.3 Non-temporal copy for WC destinations (0 to −1 ms, est.; measure first)
For `copy_all` when the destination is send memory, `pool::staging` detile output, and `upload_buffer` fills:

```rust
/// Copies into write-combined memory: plain stores up to dst's 32-byte
/// alignment, then 128 bytes a step of streaming stores, then the tail; one
/// sfence at the end so the bytes are out before the card is told.
#[target_feature(enable = "avx2")]
unsafe fn copy_to_wc(mut dst: *mut u8, mut src: *const u8, mut n: usize) {
    use std::arch::x86_64::*;
    let head = (dst as usize).wrapping_neg() & 31;
    if head != 0 {
        let h = head.min(n);
        std::ptr::copy_nonoverlapping(src, dst, h);
        (dst, src, n) = (dst.add(h), src.add(h), n - h);
    }
    while n >= 128 {
        let a = _mm256_loadu_si256(src.cast());
        let b = _mm256_loadu_si256(src.add(32).cast());
        let c = _mm256_loadu_si256(src.add(64).cast());
        let d = _mm256_loadu_si256(src.add(96).cast());
        _mm256_stream_si256(dst.cast(), a);
        _mm256_stream_si256(dst.add(32).cast(), b);
        _mm256_stream_si256(dst.add(64).cast(), c);
        _mm256_stream_si256(dst.add(96).cast(), d);
        (dst, src, n) = (dst.add(128), src.add(128), n - 128);
    }
    while n >= 32 {
        _mm256_stream_si256(dst.cast(), _mm256_loadu_si256(src.cast()));
        (dst, src, n) = (dst.add(32), src.add(32), n - 32);
    }
    if n != 0 { std::ptr::copy_nonoverlapping(src, dst, n); }
    _mm_sfence();
}
```
- The tree already uses `_mm256_stream_si256` plus `_mm_sfence` in a test (`indirect.rs:1430-1446`).
- Runs in send memory are packed at 16-byte steps (`send.rs:236-240`). Because they follow one another in the
  arena, WC buffers fill across run boundaries. Start each `wide` job's region on a 64-byte boundary so two helpers
  never split a line.
- Expected: if memcpy already streams full lines (likely for large runs), no gain. Some gain for the many runs of
  257 B to a few KiB, where memcpy's head and tail stores overlap. That is an inference; let the `copy_costs`
  extension decide.

### 5.4 DMA instead of CPU stores (−2 to −3 ms est., more work)
- **5.4a Copy-queue snapshot.** At `card_before`, record `CopyBufferRegion(dirty ranges: CPU side (WB L0) →
  per-submission card or sysmem buffer)` on a **copy queue** and signal it right away. The direct-queue submission
  `Wait`s on that fence, then copies or scatters into the card side as now (VRAM→VRAM on the direct queue). Any
  later refresh that would write those bytes of the CPU side waits on the copy fence (usually done within ~1 ms:
  66 MB at ~20 GB/s ≈ 3.3 ms of copy-engine time a frame, in pieces per submission). The submitting thread moves
  no bytes. The ordering rule is new: the refresh must check the fence before it writes `held` (a per-copy "sent
  at fence N" value). It fits the relay's existing per-send numbering (`SentRuns`, `sent_as`, `shadow.rs` around
  line 600).
- **5.4b Title memory as a copy source** (`OpenExistingHeapFromAddress1` + placed buffer). The card copies changed
  pages straight from title memory into the card side. That removes both CPU passes. The probe in `inplace.rs`
  already measures "the card copies it out in X ms" against today's shared buffer (`inplace.rs:1030-1094`).
  Differences from naixue2233's rejected `VICTORY_INPLACE=2`: shaders never read the placed heap (that cost
  341–366 ms/frame of random PCIe reads, **[V-doc: naixue2233 README]**). It is only a sequential DMA source, at the same
  19+ GB/s as a shared buffer.
  The problems:
  - the copy happens when the card runs, not when we prepare. That is console semantics for the title's CPU
    writes, but not for bytes our CPU puts into title memory (placed copies, landings);
  - write watch gives 4 KiB pages, not dwords, so more bytes cross PCIe;
  - `VirtualProtect` fails on opened pages (`inplace.rs:30-34`), so guarded (view) memory cannot be used: private
    `XMemVirtualAlloc` memory only;
  - opening locks every page in memory.

  This is the direction Kelvaroq reports (>100 MB → <8 MB copied a frame) **[V-doc: addendum.txt in this session's
  scratchpad, citing https://github.com/stellarr-studio/kelvaroq]**.

### 5.5 What not to do
- Do not move submitting-thread writes to GPU_UPLOAD/BAR. It is unsupported on Windows 10 19044 (CHANGES.md:679),
  and 3× slower than WC system memory where it was measured (`send.rs:127-138`). `VICTORY_WINDOWS_BAR_MB` /
  `VICTORY_SEND_BAR` stay as GPU-side savings for Windows 11 24H2 PCs only.
- Do not spread WC memcpy over more threads expecting bus gains. More threads help only where the limit is per
  core (memcpy into DRAM). naixue2233's flat result was most likely kernel work (§4).
- Do not read any UPLOAD/GPU_UPLOAD mapping from the CPU, including read-modify-write (`|=`, `+=`, `AND` from
  `*p = 0` at small code size). Keep fetch destinations WB (`shared_buffer`/READBACK), as they are now. If WC
  memory ever has to be read, read it with `_mm_stream_load_si128` in whole 64-byte lines.

## 6. Readback (the 12.6 ms copy-back, bandwidth view)
- Fetches from the card side go into `shared_buffer` (WB L0) (`host.rs:4991, 5309`). That is the right page
  property: READBACK is the same WRITE_BACK/L0 **[V-doc: DirectX-Specs table]**, and CPU reads of it run at cache
  speed. `Map` invalidates the CPU cache where needed (Map docs). So there is no WC-read problem in our
  copy-back. Its cost is the compare and merge into title memory (guards, `safecopy::merge`), and a bandwidth
  change would not move it **[I]**.
- `VICTORY_SKIP_WC_BACK` / `VICTORY_WC_NO_BACK` in other forks are about *title-declared* WC memory (shader output
  the title's CPU never reads), not host page types (naixue2233 RESEARCH-cpu-copies.md §2.2). Our equivalent lever is
  `LAND_NOT_KB` (research topic 5), not a heap change.

## 7. Sources
- DirectX-Specs, D3D12 GPU Upload Heaps: https://raw.githubusercontent.com/microsoft/DirectX-Specs/master/d3d/D3D12GPUUploadHeaps.md
- D3D12_HEAP_TYPE: https://raw.githubusercontent.com/MicrosoftDocs/sdk-api/docs/sdk-api-src/content/d3d12/ne-d3d12-d3d12_heap_type.md
- ID3D12Resource::Map: https://raw.githubusercontent.com/MicrosoftDocs/sdk-api/docs/sdk-api-src/content/d3d12/nf-d3d12-id3d12resource-map.md
- D3D12_MEMORY_POOL: https://raw.githubusercontent.com/MicrosoftDocs/sdk-api/docs/sdk-api-src/content/d3d12/ne-d3d12-d3d12_memory_pool.md
- OpenExistingHeapFromAddress: https://raw.githubusercontent.com/MicrosoftDocs/sdk-api/docs/sdk-api-src/content/d3d12/nf-d3d12-id3d12device3-openexistingheapfromaddress.md
- D3D12MA GPU upload heap section: https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/D3D12MemoryAllocator/master/include/D3D12MemAlloc.h
- VMA sequential-write flag: https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator/master/include/vk_mem_alloc.h
- naixue2233: naixue2233's `README.md`, …/RESEARCH-cpu-copies.md, …/crates/victory-gpu/src/host.rs
- Agility SDK 1.613.0 / 1.710.0 blog posts (search snippets only): https://devblogs.microsoft.com/directx/agility-sdk-1-613-0/, https://devblogs.microsoft.com/directx/preview-agility-sdk-1-710-0/
- Not reachable here (named for the caller): NVIDIA CPU-visible VRAM blog, GPUOpen GPU_UPLOAD and SAM articles, MJP GPU memory pools, Intel SDM / Optimization Manual, AMD Family 19h optimization guide, codedivine 2013 WC test.
- This tree: `crates/victory-gpu/src/host.rs` (8624 `copy_mapped`, 8967 `upload_buffer`, 9784 `shared_buffer`, 9868 `mapped_card_buffer`, 4527 `card_before`, 3905 send stats line, 5921 stage), `host/send.rs`, `shadow.rs` (171 `cards`, 384 `card_for`, 750 `copy_all`, 1786 `WIDE_JOB`, ~4270 `Shadow::take`), `safecopy.rs`, `upload.rs` (list upload arenas: plain WB process memory with MEM_WRITE_WATCH), `heap.rs` (the process allocator, not D3D12 heaps), `inplace.rs`, `texture.rs`, `pool.rs`, `CHANGES.md:679`, `victory-hle/src/modules/xmem.rs:61-63`.
