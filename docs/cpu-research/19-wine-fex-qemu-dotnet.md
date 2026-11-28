# 19: Write tracking outside console emulators (Wine, FEX-Emu, Box64, QEMU/KVM, .NET GC) and what applies to watch.rs

Scope: how translation layers and runtimes that are not console GPU emulators find written memory, what it cost them, and what they changed. Each lesson is mapped to `crates/victory-gpu/src/watch.rs` (kernel askings in `kernel_written`, `ask_ahead`, `ask_once`/`ask_rest`, `ask_early`, guards and write faults, the 64 KiB `PUBLISHED` bits behind `VICTORY_LIGHT_REFRESH`).

Legend: **[code]** means I read the source myself (files fetched 2026-11-28 from `raw.githubusercontent.com/<repo>/HEAD/...` and kept under `scratchpad/research/dl19/`). **[search]** means the claim comes from web-search summaries of pages I could not open: `gitlab.winehq.org` and `lwn.net` do not resolve in this session and would have to be allowed in its network settings. **[inferred]** means my own reasoning, not measured.

---

## 0. Cost model of our askings (from this repo, the baseline for every estimate)

- A kernel asking that resets written pages costs **30–70 µs whatever the range** (`AHEAD_GAP` comment, watch.rs ~L447). It also costs **about 1.4 µs per 4 KiB page found written and reset**. The title writes **about 7,000 pages a frame**, so resets alone are about **9.8 ms a frame**. "The first submission that refreshes its 174 MB heap stood 8 to 10 ms in one call" (session play-1125-0203; `early()` doc, watch.rs ~L535). **[code]**
- That asking runs on the **submitting thread**, in the stage `"submit: asking the write watch"` → `crate::watch::ask_once(&batch.ranges)` (host.rs ~L5855). On the RX 7900 XTX run this stage was 5 ms of a 48 ms submitting thread (docs/findings.md L17). **[code]**
- So the reset cost, not the call count, is what is left. `ask_once` already brought calls down from 2,644 to about 1 asking per submission, and `AHEAD_GAP`/`AHEAD_MAX` already merge ranges. **[code]**
- The most useful lesson for us is how others stop paying the re-arm cost for memory that is written all the time. Wine, KVM and Box64 all handle this in some form.

---

## 1. Wine: GetWriteWatch / ResetWriteWatch in ntdll

### 1a. The old way: mprotect, a fault per page, all under one lock [code]
`dlls/ntdll/unix/virtual.c` (https://github.com/wine-mirror/wine/blob/master/dlls/ntdll/unix/virtual.c):

- `VPROT_WRITEWATCH 0x40` (L131) is a per-page byte flag in Wine's own page-protection table. If a watched page has the flag set, `get_unix_prot` removes `PROT_WRITE` (L1184).
- `reset_write_watches()` (L1866) sets `VPROT_WRITEWATCH` over the range and then calls `mprotect_range()`, which write-protects the whole range again.
- In `virtual_handle_fault()` (L4548, write branch ~L4581), the first write to a page raises SIGSEGV. The handler clears the flag for that one host page and mprotects it writable again, all inside `virtual_mutex` (unlocked at the end of the function).
- `NtGetWriteWatch()` (L6628) needs no kernel call: it scans the byte table (`if (vprot && !(vprot & VPROT_WRITEWATCH)) addresses[pos++] = addr;`). With `WRITE_WATCH_FLAG_RESET` it sets the flag again and calls `mprotect_range` over the range.
- Kernel writes such as `read()` into watched memory unprotect first and mark the pages afterwards (`check_write_access` / `update_write_watches`, L4677/L1851). This matches our `kernel_writing`.

### 1b. The new way: userfaultfd async write-protect plus PAGEMAP_SCAN [code + search]
These are compiled in when `UFFD_FEATURE_WP_ASYNC && PM_SCAN_WP_MATCHING` are available (Linux 6.7+; L79–80):

- `kernel_writewatch_init()` (L398) opens `userfaultfd(UFFD_USER_MODE_ONLY)` with `UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED` and opens `/proc/self/pagemap`.
- `kernel_writewatch_register_range()` calls `madvise(MADV_NOHUGEPAGE)`, with the comment "Transparent huge pages will result in larger areas reported as dirty". It then registers the range with `UFFDIO_REGISTER_MODE_WP` and write-protects it with `UFFDIO_WRITEPROTECT`.
- With WP_ASYNC, the kernel resolves the write fault itself. No signal reaches user space and no Wine lock is taken.
- `kernel_get_write_watches()` (L476) runs one `ioctl(PAGEMAP_SCAN)` with `category_mask = PAGE_IS_WRITTEN`, plus `PM_SCAN_WP_MATCHING` when resetting. That does get and re-arm atomically in one call. It returns **regions** (`struct page_region rgns[256]`, start/end), not one entry per page, and it loops on `walk_end` until the caller's buffer is full:

```c
arg.flags |= PM_SCAN_WP_MATCHING;           // get and re-protect in the same walk
arg.category_mask = PAGE_IS_WRITTEN; arg.return_mask = PAGE_IS_WRITTEN;
rgn_count = ioctl( pagemap_fd, PAGEMAP_SCAN, &arg );   // returns runs of written pages
```

- Commit: Paul Gofman, "ntdll: Use UFFD for write watches support if available", MR !7871 (https://gitlab.winehq.org/wine/wine/-/merge_requests/7871). Merged in April 2025 and shipped in Wine 10.7 (https://gitlab.winehq.org/wine/wine/-/releases/wine-10.7). **[search]**
- Why it changed, from the MR text as quoted on the wine-gitlab list (https://list.winehq.org/archives/list/wine-gitlab@list.winehq.org/message/JXKI3P6HX4BIH63NBNKFKJO6CV43PZ43) and in press reports **[search]**:
  - mprotect() splits and merges VMAs, which happens very often when write protection fragments the ranges.
  - Handling the segfault for each protected page happens under Wine's global lock, so parallel access to watched memory and other VM operations are blocked.
  - Some memory, such as GPU-accessed Vulkan memory with AMD's driver, could not be tracked by write protection at all.
  - Proton had used a similar kernel mechanism before, through SteamOS and custom-kernel patches.
- Measured results **[search]**:
  - Streets of Rage 4 level loads took 1–1.5 minutes before, against almost instant on Windows.
  - A Final Fantasy XIV modding case started up in 23.6 s instead of 25.5 s.
  - Micro-benchmarks were "very positive" (Phoronix, https://www.phoronix.com/news/Wine-10.7-Released), but I could not see the figures.
- Kernel side **[search]**:
  - PAGEMAP_SCAN (Muhammad Usama Anjum, Collabora) was built to emulate GetWriteWatch/ResetWriteWatch (LWN https://lwn.net/Articles/940704, https://lwn.net/Articles/941132).
  - Early versions were based on soft-dirty bits and were dropped because VMA merging and `VM_SOFTDIRTY` gave false positives.
  - The 2022 `process_memwatch` thread says soft-dirty's mm-write-lock overhead "was very visible in our benchmarks of Windows games running over Wine" (https://lkml.iu.edu/hypermail/linux/kernel/2208.1/03022.html).
- macOS follow-up: MR !9090 uses Mach copy-on-write with the same benchmark (https://gitlab.winehq.org/wine/wine/-/merge_requests/9090). **[search]**

### 1c. Lessons for us
1. **Fault handling under one lock is the biggest cost.** This is the same finding as our `VICTORY_FAULT_UNLOCKED` port (watch.rs ~L1240: 252 of 281 ms in the handler were lock waits upstream). That is done here. Wine's answer was to move the fault into the kernel. For write-watched (private) memory we already have that, because Windows `MEM_WRITE_WATCH` is the kernel-side mechanism. Our guards on view memory are the "old Wine" design, which is why they cost what they cost.
2. **One call that gets and re-arms, returning runs, scales with runs, not pages.** Windows `GetWriteWatch` returns one address per 4 KiB page and resets page by page. That is our 1.4 µs/page. We cannot change the Windows API. What we can do is **not ask (and not reset) pages we already know will be written**, which is Lesson 2 below.
3. **Asking and re-arming must be atomic.** Wine never splits get and reset. Microsoft's docs warn that `GetWriteWatch(0)` followed by `ResetWriteWatch` loses writes made in between. So any "harvest now, re-arm later" idea (see QEMU) must not be done with two Windows calls over the same pages. **[code + MS docs]**

---

## 2. FEX-Emu: SMC tracking

[code] Files:
- `Source/Windows/Common/InvalidationTracker.{h,cpp}`
- `Source/Tools/LinuxEmulation/LinuxSyscalls/SyscallsSMCTracking.cpp`
- `FEXCore/Source/Interface/Core/Core.cpp`
- `FEXCore/Source/Interface/Core/Frontend.cpp`
(https://github.com/FEX-Emu/FEX/tree/main)

What each part does:
- **Default design.** Code pages are write-protected. A write fault calls `InvalidateGuestCodeRange(Thread, FaultBase, FEX_PAGE_SIZE, UnprotectRegionCallback)` for one page, and for every mirror of a shared mapping (`do { … } while ((VMA = VMA->ResourceNextVMA))`). That is our `open()` of all views of a page.
- **Lock design on the fault path.**
  - Linux: the handler takes `VMATracking.Mutex` **shared** (`MaskSignalsAndLockMutex<std::shared_lock>`). Only invalidation takes the exclusive `CodeInvalidationMutex`.
  - Windows `HandleRWXAccessViolation`: looks up intervals under a `shared_lock`, then "IntervalsLock cannot be held during invalidation". It takes `CodeInvalidationMutex`, invalidates, then unprotects, "with the compilation lock held to ensure that any racing invalidations are not dropped".
  - The ordering rule is: invalidate, then make writable, inside the lock that racing re-protects also take. This is the same rule as our `OPENING` bit, which is set before the block becomes writable and settled by the next lock holder.
- **Hot writers get a different mechanism, not faster faults.**
  - `Config.SMCChecks == CONFIG_SMC_FULL || Block.ForceFullSMCDetection` emits an inline CRC32 compare per instruction (`_ValidateCode`). The block checks itself on every run and needs no protection.
  - FEX turns this on per block for Mono's tail-call patch sites (`IsBranchMonoTailcall` → `BlockIt->ForceFullSMCDetection = true`). The comment says "force full non-signal-based SMC detection for that single block".
  - For Mono's call backpatcher, which patches code constantly, FEX detects the faulting `xchg` once (`DetectMonoBackpatcherBlock`). It then calls `DisableSMCDetection()`, which re-protects every RWX interval as writable so they never fault again. The backpatcher's stores are emitted as a direct call, `MonoBackpatcherWrite`, which writes under `CodeInvalidationMutex` and invalidates explicitly. That turns a known hot store into a "told" write with no fault.

Lesson for us: once a writer is known to be hot, stop guarding its memory. Either check content when it is used (CRC), or have the write told to us directly. Our `crate::titlewrite::store` (stores into guarded memory emulated in the handler) and `put_beside` belong to the second family. FEX's per-block switch to content checks is the model for proposal P2.

---

## 3. Box64: "hot pages" and `BOX64_DYNAREC_DIRTY`

[code] `src/custommem.c` (L2588–2705), `src/dynarec/dynablock.c` (`DBGetBlock`, L543–600), `src/libtools/signals.c` (L1004, L1070), `docs/USAGE.md` (https://github.com/ptitSeb/box64).

- **Detection.**
  - On a write fault into protected code memory, the handler calls `CheckHotPage(addr, prot)` and then `unprotectDB(addr, 1, 1)` (signals.c L1070).
  - `hotpage[N_HOTPAGE=32]` is a **lock-free** table: one 64-bit word per slot, `addr:36 | cnt:28`, updated with `native_lock_store_dd` and CAS.
  - A new hot page gets a countdown (`HOTPAGE_MARK 64`, `HOTPAGE_DIRTY 128`, `HOTPAGE_DIRTY2 16`). Every `isInHotPage` lookup is a "tick" that decrements all slots.
- **While a page is hot**, blocks on it are not run from cache. `DBGetBlock` returns NULL ("will be handled when hotpage is over") and the interpreter runs instead. The page is left writable, so it costs no more faults.
- **Fault again while still hot, with `BOX64_DYNAREC_DIRTY=2`.** The page becomes **NEVERCLEAN**: "Re-arming, so put the page as NEVERCLEAN and stop bothering" (`neverprotectDB(page, pagesize, 2)`).
  - A NEVERCLEAN page is **never write-protected again**.
  - Every block built from it is hash-checked on entry (`always_test`, `X31_hash_code` → `normal_fast_hash`, a 64-bit multiply-xor over the code bytes).
  - USAGE.md: "when it detects a HotPage, flag that page as NEVERCLEAN, and so it will not be write protected but blocks built from that page will always be tested. It can be faster that way".
- **Demotion.** If a block's hash still matches after the hot period, it is re-protected (`always_test==2 → 0; protectDB(...)`). NEVERCLEAN (`always_test==1`) never goes back.

Lesson for us: **if a page faults twice in a short window, stop protecting it and pay a cheap content check (or an unconditional copy) at each use.** Box64 accepts never going back, because a hash per use is cheaper than a fault plus mprotect. Upstream VIctory already has a time-based form of this for guards:
- **`VICTORY_GUARD_HOT`**, trustno1-coder/VIctory-NVIDIA 71fb27233d6684f456c5611c58ea3292491b6ebf (readmet3xt-lab, off by default; 50 ms when only `VICTORY_AB` names it). Per its message, "321 to 1,017 blocks made read-only and 323 to 331 guard faults a frame in play (logs coolfox-20261126-155824 and -172435), each fault a change of protection on a title thread and each guarding one on ours, with the guards' lock held".
- This repo ported the unlocked faults but **not** `VICTORY_GUARD_HOT` (watch.rs ~L1184: "Adapted: no `VICTORY_GUARD_HOT` here"). It keeps only `VICTORY_GUARD_REST` (3 ms, on).
- Upstream also has `VICTORY_TEXTURE_HOT` (676c4dc / 2488278, SlopComp). It hashes guarded textures at every check for 64 frames after a missed change. That is the Box64 `always_test` idea applied to textures. **[search: GitHub commit search page]**

---

## 4. QEMU / KVM dirty logging

[code] Sources:
- QEMU `accel/kvm/kvm-all.c` (L1198–1290 `kvm_log_clear_one_slot`, L1773 `kvm_dirty_ring_reaper_thread`, L2755–2780)
- `migration/ram.c` (L812–855, L1046–1056)
- `migration/migration.h` (`CLEAR_BITMAP_SHIFT_*`)
- `include/system/ramblock.h` (`clear_bmap`)
- Linux `Documentation/virt/kvm/api.rst` (§4.117 `KVM_CLEAR_DIRTY_LOG`, §7.18 `KVM_CAP_MANUAL_DIRTY_LOG_PROTECT2`, §7.36 dirty ring)

What changed in KVM and QEMU:
- **Retrieval split from clearing.** Classic `KVM_GET_DIRTY_LOG` returns the bitmap and write-protects the whole memslot again under `mmu_lock`. Paolo Bonzini's "kvm: introduce manual dirty log reprotect" (2a31b9db153530df4aa02dac8c32837bf5f47019, Nov 2018) splits the two. `GET` no longer clears, and `KVM_CLEAR_DIRTY_LOG` clears exactly the bits user space passes, in 64-page-aligned pieces. api.rst §7.18 explains why:
  - "KVM_CLEAR_DIRTY_LOG ioctl can operate on a 64-page granularity rather than requiring to sync a full memslot; this ensures that KVM does not take spinlocks for an extended period of time."
  - "…a large amount of time can pass between a call to KVM_GET_DIRTY_LOG and userspace actually using the data in the page. Pages can be modified during this time… the guest will incur a higher penalty due to write protection faults, while userspace can see false reports of dirty pages. Manual reprotection helps reducing this time…"
- **Lazy arming (`KVM_DIRTY_LOG_INITIALLY_SET`).** The bitmap starts all-ones, "so dirty logging can be enabled gradually in small chunks on the first call to KVM_CLEAR_DIRTY_LOG". Jay Zhou's patch (3c9bd4006bfc, Huawei, 2020) measured `memory_global_dirty_log_start` for a 128 GB Windows VM dropping from **460 ms to 10 ms**. An arm64 RFC measured 527 → 4 ms. **[search: lore.kernel.org/kvm/20200227013227.1401-1-jianjay.zhou@huawei.com]**
- **QEMU clears lazily, in chunks, just before sending.** In `migration/ram.c`: "Postpone the dirty bitmap clear to the point before we really send the pages, also we will split the clear dirty procedure into smaller chunks" (`clear_bmap_set`). `migration_clear_memory_region_dirty_bitmap()` clears one chunk when the first page in it is about to be sent. The chunk size is `CLEAR_BITMAP_SHIFT_DEFAULT 18`, i.e. 1 GB, with a minimum of 6 = 256 KB, settable as `x-clear-bitmap-shift`. **[code]**
- **Dirty ring (`KVM_CAP_DIRTY_LOG_RING`, Peter Xu, Linux 5.11).** KVM keeps one ring of dirty GFNs per vCPU. Harvest cost is proportional to pages dirtied, not to memory size. QEMU harvests on a separate `kvm-reaper` thread, `sleep(1)` between rounds, under the BQL (`kvm_dirty_ring_reaper_thread`, kvm-all.c L1773). Only what is left is harvested at sync time. Peter Xu's KVM Forum 2020 slides (https://kvm-forum.qemu.org/2020/kvm_dirty_ring_peter.pdf) say the old log "for big systems, can take (hang) a few seconds or more". **[search]** QEMU also notes that INITIALLY_SET must not be combined with the ring, because the ring needs everything write-protected at the start ("causes data corruption", kvm-all.c L2760). **[code]**

Lessons for us:
1. **Re-arm as late as possible, just before you copy.** Re-arming early only buys extra write faults and false dirties for memory that is written again.
   - This explains why `VICTORY_ASK_EARLY` did not help **[inferred from code]**. `ask_early()` picks the pieces that submissions found **most** written ("The most written: … `most.sort_unstable_by(|a, b| b.cmp(a))`", watch.rs ~L624).
   - Those are the pieces the title writes again before the submission, so each page is reset twice (2 × 1.4 µs) and faults in the kernel twice on the title's thread.
   - Run cpu-2's result matches this: "the submissions' own askings were none the cheaper for its 650 a frame, 12 to 18 ms where 9 were" (watch.rs ~L536).
   - KVM's documentation names this exact anti-pattern.
   - An early round can only help on pages that were written and then left alone, such as streamed or loaded data. It should never touch pages written every asking.
2. **Clearing is the expensive part, so clear as little as possible.** INITIALLY_SET is "treat it as dirty and don't arm it": KVM avoids the arming cost by assuming everything is dirty until it is first cleared. Our version: for memory written at every asking, assume it is dirty and never arm it (P1).
3. **Harvest off the critical thread, but only what will stay clean.** That is the reaper thread plus manual protect. For us that means an early-asking thread restricted to cold-after-write pieces (P3).
4. Chunking (64 pages in KVM, 256 KB–1 GB in QEMU) bounds lock hold times. Our `AHEAD_MAX` (1 GB) and `Asking::hold` already bound ours. Nothing new here.

---

## 5. .NET GC: OS write watch vs software write watch

[code] Files (https://github.com/dotnet/runtime/tree/main/src/coreclr/gc):
- `src/coreclr/gc/background.cpp`: L41–63 `reset_write_watch_for_gc_heap` / `get_write_watch_for_gc_heap`, L67–128 `switch_one_quantum` / `switch_on_reset` / `reset_write_watch`, L2550–2575 the revisit loop
- `gc.cpp` L2904 `ww_reset_quantum = 128 MB`
- `softwarewritewatch.{h,cpp}`
- `src/coreclr/clrdefinitions.cmake` L226–231

What the GC does:
- **Both backends sit behind one interface.** With `FEATURE_USE_SOFTWARE_WRITE_WATCH_FOR_GC_HEAP`, `GetDirty`/`ClearDirty` read a **byte per 4 KiB page** table (`g_gc_sw_ww_table`, "Dirtiness is tracked per byte … so that synchronization is not required"). The JIT's write barrier sets the byte when `g_sw_ww_enabled_for_gc_heap`. Without the feature, the same calls go to `GCToOSInterface::GetWriteWatch/ResetWriteWatch`.
- **The software path is now the default on every 64-bit target, Windows included** (clrdefinitions.cmake L226: AMD64/ARM64/LoongArch64/RISC-V64/ARM). The same goes for `FEATURE_MANUALLY_MANAGED_CARD_BUNDLES`, where the barrier marks a second-level card bundle instead of the OS watching the card table's pages. NativeAOT got the same on Windows in dotnet/runtime#77934 (Nov 2022). **[code + search]** I found no published before/after numbers for this switch (searched; not verified).
- **Harvest cost with the table.** `GetDirtyFromBlock` reads 8 table bytes (8 pages) per `size_t` and skips zero words. That is a memory scan, with no kernel call and no TLB work. Before reading concurrently it calls `minipal_memory_barrier_process_wide()` (FlushProcessWriteBuffers, an IPI to all cores) "to make recent changes to dirty state visible". So the writers never pay a fence; the reader pays one IPI per harvest.
- **OS resets are expensive enough to yield during them.** `reset_write_watch(concurrent_p)` calls `switch_on_reset` and sleeps 1 ms after every 128 MB reset concurrently (`ww_reset_quantum`). Clearing is chunked and moved out of the way, as in QEMU.

Lessons for us:
1. Where **we** do the writing, or the runtime sees the write, a software table beats the kernel. We cannot put a barrier into the title's native x86-64 stores, so for the title's own stores the kernel and guards stay. Our own writes into title memory are already told in software (`wrote`, `landing`, `kernel_writing`, `put_beside`), as in .NET.
   - But those writes still dirty the kernel's bits, and the next asking pays 1.4 µs per page to reset them. **[inferred]**
   - Landing alone is "16 MB a frame put as dwords" (findings.md). If that lands in write-watched memory, up to ~4,000 4 KiB pages a frame could be our own. Counting which found-written pages were last written by us is a cheap diagnostic (journal + `LANDED`).
   - If the share is large, P1's "hot" rule covers those pages too: a page we land into every frame stays dirty without being reset.
2. A two-level summary (card bundles) lets the harvester skip clean areas in O(1). Our `Bits` are already word-scanned, so a 2 MiB "any written" summary bit would only speed up `nothing_new`/`published` over huge ranges. That is small and probably not worth it.
3. The reader-pays-the-fence pattern could let the unlocked fault path use Relaxed stores, with the asker paying one FlushProcessWriteBuffers. It is low value and needs subtle reasoning, so I do not recommend it now.

---

## 6. Proposals for watch.rs, ranked by expected submitting-thread ms

### P1. Hot pages are never asked: noted as written at every asking, copied without asking (Box64 NEVERCLEAN plus KVM INITIALLY_SET, for write-watched memory)
Expected saving: **up to ~(hot share) × 9.8 ms a frame** on the submitting thread, from the `"submit: asking the write watch"` stage. If 50–80 % of the ~7,000 pages a frame are written at every asking, which is typical of upload/constant ring buffers, that is **~4–7 ms**. On title threads it also removes one kernel write fault per hot page per asking. **[inferred; measure the share first, see below]**

Why the picture cannot change:
- A hot page is reported **written at every asking** (`j.note(page, hot_parts, now)`). Refreshes therefore copy a **superset** of what the kernel would have reported, exactly as resting guard blocks already "count as written at each asking" (`VICTORY_GUARD_REST` doc).
- Nothing is missed: the kernel bit of a hot page is simply never reset, so it stays set.

Why it is cheaper even when a "hot" part was not written:
- A false positive copies 4 KiB into staging, ~1 µs at the 4.1 GB/s write-combined ceiling measured in naixue2233.
- Asking for the part costs 1.4 µs to reset.
- So for 4 KiB parts written in more than ~40 % of askings, not asking wins before counting anything else. **[inferred from the brief's numbers]**
- The real risk is downstream: a false positive inside a texture can trigger a texture rehash/detile. So make the rule strict, for example **written at each of the last 8 askings that covered it**. The rule is per asking, not per frame, because there are several submissions a frame.

Sketch (journal-held, no new lock; inside `ask_ahead`/`ask_rest`, around `kernel_written`):

```rust
/// Per 64 KiB page: the parts found written at each of the last askings that
/// covered it, and how many askings in a row (`VICTORY_HOT_PAGES`).
struct Hot { parts: u16, streak: u8, skipped: u8 }
const HOT_AFTER: u8 = 8;      // askings in a row before a page counts as hot
const PROBE_EVERY: u8 = 16;   // a hot page is asked again (and reset) this often
const SPLIT_US: f64 = 50.0;   // a kernel call that resets costs 30–70 µs

// In ask_ahead's run loop: split [first, last) around hot runs only when the
// resets they would cost exceed one more call.
fn cold_pieces(first: usize, last: usize, hot: &BTreeMap<usize, Hot>) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = first;
    for (run_from, run_to, parts) in hot_runs(hot, first, last) {   // runs of hot pages, parts counted
        if parts as f64 * 1.4 >= SPLIT_US {                         // ~36 hot 4 KiB parts or more
            if at < run_from { out.push((at, run_from)); }
            at = run_to;
        }
    }
    if at < last { out.push((at, last)); }
    out
}

// After the asking, with journal_mut() held (as now):
for (page, h) in hot.range_mut(first..last) {
    if h.skipped < PROBE_EVERY {          // not asked: counts as written now
        j.note(*page, h.parts, now);
        h.skipped += 1;
    }                                     // probed pages were asked; their answer decides below
}
for &(page, parts) in &written {          // what the kernel said
    let h = hot.entry(page).or_insert(Hot { parts: 0, streak: 0, skipped: 0 });
    h.streak = h.streak.saturating_add(1);
    h.parts |= parts;
}
// Asked and found unwritten: streak = 0, demote (remove). A probe resets the
// kernel bit; the NEXT asking (which asks the page again: skipped == PROBE_EVERY
// stays until it is answered) tells whether the title still writes it.
```

Notes:
- `j.ahead.set(asked)` must keep recording the whole merged run `(first, last)`. Hot pages inside it are answered from the journal, exactly like asked pages.
- `writes()` (the lone-range path) should use the same `cold_pieces`. Otherwise a stray per-range asking resets a hot page. That is harmless for correctness but costs the streak.
- `wrote`, `title_memory_remapped`/`unmapping`/`freed`/`changed` must forget hot entries in their range, as `opened` entries are forgotten upstream in `title_memory_changed`.
- Keep the map flat. `BTreeMap` work for ~7,000 entries per asking is ~0.3 ms; a page-indexed `Vec<Hot>` per reservation, or a hashed atomic array like `PUT`, is cheaper.

Measure first (diagnostics only, about 30 lines):
- In `kernel_written`'s caller, keep a `u8` streak per found page and log a histogram of streak lengths, plus the 4 KiB parts found written at streak ≥ 8.
- If the parts with streak ≥ 8 are a large share of the frame's ~7,000, P1 is worth it.
- Then A/B in one run with `VICTORY_AB=23,VICTORY_HOT_PAGES` and compare against draws or list calls a frame.
- Also compare bytes copied a frame and texture rehashes a frame. They must not rise beyond the false positives.

### P2. Guard hot blocks permanently open, with a hash check instead of a copy (upstream `VICTORY_GUARD_HOT` plus Box64 `always_test`)
Expected saving: on the submitting thread, the `protect()`/`VirtualProtect` calls that re-guard blocks the title writes every frame, wherever `guard()` runs for the submission's refreshes. Upstream counted 321–1,017 re-guards and 323–331 faults a frame. At several µs per protection change with TLB shootdown, that is **~1–3 ms of guard time** on whichever thread guards **[inferred; `copystat::C::GuardUs` measures it]**. Title threads also lose most of their ~4.5 ms/frame of faults.

What exists and what to change:
- This repo rests blocks for 3 ms (`VICTORY_GUARD_REST`), which caught 220 of 586 faults (run faults-1). A frame is 49 ms, so a block written once per frame re-faults every frame.
- **Port upstream `VICTORY_GUARD_HOT`** (71fb27233d66): a block re-opened soon after its rest ends rests `keep` ms, e.g. 50 ms or more than one frame.
- Then add Box64's step two: a block that becomes hot twice is **NEVERCLEAN**. It stays writable, counts as written at each asking, and is copied only if its xxh3 differs from the hash taken at its last copy. Title memory is ordinary cacheable memory, so hashing 64 KiB takes ~2–3 µs, against ~16 µs to copy it into write-combined staging **[inferred]**.
- Demote by probing: every 64 frames, guard it once (`always_test==2 → 0` in Box64).

Why the picture cannot change: superset again. A NEVERCLEAN block is either copied or its bytes are proven unchanged by hash. The 64-bit hash collision risk is the same trade upstream's `VICTORY_TEXTURE_HOT` already makes for textures.

### P3. Make `VICTORY_ASK_EARLY` ask cold-after-write pieces, never hot ones (QEMU reaper plus late re-protect)
Expected saving: **the part of the remaining (non-hot) resets that can be moved off the submitting thread**. If P1 removes the hot pages, the rest are one-off writes such as streaming and uploads. Harvesting those early moves their 1.4 µs/page to the early thread with no double reset. Perhaps **1–2 ms** **[inferred]**.

Changes in `ask_early()`:
- Score a 2 MiB piece by pages found written whose P1 streak is **1**, i.e. written once and not at the next asking.
- Skip any piece holding hot pages, using P1's `cold_pieces`.
- Stop sorting by "most written".

Also, on why it "asked 0 pieces" **[inferred from code; verify in the run's environment]**:
- `early()` is off unless `VICTORY_ASK_EARLY` is set, and `HOT` is fed only by `note_hot()`, which only `ask_ahead`/`ask_rest` call.
- Askings made through `writes()` (the per-range path, `kernel_written` at ~L861) and through `guard()` never feed `HOT`.
- `EARLY[0]` counts a piece before `writes()` is called, so a count of 0 means the candidate list was empty, not that the journal answered.

### P4. Count our own writes among the found-written pages (.NET lesson: software knowledge, kernel cost)
Diagnostic only: of the pages an asking finds written, how many were last written by us (`landing`, `wrote`, copy-back) with no title write known since. If the share is large, those pages are paying a reset for nothing we did not already know. P1 picks them up automatically if they are written at every asking. Expected saving: part of P1's figure, not additional.

---

## 7. What did not transfer
- **Soft-dirty and PAGEMAP_SCAN, userfaultfd async WP, the KVM dirty ring.** These are Linux kernel mechanisms; Windows has no user-visible equivalent beyond `MEM_WRITE_WATCH`, which we already use. Their lesson (get and re-arm in one walk, in the kernel, no user fault) is already what Windows write watch gives us. Our extra costs are resets per page and guards on views, which write watch cannot cover.
- **.NET's software table and FEX's CRC-in-the-block.** Both need instrumentation in the writer's code. The title's code runs natively and unmodified, so this only applies to writes that pass through our runtime, which already tells the journal about them.
- **Wine's MADV_NOHUGEPAGE.** Watched memory on Windows cannot be large-page memory anyway.

## 8. Verified vs inferred
- **Verified by reading code:**
  - Wine `virtual.c` (old and UFFD paths).
  - FEX InvalidationTracker, SMC tracking, Frontend and Core (lock order, Mono handling, `ForceFullSMCDetection`).
  - Box64 hotpage table and NEVERCLEAN.
  - QEMU clear-bitmap, reaper thread, and the INITIALLY_SET/ring exclusion; KVM `api.rst` text.
  - .NET background.cpp, softwarewritewatch.cpp and clrdefinitions.cmake.
  - Upstream `VICTORY_GUARD_HOT` code (raw watch.rs) and its commit page (via GitHub web fetch).
  - This repo's watch.rs and host.rs call sites.
- **From search summaries only:** Wine MR !7871's wording and game numbers; LWN and LKML statements; the Jay Zhou 460→10 ms figure; KVM Forum "few seconds"; the dotnet PR #77934 description.
- **Inferred:** every ms saving in §6; the Windows per-page reset cost being PTE plus TLB work; why ASK_EARLY did not help or asked nothing; the hash and copy throughput figures. All of these need the diagnostics named in P1–P4 and one `VICTORY_AB` run on the RTX 5070 baseline (Series S, 1080p, warm cache, `-NoSmoothMotion`).
