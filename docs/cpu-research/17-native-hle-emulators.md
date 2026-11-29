# 17 — Native/HLE emulators closest to our design: how they tell that guest memory changed, and how they submit

Scope: projects where guest code runs natively (or nearly) and GPU work is translated to a host API while
GPU resources live in guest CPU memory the guest writes directly. Xenia tracking, shadPS4, yuzu/Ryujinx,
RPCS3, Cemu and Dolphin are covered by other agents and left out here. Studied: **Cxbx-Reloaded**,
**xemu**, **fpPS4** (the `kern` branch, the live code), **Kyty**, **Obliteration**/**psOff**/**GPCS4**
(briefly), and the command-processor and submission changes in **xenia-canary** and **Xenia Edge**
(has207/xenia-edge).

Our numbers (BRIEF.md, RTX 5070 / Ryzen 7 7700 / Win10 19044, Series S 1080p, warm cache): the submitting
thread is busy ~43 ms of a ~49 ms frame. Of that, refreshes take 13.9 ms (~5,900 a frame in 64 flushes,
5,026 already known to copy nothing, ~900 that do work), card-memory copies take 10.6 ms and sending takes ~2 ms.

Legend: **[read]** means I read the source or commit page myself. **[inferred]** means a mapping or estimate
of mine that has not been measured.

---

## 1. What each project does

### 1.1 Cxbx-Reloaded (original Xbox, HLE, D3D9 on Windows)

**Textures and surfaces: a content hash on a timer that backs off.** [read]
`HostResourceRequiresUpdate` in
[src/core/hle/D3D8/Direct3D9/Direct3D9.cpp#L1104](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/master/src/core/hle/D3D8/Direct3D9/Direct3D9.cpp#L1104)
hashes the whole Xbox data (XXH3, `#define ComputeHash XXH3_64bits` in `src/common/util/hasher.h`) only once
a per-resource deadline has passed. The deadline grows while the data stays the same:

```cpp
if (now > it->second.nextHashTime || it->second.forceRehash) {
    uint64_t oldHash = it->second.hash;
    it->second.hash = ComputeHash(it->second.pXboxData, it->second.szXboxDataSize);
    if (it->second.hash != oldHash) { it->second.hashLifeTime = 1ms; ... modified = true; }
    else if (it->second.lastUpdate + 1000ms < now) {
        if (it->second.hashLifeTime < 1000ms) it->second.hashLifeTime += 10ms; }
    it->second.forceRehash = false; }
it->second.nextHashTime = now + it->second.hashLifeTime;
```

- **API-level write signals.** `ForceResourceRehash` (L1039) is called from the Lock2D/Lock3D surface patches
  (L7249, L7308, L7340, L7395). When the guest announces a CPU write, the resource is rehashed at its next use
  regardless of the timer.
- **Render targets are never hashed.** "Render targets are written by the GPU, not the CPU... never re-hash or
  re-create it" (L2378–2384, added in backport [1c7ae14](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/commit/1c7ae14)).
- **Cost and correctness trade.** A CPU write that comes without a Lock can show stale data for up to about
  1 s once a resource has been stable. Cxbx accepts that for speed. We cannot.

**Vertex streams: a full hash at every draw, keyed by content.** [read]
[XbVertexBuffer.cpp#L375-L392](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/master/src/core/hle/D3D8/XbVertexBuffer.cpp#L375)
hashes only the region the draw touches (from base vertex and LowIndex), then looks up a converted stream by
`(dataHash, streamInfoHash)`:

```cpp
// To avoid hashing and converting unused vertices, identify the "interesting" region
...
const uint64_t vertexDataHash = ComputeHash(pXboxVertexData, xboxVertexDataSize);
```

**Index buffers: a cheap signature before the full hash** (Apr 2026, [3942749](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/commit/3942749)). [read]
`CxbxComputeIndexBufferFastSignature` (L2515) xors the count with three sampled indices (first, middle,
last). Only candidates whose signature matches pay for `ComputeHash`. The cache is an LRU with up to 8
variants per guest address.

**Binding fast path that skips the check altogether.** [read]
In `CxbxUpdateHostTextures` (L7961), from backport 1c7ae14, the code comment says it skips about
"~6000+ redundant D3D9 calls per frame" when a stage's texture pointer and Data are unchanged:

```cpp
if (pXboxBaseTexture == s_lastXboxTexture[stage] && xboxData == s_lastXboxTextureData[stage]) { continue; }
```

This also skips the rehash, so a CPU rewrite of a texture that stays bound is not seen.

**Other 2026 Cxbx performance backports.** [read]
- [271509d](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/commit/271509d) fixes a VC3 30 fps regression. It
  replaced a per-call `VirtualQuery` (committed-memory check in SetViewport/SetRenderTarget) with an SEH-guarded
  read. It also made a blocking render-target clear sequence asynchronous (`ColorFill`). No fps figure is given.
- 1c7ae14 adds dirty flags for fixed-function state ("~0.3 ms/frame on WMMT2"), a vertex-buffer pool in
  power-of-two buckets, and fixes a stride self-compare bug in the vertex cache check.
- Older context: [PR #1791](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/pull/1791) put the palette hash in
  the texture key instead of freeing textures on palette change.

**Push buffers.** [read] `XbPushBuffer.cpp` contains no content tracking: push buffers are parsed and executed,
not cached.

### 1.2 xemu (original Xbox, QEMU, nv2a to OpenGL/Vulkan)

**A separate dirty bitmap for each consumer.** [read]
[hw/xbox/nv2a/nv2a.c#L238-L240](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/nv2a.c#L238)
enables two logging clients on VRAM, `DIRTY_MEMORY_NV2A` (vertex data, surfaces) and `DIRTY_MEMORY_NV2A_TEX`
(textures), beside QEMU's own VGA, CODE and MIGRATION bitmaps. A guest write sets the bit in every client's
bitmap
([system/physmem.c `physical_memory_set_dirty_range`](https://github.com/xemu-project/xemu/blob/master/system/physmem.c#L1155)),
and each consumer test-and-clears only its own. The texture cache and the vertex cache therefore never consume
each other's information.

**The check is a few atomic bit operations in user space.** [read]
`physical_memory_test_and_clear_dirty` (physmem.c L1215) walks
`bitmap_test_and_clear_atomic(blocks->blocks[idx], offset, num)` over 4 KiB-page bits. Only if something was
dirty does it re-arm write trapping (`tlb_reset_dirty_range_all`). The cost of marking is paid on the guest CPU
thread, once per clean-to-dirty transition per page (TCG's not-dirty slow path).

[inferred] xemu's `memory_region_test_and_clear_dirty`
([system/memory.c#L2359](https://github.com/xemu-project/xemu/blob/master/system/memory.c#L2359)) first calls
`memory_region_sync_dirty_bitmap`. Under a hardware accelerator that would be a kernel dirty-log fetch, the same
cost class as our `GetWriteWatch`. Under TCG it does no kernel work.

**Textures: page dirty, then a content hash, then upload only if the hash changed.** [read]
In [pgraph/vk/texture.c `create_texture`, L1075-L1210](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/pgraph/vk/texture.c#L1075),
a dirty texture marks every other cached texture that overlaps the range "possibly dirty", because the
test-and-clear consumed the bits for all of them:

```c
if (check_texture_dirty(d, texture_vram_offset, length)) {
    possibly_dirty = true;
    pgraph_vk_mark_textures_possibly_dirty(d, texture_vram_offset, length);  // all overlapping
}
...
if (!surface_to_texture && (snode->draw_time || possibly_dirty)) {
    content_hash = fast_hash(texture_data, texture_length);   // XXH3_64bits
...
if (snode->draw_time || (possibly_dirty && content_hash != snode->hash)) upload_texture_image(...);
```

The Vulkan backend skips all texture work when no texture register was written since the last draw
(`check_textures_dirty`, L1395; `// FIXME: Check for modifications on bind fastpath (CPU hook)`, L1424). The GL
backend still does the cheap bitmap check on that path (gl/texture.c L266-L279).

**Vertex data: one big mirror of guest RAM, with checks merged per draw.** [read]
- In [pgraph/vk/draw.c `sync_vertex_ram_buffer`, L1560-L1640](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/pgraph/vk/draw.c#L1560),
  a draw's vertex ranges are sorted and merged ("Merge overlapping/adjacent requests to minimize number of
  tests", at most 16). Each merged range is then tested once.
- A dirty range is memcpy'd into a persistently mapped Vulkan buffer that mirrors all of RAM
  (`pgraph_vk_update_vertex_ram_buffer`,
  [vk/vertex.c#L45](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/pgraph/vk/vertex.c#L45)).
- An `uploaded_bitmap` records which pages the command buffer being built already used. If such a page is
  dirtied again, the code calls `pgraph_vk_finish(pg, VK_FINISH_REASON_VERTEX_BUFFER_DIRTY)` before overwriting.
  This plays the role of our flight rules, but with a hard flush.

### 1.3 fpPS4 (PS4, native x86-64 on Windows, Vulkan) — `kern` branch

The README says the core is being rewritten in `kern`. That branch has a BSD-style VM with a tracking map.

**Push model: a write fault notifies every overlapping GPU object at fault time.** [read]
- [sys/vm/vm_tracking_map.pas](https://github.com/red-prig/fpPS4/blob/kern/sys/vm/vm_tracking_map.pas) keeps
  track objects (`H_GPU_IMAGE`, `H_GPU_BUF`, `H_JIT_CHUNK`) in a range tree. Each object has
  `on_trigger(handle, mode)` callbacks; the modes are `M_CPU_WRITE`, `M_DMEM_WRITE`, `M_GPU_PLANNED` and
  `M_GPU_APPLY`.
- The vectored handler ([sys/md/md_exception.pas#L415-L430](https://github.com/red-prig/fpPS4/blob/kern/sys/md/md_exception.pas#L415))
  calls the trigger on a tracked write fault:

```pascal
VM_PROT_WRITE:
  if ((ppmap_get_prot(get_pageflt_addr(p),data.instr.mema_size) and VM_PROT_WRITE)<>0) then begin
    vm_map_track_trigger(p_proc.p_vmspace, get_pageflt_addr(p),
                         get_pageflt_addr(p)+data.instr.mema_size, nil, M_CPU_WRITE);
    Exit(EXCEPTION_CONTINUE_EXECUTION);
```

- `vm_track_map_trigger2` walks every entry overlapping the range and calls each instance's object.
- For images, the trigger is one atomic increment
  ([vulkan/vImageManager.pas#L230-L262](https://github.com/red-prig/fpPS4/blob/kern/vulkan/vImageManager.pas#L230)):

```pascal
M_CPU_WRITE, M_DMEM_WRITE: System.InterlockedIncrement(image.change_rate.trigger);
M_GPU_PLANNED:             System.InterlockedIncrement(image.change_rate.planned);
M_GPU_APPLY: { move planned -> trigger }
```

**At use, the question costs three atomic loads.** [read]
`pm4_load_from` in [vulkan/vImageTiling.pas#L1169-L1203](https://github.com/red-prig/fpPS4/blob/kern/vulkan/vImageTiling.pas#L1169)
does `change_rate:=image.get_change_rate; if not change_rate.need_read then Exit;`, where `need_read` is
`(state=0) or (trigger<>0) or (planned<>0)`. Only when something changed does it:
1. re-arm the guard (`image.restore_vm_track`) **before** reading;
2. record the load;
3. subtract the counts it saw (`apply_change_rate`), so a write that lands during the read stays counted.

**GPU writes are announced twice.** [read] `AddPlannedTrigger` sends `M_GPU_PLANNED` when a command buffer that
writes a range is recorded. `ReleaseAllPlannedTriggers` sends `M_GPU_APPLY` when it completes. An `exclude`
pointer keeps the writer from invalidating itself
([vulkan/vCmdBuffer.pas#L760-L805](https://github.com/red-prig/fpPS4/blob/kern/vulkan/vCmdBuffer.pas#L760)).

**No CPU copy at all.** [read]
- Guest memory is imported as Vulkan memory (`VK_EXT_external_memory_host`, `vkAllocHostMemory`,
  [vulkan/vMemory.pas#L2240](https://github.com/red-prig/fpPS4/blob/kern/vulkan/vMemory.pas#L2240)).
- Texture loads are `CmdCopyBufferToImage` from a host buffer over the guest address (`FetchHostBuffer`,
  vImageTiling.pas L801 and L899). Detiling is a GPU-side copy or shader.

**Threading: two stages.** [read] The guest submit path (`chip/ps4_videodrv.pas`) pushes PM4 into a queue. A PFP
stage parses it into stream nodes. A separate `[GFX_ME]` kernel thread
([chip/pm4_me.pas#L313, L3919](https://github.com/red-prig/fpPS4/blob/kern/chip/pm4_me.pas#L3919)) pops streams
and does all Vulkan recording, image loads and submission.

### 1.4 Kyty (PS4/PS5 HLE, Vulkan)

**Memory watcher off; one hash per object per submission.** [read]
In [source/emulator/src/Graphics/Objects/GpuMemory.cpp `GpuMemory::Update`](https://github.com/InoriRus/Kyty/blob/master/source/emulator/src/Graphics/Objects/GpuMemory.cpp),
`bool mem_watch = false;`, and `GpuMemoryWatcherEnabled()` returns false:

```cpp
if ((mem_watch && o.cpu_update_time > o.gpu_update_time) || (!mem_watch && submit_id > o.submit_id)) {
    ... hash[vi] = calc_hash(vaddr[vi], size[vi]);   // XXH64
    if (o.hash[vi] != hash[vi]) need_update = true; ...
    o.submit_id = submit_id; }
```

The useful part for us is the **per-submission memo**: an object used by many draws of one submission is checked
once, and later uses in the same submission cost one integer compare. Shader-written objects get
`cpu_update_time` and hash fixups in `WriteBack` (L1734-L1775) so they are not re-uploaded.

### 1.5 Others checked

- **Obliteration** (obhq/obliteration): a PS4 kernel in Rust under a custom VMM (WHPX/KVM/HVF). It has no GPU
  path yet. [read]
- **psOff_public**: archived in Oct 2024; the graphics work went closed-source as psOff_premium. [read]
- **GPCS4**: an early DXVK-based work in progress. I found no memory tracking worth studying.

### 1.6 Xenia forks: submission and command-processor work (tracking itself is covered elsewhere)

- **Xenia Edge [f61c888](https://github.com/has207/xenia-edge/commit/f61c888)** (2026-11-28), "[Vulkan] Record
  uploads of unused pages ahead of the submission". [read]
  - A per-page bitmask `submission_used_pages_` (shared_memory.cc/.h) marks pages the submission has requested
    or written.
  - Uploads to pages not yet used go into an `early_upload_command_buffer_`. It runs before the deferred command
    buffer and shares one pair of barriers (start usage to transfer-dst and back).
  - The rule: if a request includes any page already used in the submission, all of its uploads stay in order
    in the normal list.
  - Motive: each in-order upload broke the render pass. No numbers are given.
- **Xenia Edge [886a95a](https://github.com/has207/xenia-edge/commit/886a95a)** and
  [d2cdc93](https://github.com/has207/xenia-edge/commit/d2cdc93): consecutive register writes are applied as one
  range, with one constant-buffer invalidation and one texture-cache notify per run instead of per register.
  This is command-processor CPU work; no numbers are given. [read]
- **Xenia Edge [0eca97a](https://github.com/has207/xenia-edge/commit/0eca97a)**: the Windows fault path no longer
  calls `QueryProtect` under the global lock before the watch callback; the callback's own page state resolves
  races (+11/−42). [read] This affects guest threads, not the submitting thread. We already did the equivalent
  in d4de863 and 97a97be.
- **xenia-canary [0bfc8fa](https://github.com/xenia-canary/xenia-canary/commit/0bfc8fa)** (2026-10-27), "[D3D12]
  Only write back memexport bytes the draw changed". [read]
  - Before the draw, the export ranges are copied into the first half of a 2× readback buffer; after it, into
    the second half.
  - On the CPU, after `AwaitAllQueueOperationsCompletion()`, only bytes that differ are written into guest
    memory. The reason given: a whole-range copy "would overwrite anything the CPU wrote there while the draw
    was in flight".
  - This is the same idea as our snapshot and compare-on-card copy-back, but with a CPU compare and a full wait.
- **xenia-canary [e2c3368](https://github.com/xenia-canary/xenia-canary/commit/e2c3368)**, double-buffered
  `readback_resolve`. [read]
  - The default `fast` mode reads the previous frame's resolve buffer: "1 frame delay, no GPU stall".
  - Up to 64 buffers are kept, with eviction after 60 frames.
- **xenia-canary [5845f34](https://github.com/xenia-canary/xenia-canary/commit/5845f34)**: asynchronous pipeline
  compilation for D3D12/Vulkan. [f9431eb](https://github.com/xenia-canary/xenia-canary/commit/f9431eb) waits for
  pipelines on draws that may not be redone. These affect first-run stalls only.
- I found no recent canary commit that moves submission to a second thread or reports a command-processor fps
  gain. Canary's D3D12 command processor history since Dec 2025 is about fences
  ([fe1fd36](https://github.com/xenia-canary/xenia-canary/commit/fe1fd36), simpler fence management),
  readback, EDRAM and pipelines. [read]

---

## 2. How this maps onto our submitting thread

The relevant code (VIctory-NVIDIA-Aspect at 4d19562):
- `host.rs` `Batch::add`, `flush`, `flush_all` (~L8229 and ~L8480-8620).
- `shadow.rs` `Shadow::nothing_new` (~L3938), `update`/`update_free` (~L3894).
- `watch.rs` `nothing_new` (~L913), `ask_ahead`/`ask_rest` (~L460/L694), `early`/`ask_early` (~L550-L690).
- `texture.rs` `refresh_timed` (~L1273).

Observed [read]:
- `flush_all` filters known-unchanged copies with `shadow.nothing_new` **on the submitting thread only when
  there are ≤ 256 refreshes** (`FEW`).
- Above that, the filter runs inside `wide_each` on helpers, and the submitting thread waits for all of them.
  That is why "4,914 spread over helper threads" includes most of the 5,026 that copy nothing.
- Each `nothing_new` takes three mutexes (`pending` when flights pend, `copied`, `ranged`) and a journal
  `RwLock`. It loops over pages and does a `BTreeMap::range` over `j.written`, so it is O(pages of the range).
- A flush happens before every `Copy`, `Placed` and `Run` step (`batch.fill()`), which gives 64 flushes a frame.
  Each flush pays the `ask_ahead` gather and sort and one `wide_each` round trip.

### Ranked ideas (estimates are [inferred] until measured; "ms" means submitting-thread ms a frame)

| # | Technique (source) | Our change | Est. ms saved | Keeps picture? | Risks |
|---|---|---|---|---|---|
| 1 | **Push-model change counters** (fpPS4 `on_trigger` + `need_read`; xemu "possibly_dirty" propagation to overlapping objects; Kyty per-submit memo) | Give each `Shadow` an atomic write generation. Bump it (a) from the guard fault path for blocks it covers (a block→shadows index, as fpPS4's tracking map), (b) when any asking notes a page of its range into the journal (`Journal::note`), (c) from `watch::writing`/`wrote` for our own writes. A refresh whose generation equals the one at its last copy is dropped in `Batch::add` before it joins a flush, on the submitting thread, with no locks and no helper round trip. Keep `nothing_new` as the fallback when the generation moved. | **1.5–4**: removes ~5,000 jobs a frame from `wide_each` and the wait on them. Measure first with a timer around the helpers' `nothing_new` calls and a count of how many share a generation. | Yes, if every path that changes title memory bumps the generation. | A missed notifier gives stale data. The fault path gets a little dearer (title threads, beside us). Write-watched pages only become known when someone asks, so (b) needs an asking before the check. This idea pairs with #3 or with the submission's one asking (`ask_once`). |
| 2 | **Hoist untouched-page refreshes to the front** (Xenia Edge f61c888) | Track the 64 KiB pages each submission has touched so far (refreshed, written by `Run`/`Placed`/`Copy`, given to shaders). A refresh whose pages are untouched goes to one "early" flush done once, at the first refresh. Refreshes that hit touched pages keep today's in-order flush. | **1–4**: 64 flushes collapse toward a few. Each saved flush is one `ask_ahead` gather and sort, one `wide_each` handoff with its spin (Blueyes), and one `ask_ahead_done`. The real gain is 63 × (fixed cost per flush), which is unmeasured; time `flush()` for empty and near-empty flushes. | Yes. Edge's rule keeps order exactly where it matters. | A refresh moved ahead of a `Run` step that writes title memory would copy pre-write bytes. Every Step kind that writes title memory must mark its pages touched; `Run`'s pages are unknown, so a `Run` must close the early window (as `ask_once_end` already does). |
| 3 | **A background asker over all hot watched ranges, feeding #1** (xemu's design: marking happens on the writer side, the check is a bit) | Repair and widen `VICTORY_ASK_EARLY` so a helper thread asks the write watch for the submission's previous-frame ranges while the title records, and bumps generations (#1). The submission's own asking then finds only pages written in the last few ms. | **0.5–3** of the asking inside refreshes. The doc puts the asking at ~1.4 µs per page found and ~7,000 pages written a frame, so that ceiling is ~9.8 ms over all threads; the submitting-thread share is unknown. | Yes: the submission still asks for itself. | Hypothesis, not verified, for why it asked 0 pieces: `ask_early` skips pieces where `published()` holds (light mode, on by default), and filters on `>= 16` hits per 2 MiB piece. If the hot memory is guarded or published view memory, nothing remains to ask. Log those two filter counts. |
| 4 | **Merge overlapping refresh checks across copies** (xemu merges a draw's ranges before testing; separate consumers keep separate bitmaps) | `Batch::add` merges by `Arc` pointer only. Nested buffers and textures inside buffers that overlap the same pages each run their own `nothing_new` or `update`. Merge by page range for the check, then fan the verdict out to each copy, as xemu marks every overlapping texture possibly dirty. | **0.3–1.5** | Yes | Little, if the journal stays the single source of truth. |
| 5 | **Hash before detiling on the write-watched texture path** (xemu: dirty → XXH3 → upload only on a changed hash; Cxbx likewise) | `texture.rs` `refresh_timed`: when the write watch says written, the code copies and detiles without a content check. Add XXH3 over the already-read tiled bytes and skip the detile and the write-combined staging write if the hash equals `last.hash`. | **0–2**: depends on how often the title rewrites identical bytes or writes a neighbour in the same page. XXH3 runs at over 10 GB/s per core, against naixue2233's ~4.1 GB/s ceiling for write-combined writes. | Yes | It only pays when unchanged rewrites are common. Count first how often the detiled result equals the old one. |
| 6 | **Two-stage submission** (fpPS4 `[GFX_ME]` thread behind the PFP parser; xemu runs PGRAPH on its own thread) | Supports El1xr's send thread (VICTORY_SEND_THREAD) and recording card copies on it (VICTORY_CARD_RECORD_SEND). fpPS4 does all host-API recording and submission off the guest-facing thread. | **~2 (send) + part of the 10.6 (card copies)** | Yes | Ordering: every queue user must go through the stage (see BRIEF: Present, tile mappings, fetches, defrag reads), and fences must be signalled on error. |
| 7 | **The card reads title memory itself** (fpPS4 `VK_EXT_external_memory_host` + buffer→image copies) | Already present as `inplace.rs` (`VICTORY_INPLACE`, `OpenExistingHeapFromAddress[1]`); `flush_all` already drops in-place copies first. | Large for the memory it covers: both refresh copies and card copies vanish there. | Yes | inplace.rs records that while a heap is open, `VirtualProtect` fails (error 87), so our guards cannot work there. fpPS4 can guard imported memory on Vulkan; D3D12 forbids it, so only write-watched private memory qualifies. A tile mapping into such a heap removes the device. |
| 8 | **Snapshot before and after, write back only changed bytes** (canary 0bfc8fa) | We already compare on the card. Canary's CPU compare with a full wait is the slower variant. | 0 | — | — |
| 9 | **Read results one frame late** (canary e2c3368 `readback_resolve=fast`) | Would let copy-back avoid waiting. | Possibly large for the 12.6 ms of copy-back. | **No in general**: the title would see last frame's bytes. Out of scope under "keeps the picture"; usable only where a fork shows the title tolerates it. | Visual and logic errors. |
| 10 | **A timed rehash that backs off, or skipping checks while bindings are unchanged** (Cxbx `hashLifeTime`, Cxbx/xemu-vk binding fast paths) | Do not adopt for title-visible data: up to 1 s stale, and changes are missed while a texture stays bound. Our `texture.rs` "turn" hashing every eighth frame for guarded textures is the safe form of this already. | — | No | — |

### Why the remaining ~900 working refreshes might cost so much [inferred]

None of the studied projects copies thousands of small ranges a frame on one thread. xemu merges to at most 16
checks a draw into one mirror. fpPS4 and Kyty upload a whole object only when its counter or hash changed, and do
it with GPU copies from imported memory.

Our per-refresh fixed costs come from `update_free`:
- `watch::writes(from, to, true)`: a journal lookup or a kernel asking;
- `copy_stale`;
- the `refresh_check` toggle test;
- three or more mutexes;
- a `wide_each` slot.

These likely dominate for small refreshes. Two measurements would settle it:
1. a histogram of refresh sizes against µs;
2. the share of `flush()` time spent waiting in `wide_each` against working.

---

## 3. Suggested measurement order (cheap first)
1. Time `Shadow::nothing_new` on helpers and on the submitting thread. Count refreshes whose copied range saw no
   journal entry since its last copy. This sizes #1.
2. Time `flush()` alone and count flushes holding ≤ 4 refreshes. This sizes #2.
3. Log `ask_early`'s filter counts (pieces dropped by `published` and by `< 16`). This answers BRIEF Q4 and
   sizes #3.
4. Count texture refreshes whose new tiled-bytes hash equals the old one. This sizes #5.

Run each as a same-run A/B with `VICTORY_AB` (23 s phases), comparing against draws per frame, as AGENTS.md
requires.

## Sources
- Cxbx-Reloaded:
  - [Direct3D9.cpp](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/master/src/core/hle/D3D8/Direct3D9/Direct3D9.cpp)
  - [XbVertexBuffer.cpp](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/master/src/core/hle/D3D8/XbVertexBuffer.cpp)
  - [hasher.h](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/master/src/common/util/hasher.h)
  - commits [1c7ae14](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/commit/1c7ae14),
    [271509d](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/commit/271509d),
    [3942749](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/commit/3942749)
  - [PR #1791](https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/pull/1791)
- xemu:
  - [nv2a.c](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/nv2a.c)
  - [pgraph/vk/texture.c](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/pgraph/vk/texture.c)
  - [pgraph/gl/texture.c](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/pgraph/gl/texture.c)
  - [pgraph/vk/draw.c](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/pgraph/vk/draw.c)
  - [pgraph/vk/vertex.c](https://github.com/xemu-project/xemu/blob/master/hw/xbox/nv2a/pgraph/vk/vertex.c)
  - [system/physmem.c](https://github.com/xemu-project/xemu/blob/master/system/physmem.c)
  - [system/memory.c](https://github.com/xemu-project/xemu/blob/master/system/memory.c)
  - [util/fast-hash.c](https://github.com/xemu-project/xemu/blob/master/util/fast-hash.c)
- fpPS4 (kern branch):
  - [vm_tracking_map.pas](https://github.com/red-prig/fpPS4/blob/kern/sys/vm/vm_tracking_map.pas)
  - [md_exception.pas](https://github.com/red-prig/fpPS4/blob/kern/sys/md/md_exception.pas)
  - [vImageManager.pas](https://github.com/red-prig/fpPS4/blob/kern/vulkan/vImageManager.pas)
  - [vImageTiling.pas](https://github.com/red-prig/fpPS4/blob/kern/vulkan/vImageTiling.pas)
  - [vCmdBuffer.pas](https://github.com/red-prig/fpPS4/blob/kern/vulkan/vCmdBuffer.pas)
  - [vMemory.pas](https://github.com/red-prig/fpPS4/blob/kern/vulkan/vMemory.pas)
  - [pm4_me.pas](https://github.com/red-prig/fpPS4/blob/kern/chip/pm4_me.pas)
- Kyty: [GpuMemory.cpp](https://github.com/InoriRus/Kyty/blob/master/source/emulator/src/Graphics/Objects/GpuMemory.cpp)
- Xenia Edge: [f61c888](https://github.com/has207/xenia-edge/commit/f61c888),
  [886a95a](https://github.com/has207/xenia-edge/commit/886a95a),
  [0eca97a](https://github.com/has207/xenia-edge/commit/0eca97a),
  [commit list](https://github.com/has207/xenia-edge/commits/edge)
- xenia-canary: [0bfc8fa](https://github.com/xenia-canary/xenia-canary/commit/0bfc8fa),
  [e2c3368](https://github.com/xenia-canary/xenia-canary/commit/e2c3368),
  [d3d12_command_processor.cc history](https://github.com/xenia-canary/xenia-canary/commits/canary_experimental/src/xenia/gpu/d3d12/d3d12_command_processor.cc)
- Obliteration: https://github.com/obhq/obliteration · psOff_public: https://github.com/SysRay/psOff_public
