# 18: PCSX2, Dolphin, Citra/Azahar, PPSSPP, Vita3K: GPU work off the main thread, and cheap texture/buffer invalidation

Scope: what these five mature emulators do that maps to our submitting thread (13.9 ms/frame refreshes of
about 5,900 host copies, about 900 of which do work; 10.6 ms card-memory copies; about 2 ms sending; helpers
sometimes idle while the submitting thread waits). Each idea is mapped to
`this repository` and ranked by the submitting-thread ms it could remove.

**Legend.** **[V]** means I read it in the source or on the PR page linked. **[M]** means I measured it here,
on this cloud box (Intel Xeon @ 2.30 GHz, 4 vCPU, Linux). It is not the user's Ryzen 7 7700, so read those
figures as ratios only. **[I]** means inference: no fork or emulator measured it on our workload.

Network note: `dolphin-emu.org` (the blog and progress reports) does not resolve from this session. To verify
the Dolphin blog posts, it has to be allowed in the session's network settings. The Dolphin figures below come
from GitHub PR pages and the source instead.

---

## 0. Ranked findings (expected submitting-thread ms saved)

The ms figures are inferred estimates. Each "how to confirm" line names counters the tree already has.

| # | Change (source idea) | Maps to | Est. ms saved on the submitting thread | Picture risk |
|---|---|---|---|---|
| 1 | **Cool off "hot" textures instead of hashing them at every check**: PPSSPP's exponential back-off and "regain trust", and its sync-domain rule (hash at most once per point where the guest could have written) | `texture.rs` `refresh_timed`: `HOT_FRAMES` = 64 (every new texture), `blind_hot_frames()` = 1,024 (caught changing unseen), each hashed at **every** check, i.e. in every submission that samples it | 1–4 ms if `HASHED_WHY[3]` (hot) is a big share of bytes hashed **[I]** | Low if cooling starts only after M consecutive matching hashes and any mismatch makes it hot again. Keep the video-ring case (wt5, fx-flicker 1441) as the test |
| 2 | **Skip the hash when a change is near-certain; detile straight away** (PPSSPP `skipHash` for VIDEO textures; PCSX2 "unswizzling is faster than hashing") | `refresh_timed` why=1 (guard saw a write) and blind-hot textures whose recent checks all changed: today they hash the whole tiled texture, then detile it, which reads it twice | about one full read pass per changed texture; 0.5–2 ms **[I]** | None if the hash is still taken on its turn. The only cost is an extra detile and upload when a write left the content the same |
| 3 | **Faster content hash** (XXH3 in PCSX2, PPSSPP and Vita3K) | `texture.rs::digest` (scalar 4-lane u64×u64→u128 fold) | `digest` is 2–3× slower than an XXH3-style SIMD accumulate **[M]** and below DRAM read speed. 0.5–2 ms on the critical path **[I]** | None (keep 128-bit output; in-memory only) |
| 4 | **Balance the helpers: largest job first, big textures split into chunks** (the Blueyes finding; PCSX2 and Citra keep per-page/per-block state, which makes chunking natural) | `shadow.rs::wide_each` hands out indices in list order; one large texture hash plus detile is one indivisible job, so the submitting thread waits on the last one | 1–3 ms if the per-call tail is a big texture **[I]** | None |
| 5 | **Partial detile and upload of only the written pages or blocks** (PCSX2 partial preloading with `m_valid` block bits; Citra `invalid_regions` intervals) | `texture.rs` header: "shortcut: a change detiles the whole texture, not the pages written". The write-watch path already knows which pages were written | 0.5–3 ms, plus fewer upload bytes into card copies **[I]** | Medium: per-tile-mode page-to-rect mapping, mip tail |
| 6 | **Push dirty state instead of pulling it** (PCSX2 `SourceMap::m_map[page]`; Citra/Azahar `cached_pages` counts and page attributes) | `Shadow::nothing_new` takes 2–3 mutexes plus a journal walk per refresh; `watch::writes` locks the journal and allocates a `Vec` per call | 0.5–1.5 ms **[I]** | Medium: write-watch and guard semantics |
| 7 | **Helper wake policy**: Dolphin #2172 (80 sleeps a frame cost 8% of the CPU thread; fix: sleep at most once per ms) and PCSX2 `WorkSema` (notify is one atomic op unless the worker sleeps; 50 µs spin) | `shadow.rs::wide`: Mutex+Condvar queue; a `Mutex<usize>` "left" counter per job; spin 0 by default | 0.2–1 ms; `VICTORY_WIDE_SPIN` already measured "no effect" (CHANGES.md) **[V]**, so this is low | None |
| 8 | **Batch our card passes like Dolphin's deferred EFB copies** (#7539: 35 copies a frame joined into one GPU idle; Xenoblade 62 → 156 fps) | `host.rs` `card_pass`, `VICTORY_CARD_REHASH_RUNS=1` (exists, off by default) | Unknown; a pass is a root-constant set plus `Dispatch` on the CPU, so it only matters if the 10.6 ms is per-pass overhead **[I]** | None (same pieces hashed) |
| 9 | **Hash cache / secondary cache keyed by content** (PCSX2 #5545; PPSSPP `secondCache_`; Dolphin `m_textures_by_hash`) | A texture whose new content was seen before reuses the old detiled staging contents | Small in steady state; helps streaming **[I]** | Low |
| – | Minor: byte-wise all-zero scans | `texture.rs:1396` (release, partly mapped textures) and `:1536` (diagnostics build only, every detile) | 3.8 GB/s byte-wise vs 124 GB/s with 64-byte OR chunks **[M]**; matters only for long zero runs | None |

Not recommended (they lower the picture or were already tried):
- Dolphin's **sampled hashing** (default "Fast" = 128 u64 samples a texture), and PPSSPP's 512 → 272-row hash
  for 512-high textures. Both can miss changes.
- An **MTGS/dual-core-style queue** in front of the preparation work. It exists (`VICTORY_ASYNC_SUBMIT`,
  `queue/behind.rs`) and measured 0.0 fps with +1 GB private memory (CHANGES.md) **[V]**. The PCSX2 lesson is
  how to bound it (§1.1). It does not shorten the critical path, because the preparation itself is the path.

---

## 1. PCSX2

### 1.1 MTGS: the EE → GS ring buffer **[V]**
Source: [pcsx2/MTGS.cpp](https://github.com/PCSX2/pcsx2/blob/master/pcsx2/MTGS.cpp),
[common/Threading.h](https://github.com/PCSX2/pcsx2/blob/master/common/Threading.h),
[common/Semaphore.cpp](https://github.com/PCSX2/pcsx2/blob/master/common/Semaphore.cpp),
[common/HostSys.cpp](https://github.com/PCSX2/pcsx2/blob/master/common/HostSys.cpp).

- **Ring buffer.** It is a single-producer/single-consumer ring of `1 << 19` u128 (8 MiB): `RingBufferSizeFactor = 19`
  in MTGS.h. `s_WritePos` is written only by the EE thread and `s_ReadPos` only by the MTGS thread, with
  release/acquire ordering. Packets are copied in as data, not pointers.
- **Batched wakes.** The consumer is woken only after 0x2000 qwords (128 KiB) are queued, or at vsync:
  ```cpp
  s_CopyDataTally += s_packet_size;
  if (s_CopyDataTally > 0x2000)
      SetEvent();
  ```
- **The wake itself is cheap.** `WorkSema::NotifyOfWork` is one `fetch_add`, and it posts the kernel
  semaphore only if the worker was asleep:
  ```cpp
  s32 old = m_state.fetch_add(2, std::memory_order_release);
  if (old == STATE_SLEEPING)
      m_sema.Post();
  ```
  The waiting side spins about 50 µs before sleeping (`SPIN_TIME_NS` defaults to `50 * 1000`;
  `WAIT_SPIN_MICROSECONDS` overrides it), in about 500 ns steps of `_mm_pause` (`ShortSpin`).
- **The ring is bounded.** When it is full, the producer waits until a quarter of it is free (`somedone =
  (RingBufferSize - freeroom) / 4`): it spins for small amounts and sleeps on `s_sem_OnRingReset` for larger
  ones. It also stops on queued frames: `if (s_QueuedFrameCount.fetch_add(1) < EmuConfig.GS.VsyncQueueSize)
  return; ... s_sem_Vsync.Wait();` with `VsyncQueueSize = 2` (pcsx2/Config.h). The comment says an unbounded
  queue "creates input lag".
- **Mapping.** Our `wide()` queue (`shadow.rs` ~1628–1760) pushes boxed jobs under a `Mutex<VecDeque>`. It
  calls `notify_one` per helper per call, and every job's completion takes a second mutex (`left`). A
  `WorkSema`-style state word would make the notify and finish paths lock-free. A single atomic "remaining"
  counter would replace the per-job `Mutex<usize>`. **[I]** Expected gain is small, because the helpers' spin
  measured "no effect" (CHANGES.md, the "Looked at, not done" list).
- **Mapping for `VICTORY_ASYNC_SUBMIT`.** Its rejected default (K2) came with about +574 MB private memory
  (708 → 1,282 MB) and "no free dynamic descriptor slots". MTGS bounds its queue by bytes (8 MiB) and by frames
  (2). A cap of 1–2 frames on `queue/behind.rs`'s Lane is the direct analogue. **[I]**

### 1.2 GS hardware texture cache: invalidation by page, not by polling **[V]**
Source: [GSTextureCache.cpp](https://github.com/PCSX2/pcsx2/blob/master/pcsx2/GS/Renderers/HW/GSTextureCache.cpp),
[GSTextureCache.h](https://github.com/PCSX2/pcsx2/blob/master/pcsx2/GS/Renderers/HW/GSTextureCache.h).

- **Per-page index.** `SourceMap` holds `std::array<FastList<Source*>, GS_MAX_PAGES> m_map`: one list of
  sources per 8 KiB GS page (512 pages). Each `Source` keeps `std::array<u16, GS_MAX_PAGES> m_erase_it` for
  O(1) removal and a precomputed `GSOffset::PageLooper m_pages`.
- **Push-based invalidation.** Every GS write (a transfer, or a draw into a target) calls
  `InvalidateVideoMem(off, rect)`. That walks only the written pages (`off.loopPages(rect, ...)`) and, for each
  source on those pages, does one of three things:
  - removes it (hash-cached sources: "No point keeping invalidated sources around when the hash cache is active,
    we can just re-hash and create a new source from the cached texture"),
  - clears its per-block valid bits (`valid[page] = 0`, or `valid[k.x] &= k.y` for repeating sources),
  - clears `m_complete_layers` (preloaded sources).

  Nothing is polled at draw time. The cost scales with **writes**, not with textures used.
- **Partial preloading (`Source::Update`).** `std::unique_ptr<u32[]> m_valid; // each u32 bits map to the 32
  blocks of that page`. At use, only blocks inside the draw's used rect whose bit is clear are unswizzled.
  Adjacent block rects are merged (`Write` extends right/down) before `Flush` uploads them.
- **Full preloading (`Source::PreloadLevel`).** The hash is taken **only when the layer was invalidated**
  (`m_complete_layers` bit clear). If it matches the stored per-layer hash, nothing is uploaded:
  ```cpp
  const HashType hash = HashTexture(m_TEX0, m_TEXA, m_region);
  m_complete_layers |= layer_bit;
  if ((m_valid_hashes & layer_bit) && m_layer_hash[level] == hash)
      return;
  ```
- **What is hashed.** `HashTextureLevel` hashes the **swizzled GS blocks directly** with XXH3
  (`GSXXH3_64bits_update` per 256-byte block, a multi-ISA build). It unswizzles first only for small or
  partial-bit formats. The comment on that path:
  > "Even though you might think this would be slower than just hashing for the hash cache, it actually ends up
  > faster (unswizzling is faster than hashing)."
- **Hash cache.** `HashCacheEntry {texture, refcount, age, alpha_minmax...}`, keyed by `HashCacheKey` (TEX0
  hash, CLUT hash, TEX0, TEXA, region; 40 bytes). It is aged with `MAX_HASH_CACHE_AGE = 30` frames and capped
  at `MAX_HASH_CACHE_SIZE = 800`. The comment: "Corvette draws its background FMVs with a ton of 17x17 tiles,
  which ends up being about 600 texture uploads per frame."
- **PRs.**
  - [#5545 "GS: Add hash based texture cache"](https://github.com/PCSX2/pcsx2/pull/5545) (stenzek, Feb 2022):
    "Partial preloading is equivalent to the current preloading setting, and full uses the hash cache". The
    reason given was a PS2 title's texture uploads that "previously exceeded 1,000 per frame". The page has no
    fps/ms numbers; testers report lag spikes "completely gone" and "lower GS %".
  - [#6559](https://github.com/PCSX2/pcsx2/pull/6559): Full became the default (Jul 2022), with no numbers.
    One report says Ridge Racer V got slower with both preloading modes.
  - #8703 "Put a cap on the hash cache count" and #7546 relate to cache size limits.

**Mapping.**
- PCSX2 hashes a texture **once per invalidation**, and only because a write touched its pages. Our texture
  path does the same for write-watched textures (it detiles on a written page without hashing). For guarded
  view-memory textures, it hashes on every check while "hot", and on a turn every eighth frame otherwise
  (`HASH_EVERY = 8`). The turn hash exists because our guard can miss writes made through another view
  (texture.rs ~1297). PCSX2 never has that blindness. The rest of the cost is the price of that blindness:
  ranks #1 and #2 shrink it.
- Partial preloading is rank #5: detile only the written pages or tiles.

---

## 2. Dolphin

### 2.1 Dual core: CPU → GPU FIFO **[V]**
Source: [VideoCommon/Fifo.cpp](https://github.com/dolphin-emu/dolphin/blob/master/Source/Core/VideoCommon/Fifo.cpp),
[Common/BlockingLoop.h](https://github.com/dolphin-emu/dolphin/blob/master/Source/Core/Common/BlockingLoop.h).

- The CPU thread writes GP FIFO data. `RunGpu()` calls `m_gpu_mainloop.Wakeup()`, which is one atomic load
  in the common case:
  ```cpp
  if (m_running_state.load() >= STATE_NEED_EXECUTION) return;           // already running
  if (m_running_state.exchange(STATE_NEED_EXECUTION) != STATE_SLEEPING) return;
  m_new_work_event.Set();
  ```
  The GPU thread busy-loops (`STATE_DONE` → "Busy loop") until the CPU side calls `AllowSleep()`
  (`GpuMaySleep`). Only then does it block on the event.
- [PR #2172 "Block gpu thread"](https://github.com/dolphin-emu/dolphin/pull/2172) (degasus, 2015).
  - First version: wake latency averaged about 4 µs, but "the GPU went idle roughly 80 times per frame, costing
    about 8% of CPU-thread time" (270 → 246 fps).
  - Final rule: "The GPU thread may sleep only once per millisecond of emulated time."
  - Results: Melee about 400 → 420 fps, CPU use about −25%; Xenoblade on an Athlon II X2 17–18 → 29–31 fps
    (master reached 29–31 too on a newer build).
  - Mapping: our `wide` is called about 95 times a frame (comment in `shadow.rs::spin`: "asleep, a thread is
    woken in 50 us and more, 95 times a frame"). Dolphin's policy keeps helpers awake while a submission is
    being prepared, and lets them sleep only between submissions or frames. Our own A/B of a 50 µs spin showed
    no effect in a noisy run (53–64 ms cycles). Re-measure with the timeline's "a job for another thread"
    spans before discarding it. **[I]**
- **Sync GPU.** `m_sync_ticks` holds the GPU within `[min_distance, max_distance]` emulated cycles of the CPU,
  in 1,000-cycle slots (`GPU_TIME_SLOT_SIZE`).
  [PR #13831](https://github.com/dolphin-emu/dolphin/pull/13831) (Aug 2025) changed the desktop default to
  **Dual Core off** because of "inexplicable crashes", timing bugs and NetPlay desyncs. JMC47: "SyncGPU is
  usually slower than single core".
  - Lesson: keep a threaded pipeline deterministic, or let it stay optional. That matches our send-thread risk
    list (every queue path ordered behind it).

### 2.2 Texture cache hashing **[V]**
Source: [TextureCacheBase.cpp](https://github.com/dolphin-emu/dolphin/blob/master/Source/Core/VideoCommon/TextureCacheBase.cpp),
[Common/Hash.cpp](https://github.com/dolphin-emu/dolphin/blob/master/Source/Core/Common/Hash.cpp),
[GraphicsSettings.cpp](https://github.com/dolphin-emu/dolphin/blob/master/Source/Core/Core/Config/GraphicsSettings.cpp).

- **"Texture Cache Accuracy".** `SafeTextureCacheColorSamples`; the default is **128** (the UI slider in
  `HacksWidget.cpp` is `{0, 512, 128}`: Safe = 0 = all, 512 = Medium, 128 = Fast).
  - `GetHash64_SSE42_CRC32` steps through the data, `Step = len/8/samples`, and CRC32s four u64 streams.
    "Fast" reads 128 u64 per texture.
  - Fully hashed textures (or ones smaller than samples×8 bytes) are also looked up **by hash**
    (`m_textures_by_hash`), whatever their address: "Tales of Symphonia (GC) uses over 500 small textures in
    menus, but only around 70 different ones".
- **No re-hash while TMEM state proves it unchanged.**
  `if (!force_reload && TMEM::IsValid(stage) && m_bound_textures[stage])` reuses the entry without hashing.
  Otherwise it re-hashes: `if (!entry->invalidated && entry->base_hash == entry->CalculateHash()) return entry;`.
- **Mapping.**
  - Sampling is out of scope (risks stale textures).
  - Hash lookup by content across addresses matches rank #9.
  - "Skip the hash while the bind state proves nothing changed" is our `Batch.textures`. It already holds
    within one submission (host.rs ~7884: "Checked once, it is checked again only after a step that writes
    title memory").

### 2.3 Deferred/batched EFB copies and the EFB peek cache **[V]**
- [PR #7539 "TextureCache: Deferred/batched EFB copies"](https://github.com/dolphin-emu/dolphin/pull/7539)
  (stenzek, Nov 2018).
  - Before: each EFB→RAM copy idled the GPU ("20 or 30 times per frame").
  - After: copies are queued, "just how the GPU likes it", and written to RAM in order at DrawDone or a PE token.
    A newer copy that fully overlaps an older one of the same size skips the older one on the CPU side.
  - Numbers: Xenoblade sunset (35 copies/frame) EFB2RAM 62 → 156 fps (EFB2Tex 180); Wind Waker ocean
    105 → 130 fps; Silent Hill SM 49 → 55; Android Wind Waker Vulkan 14.7 → 18.9 fps.
  - Mapping: our copy-back and "land" of shader-written memory (12.6 ms/frame logged), plus our 446 hash and
    474 compare passes. Land at the title's sync point (fence wait or CPU read), coalesce a range written
    twice, and join passes (`VICTORY_CARD_REHASH_RUNS=1` already exists for the hash passes and is off).
    **[I]**
- [PR #11098 "Update EFB peek cache on draw done and tokens"](https://github.com/dolphin-emu/dolphin/pull/11098)
  (K0bin, 2022).
  - At sync tokens, the GPU thread queues a refresh of the EFB tiles read before, so later CPU reads hit.
  - Numbers: Snapdragon 865 about 40 → 60 fps in Mario Galaxy scenes; `WaitForCommandBuffer` had been 10–25% of
    video-thread time. No change on desktop NVIDIA.
  - Mapping: prefetch the shader results the title reads every frame at the fence that precedes the read
    (relay/land), not on demand.
- **XFB settings** (defaults from GraphicsSettings.cpp): `SkipDuplicateXFBs = true`, `ImmediateXFBEnable =
  false`. `Presenter` compares `m_last_xfb_id` to skip presenting an unchanged frame. The blog posts behind
  these were not reachable (see the network note). No direct map to the submitting thread; Present is already
  ordered behind sending.
- **Vertex loader JIT and bounding box.** Not related to our hot path; the vertex data stays in title memory
  and the shaders read it. Skipped.

---

## 3. Citra / Azahar (3DS): exact invalidation by trap, no hashing **[V]**
Source: [azahar src/video_core/rasterizer_cache/rasterizer_cache.h](https://github.com/azahar-emu/azahar/blob/master/src/video_core/rasterizer_cache/rasterizer_cache.h),
[src/core/memory.cpp](https://github.com/azahar-emu/azahar/blob/master/src/core/memory.cpp),
[surface_base.h](https://github.com/azahar-emu/azahar/blob/master/src/video_core/rasterizer_cache/surface_base.h).

- **Cached-page counts.** `UpdatePagesCachedCount(addr, size, delta)` keeps a `boost::icl` interval map of
  per-page counts (`cached_pages`).
  - When a page's count goes 0 → n, `RasterizerMarkRegionCached(..., true)` switches every virtual alias of that
    physical page to `PageType::RasterizerCachedMemory` and nulls its fast pointer. Every CPU access to it then
    takes the slow path.
  - When the count reaches 0, the fast pointer is restored. Only pages that back a live surface pay.
- **Reads and writes on cached pages.**
  - Reads call `RasterizerFlushVirtualRegion(vaddr, size, FlushMode::Flush)`: download only the dirty
    intervals (`dirty_regions`).
  - Writes call `FlushMode::Invalidate`: `surface.MarkInvalid(interval)` on the exact byte interval. A surface is
    dropped only when `IsFullyInvalid()`.
  - `ValidateSurface` uploads only `surface.invalid_regions & validate_interval`.
- **Heuristic against trap storms.** Size ≤ 8 is treated as a CPU store. The whole surface is flushed and
  removed so its pages go back to fast memory:
  > "Small sizes imply that this most likely comes from the cpu, flush the entire region the point is to avoid
  > thousands of small writes every frame"
- **Async.** Azahar settings show `async_presentation` (default true), `async_shader_compilation` (default false)
  and `async_custom_loading`. The PICA command processing itself is not on its own thread.
- **Mapping.**
  - Intervals plus upload-only-invalid is rank #5 (partial detile).
  - Refcounted page marking is rank #6 (push model).
  - The ≤ 8-byte heuristic matches Vita3K's rule (§5): do not guard pages mixed with hot small data. That bears
    on guard-fault cost on the title's threads, not on the submitting thread.
- yuzu's version (`RasterizerAccelerated::UpdatePagesCachedCount`, PR #6372, `int delta`) belongs to the
  yuzu/Ryujinx agent.

---

## 4. PPSSPP: quick and full hash tiers, back-off, then sync domains **[V]**
Sources: current [GPU/Common/TextureCacheCommon.cpp](https://github.com/hrydgard/ppsspp/blob/master/GPU/Common/TextureCacheCommon.cpp)
and [.h](https://github.com/hrydgard/ppsspp/blob/master/GPU/Common/TextureCacheCommon.h);
v1.10.3 [TextureCacheCommon.cpp](https://github.com/hrydgard/ppsspp/blob/v1.10.3/GPU/Common/TextureCacheCommon.cpp),
[.h](https://github.com/hrydgard/ppsspp/blob/v1.10.3/GPU/Common/TextureCacheCommon.h),
[TextureDecoder.cpp](https://github.com/hrydgard/ppsspp/blob/v1.10.3/GPU/Common/TextureDecoder.cpp);
[Core/HLE/sceGe.cpp](https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceGe.cpp).

### 4.1 The old tiering (v1.10.3)
- **Per-lookup "minihash".** `MiniHash(ptr) { return ptr[0]; }`, the first u32, compared on every lookup when
  `DIRTY_TEXTURE_IMAGE` is set.
- **Full hash on exponential back-off** (`framesUntilNextFullHash`), with jitter so textures do not all rehash
  in the same frame:
  ```cpp
  if (entry->framesUntilNextFullHash < diff) {
      // Exponential backoff up to 512 frames.  Textures are often reused.
      if (entry->numFrames > 32) {
          // Also, try to add some "randomness" to avoid rehashing several textures the same frame.
          entry->framesUntilNextFullHash = std::min(512, entry->numFrames) + (((intptr_t)(entry->textureName) >> 12) & 15);
      } else {
          entry->framesUntilNextFullHash = entry->numFrames;
      }
      rehash = true;
  }
  ```
- **Trust states.** `STATUS_UNRELIABLE` means always recheck. A texture regains trust after
  `FRAMES_REGAIN_TRUST = 1000` unchanged frames. `STATUS_CHANGE_FREQUENT` means a change came within
  `TEXCACHE_FRAME_CHANGE_FREQUENT = 6` frames.
- **Known writes.** `Invalidate(addr, size)` resets `numFrames = 0` and `framesUntilNextFullHash = 0` (with
  `GPU_INVALIDATE_SAFE`: `numFrames = 256`).
- **The quick hash.** `QuickTexHashSSE2`: 16-bit `mullo` plus add/xor over 64 bytes per step, a 32-bit result.
  It was weak: issue [#14069](https://github.com/hrydgard/ppsspp/issues/14069) had changes "just the right
  zero-sum" to go unseen.
- **Secondary cache.** `secondCache_`, keyed by (fullhash | cluthash << 32), used after `numInvalidated > 2`
  (and < 128) so content seen before is reused; evicted under `TEXCACHE_SECOND_MIN_PRESSURE = 4 MB`.

### 4.2 Current: sync domains replace the back-off
[PR #21808 "Texture cache: Smarter re-hashing of textures"](https://github.com/hrydgard/ppsspp/pull/21808),
merged Jun 10, 2026.
- **The rule.** `gstate_c.textureSyncTimeDomain++` at `sceGeListSync`, `sceGeDrawSync` and GE interrupts. A
  texture is re-hashed only when `entry->lastSyncDomain != gstate_c.textureSyncTimeDomain`. The GPUState.h
  comment: "The PSP CPU can only safely modify textures *between* syncs, so we can safely cache textures without
  rehashing until the next sync."
- **Removed.** The minihash and "Lazy texture caching" (the back-off) were deleted. The full hash is now
  `XXH3_64bits`: "XXH3 is faster than StableQuickTexHash on ARM64 and doesn't collide the way it did (#8249)".
- **Numbers.** Hashed data "often less than half or a third"; Motorstorm about 3–4 MB → 1.5 MB hashed a frame.
  Gran Turismo needed block-copy invalidation kept (`HASH_RECHECK` on `Invalidate`).
- **Video textures skip the hash.** "A video texture is new every frame by definition, so hashing it only
  confirms what the VIDEO flag already said": `const bool skipHash = isVideo;`.
- `RecheckAllAfterLoad`: after a savestate load, everything is marked `HASH_RECHECK` instead of re-decoded,
  because "Decoding them all again stutters, while hashing finds the ones that are still the same."

### 4.3 Mapping to `texture.rs` (our ~900 working refreshes)

| PPSSPP | Ours today | Proposed |
|---|---|---|
| Sync domain (hash at most once between guest sync points) | `Batch.textures`: once per submission until a title-write step. Hot textures are hashed in **every** submission that samples them (about 28 submissions a frame) | The Xbox equivalent of a sync point is the submission, so per submission is the strict bound and stays for textures caught changing unseen. New textures (`HOT_FRAMES = 64` from first check) could use **once per frame** (`turn_once`-style) **[I]** |
| Back-off, `FRAMES_REGAIN_TRUST` | `blind_hot_frames()` = 1,024 frames of every-check hashing after one unseen change, about 50 s at 20 fps, even if the texture never changes again | Cool exponentially once K consecutive checks match: every check → once a frame → the 8-frame turn. Any mismatch makes it hot again (rank #1) **[I]** |
| VIDEO `skipHash` | A texture caught changing at most checks is still hashed whole, then detiled whole (two reads) | If its last N hashes all changed, detile directly and take the hash only on turn frames (rank #2) **[I]** |
| XXH3 instead of the quick hash | `digest` | Rank #3 |
| Secondary cache | none | Rank #9 |

How to confirm before building: the diagnostics build already counts `HASHED_WHY[0..5]` bytes (0 partial or
unwatched, 1 guard saw a write, 2 turn, 3 hot, 4 others), `TexHashed`/`TexChanged`/`TexHot` in `copystat`, and
`REFRESH_WAITS` ("texture refreshes per frame, all threads: ... ms, of them ... waiting for a texture another
thread ..."). Which change pays depends on the split:
- a high why=3 share with a low changed/hashed ratio → rank #1;
- a high changed/hashed ratio in why=1/3 → rank #2;
- large `REFRESH_WAITS[0]` (waiting on another thread's texture) → rank #4.

---

## 5. Vita3K **[V]**
Source: [vita3k/renderer/src/texture/cache.cpp](https://github.com/Vita3K/Vita3K/blob/master/vita3k/renderer/src/texture/cache.cpp),
[texture_cache.h](https://github.com/Vita3K/Vita3K/blob/master/vita3k/renderer/include/renderer/texture_cache.h).

- **"Hashless texture cache"** (`use_protect`). Textures of **at least 4 host pages**, after the range is aligned
  *inward*, are write-protected (`add_protect(..., MemPerm::ReadOnly, ... info->dirty = true)`) and not hashed.
  Smaller ones are hashed. The comment: "To prevent protecting too commonly accessed data that belongs to the
  page where the texture also resides (for example, uniform buffer value and texture data got mixed, so page
  faults are triggered too many...)".
- **Hash generations.** "A texture is hashed at most once per generation. The generation changes whenever guest
  memory may have been written since: by the guest between command lists or after it was signaled, or by the
  renderer." `hash_generation++` in `invalidate_hashes()`. This is the same sync-domain idea as PPSSPP.
- **What is hashed.** Only the first mip: "assume no game would modify other mips (and faces) without modifying
  the first one". This is a picture risk, so not recommended. Swizzled and tiled textures hash only the bytes that
  hold visible pixels (`hash_arbitrary_swizzled`, `hash_unaligned_tiled`), with XXH3 through `xxh_x86dispatch`.
- **Mapping.** The 4-page rule is a cheap guard policy for the title's fault cost (guard-lock waits on the
  title's threads). The generation is what `Batch.textures` already does.

---

## 6. Measurements made here **[M]**

Bench: `research notes: bench18/main2.rs`.
It runs our `texture.rs::digest`, copied verbatim, against an XXH3-style 8-lane 32×32→64 accumulate (a sketch,
not real XXH3), `memcpy`, and an xor-fold read. Built with `rustc -O -C target-cpu=native`, on the 2.3 GHz
cloud Xeon:

| buffer | `digest` | XXH3-style sketch | memcpy | xor-fold read |
|---|---|---|---|---|
| 256 KiB (in L2) | 9.3–9.8 GB/s | 27.3 GB/s | 41–46 GB/s | 68–88 GB/s |
| 4 MiB | 8.5 GB/s | 17.2 GB/s | 11–12 GB/s | 22 GB/s |
| 64 MiB (DRAM) | 3.6–4.0 GB/s | 6.4 GB/s | 4.2–5.2 GB/s | 13–17 GB/s |

What this shows:
- `digest` is compute-bound: four dependent multiply chains, 64 bytes a step. It is slower than reading the
  same bytes, at every size.
- Real XXH3 (AVX2) is usually faster than this sketch.
- On a 5+ GHz Zen 4, absolute rates are higher but the ratio holds.
- A detile pass plus a hash pass reads a changed texture twice (rank #2).

Zero scan (`z.rs`, 4 MiB of zeros): `iter().all(|&b| b == 0)` runs at 3.8 GB/s; OR-ing 64-byte chunks runs at
124 GB/s. Used at `texture.rs:1396` (partly mapped textures, release builds, at most every 30 frames each) and
`:1536` (diagnostics builds, every detile; stops at the first non-zero byte, so cheap unless the texture
starts with zeros, e.g. a not-yet-streamed large mip).

---

## 7. Answers to the brief's questions from this angle

- **Q1 (what is in the 13.9 ms).**
  - Every emulator here hashes a texture only after evidence of a write (PCSX2, Citra), or at most once per
    guest sync interval (PPSSPP, Vita3K).
  - Ours hashes guarded view-memory textures on their turn, at every check while hot (64 frames for each new
    texture, 1,024 after an unseen change), and whole even when a write was seen. It then detiles the whole
    texture in a second pass.
  - Those are the likely costs, along with the tail of the largest job in each `wide_each` call. This is
    inferred from the code; the `HASHED_WHY` split will confirm it.
- **Q7 (what limits next).**
  - PCSX2 and Dolphin both show that a producer/consumer queue only helps when the producer was blocked on the
    consumer. Our `VICTORY_ASYNC_SUBMIT` measured 0.0 fps.
  - Once the preparation work itself gets shorter, the next limit is either the title's own submit cadence or
    the card (idle 10.7–13.3 ms a frame now). The card has about 11 ms of headroom before it becomes the limit.
    **[I]**

## 8. Files
- Fetched sources (read only, not executed):
  `research notes: src18/`
- Benchmarks (our code only):
  `research notes: bench18/`
- Local code referenced:
  - `crates/victory-gpu/src/texture.rs`: `refresh_timed` ~1271–1445,
    `digest` 759, `detile` 1519, `HOT_FRAMES`/`blind_hot_frames` 132–147.
  - `crates/victory-gpu/src/shadow.rs`: `wide`/`wide_each`/`spin` 1623–1785,
    `nothing_new` 3938.
  - `crates/victory-gpu/src/host.rs`: `Batch` 7892, `refresh_textures` 8507,
    `flush_all` 8540, `card_pass`/`rehash_runs` 2327–2355.
  - `crates/victory-gpu/src/watch.rs`: `writes` 834.
