# Research question 6: letting the card read title memory directly instead of the CPU copy loop

Date: 2026-11-28. Labels used below:

- **[verified]**: I read the code or page myself.
- **[snippet]**: taken from a search-engine snippet. These sites could not be fetched from this session: learn.microsoft.com, developer.nvidia.com, devblogs.microsoft.com, therealmjp.github.io (I read its HTML through raw.githubusercontent instead) and the port tracker's site. All failed with "host not in the session's allowed network domains".
- **[inferred]**: my own reasoning or estimate, not measured.

## TL;DR

1. **Kelvaroq's "unified memory" layer has not been released.** The README says the public build "still uses the copy loop". The new layer (in testing) is not public: game memory is kept in VRAM behind GPU page tables, aliases included, and only CPU-touched pages are moved. There is no branch for it; `main` is the only branch. The figure ">100 MB → <8 MB copied per frame in the first scenes" is self-reported and has no protocol behind it. What *is* public is patch `native/patches/0063-uma.patch` (opt-in `VICTORY_UMA=1`). It does three things:
   - places small read-only private title buffers in place (`OpenExistingHeapFromAddress1`);
   - makes the page pool openable in committed slabs (`PoolCommit`, `VICTORY_UMA_POOL_COMMIT_MB`=8192) and opens them with `OpenExistingHeapFromFileMapping` (at most 256 MiB open, `VICTORY_UMA_POOL_OPEN_MB`);
   - points the raw-address **directory** (`memory.rs`, the same module this tree has) and constant-buffer views at those slabs, for submissions with no GPU writes.

   This matches the README's "64 M of 115 M lookups found directly in the game's memory". [verified]
2. **Our tree already has most of the low-level machinery.** It is in `crates/victory-gpu/src/inplace.rs`:
   - `VICTORY_INPLACE` stage 1 (windows) and stage 2 (title buffers);
   - a hardware probe (`VICTORY_INPLACE_PROBE`) and a census;
   - `Shadow::placed` (a copy that is title memory);
   - `beside()`, our own never-guarded view of a page-pool section.

   It is **off**, and stage 2 is documented as unsafe with late wait / the relay, which are **on by default**. View memory (the page pool, where textures and the title's 174 MB graphics heap live) is refused, because xmem makes the pool `SEC_RESERVE`. No in-game measurement of `VICTORY_INPLACE` is recorded in the tree. [verified]
3. **Shaders should not read title memory over the bus.** Three measurements agree:
   - El1xr measured that in-place reads are not cached in the card's L2: streaming runs at 0.91×, but the same 64 KiB read 16 times is 25× slower.
   - The skinning list in this tree went from 50.5 to 4.5 ms when big title buffers moved to VRAM (`cards`, run 75).
   - Microsoft's own docs call these heaps "diagnostic" and say they "preclude many optimization opportunities".

   The useful role for in-place memory is as a **DMA / compute source**: the card copies the title's dirty pages into its VRAM copy itself, so the submitting thread copies nothing. [verified sources, inferred conclusion]
4. **Recommended path** (§5):
   - **(A)** Replace the CPU memcpy in `send::take` with a copy-engine snapshot into a VRAM send ring. This needs no in-place heap. Estimate: about **3 ms** off the submitting thread, and about 5 ms less card time on up-copies.
   - **(B)** Open the 174 MB graphics heap through our own view (`beside`, as El1xr's `port.rs` does). Then move the carded copies' "changes-only" refresh onto the card: one compute pass per copy over the dirty page list compares title, last-sent and card side. Estimate: a further **2–6 ms**, plus 0.5–2 ms from recording fewer hash passes.
   - **(C, later)** Detile textures on the GPU from page-pool slabs.

   Write watch / guards are **still needed** to say which pages changed. Without them the card would have to read the whole 174 MB heap on every submission (≈9 ms of PCIe per pass).

## 1. Kelvaroq (stellarr-studio/kelvaroq) and the tracker

Sources:
- [README](https://github.com/stellarr-studio/kelvaroq/blob/main/README.md), [RELEASE_NOTES](https://github.com/stellarr-studio/kelvaroq/blob/main/RELEASE_NOTES.md), [documentation.md](https://github.com/stellarr-studio/kelvaroq/blob/main/documentation.md) (French), [patches](https://github.com/stellarr-studio/kelvaroq/tree/main/native/patches), [issues](https://github.com/stellarr-studio/kelvaroq/issues), [branches](https://github.com/stellarr-studio/kelvaroq/branches/all).
- Local copies are in `scratchpad/research/kelv/`. [verified]

**What it is.** An "Xbox Series compatibility runtime" built on VIctory plus victory-fork, pinned to `f85101b` with patches 0000–0064 applied. It is made with "Moon AI" by Stellarr Studio SAS. It has 54 commits on `main`, its only branch, last updated 2026-11-27. It has 28 open issues; none are about the memory layer.

**Public status.**
- About 10 fps in the prologue at 4K on an RTX 5080. The heavy-frame median is 108.5 ms (patches 0044–0048).
- An external 36-minute run on a 4090 averaged 10 fps.
- The README says: "The figures below are those of the current public build", and "the public build stays on the current engine while the new layer is tested".

**Claims about the new layer** (README updates of 26–27 Nov 2026):
- "the memory copied every frame fell from over 100 MB to under 8 MB" in the first scenes;
- "the GPU found ... about 64 million of 115 million lookups directly in the game's own memory instead of a copy";
- the new layer "gives the GPU the game's memory where the console has it, in video memory behind the card's own page tables, and moves only the pages the processor really touches";
- "22 ms of GPU work per open-world frame ... with the game's data in video memory";
- "Loading screens and the intro locked at 30 fps on the new direct memory path".

None of these comes with a reproducible protocol or a public build.

**What is public: `native/patches/0063-uma.patch`** (85 KB). It adds `host/uma.rs`, `inplace/pool.rs` and `memory/pool.rs`, and touches `inplace.rs`, `shadow.rs`, `tiles.rs` and `xmem.rs`. [verified]

Switches:
- `VICTORY_UMA=1` (master switch, off by default);
- `VICTORY_UMA_PRIVATE` (default on under UMA);
- `VICTORY_UMA_PRIVATE_CBV`;
- `VICTORY_UMA_POOL`, `VICTORY_UMA_POOL_RAW`, `VICTORY_UMA_POOL_CBV`;
- `VICTORY_UMA_POOL_OPEN_MB` (256), `VICTORY_UMA_POOL_COMMIT_MB` (8192).

How it works:
- **Private reads.** "Approach after XCL f3b15b9: bind a buffer over committed title pages. The census found private buffers small enough to keep in system memory." Only *declared small read-only* buffers get a permanent in-place binding (`place_for(.., read_only)`).
- **Ordering rule.** A CPU step that writes title memory which an in-air list reads directly blocks on that flight. `blocked_by` was extended: `if recording.direct.values().any(|(_, from, to)| touches(written, from, to)) { return Some(WHY_READ) }`.
- **The pool.**
  - xmem reserves commit in slabs (`PoolCommit::reserve`, so "Windows charges a pagefile section until its last owner lets go").
  - Each committed section is opened with `OpenExistingHeapFromFileMapping` and one buffer is placed over it (`pool::lookup`).
  - Opening is capped at 256 MiB because "The hardware probe charged the entire section to shared GPU memory".
- **Directory publishing.** The raw-address directory gets up to 64 extra slots naming whole sections. For read-only submissions, a directory entry is repointed to `(section slot, physical offset)`. This is published "under the submission lock after earlier directory readers finish" (`uma::prepare_directory` calls `host.settle(submitted, WHY_READ)` first). This is the "lookups found directly in game memory" figure.
- **Detached constant-buffer fills** are bound straight to the pool's physical offset, or to a private page (`uma::bind_constants`).

Patch 0039-rebar-copies goes the other way: read-only windows and buffers go into a `GPU_UPLOAD` (ReBAR) buffer that the CPU fills at submission. That is the CPU write-combined path; naixue2233 found it caps at about 4.1 GB/s.

Kelvaroq's own diagnosis ([documentation.md](https://github.com/stellarr-studio/kelvaroq/blob/main/documentation.md) "Reste à construire"):
- the CPU side is the limit at about 120 ms: 80 ms of waits, about 55 ms of title-memory copies, about 30 ms of copy-back;
- they propose "lazy coherence", where GPU writes stay on the card and come back only on a CPU access fault.

**The port tracker** could not be resolved from this session and was not read. Kelvaroq's README cites it: "Ranked #1 of 44 projects ... check of 25 November 2026".

**XCL** (xcl-dev/xcl). Kelvaroq's 0063 credits it ([commit f3b15b9](https://github.com/xcl-dev/xcl/commit/f3b15b9), "Title memory above 4 GB: UMA in up to four 4 GiB windows"; `crates/xcl/src/gpu/uma.rs`, `HANDOFF.md`). [verified]
- It keeps the title's graphics memory in fully committed `VirtualAlloc` regions opened with `OpenExistingHeapFromAddress` ("coherent windows"). Translated shaders address them through raw 40-bit addresses.
- Measured on an RX 9070: "a reservation with partial commit is rejected; up to 4095 MiB works (exactly 4 GiB is rejected), opening 4 GiB takes ~0.5 s".
- PR #40 then moved title graphics memory into **VRAM "sparse windows"**: 4 GiB reserved buffers whose 64 KiB tiles are mapped onto VRAM heaps as pages are committed.
  - CPU writes (write watch) are uploaded before each `ExecuteCommandLists` as "only the 64-byte chunks that changed (hashes of what was sent), so what the GPU wrote on the same page is not overwritten".
  - GPU writes are not copied back.
  - In XDefiant's menu this costs about 0.8 ms per submit for the write-watch scan over about 2 GB of tiles, plus about 0.3 ms of uploads.
  - "tiles mapped onto heaps opened from file mappings removed the device (do not try again)".
- `HANDOFF.md` also confirms that `OpenExistingHeapFromFileMapping` works for `SEC_COMMIT`, while "SEC_RESERVE sections are refused (E_INVALIDARG) even when every page is committed — a heap always costs its full commit".

## 2. Other forks with direct reads (verified by reading their `inplace.rs` / `port.rs`)

I fetched each file from raw.githubusercontent and diffed it against ours. Files are in `scratchpad/research/forks6/`.

| Fork | What it adds | Default |
|---|---|---|
| **El1xr** (kylepelham/El1xr, `third_party/victory/crates/victory-gpu/src/port.rs`) | **"Renderer port #1"** (`VICTORY_PORT_CONSTANTS=1`): the title's 185 MB reservation below 4 GiB, one stretch of one section (the 174 MB buffer at 0x34e10000 is in it: the constants ring plus the skinning heap), is mapped again at our own address and opened with `OpenExistingHeapFromAddress1`. Title buffers and windows in it become placed buffers. "Nothing is tracked, sent up, fetched back or compared for it." The heap is opened on *our* view, so the title's own views stay free to be protected, unmapped or remapped. What it replaced: "17 MB a frame in ~600 pieces" sent up, plus about 6,000 fills a frame. Ordering: [0f10672e](https://github.com/kylepelham/El1xr/commit/0f10672ede2d18b40da28dbbad351832bbb5db50) adds `VICTORY_PORT_CONSTANTS_ORDER` (title buffer copies into in-place memory are done **on the card at their place**, and indirect arguments there are not clamped ahead) and `VICTORY_PORT_CONSTANTS_ACCOUNT` (shader writes into in-place memory go into the flights' write account, so later CPU steps wait), after avatarmanz/VIctory-7900XTX `014d52dedf` and fxceless/victory-fork `bcc542151d`. **No measured fps or ms found.** | off |
| El1xr `inplace.rs` | `VICTORY_INPLACE_WINDOWS=1`: only large sized asks (≥ 256 KiB, `VICTORY_INPLACE_WINDOWS_MIN_KB`; vertex and index streams), because "The card's reads of it are not cached in its L2 (feedcard: 0.91x streaming, 25x slower for the same 64 KiB read 16 times)". It also notes that host copies of windows were "3.1 GB of them alive in train_b5m_mem, all charged to commit a second time". | off |
| **TRIDENT** (ECHOZwei/TRIDENT) | `VICTORY_XMEM_COMMIT=1` (or a MiB cap): `XMemAllocatePhysicalPages` tries `SEC_COMMIT` and falls back to `SEC_RESERVE` on error 1455. `inplace.rs` then places buffers inside committed sections (`place_section`, `OpenExistingHeapFromFileMapping`, `VICTORY_INPLACE_SECTIONS_MB`=1024) and caps `VICTORY_INPLACE_MB` at 512 on hosts with ≤ 32 GiB. Section buffers are allowed with late wait only with `VICTORY_INPLACE_SECTION_BUFFERS=1`. | off |
| **naixue2233** | `blocks_waiting()`: with `VICTORY_INPLACE>=2` it **turns late wait and the relay off**, because "with title buffers in place the flights' rules cannot see what shaders write". | off |
| VIctory-Neo, upstream trustno1-coder, tapin | Same as ours, give or take 100–150 lines. | off |
| Kajcsi | Referenced in our `1ed26e3`: in-place copies leave the refresh batch first ("a street scene scheduled thousands of such jobs there"). This suggests in-place is used in that tree; I did not open it. | ? |

**So: no fork ships direct reads on by default, and none publishes a same-run A/B in fps or submitting-thread ms.** The only public numbers are bytes (Kelvaroq >100 → <8 MB) and lookups (64 M of 115 M), both self-reported.

## 3. D3D12 and Vulkan mechanisms

### 3.1 OpenExistingHeapFromAddress / …Address1 / …FromFileMapping

Microsoft's docs, read from the [MicrosoftDocs/sdk-api source](https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/d3d12/nf-d3d12-id3d12device3-openexistingheapfromaddress.md) [verified]:

- `OpenExistingHeapFromAddress`: "Creates a special-purpose **diagnostic** heap in system memory from an address. The created heap can persist even in the event of a GPU-fault or device-removed scenario. ... It wraps the entire VirtualAlloc region. Heaps can be used for placed and reserved resources, as orthogonally as other heaps. Restrictions may still exist based on the flags that cannot be app-chosen."
- `OpenExistingHeapFromFileMapping`: the same, from a file mapping handle.
- [`D3D12_FEATURE_DATA_EXISTING_HEAPS`](https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/d3d12/ns-d3d12-d3d12_feature_data_existing_heaps.md): "**For a variety of performance and compatibility reasons, applications should not make use of this feature except for diagnostic purposes.** In particular, heaps created using this feature only support system-memory heaps with cross-adapter properties, which precludes many optimization opportunities".
- `OpenExistingHeapFromAddress1` (`ID3D12Device13`, takes address plus size): I found no Microsoft reference page. The sdk-api source has none (404). The signature is confirmed by the windows-rs bindings ([ID3D12Device13](https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/Graphics/Direct3D12/struct.ID3D12Device13.html)) [snippet] and by vkd3d-proton (below). I could not confirm which Agility SDK version introduced it. On Windows 10 19044 with the app-local SDK, check the probe line `ID3D12Device13 true/false`.

What our own probe found (`inplace.rs` header, measured on the *software* adapter; the probe exists to repeat this on the card) [verified]:
- `FromAddress` needs the base of a whole `VirtualAlloc`, with every page committed and one protection. **Opening locks every page** (256 MiB never touched: 70 ms and 256 MB of working set).
- `FromAddress1` takes any committed part, and also a committed *view of a section*.
- `FromFileMapping` needs `SEC_COMMIT` and refuses `SEC_RESERVE`. It locks nothing (256 MiB in 0.2 ms), and the heap outlives views and the handle.
- The heap is CUSTOM, WRITE_BACK, L0, shared plus cross-adapter, with 64 KiB alignment. Buffers need `ALLOW_CROSS_ADAPTER`; UAV is allowed. Textures must be row-major with one mip level.
- **Tile mappings into such a heap remove the device** (XCL saw the same).
- While an address-opened heap stands, `VirtualFree` and `VirtualProtect` on its pages fail with error 87, so they **cannot be guarded**. Write watch still works, and the probe checks this.

Kelvaroq's 0063 adds one hardware fact: opening a section "charged the entire section to shared GPU memory", so open it in slabs. [verified]

### 3.2 Alignment, residency, coherency, bandwidth

- **Alignment.** Heaps and placed resources sit on 64 KiB, the Windows allocation granularity and the console page (`K64` in `inplace.rs`). vkd3d-proton sets `D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT` for these heaps. [verified]
- **Residency.** Address-opened heaps are page-locked at open (our probe). They are not evicted, so `MakeResident`/`Evict` is not needed. They count toward the shared (non-local) segment (Kelvaroq). [verified + inferred]
- **Coherency** [inferred, standard x86/PCIe behaviour, matching how D3D12 READBACK and WRITE_BACK custom heaps work]:
  - The pages are WRITE_BACK. GPU reads over PCIe are snooped by the CPU caches, so CPU writes made before `ExecuteCommandLists` are visible without any flush.
  - The probe checks this directly ("the GPU reads ... those the CPU wrote afterwards, with no call in between") and also checks GPU-to-CPU visibility through copies and UAV stores.
  - Writes made *while* a list runs carry no guarantee.
  - Write watch does **not** see GPU DMA writes. El1xr's `told_written` marks pages written by hand after the submission.
- **Bandwidth.**
  - MJP measured an RTX 2080 (PCIe 3.0) reading SysRAM from a compute shader at about 32× slower than VRAM, about 16 GB/s, and recommends the COPY queue's DMA engine for uploads ([blog](https://therealmjp.github.io/posts/gpu-memory-pool), read via raw GitHub HTML). [verified]
  - On the user's machine (from the brief), naixue2233 measured the card copying from a shared (WRITE_BACK, L0) buffer at **19.4 GB/s**, against CPU writes into write-combined card memory topping out at **4.1 GB/s**. An in-place heap is the same kind of memory (WB, L0), so it should match the shared buffer. `probe(.., mb)` measures exactly this ("the card copies it out in X ms" for an in-place heap against "a shared buffer of today's kind").
  - NVIDIA: "L2 accesses from system memory have high latency ... preferable to hide that latency by copying the data from system memory to VRAM before the draw command is executed" [snippet, developer.nvidia.com blog on CPU-visible VRAM].
  - AMD GPUOpen: reading from UPLOAD "requires reaching out to system RAM through PCIe" [snippet].
- **D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER.** These heaps always carry it (our probe, vkd3d-proton). In vkd3d-proton it is what maps to `VK_EXT_external_memory_host` (below). The [ResourceHeaps spec](https://github.com/microsoft/DirectX-Specs/blob/master/d3d/ResourceHeaps.md) limits sampling and rendering of cross-adapter textures to "a non-mipped array of subresources ... pitch-linear/row-major". So **tiled console textures cannot be placed there**; they must be detiled into a real texture. [verified]

### 3.3 Vulkan analog and how emulators use it

- **vkd3d-proton** implements all three calls on top of `VK_EXT_external_memory_host` ([libs/vkd3d/device.c](https://github.com/HansKristian-Work/vkd3d-proton/blob/master/libs/vkd3d/device.c), `d3d12_device_OpenExistingHeapFromAddress1`; [heap.c](https://github.com/HansKristian-Work/vkd3d-proton/blob/master/libs/vkd3d/heap.c): "OpenExistingHeapFrom* maps to D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER, which in turn maps to VK_EXT_external_memory_host"). [verified]
  - It forces `D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS`, WRITE_BACK, L0.
  - `FromAddress` checks `AllocationBase == address`, that all pages are committed, and that there is a single protection region, then calls `Address1` with the region size.
  - `FromFileMapping` maps the whole view and opens that.
  - Without the extension it falls back to an ordinary heap (FIXME).
  - So the Wine/Linux users (Kelvaroq issue #14) get the same path.
- **RPCS3** "passthrough DMA" ([vkutils/memory.cpp](https://github.com/RPCS3/rpcs3/blob/master/rpcs3/Emu/RSX/VK/vkutils/memory.cpp) `memory_block_host`, [VKDMA.cpp](https://github.com/RPCS3/rpcs3/blob/master/rpcs3/Emu/RSX/VK/VKDMA.cpp), [VKGSRender.cpp](https://github.com/RPCS3/rpcs3/blob/master/rpcs3/Emu/RSX/VK/VKGSRender.cpp)) [verified]:
  - It imports guest memory in **64 KiB blocks** (`s_dma_block_length = 0x10000`) as host-pointer buffers. They serve as GPU DMA sources and destinations and for "host GPU labels".
  - On NVIDIA/Windows each block is first checked with `VirtualQuery` so it does not straddle a region ("NVIDIA GPUs can disappoint when DMA blocks straddle VirtualAlloc boundaries").
  - It is turned **off** on AMDGPU-kernel Linux drivers (RADV/AMD) and on Intel.
  - Its texture uploads use GPU compute deswizzle (`cs_deswizzle_3d`) from a staging buffer, not straight from imported memory.
- **Xenia** (D3D12) keeps guest memory as a 512 MB GPU buffer kept current from watched pages, and does **all texture untiling on the GPU** with `texture_load_*_cs` compute shaders reading that buffer ([d3d12_texture_cache.cc](https://github.com/xenia-project/xenia/blob/master/src/xenia/gpu/d3d12/d3d12_texture_cache.cc), [d3d12_shared_memory.cc](https://github.com/xenia-project/xenia/blob/master/src/xenia/gpu/d3d12/d3d12_shared_memory.cc)). It is the precedent for "the card detiles from a mirror of guest memory". It does not use host import. [verified]
- I could not confirm use in yuzu, Dolphin or Cemu (the search found nothing, and the raw paths I tried returned 404).

## 4. Our tree: what `inplace.rs` already does, and what stops it doing more

### 4.1 What exists (all verified in `crates/victory-gpu/src/`)

- `inplace.rs` (1,485 lines):
  - `open()` covers all three openings;
  - `place_part()` places one UAV-capable cross-adapter buffer over the 64 KiB pages of a range;
  - `place_for(start, len, window)` is gated by `VICTORY_INPLACE` (1: windows; 2: title buffers too, except the big `cards` ones), with `VICTORY_INPLACE_MB` (4096) and `private_whole()` (one `VirtualQuery`);
  - `title_memory_freeing()` lets go of placements before the title remaps or frees;
  - the probe (`VICTORY_INPLACE_PROBE=1|2`, `_MB`) and a census of which copies could be opened (private-whole / one run of a section / scattered / holes);
  - the record of the title's views of physical pages (`title_memory_view`, `cover`, `beside`, `beside_page`, `shown_elsewhere`, `other_views`).
- `shadow.rs`:
  - `Shadow::placed()` (line ~3143): a copy that *is* title memory. "what copies does nothing (`Shadow::update`, `Shadow::gpu_writes`)", `watched = NOT_WATCHED`.
  - It is used at `lookup` for title buffers (line ~5234: `if !big && let Some(placed) = place_for(key.0, len, false)`) and for loose windows (~5558).
- `host.rs:8549`: in-place copies leave the refresh batch first (`1ed26e3`). `host/place.rs` and `card_steps.rs` skip in-place copies.
- **`beside()`**: our own writable view of a whole page-pool section, never guarded. It is the same idea El1xr's port uses to open view memory without blocking the title's protections and remaps.
- **"card buffers"** (`shadow.rs` `cards()`, on by default; `card_limits()` (16 MiB, 512 MiB) on 12 GB cards; `struct Card`):
  - Big title buffers get a VRAM side for shaders and a CPU side in `staging`, a shared WB L0 buffer.
  - Refreshes copy title memory into `staging` on the CPU.
  - `Host::card_before` (`host.rs:4527`) gathers `card_dirty`, then `send::take` copies staging into per-submission send memory (`VICTORY_SEND_OWN`, on).
  - It records `CopyBufferRegion` per range and one hash pass per range (`card_pass`, about 446 a frame), then a compare pass per declared range after the lists (about 474 a frame). It fetches differing 64 KiB pieces and merges them byte by byte against `staging` (`Shadow::card_merge`, `card_merge_relay`).
- `send.rs` already measured both alternatives to the CPU fill:
  - send memory in **card memory (BAR)**: up-copies on the card take **0.4 ms instead of 5.4 ms of a 30 ms card frame (342 copies)**, but filling it costs the submitting thread **8–9 ms instead of 3 ms (73–93 MB, run card-3 against card-1)**. Off by default.
  - So today the plain CPU fill is about **3 ms of the submitting thread**, and up-copies from system memory are about **5 ms of card time**.

### 4.2 What stops it covering more of the refresh and copy work

1. **It is off, and stage 2 conflicts with the default relay.** `inplace.rs`: "Do not combine 2 with late wait". `relay()` is on by default (`shadow.rs:962`), and that turns on late wait stage 3 (`host.rs` `late_stage`).
   - The reason: with direct shader reads, title memory is read when the card runs, while our preparation-time CPU steps (about 13,000 title buffer copies into title memory a frame, per CHANGES C11) write it for later submissions.
   - Forks handle this in three ways. naixue2233 turns the relay off. Kelvaroq blocks a CPU writer on the in-air flight (`blocked_by` → `WHY_READ`) and settles before publishing. El1xr does those copies on the card (`ORDER`) and accounts in-place shader writes (`ACCOUNT`).
2. **View memory is refused.**
   - xmem makes the page pool `SEC_RESERVE` (`victory-hle/src/modules/xmem.rs:665`, `SEC_COMMIT` only under Wine) because "the title asks for 6.1 GiB at once, which a busy host often cannot commit (error 1450)".
   - `place_for` refuses any range the views cover.
   - That excludes the **174 MB graphics heap** (El1xr `port.rs`: one stretch of one section) and **all streamed textures**.
   - Ways round it: El1xr's own-view `Address1` (no commit change, since the runtime commits each page before showing it; `beside` already maps such a view), TRIDENT's `VICTORY_XMEM_COMMIT` with fallback, or Kelvaroq's commit slabs.
3. **Shaders reading system memory are slow.** El1xr: no L2 caching, 25× slower for re-read data. `cards` exists precisely because the skinning list took 50.5 ms reading the heap over the bus and 4.5 ms from VRAM (`shadow.rs` doc on `cards()`). In place is good for stream-once data (vertex and index streams ≥ 256 KiB, small read-only constants) and as a **copy source**. It is poor for the hot heaps.
4. **Textures cannot be placed.** Cross-adapter heaps take only row-major, one-level textures, and title textures are tiled (detiled on the CPU: `texture.rs`, `victory-formats/src/texture.rs`). A direct path needs a GPU detiler reading a placed *buffer*, as Xenia does. It also needs the pool to be openable, and textures in view memory are guarded, not write-watched.
5. **Guards cannot sit on an address-opened part** (error 87). Private title memory is write-watched, so that is fine. View memory must be opened through our own view, so that the guards on the title's view keep working.
6. **No tile mappings** into these heaps, or the device is removed. In-place buffers can never be `tiles.rs` targets. Kelvaroq adds `tiles::rejects_test_heap`.
7. **Pages locked plus commit charged twice.** Address-opened parts lock all their pages, and the title cannot decommit or free them. Hence `VICTORY_INPLACE_MB` and `title_memory_freeing`.
8. **Platform**: `Address1` needs `ID3D12Device13`; check it on Windows 10 19044 with the app-local Agility SDK. RPCS3 notes NVIDIA trouble when a block straddles `VirtualAlloc` regions, so open whole allocations or our own section view.

## 5. Recommendation: in-place memory as the card's copy source, not as shader memory

The rule I recommend [inferred design, built from measured parts]:
- Shaders keep reading the VRAM side (`cards`).
- Title memory, opened in place, becomes the **source the card copies from**.
- The CPU keeps one job: saying which pages changed (write watch for private memory, guards for view memory).

The CPU stops copying bytes, and the CPU's "changes-only" comparison moves onto the card.

### Stage A: copy-engine snapshot for `send::take`. No in-place heap needed. Est. −3 ms of the submitting thread.

- **Today.** `send::take` (`host/send.rs:226`) copies each run of the carded copies' CPU sides into per-submission send memory, on the submitting thread. This is "as it was when its submission was prepared", which `send.rs` explains. It costs about **3 ms a frame for 73–93 MB**.
- **Change.**
  - For runs above `SHORT` (256 B), record `CopyBufferRegion(staging → VRAM send ring)` on a **COPY queue**, executed and signalled at submission time.
  - The direct-queue list then `Wait`s that fence and copies ring → card side, VRAM to VRAM.
  - Short runs keep the current pairs and dispatch path.
- **Ordering.** The snapshot must run before anything writes those staging bytes again. The only writers are the submitting thread (refreshes and merges of *later* submissions) and the landing thread's merges. So:
  - add a per-copy "snapshot fence value";
  - before a CPU write to a carded copy's staging, check `fence.GetCompletedValue() >= value` and wait if not.
  - The copy queue is otherwise idle and a submission's snapshot is about 1.5 MB (93 MB ÷ 64 flushes), about 75 µs at 19.4 GB/s. The expected wait is about 0, but count it.
- **Expected effect.**
  - About **3 ms off the submitting thread** (the measured CPU fill).
  - The up-copies' card time should fall from about 5.4 ms towards 0.4 ms (the measured VRAM-source case). The PCIe read moves to the copy engine and overlaps graphics.
  - The picture is unchanged: same bytes, same order. The snapshot is taken at the copy queue's run, before any later writer.
- **Where to measure.** Same-run A/B with `VICTORY_AB` on a new switch, about 23 s phases. Compare the `copies in the card's memory: taken` span and the frame ms. [inferred]

### Stage B: open the carded copies in place and run their refresh on the card. Est. a further −2 to −6 ms, plus −0.5 to −2 ms of recording.

- **Opening.**
  - For the 174 MB graphics heap (view memory, one run of one section), use `OpenExistingHeapFromAddress1` over **our own view** of the section (`inplace::beside` already maps one; El1xr's `port.rs` does the same) and place one SRV buffer over the run.
  - For carded copies in private memory committed whole, use `place_part` directly. Those pages cannot be guarded afterwards, but private memory is write-watched.
  - **Never** tile-map them, and keep `VICTORY_INPLACE_MB`.
- **What changes.** The carded copy's refresh no longer copies title → staging on the CPU. That covers the memcpy and the changes-only compare, which are part of the 13.9 ms of refreshes and their helpers.
  - The CPU hands the card the copy's **dirty page list**: 4 B per 4 KiB or 64 KiB page, from write watch or guards, as today.
  - One compute dispatch per carded copy then runs, per 32-bit word of each dirty page:
    - `t` = title (in place), `s` = last sent (`staging`, the existing CPU side), `c` = card side;
    - if `t != s` and `c == s`: `c = t; s = t` (the title wrote it, and no shader has written it since it was sent);
    - if `t != s` and `c != s`: leave it. A shader wrote it, and "shader wins" is today's `words_under` rule ("A word is taken to be the title's or the shaders'"). The merge brings the shader value into title memory, and a later pass then sees `t == c` and sets `s`.
    - if `t == s`: nothing;
    - set a flag on every 64 KiB piece it changed, so it is hashed again. One hash dispatch per copy then replaces the per-range `card_pass` (about 446 a frame).
- **The merge baseline stays `staging`**, but now only the card writes it. `card_merge` / `card_merge_relay` should then write title memory only, not `staging`. The next pass makes `s` match `t`. This removes the concurrent CPU/GPU writer problem.
- **Ordering.**
  - The pass runs on the direct queue in today's place, before the submission's lists and after earlier flights' lists.
  - It reads title memory when the card runs it. For the title's own CPU writes, that is console semantics.
  - For our own preparation-time writes into those bytes (title buffer copies, fills), apply one of the fork rules:
    - (i) El1xr `ORDER`: do those copies on the card at their place (`card_steps` stage 2 already exists, off by default);
    - (ii) Kelvaroq `WHY_READ`: before such a CPU write, wait for the in-air passes that read that range. Use a per-copy fence; it is usually already passed if the pass runs early.
- **Cost on the card.** Dirty volume: El1xr counted about 17 MB a frame in about 600 pieces sent for the heap; our run card-3 sent 73–93 MB. Read twice over PCIe (`t` and `s`) at about 19 GB/s, that is roughly 2–10 ms of card time.
  - To halve it, keep `s` in VRAM. That costs the copy's size in VRAM again (the "before" twins were removed for 399 MB).
  - The card is idle 10.7–13.3 ms a frame waiting for the CPU, but question 7 asks what limits next. Run it on an async compute queue if it competes with drawing.
- **Saving on the submitting thread** [inferred]:
  - the refresh memcpy and compare of carded copies;
  - Stage A's 3 ms, which this subsumes;
  - per-range recording, about 446 hash passes plus about 514 range copies down to one or two dispatches per copy.
  - I estimate **5–10 ms of the 24.5 ms** (refreshes 13.9 plus card copies 10.6) when Stages A and B are combined. The split between the two is not in the tree: add counters for bytes and time of carded-copy refreshes versus texture refreshes before building this.
- **Is write watch still needed? Yes.** Without the dirty list the card would read the whole heap per submission: 174 MB at about 19 GB/s is about 9 ms, times 64 flushes a frame. A whole-frame GPU compare could replace per-submission asking only if submissions reading that heap were folded into one refresh a frame, which changes semantics. So asking (question 4) stays. Only the byte copying and comparing leave the CPU.

### Stage C (later, largest and riskiest): textures detiled on the card from the page pool

1. Make the pool openable in slabs: Kelvaroq `PoolCommit` (≤ 8 GiB commit, `SEC_COMMIT` slabs, ≤ 256 MiB open at once because of the shared-GPU-memory charge) or TRIDENT `VICTORY_XMEM_COMMIT` with fallback.
2. Keep a page table on the card (virtual 64 KiB page → slab and offset), the directory idea `memory.rs` already has.
3. Port the detiler (`victory-formats/src/texture.rs`, Addrlib-derived) to HLSL compute, as Xenia's `texture_load_*_cs` and RPCS3's `cs_deswizzle_3d` do. It would read the slab buffer and write the host texture, or a buffer followed by `CopyTextureRegion`.
4. Hash on the card instead of the CPU, so "nothing changed" is decided without CPU reads.

What keeps the picture the same: test bit-exactness against the CPU detiler. `texture.rs:2074-2099` already compares in-place and copied detiles in a test. This removes texture-refresh memcpy and detile time from the CPU. It does not remove guard and fault handling. I make no ms estimate until the frame line's "texture refreshes per frame, all threads" is split into hash, detile and copy.

### Smaller direct-read uses that are safe now

- **Windows in card memory filled through the bus** (`window_mapped_for`, `VICTORY_WINDOWS_BAR_MB`). The CPU write-combined path is capped at about 4.1 GB/s (naixue2233). A GPU copy from an in-place source runs at about 19.4 GB/s with no CPU time. Same ordering rule as Stage A.
- **Stream-once vertex and index windows ≥ 256 KiB, in place** (El1xr `VICTORY_INPLACE_WINDOWS`). This needs El1xr's ORDER and ACCOUNT rules under the relay. Its measured streaming factor is 0.91×.

## 6. What to run first (no code change)

1. `VICTORY_INPLACE_PROBE=2` with `VICTORY_INPLACE_PROBE_MB=256` on the RTX 5070 / Windows 10 19044, at the baseline profile. Read the lines:
   - "ID3D12Device13 …";
   - "VERDICT …";
   - "the card copies it out in X ms" for in-place against a shared buffer (expect about 13 ms for 256 MB at 19.4 GB/s);
   - the census at 30 s and 150 s (how many MB of title buffers are private-whole, one section run, or scattered).

   This says how much of the carded and refreshed volume Stage B could open.
2. Add counters before building: per-frame bytes and ms of carded-copy refreshes versus other buffer refreshes versus texture refreshes on the submitting thread, and bytes sent up under in-air declared writes versus not.

## 7. Sources (all read in this session unless marked)

- Kelvaroq: https://github.com/stellarr-studio/kelvaroq (README, RELEASE_NOTES.md, documentation.md, native/patches/0063-uma.patch, 0039-rebar-copies.patch, issues, branches)
- XCL: https://github.com/xcl-dev/xcl/commit/f3b15b9 ; https://github.com/xcl-dev/xcl/blob/HEAD/crates/xcl/src/gpu/uma.rs ; HANDOFF.md
- El1xr: https://github.com/kylepelham/El1xr/blob/HEAD/third_party/victory/crates/victory-gpu/src/port.rs ; …/inplace.rs ; commit https://github.com/kylepelham/El1xr/commit/0f10672ede2d18b40da28dbbad351832bbb5db50
- TRIDENT: https://github.com/ECHOZwei/TRIDENT/blob/HEAD/crates/victory-hle/src/modules/xmem.rs ; …/victory-gpu/src/inplace.rs
- naixue2233: naixue2233's `crates/victory-gpu/src/inplace.rs`
- Microsoft docs source: https://github.com/MicrosoftDocs/sdk-api (openexistingheapfromaddress, …fromfilemapping, d3d12_feature_data_existing_heaps); DirectX-Specs ResourceHeaps.md, D3D12GPUUploadHeaps.md
- vkd3d-proton: https://github.com/HansKristian-Work/vkd3d-proton/blob/master/libs/vkd3d/device.c , heap.c
- RPCS3: rpcs3/Emu/RSX/VK/vkutils/memory.cpp, buffer_object.cpp, VKDMA.cpp, VKGSRender.cpp, VKTexture.cpp
- Xenia: src/xenia/gpu/d3d12/d3d12_texture_cache.cc, d3d12_shared_memory.cc
- MJP, "GPU Memory Pools in D3D12": https://therealmjp.github.io/posts/gpu-memory-pool (read via the raw GitHub HTML)
- [snippet] NVIDIA "Optimizing DX12 resource uploads to the GPU using CPU-visible VRAM"; AMD GPUOpen "Effective use of D3D12_HEAP_TYPE_GPU_UPLOAD"
- Not reachable: the port tracker's site, learn.microsoft.com, devblogs.microsoft.com, developer.nvidia.com
- Our tree: crates/victory-gpu/src/inplace.rs, shadow.rs (cards, Card, placed, card_merge), host.rs (card_before 4527, relay/late 2575-2690, rehash_runs 2342), host/send.rs, host/card_steps.rs, victory-hle/src/modules/xmem.rs (SEC_RESERVE at ~665)
