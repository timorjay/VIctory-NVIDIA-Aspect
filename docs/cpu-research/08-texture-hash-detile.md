# 08: What texture refreshes spend their time on (hashing, detiling, copying), and what to change

Research question 1, the texture part. Tree: this repository at `4d19562`.
Legend: **[V]** verified by reading code or pages, or by measuring it myself. **[I]** inferred. **[M]** from memory and not re-verified this session.

---

## 0. Short answer

* **The hash is not the cost.** **[V]** The tree's `digest` (crates/victory-gpu/src/texture.rs:759) is a custom 128-bit hash in the wyhash/rapidhash style: 4 lanes, a folded 64x64->128 multiply, 64 bytes a step. It is already in the xxh3/rapidhash class. I measured it at about 20-22 GB/s in cache on a 2.3 GHz Xeon VM (0.047 ms/MB). Expect about 40 GB/s on the Ryzen 7 7700. On data that is not in cache it runs at memory speed, like any hash.
  * After T-3 (`a1225d1`, `VICTORY_TURN_ONCE`) only **about 7.5 MB a frame** is hashed (CHANGES.md:517). That is roughly 0.2-0.4 ms of thread time a frame, spread over the helpers.
  * Switching to xxh3, gxhash or rapidhash would save **≤0.1 ms** of submitting-thread time.
* **The cost is in the write-watched path.** **[V]** Any write to a write-watched texture costs **the whole texture, three times over**:
  1. a `ReadProcessMemory` copy into a thread buffer (`copy_mapped`, texture.rs:1290);
  2. a full CPU detile into a mapped **`D3D12_HEAP_TYPE_UPLOAD` (write-combined)** staging buffer (`Staging::detile`, texture.rs:1519; `pool::staging`/`upload_buffer`, host.rs:8967);
  3. a card copy of every subresource.

  The source says so itself: "shortcut: a change detiles the whole texture, not the pages written" (texture.rs:13). The watched path is not hashed at all.
* **One big texture is one job.** **[V]** A big texture is a single job on the helper pool (`wide_each(spans.len()+due.len(), …due[i].refresh())`, host.rs:8405-8408 and 8517). The submitting thread waits at the join for the slowest job, so a 16-22 MB texture refreshed by one thread sets the length of the flush.
* **Best changes, by submitting-thread ms saved** (details in section 4):
  1. Detile only the 64 KiB blocks that the write watch reports written.
  2. Split big texture refreshes into per-subresource and per-row-band jobs.
  3. Put staging in a CPU write-back custom heap instead of the write-combined UPLOAD heap, or measure first whether WC write speed is the limit.
  4. Read write-watched textures in place when they are committed, which removes the `ReadProcessMemory` copy.
  5. Longer term: a card-side mirror plus compute detile (the Xenia model).
* **Turn-hash interval 64 instead of 8** (VIctory-lap: 20.7 → about 22 fps) was measured **before** this tree's T-3. VIctory-lap's code has no `turn_once`, and it hashed 35 MB a frame of turns. Here turns are already about 7.5 MB a frame, so expect ≤0.3 ms of thread time and well under 1 fps.

---

## 1. Our refresh path, read in code

### 1.1 Call sites **[V]**

* `Batch::refresh_front` (host.rs:8341): shadow spans and due textures go into one `crate::shadow::wide_each` call. Textures go first ("they are the longer pieces"). Each texture is **one** job (`due[i].refresh()`).
* `Batch::refresh_textures` (host.rs:8507): `wide_each(due.len(), |i| due[i].refresh())`. With fewer than 2 due textures it runs inline on the submitting thread.
* `texture/ahead.rs:239`: refreshes taken ahead.
* `wide`/`wide_each` (shadow.rs:1702, 1764): the caller takes jobs from the queue too. The join waits for every job, so the critical path is at least the largest single job.

### 1.2 `Staging::refresh_timed` (texture.rs:1273-1446) **[V]**

There are three cases:

1. **Write-watched memory** (`crate::watch::writes(start, start+size, false)` returns `Some`):
   * If no page was written since `last.asked`, it returns 0.
   * Otherwise it copies the **whole texture** through `copy_mapped` (`ReadProcessMemory`, or `safecopy`) into the thread's `READ` buffer, then runs `self.detile(read)` on the whole texture.
   * There is **no hash** in this case. Any written page means a full read, a full detile and a full upload.
2. **Guarded view memory** (physical-page views, `writes(..., true)`):
   * If the guard saw no write and the texture is neither on its turn nor hot, it returns 0.
   * The turn is `(frame + (start>>16)) % HASH_EVERY(8) == 0`, and with `turn_once` it is taken once per turn frame.
   * Hot means the first `HOT_FRAMES = 64` frames, or `blind_hot_frames()` = 1,024 frames after an unseen change (the Bink-video fix).
   * Otherwise, under `title_memory_reading`, it reads in place (`from_raw_parts(self.memory, size)`), runs `digest(tiled)`, and if the hash changed, detiles the whole texture.
3. **Partly mapped memory**: it re-reads at most every 30 frames through `copy_mapped`, hashes, and detiles if the hash changed and the bytes are not all zero.

### 1.3 The hash **[V]**

texture.rs:755-801. The comment there reads: "Not a cryptographic one, which took 0.27 ms a megabyte, four times the detiling it was to spare".

* That puts blake3 at 0.27 ms/MB (about 3.7 GB/s) and the detile at about 0.07 ms/MB (about 15 GB/s) on the user's PC. **[I]** This is read from the comment; I did not re-run it.
* The constants are wyhash's secrets (`0xa0761d6478bd642f`, `0xe7037ed1a0b428db`, …) plus the golden-ratio and Murmur constants.
* Each step is `lane = fold(a ^ K, b ^ lane) + (rotl(a,23) ^ rotl(lane,41)) ^ b` over 4 lanes, with a 128-bit output. Structurally it is a 4-lane rapidhash/wyhash.
* El1xr still uses `blake3::Hash` in `Last` (El1xr texture.rs:122), so our tree is about 5x ahead there.

My measurement (scratchpad/bench08: the tree's `digest` copied verbatim, `cargo build --release`, Intel Xeon @ 2.3 GHz, 4 vCPU, a shared VM, so noisy) **[V]**:

| size | `digest` | 8-lane variant | `==` against a kept copy (reads 2x) | memcpy |
|---|---|---|---|---|
| 256 KiB | 20.6-22.5 GB/s (0.044-0.048 ms/MB) | 19-20 GB/s | 57-79 GB/s | 42-49 GB/s |
| 4 MiB | 11-19.8 GB/s | 11-17.6 | 9.6-15 | 9.4-15.5 |
| 64 MiB (DRAM) | 4-5.9 GB/s | 4.6-5.8 | 5.6-9.8 | 5-7.8 |

* From cache the digest runs at about 9 bytes a cycle.
* A wider (8-lane) form gains nothing: it is load/ALU bound, not latency bound.
* From DRAM every option, the digest, memcmp and memcpy alike, is bandwidth bound.
* The tree's own detiler (`victory_formats::texture::Layout::detile`, linked from the tree) into ordinary memory on the same VM measured **14.3 GB/s** (BC7 1024², SW_64KB_S, 0.070 ms/MB) and **10.8 GB/s** (RGBA8 1024², SW_4KB_S). The XOR modes (`_X`) need the pipe configuration that victory-gpu sets, so they were not measured standalone.

### 1.4 How often the guarded path rehashes **[V]**

| What | Value | Where |
|---|---|---|
| `HASH_EVERY` | 8 frames, staggered by `start>>16` | texture.rs:1325 |
| `HOT_FRAMES` | 64: every check, from the first check | texture.rs:135 |
| `blind_hot_frames` | 1,024 after an unseen change (`VICTORY_VIDEO_HOT_FRAMES`) | texture.rs:146 |
| `turn_once` | default on (T-3: "hashed 34-44 → about 7.5 MB a frame") | CHANGES.md:517 |

T-0 found "all of the 34-44 MB a frame were turn hashes, none written by the guard's account". That means **hashing only the written parts (T-1) would save nothing** for the guarded path (CHANGES.md, "Measured or found").

### 1.5 Where the bytes land **[V]**

* Staging buffers come from `crate::pool::staging`, which takes 16 MB blocks from `host.upload_buffer` = **`D3D12_HEAP_TYPE_UPLOAD`** (host.rs:8967-8972). That is write-combined, uncached CPU memory.
* The tree already has a CPU write-back custom heap (`shared_buffer`: `D3D12_HEAP_TYPE_CUSTOM`, `CPU_PAGE_PROPERTY_WRITE_BACK`, `MEMORY_POOL_L0`, host.rs:9784-9790). Shadows use it; texture staging does not.
* The brief's naixue2233 finding is that CPU writes into card-visible WC staging top out at about 4.1 GB/s regardless of thread count. The detile comment's about 0.07 ms/MB (about 15 GB/s) disagrees, so which ceiling applies on the user's PC must be measured (section 4, item C).

### 1.6 Counters already in the tree for splitting the time **[V]**

* `"texture refreshes per frame, all threads: {all} ms, of them {own} ms waiting for a texture another thread is refreshing, {asking} ms asking the write watch and the guards, {still} ms waiting for title memory to hold still …; the rest is reading, hashing and detiling"` (host.rs:9186-9193).
* `"textures hashed per frame, by why: …"` (`HASHED_WHY`, host.rs:9195).
* copystat `TexWatched`, `TexHashed` and `TexChanged` MB (copystat.rs:1218-1220): the bytes read whole because of a write-watch write, the bytes hashed, and the bytes changed.
* The frame line's `texture_ms`/`texture_mb` (`PREPARING[2..3]`, host.rs:9149) are wall time on the submitting thread for wide calls (host.rs:8513-8519 subtracts the threads' sum and adds elapsed time).

**A first step needs no code:** read these four from one settled-world run.

* `TexWatched` MB times about 0.15-0.25 ms/MB (RPM copy plus WC detile) is the watched-texture thread time.
* `HASHED_WHY` total times about 0.03 ms/MB is the hash time.
* "asking" and "still" are the write-watch and remap waits.

These tell exactly how much of the 13.9 ms is texture work and how much is shadow (`Self::update`) work. Both share the same `wide_each` and the same "refreshes of copies" span.

---

## 2. "Did these N bytes change?": the fastest options

| Option | Throughput, where measured | Source | Fit here |
|---|---|---|---|
| **Our `digest`** | about 20-22 GB/s at 2.3 GHz (this session); about 40 GB/s expected at 5 GHz **[I]** | texture.rs:759, scratchpad/bench08 | already in the fast class |
| XXH3 (AVX2) / XXH128 (AVX2) | 59.4 / 57.9 GB/s; SSE2 31.5 / 29.6; memcpy from RAM 28.0 for reference (i7-9700K, clang -O3) | https://github.com/Cyan4973/xxHash (README "Benchmarks") **[V]** | ≤1.5x over ours in cache; equal from DRAM |
| rapidhash | 68 GB/s against xxh3's 78 GB/s on a Ryzen 9700X for 16 KB-2 MB inputs (unrolled) | https://github.com/Nicoshev/rapidhash README **[V]** | ours is a 4-lane cousin |
| gxhash64 (AES-NI) | 48,920 MiB/s in smhasher (Ryzen 5 3350G); README: fastest, `hybrid` VAES+AVX2 for large inputs | https://github.com/rurban/smhasher README; https://github.com/ogxd/gxhash README **[V]** | needs AES target features; "oob UB" noted by smhasher |
| MeowHash (AES-NI) | 29,970 MiB/s (smhasher, same machine) | smhasher README **[V]** | no gain |
| xxh3 / xxh128 in smhasher | 14,867 / 12,520 MiB/s (3350G, not the AVX2 build) | smhasher README **[V]** | |
| wyhash / rapidhash in smhasher | 22,640 / 21,514 MiB/s | smhasher README **[V]** | ours is this family |
| ahash64 | 9,863 MiB/s | smhasher README **[V]** | slower |
| blake3_c | 1,298 MiB/s single-thread in smhasher; 0.27 ms/MB (3.7 GB/s) in our tree's comment | smhasher; texture.rs:757 **[V]** | El1xr still uses it |
| `memcmp` against a kept copy | 57-79 GB/s in L2 and 6-10 GB/s from DRAM here (reads 2x bytes), and it keeps a second copy of every texture | this session **[V]** | no better than hashing; costs RAM (the tree dropped per-texture copies, texture.rs `READ` comment) |
| Hash only the pages the write watch reported, with per-page hashes combined | proportional to dirty pages | T-0/T-1 in CHANGES.md **[V]** | **nothing to gain**: hashed bytes are all turn hashes of *unwritten* textures, and written (watched) textures are not hashed at all |
| Sampled hashing | Dolphin: `SafeTextureCacheColorSamples` default 128 samples per texture (GraphicsSettings.cpp, `GetHash64(..., samples)` strides the data). Cemu: 32 samples for compressed or GPU-written textures (`_quickStochasticHash`). El1xr: `VICTORY_TEXTURE_HASH_SAMPLED=<frames>`, a sample at each look and a full hash every N | Dolphin Hash.cpp:337 and TextureCacheBase.cpp:1464; Cemu LatteTextureCache.cpp:24-108; El1xr texture/blind_hash.rs **[V]** | cuts the 7.5 MB of turn reads, but can miss a change for N frames |
| GPU hash or compare | the tree already runs hash and compare passes on the card for shader-written memory | brief; host.rs `CARD_PASSES` **[V]** | for textures it would need the raw bytes on the card first (section 4, item F) |

**Conclusion [I]:** the hash function is not worth changing. Throughput is bandwidth bound, and only about 7.5 MB a frame is hashed. The worthwhile targets are the **bytes that are read and detiled whole**, and the long single jobs.

---

## 3. What emulators do

| Emulator | How it detects change | Where it detiles | Verified detail |
|---|---|---|---|
| **Xenia** (Xbox 360) | Page watches on a **shared memory** buffer on the card that mirrors guest memory. `SharedMemory::RequestRange` uploads **only invalidated pages** (`D3D12SharedMemory::UploadRanges`: memcpy into an upload pool, then a copy into the card buffer). Texture `WatchCallback`s mark base and mips outdated. | **On the GPU**. `D3D12TextureCache::LoadTextureDataFromResidentMemoryImpl` picks a `load_pipelines_[load_shader]`, binds `shared_memory.GetGPUAddress()` as the source, dispatches into a scratch UAV buffer, then `CopyTextureRegion` into the texture. Shaders: `src/xenia/gpu/shaders/texture_load_*.cs.xesl`. The CPU's only per-texture work is copying dirty pages linearly. | texture_cache.cc:606-680; d3d12_texture_cache.cc:1597-1957; shared_memory.h:76-140; d3d12_shared_memory.cc:318-345 (https://github.com/xenia-project/xenia) **[V]**. No speedup figure found. |
| **RPCS3** (PS3) | Page protection of "sections" (`ro`/`no_access`); faults flush or unprotect overlapping sections. | **GPU deswizzle plus byteswap compute** (`cs_deswizzle_3d`, `gpu_deswizzle_sections_impl`) when a subresource is ≥1,024 bytes (`supports_hw_deswizzle = image_linear_size >= 1024`). It can run on an async transfer queue (`upload_contents_async`, `AsyncTaskScheduler`). | rpcs3/Emu/RSX/VK/VKTexture.cpp:913-961, 1160-1200, 1262-1385; RSX/Common/texture_cache.h (https://github.com/RPCS3/rpcs3) **[V]** |
| **Dolphin** (GC/Wii) | Hash of texture memory: CRC32 SSE4.2 in 4 lanes, **sampled** (128 samples by default; 0 = "safe", the whole texture). Hash maps reuse identical textures at other addresses. | CPU `TexDecoder_Decode` by default. Optional **GPU texture decoding** (`DecodeTextureOnGPU`: `UploadTexelBuffer`, then a compute decode shader, then a copy into the texture). | Common/Hash.cpp:337-441; VideoCommon/TextureCacheBase.cpp:1392-1476, 1650-1680, 2910-2975; GraphicsSettings.cpp (`SafeTextureCacheColorSamples`, 128) (https://github.com/dolphin-emu/dolphin) **[V]** |
| **PCSX2** (PS2) | XXH3 over 256-byte GS blocks (`BlockHashAccumulate`). A "hash cache" keyed by content. Comment: "unswizzling is faster than hashing", so they expand, then hash. | CPU (`rtx` readTexture) | pcsx2/GS/Renderers/HW/GSTextureCache.cpp:9246-9300 (https://github.com/PCSX2/pcsx2) **[V]** |
| **Cemu** (Wii U) | Hash **once a frame at most** (`lastDataUpdateFrameCounter`). Stochastic hash: 32 samples for compressed or GPU-updated textures (`LatteTC_SwitchToLightHash`), fuller hashes for small ones. | CPU untile through LatteAddrLib (`LatteTextureLoader.cpp`) | Cafe/HW/Latte/Core/LatteTextureCache.cpp:24-275 (https://github.com/cemu-project/Cemu) **[V]** |
| **Vita3K** (Vita) | XXH3 of the **first mip only** ("assume no game would modify other mips … without modifying the first one"). At most once per `hash_generation`. Textures of ≥4 host pages use **page protection, not a hash** (`hashless_texture_cache`, `add_protect … ReadOnly`, a callback sets `dirty`). | CPU | vita3k/renderer/src/texture/cache.cpp:41-66, 775-883 (https://github.com/Vita3K/Vita3K) **[V]** |
| **yuzu** (Switch) | Memory tracking flags textures dirty on CPU writes (Texture Cache Rewrite) | **GPU block-linear unswizzle** (`block_linear_unswizzle_2d/3d.comp`, `util_shaders.BlockLinearUpload2D`) and **GPU ASTC decode**, added together in PR #5927 "astc-compute" (ameerj) | commit mirror https://git.morozoff.pro/aiden/yuzu/commit/5ee669466fcebd2258229ed6bfe6b5e5529e0200 (via search summary **[V-partial]**). Upstream is gone; yuzu-mirror.github.io and git.suyu.dev were not reachable from this session. |
| **Ryujinx** (Switch) | Region or page handles per texture group (`TextureGroup`, partial sync per layer and level), `SynchronizeFull` | CPU (`LayoutConverter`, `ConvertToHostCompatibleFormat`, with SIMD); unsupported formats decoded on the CPU | Via search summaries only (https://github.com/Ryujinx/Ryujinx/pull/2971; mirror mentions of PR #3745) **[V-partial]**. Whether `SynchronizeFull` skips the upload by content hash (XXHash128) I could not verify **[M]**; the mirror hosts are blocked here. |

**Which ones detile on the GPU:**

* Xenia: always.
* RPCS3: subresources ≥1 KB.
* yuzu: block linear and ASTC.
* Dolphin: optional.
* El1xr: `VICTORY_GPU_DETILE=1`, off by default; see below.

None of the pages I could reach published a CPU-ms speedup for GPU detiling specifically.

### Forks

* **El1xr `VICTORY_GPU_DETILE=1`** (off by default), file `third_party/victory/crates/victory-gpu/src/texture/gpu_detile.rs`. It is a port of fxceless/victory-fork `3461f52faa` (`gpudetile.rs`) **[V]**:
  * The staging buffer holds the title's bytes as laid out ("one plain copy"), plus a level mask and the layout's pattern tables.
  * A prelude compute shader (one thread per 32-bit word, `ByteAddressBuffer` to `RWByteAddressBuffer`) detiles into a buffer in card memory, and the prelude copies read from it.
  * It is exact: it is tested byte for byte against the CPU detiler.
  * **It covers no pipe or bank XOR modes** ("every mode it covers without pipe or bank XOR (linear, S, D, thin and thick)"; `Fallback::Mode`). RDNA2 titles mostly use `_X` modes (SW_64KB_R_X/S_X/D_X, texture.rs `Swizzle`) **[I]**, so with the switch on, most of this title's textures may still detile on the PC. Its `line()` counts the fallbacks.
  * The PC still does the write-watch asking, reading, hashing and the plain copy into WC staging. **So it saves the address arithmetic, not the write of the bytes into staging.**
* **El1xr `VICTORY_TEXTURE_HASH_BEHIND=1`** (texture/hash_behind.rs) **[V]**:
  * The turn "looks" go to threads of their own. The check carries on as if the texture were unchanged. A found change makes the next check read it whole: "a missed write shows at most one check later".
  * El1xr measured: "33 joins a frame, 204 textures, 4.4 ms of check time on the threads and 3.2 ms of the submitting thread at the joins, of which the looks were 48 textures, 16.8 MB and 3.2 ms; they found no change."
  * That was with blake3. In our tree (digest plus TURN_ONCE, about 7.5 MB) the same looks should cost about 0.3-0.5 ms **[I]**.
* **El1xr `VICTORY_TEXTURE_HASH_EVERY` / `_HASH_SAMPLED`** (texture/blind_hash.rs) **[V]**: "Batch 3 … found 0-3 such changes a run, all in the streaming window, while these reads were 15-60 MB and 3-19 ms a frame (all threads) there and 16 MB and 3.5 ms settled, a third of the texture refreshes' time."
* **VIctory-lap** **[V]**:
  * README: "Textures hashed again only every 64th frame | 20.7 | about 22" (boat mission).
  * Its code comment: "At the title's boat mission the turns hashed 35 MB a frame and found no change the guard had not seen, run h7". The default in code is still 8 (texture.rs:1305-1317).
  * It has **no `turn_once`** (grep: 0 hits). Its 35 MB a frame equals our pre-T-3 34-44 MB.

---

## 4. Recommendations for this tree (ranked by expected submitting-thread ms)

The base figures are refreshes at 13.9 ms of the submitting thread a frame across about 900 working refreshes, shared with shadow updates. The split between textures and shadows is not in the brief: get it from the four counters in section 1.6 first. The ms figures below are per MB of watched-texture bytes and must be multiplied by the `TexWatched` MB a frame.

### A. Detile only the written 64 KiB blocks of write-watched textures **[I]**

*Where:* `Staging::refresh_timed`, watched branch (texture.rs:1282-1296), and `Staging::detile`/`Layout::detile`.

*How:*

1. `crate::watch::writes` already returns `written: &[(page, asking)]`. Map the written 4 KiB pages to the layout's blocks (`Layout.alignment`, 64 KiB for SW_64KB_*).
2. For each written block, find its (mip, slice, block-x, block-y) by inverting `row()`/`column()`, or with a block-to-tile table made once per layout. Mip-tail blocks hold all tail mips.
3. Copy only those blocks' bytes (one `copy_mapped` per run of blocks), then detile only those tiles' rectangles into the staging buffer, which keeps its other contents because staging persists per texture.
4. Upload only those boxes (`CopyTextureRegion` with a `D3D12_BOX`), or the whole texture as now.

Pipe and bank XOR only permutes addresses *within* a block, so a block still holds exactly one tile's elements and the mapping stays rectangular (addrlib).

*Saves:* for a texture with k of B blocks written, (1 − k/B) of its read, detile and upload. For streamed or atlas textures with a few blocks written per frame, that is most of the `TexWatched` cost.

*Picture risk:*

* A wrong block-to-tile mapping (test it against the full detile byte for byte, as gpu_detile's tests do).
* `once`/new staging buffers must still fill whole.
* Levels on demand (`held` mask) must be re-judged as now.
* A write-watch page partly outside the texture.

The source names this shortcut itself, at texture.rs:13.

### B. Split one big texture refresh into several jobs **[I]**

*Where:* `refresh_front` (host.rs:8405) and `refresh_textures` (host.rs:8517). Make `Staging::refresh` return "pieces": after the read (and hash), detile each subresource, and mip 0 by bands of block rows, as separate `wide_each` items writing disjoint staging ranges. The join stays where it is, so ordering does not change.

*Saves:* the long pole. If the largest texture job is L ms and the others balance out, the flush drops by up to L·(1 − 1/threads), capped at threads + 1 = 3-7. A 16 MB BC7 4K texture with mips at about 0.15-0.25 ms/MB is 2.4-4 ms on one thread; split, it is 0.5-1 ms. That is up to about 2-3 ms in frames with one such texture, and 0 when no big texture changes.

*How to tell:* the timeline span "a texture's refresh" (texture.rs:1258) shows long single spans inside "refreshes of copies".

*Risk:* none to the picture; the same bytes. The hash must run once, before the split.

### C. Staging in CPU write-back memory, or at least a measurement **[I]**

*Where:* `pool::staging` / `Host::upload_buffer` for texture staging (pool.rs:377, host.rs:8967).

*How:* use the existing `shared_buffer` heap (CUSTOM, WRITE_BACK, L0) for staging blocks. Copies from it into textures are legal. The card reads over PCIe either way.

*First, measure:* extend the tree's own `#[ignore]` test `cold_texture_costs` (texture.rs:2228-2275), which already times "detiled into upload memory" and "copied into upload memory", with the same two into a `shared_buffer`. Run it on the user's PC.

*Saves:* if the 4.1 GB/s WC ceiling (naixue2233) holds for UPLOAD on the user's driver, the detile drops from about 0.24 ms/MB to about 0.07-0.1 ms/MB, roughly 60%. If the test shows about 15 GB/s into upload memory (the hash comment implies about 0.07 ms/MB), the gain is small.

*Risk:* none to the picture. The card's copy from WB memory may be a little slower (snooped reads). RAM use is the same.

### D. Read write-watched textures in place when committed **[I]**

*Where:* texture.rs:1288-1292. The read goes through `copy_mapped` (`ReadProcessMemory`) "which stands unmapped pages: memory of big pools is too slow to ask page by page". Since then `committed()` asks `QueryWorkingSetEx` for up to 256 pages at once (texture.rs:1703-1773), which is fast.

*How:* take `title_memory_reading`, call `committed(self.memory, size)`, and on true detile straight from `from_raw_parts(self.memory, size)`, as the guarded path already does at texture.rs:1429-1431. On false, use `copy_mapped` as now.

*Saves:* one full copy of the texture, plus a syscall: about 0.07-0.1 ms/MB at 10-15 GB/s.

*Risk:* the lock must be held across the detile, which the guarded path already does. It adds `committed` queries, but those are cheap now.

### E. Turn looks: interval and behind **[V]** (numbers) / **[I]** (estimate)

* **`HASH_EVERY` 64.** Make it a switch (`VICTORY_TEXTURE_HASH_EVERY`, as VIctory-lap and El1xr have) and A/B it.
  * Here it moves about 7.5 → about 1 MB a frame: ≤0.2-0.3 ms of thread time, most of it on helpers. The submitting thread saves only its share at the join.
  * VIctory-lap's +1.3 fps does **not** carry over, because it came from 35 MB without `turn_once`.
  * *Risk:* a texture written only through another view is first caught up to 64 frames late, not 8. The 64-frame hot start and the 1,024-frame `blind_hot` after a find soften this. El1xr's batch-3 found 0-3 such changes a run, all while streaming.
* **El1xr hash-behind** (texture/hash_behind.rs) takes the looks off the critical path entirely. Its 3.2 ms figure was blake3 at 16.8 MB; here it would be about 0.3-0.5 ms. It is worth porting only if the counters show turn looks on the submitting thread's joins.
* **Sampled looks** (El1xr `HASH_SAMPLED`; Dolphin and Cemu sample by default) save the same bytes again, with a correctness risk of missing a change for up to the full-hash interval. Lower priority.

### F. Longer term: detile on the card from a card-side mirror (the Xenia model) **[I]**

* Upload only written pages, linearly, into a card-side copy of texture memory. The shadows already do this for buffers (`Shadow::update`/`copy_stale`, page by page, into WB shared buffers).
* Detile in a prelude compute pass, as El1xr's `gpu_detile.rs` does, but **reading the shadow, not a per-texture staging copy**, and **with the XOR modes added** (they are all in `victory_formats::texture` already, so the pattern tables just need the XOR term).
* The CPU's per-texture cost becomes "copy the dirty pages", which is often 0-a few blocks. Detile and full-texture writes leave the submitting thread and the helpers.
* With the card reading title memory directly (Kelvaroq, research question 6), even that copy goes.
* *Risk:* a texture-shader path that every texture uses; a cold-cache and pipeline cost of a few shaders; it must be exact byte for byte (El1xr's tests are the model). Card time: detile on an RTX 5070 runs at VRAM bandwidth, far below 1 ms for tens of MB.

### G. Not worth doing

* **A faster hash** (xxh3, gxhash, rapidhash): ≤0.1 ms. Ours is already in that class and bandwidth bound.
* **Hashing per dirty page** for guarded textures: T-0 showed none of the hashed bytes are guard-written.
* **Skipping the hash for textures written only by the card:** host-written textures are already handled through `HOST_WRITTEN` in `upload_from` (texture.rs:817), not by refresh hashing.

---

## 5. What still needs a run on the user's PC

1. One settled-world 23 s phase with the four counters (section 1.6), to split the 13.9 ms into texture and shadow, and texture into watched-read/detile, hashing, asking and remap waits.
2. `cold_texture_costs` with a WB-heap variant (item C), to settle whether WC writes are 4 or 15 GB/s there.
3. A timeline (`VICTORY_TIMELINE`) of 5 world frames, to find whether a single "a texture's refresh" span sets the flush length (item B).
4. The swizzle-mode census of staged textures, to tell how many are `_X`. This settles whether El1xr's GPU detile, without XOR, would cover anything.

## Sources

* Local: crates/victory-gpu/src/texture.rs (13, 100-160, 400-460, 755-801, 1255-1560, 1703-1790, 2228-2275), host.rs (8278-8519, 8624-8700, 8818-8830, 8967, 9140-9215, 9784-9790), shadow.rs (1702-1783, 3894-4112), pool.rs (320-400), crates/victory-formats/src/texture.rs (633-808), CHANGES.md (517 and "Measured or found"), docs/settings.md (220).
* Measurements: (local scratch folder) (the tree's `digest` and `Layout::detile`, Xeon 2.3 GHz VM).
* xxHash benchmarks: https://github.com/Cyan4973/xxHash (README)
* smhasher table: https://github.com/rurban/smhasher (README; default machine AMD Ryzen 5 3350G)
* gxhash: https://github.com/ogxd/gxhash (README)
* rapidhash: https://github.com/Nicoshev/rapidhash (README)
* Xenia: https://github.com/xenia-project/xenia — src/xenia/gpu/texture_cache.{h,cc}, d3d12/d3d12_texture_cache.cc, shared_memory.h, d3d12/d3d12_shared_memory.cc, shaders/texture_load_*.cs.xesl
* RPCS3: https://github.com/RPCS3/rpcs3 — rpcs3/Emu/RSX/VK/VKTexture.cpp, RSX/Common/texture_cache.h
* Dolphin: https://github.com/dolphin-emu/dolphin — Source/Core/Common/Hash.cpp, VideoCommon/TextureCacheBase.cpp, Core/Config/GraphicsSettings.cpp
* PCSX2: https://github.com/PCSX2/pcsx2 — pcsx2/GS/Renderers/HW/GSTextureCache.cpp
* Cemu: https://github.com/cemu-project/Cemu — src/Cafe/HW/Latte/Core/LatteTextureCache.cpp, LatteTextureLoader.cpp
* Vita3K: https://github.com/Vita3K/Vita3K — vita3k/renderer/src/texture/cache.cpp
* yuzu GPU unswizzle and ASTC: https://git.morozoff.pro/aiden/yuzu/commit/5ee669466fcebd2258229ed6bfe6b5e5529e0200 (search summary)
* Ryujinx: https://github.com/Ryujinx/Ryujinx/pull/2971 (search summary only)
* El1xr: https://github.com/kylepelham/El1xr — third_party/victory/crates/victory-gpu/src/texture.rs, texture/gpu_detile.rs, texture/hash_behind.rs, texture/blind_hash.rs; README line 69
* VIctory-lap: https://github.com/ReZOnGithub/VIctory-lap — README "What was tried for speed" table; crates/victory-gpu/src/texture.rs:1305-1317
* Not reachable from this session: yuzu-mirror.github.io, git.suyu.dev, git.dawidpotocki.com (Ryujinx mirror). They would need to be allowed in the session's network settings.
