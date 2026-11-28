# CPU research: shortening the submitting thread (2026-11-28)

The frame waits for one thread. The submitting thread is busy about 43 of every 49 ms, and the card sits idle
10.7-13.3 ms a frame waiting for it. This page collects what 19 research passes found that could shorten that
thread. It covers this tree's code, the VIctory forks and other open-source emulators and translation layers.
It also lists what branch `CPU-WORK` changes so far.

**Nothing here was measured in the title.** The work was done on a PC with no Windows and no card. Every
submitting-thread figure is either another project's own measurement (named with its machine) or an estimate.
Each change on `CPU-WORK` was checked with `cargo check` and `cargo clippy` for `x86_64-pc-windows-msvc`, with and
without diagnostics. The new helper pool was also run on Linux, in a copy with the Windows calls stubbed out.
New behaviour is behind switches that `VICTORY_AB` can flip while the title runs. Only two defaults change; both
are listed below.

The full reports, with sources, code quotes and file:line references, are in [`cpu-research/`](cpu-research/).
Some pages could not be read from the research machine and were used through search summaries only:
learn.microsoft.com, developer.nvidia.com, gpuopen.com, dolphin-emu.org, lwn.net, gitlab.winehq.org and
the port tracker's site. Each report marks which claims it read in code, read on a page, or inferred.

## Answers to the seven questions

1. **What costs the 13.9 ms of refreshes.**
   - The figure is the wall time of about 64 flushes a frame, not copy work alone. Each flush pays:
     - the serial "nothing new" checks (256 or fewer on the submitting thread, more on the helpers);
     - a gather and sort of ranges to ask about;
     - waking the helpers and waiting for the last job.
   - Hashing is small. The tree's own hash runs at about 20 GB/s, and only about 7.5 MB a frame is hashed
     ([08](cpu-research/08-texture-hash-detile.md)).
   - The waits are not small:
     - Helpers sleep with no spin.
     - Jobs are coarse: a whole texture, or a whole copy's span.
     - The longest job decides the end of the flush.
     - The queue is shared with the relay thread, so the waiting submitting thread ran the relay's copy-back
       work itself ([13](cpu-research/13-code-map.md), [03](cpu-research/03-blueyes-4gb.md),
       [11](cpu-research/11-thread-pools.md)).
   - Victory-Blueyes measured 7.6 ms a frame of such waiting (run fm14). Only a tenth of it was wake-ups; the
     rest was the longest item in each group.
   - Forks that took this off the thread:
     - upstream helper priority (80c70b7);
     - VIctory-lap: the caller takes items from the back, plus a cheaper "nothing new" check;
     - Kemerd: small flushes done without waking anyone;
     - upstream PR 1278 and PR 1373: batched "nothing new" checks.
2. **Card-memory copies off the thread.**
   - Of the 10.6 ms, the byte copy is about 3 ms (`send.rs` comments; [10](cpu-research/10-copy-bandwidth.md)).
     Recording the two lists (about 446 hash and 474 compare passes) is about 3 ms (`CHANGES.md`).
     `card_dirty` is about 3 ms.
   - El1xr records the lists on its send thread (`VICTORY_CARD_RECORD_SEND`, fe16a09238, `host_card_rec.rs`).
     Its launcher notes "card_before 2.13 -> 0.57, prep -0.98, +0.8 fps" (RTX 5090, 9950X3D)
     ([01](cpu-research/01-send-thread.md)).
   - The plan captures everything the lists need, and the lists come back only after the fence.
   - On 8 cores, splitting more of a submission onto a send thread was mixed: upstream PR 1066 was 2.8-25%
     slower on a 5700X ([15](cpu-research/15-upstream-forks.md)).
3. **The send thread on by default.**
   - El1xr, tapin and Kemerd turn `VICTORY_SEND_THREAD=1` on in their launchers; the code default stays off.
   - No fork gives an fps figure for it alone.
   - The ordering rule is the same everywhere: one FIFO, and every other user of the queue waits for it to be
     empty first.
   - tapin's crash came from the present: the device was lost in 5 of 5 starts without the wait, in 0 of 46
     runs with it.
   - This tree has 8-10 such paths ([14](cpu-research/14-queue-paths.md), [09](cpu-research/09-submission-threads.md)).
4. **Why `VICTORY_ASK_EARLY` asked nothing.** Most likely it was off:
   - it reads only its own variable;
   - the launchers clear every `VICTORY_*` not passed through `-More`;
   - `VICTORY_AB` could not switch it;
   - the frame line prints 0 pieces either way.

   Even when on, it is fed only by the submissions' kernel askings, not by guarded memory, so few 2 MiB pieces
   reach its count of 16. And when it did run (run cpu-2, 650 pieces a frame), the submissions' own askings
   were no cheaper, because it re-arms pages the title writes again
   ([04](cpu-research/04-lap-trident.md), [07](cpu-research/07-dirty-tracking.md),
   [19](cpu-research/19-wine-fex-qemu-dotnet.md)). VIctory-lap gained only with `ASK_SHARED`.
5. **El1xr's smaller moves and Blueyes' fix.**
   - We had `WAKE_FEW` (wake one helper per job), part of `RESET_ASIDE` and part of `TOUCHED_LIST` already.
   - Missing:
     - `SKIP_WC_BACK` (prep -7 ms there);
     - `TEXTURE_HASH_BEHIND` (-1.8);
     - `RESET_ASIDE`'s prelude reset (-1.0);
     - `FLUSH_BESIDE` (-0.85);
     - `COPIED_SHARED` (-0.55);
     - `RESULT_RING` (-0.47);
     - the caller-only spin;
     - Blueyes' "a caller runs its own jobs".
   - `VICTORY_WC_NO_BACK` is not in this tree, although the addendum assumed it was
     ([02](cpu-research/02-el1xr-small-moves.md)).
6. **The card reading title memory.**
   - Kelvaroq's new memory layer is not public; its README says the public build still uses the copy loop.
   - This tree already has the pieces (`inplace.rs`, `VICTORY_INPLACE`). They are off, never measured here,
     and documented as unsafe with the relay.
   - The useful role is as a copy source for the card, not memory shaders read: the card does not cache such
     reads ([06](cpu-research/06-direct-host-memory.md)).
7. **The next limit.**
   - Most likely the card, at about 37-38 ms (26-27 fps), once 11-12 ms are off the submitting thread
     ([12](cpu-research/12-critical-path.md)).
   - Neo found the title's own main thread next. But Neo prepares on a thread of its own, at 38.9 fps, with a
     card that was not the limit. Here the preparing runs on the title's submitting thread
     ([05](cpu-research/05-neo-lowstutter-ripcuban.md)).
   - `VICTORY_PAD_US` (below) and a run at `-Resolution 540` tell which.

## Candidates, by expected submitting-thread ms

"Expected" is an estimate for this tree. "Measured" is the other project's own number, on its own PC.

| Change | Expected | Measured elsewhere | Picture risk | On `CPU-WORK` |
|---|---|---|---|---|
| Helper priority level 2 (`VICTORY_HELPER_PRIORITY`) | 1.5-3.5 ms | refreshes 23.1 -> 17.6 ms, 8.6 -> 9.6 fps (upstream 80c70b7, i5-12400F) | none | switchable in-run, off |
| Caller runs only its own jobs; caller-only spin; items from both ends, textures largest first; probe before waking helpers | 2-5 ms together | Blueyes fm14: 7.6 ms waiting; VIctory-lap 11.3/8.9 ms in front refreshes; Kemerd 38-40 flushes at 0.27 ms; El1xr +1.4 fps for the spin | none | yes (own jobs and the order on; the rest off) |
| Leave copy-back off for write-combined memory over 1 MiB (`WC_NO_BACK` / `SKIP_WC_BACK`) | 3-7 ms, part of the 10.6 too | El1xr prep -7 ms, 21.5 -> 24.6 fps | medium (near-black cutscenes upstream when every WC copy stayed) | no: needs `xmem.rs` to keep the 0x400 bit |
| Lazy compare of big card copies (`VICTORY_LAZY_COMPARE_MB=64`, `LAZY_NARROW`) | 2-4 ms | upstream PR 501 (RTX 4070): submitting thread 49.5 -> 45.8 ms; Neo +0.6 fps | low (a first write seen one sweep late) | no: port of Neo 8556a378, close to mechanical |
| Send thread (`VICTORY_SEND_THREAD`) | 1.6-2.0 ms | El1xr exec_submit 1.56 -> 0.11 ms | none if ordered; device removal if a path is missed | yes, off |
| Card lists recorded on the send thread (`CARD_RECORD_SEND`) | 2-3 ms more | El1xr card_before 2.13 -> 0.57 ms, +0.8 fps | low | no |
| Lock-free or batched "nothing new" check; dirty marks pushed at write time (fpPS4, Xenia, Cemu) | 1.5-4 ms | upstream PR 1373 -2.29 ms; Biskwit `REFRESH_STAMPS` -0.5 ms | low if every writer marks | no |
| A title copy flushes only the refreshes it overlaps (`TITLE_RANGE`) | 1-1.5 ms | VIctory-lap 1.66 ms; naixue2233 19,922 -> 7,593 steps | low | no |
| Hot pages left out of the write-watch asking (Box64, KVM manual protect) | 4-7 ms of asking (outside the 13.9) | none for this tree | none (copies a superset) | no |
| One `ExecuteIndirect` for the ~920 card passes | 3-6 ms of the 10.6 | none; inferred | none | no |
| Copy queue moves the sent bytes instead of the CPU (stage A of [06](cpu-research/06-direct-host-memory.md)) | about 3 ms | `send.rs`: CPU fill about 3 ms for 73-93 MB | none | no |
| Texture refreshes cut into pieces; only written 64 KiB blocks detiled | 1-3 ms in heavy frames | Blueyes `WIDE_PIECES`, `REFRESH_PIECES` | needs a byte test | no |
| Rehash guarded textures every 64th frame | up to 0.3 ms here | VIctory-lap 20.7 -> 22 fps (35 MB hashed a frame there) | a write through another view shows up to 64 frames late | switchable (`VICTORY_TEXTURE_HASH_EVERY`), 8 |
| Faster hash (xxh3-style) | 0.1-0.5 ms | Our digest is 1.6-2.8x slower than an XXH3-style loop (measured on a Xeon VM) | none | no |

Not to adopt: Dolphin's sampled hashing and PPSSPP's partial-height hash (they can miss changes), Cxbx's
rehash interval that grows to 1 s, xenia-canary's one-frame-late readback, the textures-only
`VICTORY_GPU_DETILE` (no XOR swizzle modes), and moving the "known clean" filter onto the helpers
(naixue2233: refreshes 18.1 -> 25.8-38.5 ms).

## What `CPU-WORK` changes

| Commit | Change | Switch (default) |
|---|---|---|
| `a2c6922` | A caller of the helper pool runs only its own jobs; the join waits on a counter of its own; new frame line "the submitting thread's work spread over helpers" (calls, ms waited after its own part, longest wait, others' jobs run, calls done alone) | `VICTORY_WIDE_OWN` (**on**; 0: as before) |
|  | `wide_each`'s caller does items alone for a while before waking anyone | `VICTORY_WIDE_PROBE_US` (0; A/B: 100) |
|  | The caller takes items from the back, helpers from the front; due textures are ordered largest first | `VICTORY_WIDE_TWO_ENDS` (off); the order is **always on** |
|  | The caller alone waits awake for its last job | `VICTORY_WIDE_WAIT_SPIN` (0; A/B: 50) |
|  | Helper priority seen before each job, level 3 added, switchable in-run | `VICTORY_HELPER_PRIORITY` (0; A/B: 2) |
|  | A deliberate delay per submission, to measure the critical path (diagnostics) | `VICTORY_PAD_US` (0; A/B: 100) |
| `38f3794` | `VICTORY_ASK_EARLY` switchable in-run; its count settable; why pieces are left out is logged | `VICTORY_ASK_EARLY`, `VICTORY_ASK_EARLY_MIN` (16) |
| `b9e066c` | Turn-hash interval of guarded textures settable | `VICTORY_TEXTURE_HASH_EVERY` (8; A/B: 64) |
| `baaf811` | Resetting write-watch askings one at a time (a reported kernel race) | `VICTORY_ASK_SERIAL` (off) |
| `39c1e63` | Late submissions sent by `victory-send`; every other use of the drawing queue drains it first | `VICTORY_SEND_THREAD` (off) |

The two default changes are a caller of `wide` running only its own jobs, and textures refreshed largest first.
Neither changes what is copied, only which thread does it and in what order. `VICTORY_WIDE_OWN=0` restores the
first. Both still need an in-game check.

## How to measure, in order

Use the baseline of [testing.md](testing.md): Series S at 1080p, warm cache, `scripts/autotest.ps1` on a copy of
the save, 23 s phases. In each phase read:
- the frame-rate line;
- `preparing per frame, the submitting thread`;
- the new `the submitting thread's work spread over helpers`;
- `the card's clock per frame`;
- draws a frame.

```powershell
$gameExe = 'D:\My Games\My Title\game.exe'
# 1. Is the frame really this thread? It should grow by about 28 x 100 us = 2.8 ms.
.\scripts\autotest.ps1 -Exe $gameExe -Seconds 420 -More @{ VICTORY_PIPELINE_BOOK='0'; VICTORY_AB='23,VICTORY_PAD_US' }
# 2. The helpers: priority, probe, two ends.
.\scripts\autotest.ps1 -Exe $gameExe -Seconds 600 -More @{ VICTORY_PIPELINE_BOOK='0'; VICTORY_AB='23,VICTORY_HELPER_PRIORITY,VICTORY_WIDE_PROBE_US,VICTORY_WIDE_TWO_ENDS' }
# 3. Own jobs and the caller's spin.
.\scripts\autotest.ps1 -Exe $gameExe -Seconds 420 -More @{ VICTORY_PIPELINE_BOOK='0'; VICTORY_AB='23,VICTORY_WIDE_OWN,VICTORY_WIDE_WAIT_SPIN' }
# 4. The send thread; then 20 or more cold starts with it on, checking for device removal.
.\scripts\autotest.ps1 -Exe $gameExe -Seconds 420 -More @{ VICTORY_PIPELINE_BOOK='0'; VICTORY_AB='23,VICTORY_SEND_THREAD' }
# 5. Early asking, with its reasons logged; the rehash interval.
.\scripts\autotest.ps1 -Exe $gameExe -Seconds 420 -More @{ VICTORY_PIPELINE_BOOK='0'; VICTORY_AB='23,VICTORY_ASK_EARLY,VICTORY_TEXTURE_HASH_EVERY' }
```

A faster phase with fewer draws fails the comparison.

For the next limit, compare one pair at `-Resolution 540`. If fps rises, the card is near the limit. Run
`VICTORY_INPLACE_PROBE=2 VICTORY_INPLACE_PROBE_MB=256` once: it shows whether the driver on Windows 10 19044 can
open title memory for the card, and how fast the card copies from it.

## Corrections to earlier notes

- `VICTORY_WC_NO_BACK` does not exist in this tree; `xmem.rs` masks the write-combine bit off.
- naixue2233's "4.1 GB/s write-combined wall" was measured on copies into cached system memory (CUSTOM, WRITE_BACK)
  that open guards and fault. So it is not a write-combining limit. Our own comments put filling upload memory
  at about 25-30 GB/s ([10](cpu-research/10-copy-bandwidth.md)).
- "12 to 18 ms where 9 were" is the early-asking thread's own result (`watch.rs`), not a parallel asking.
- `VICTORY_WAKE_FEW` and `VICTORY_TOUCHED_LIST` are Blueyes' (from upstream), not El1xr's.
- GPU upload heaps are not available on Windows 10 19044 (`CHANGES.md`), so ReBAR-based ideas do not apply to the
  test PC.

## The reports

| # | Topic |
|---|---|
| [01](cpu-research/01-send-thread.md) | El1xr's send thread and card-list recording, tapin's present fix |
| [02](cpu-research/02-el1xr-small-moves.md) | El1xr's smaller moves against this tree |
| [03](cpu-research/03-blueyes-4gb.md) | Blueyes and victory-4gb: helpers and refreshes |
| [04](cpu-research/04-lap-trident.md) | VIctory-lap, naixue2233, TRIDENT, victory-perf |
| [05](cpu-research/05-neo-lowstutter-ripcuban.md) | Neo, LowStutter, RipcuBAN, CCS03; what limits Neo |
| [06](cpu-research/06-direct-host-memory.md) | The card reading title memory; Kelvaroq |
| [07](cpu-research/07-dirty-tracking.md) | Write tracking in emulators and the Windows write watch |
| [08](cpu-research/08-texture-hash-detile.md) | Texture hashing and detiling |
| [09](cpu-research/09-submission-threads.md) | Submission threads in DXVK, vkd3d-proton and Xenia |
| [10](cpu-research/10-copy-bandwidth.md) | Copy speed into card-visible memory |
| [11](cpu-research/11-thread-pools.md) | Helper pools, wake latency and priorities on Windows |
| [12](cpu-research/12-critical-path.md) | Critical-path measurement and pipelining |
| [13](cpu-research/13-code-map.md) | Map of this tree's refresh, card-copy and copy-back paths |
| [14](cpu-research/14-queue-paths.md) | Every path to the host queue; a send-thread design |
| [15](cpu-research/15-upstream-forks.md) | Upstream and the newest forks |
| [16](cpu-research/16-emulator-mirrors.md) | GPU mirrors of guest memory: Xenia, shadPS4, yuzu, RPCS3 |
| [17](cpu-research/17-native-hle-emulators.md) | Cxbx-Reloaded, fpPS4, Kyty, xemu, Xenia Edge |
| [18](cpu-research/18-pcsx2-dolphin-citra-ppsspp.md) | PCSX2, Dolphin, Azahar, PPSSPP, Vita3K |
| [19](cpu-research/19-wine-fex-qemu-dotnet.md) | Wine, FEX-Emu, Box64, QEMU/KVM and .NET write tracking |
