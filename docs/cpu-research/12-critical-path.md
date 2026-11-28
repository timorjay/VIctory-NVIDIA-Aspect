# 12: Critical-path analysis and pipelining for one submitting thread (research question 7 and measurement method)

Date: 2026-11-28. Scope: what limits the frame once `HostQueue::submit` gets shorter, how to measure that with this tree's `VICTORY_AB` harness, and a two-thread split of `submit()` with the ordering rules visible in the code.

Verification labels:
- **[code]**: read in this clone. Line numbers are for `crates/victory-gpu/src/host.rs` unless stated.
- **[src]**: read from another project's source through raw.githubusercontent.com (the files are saved in `scratchpad/research/dl12/`).
- **[page]**: read from a fetched page.
- **[search]**: known only from a search-result snippet. The page itself was not reachable here: learn.microsoft.com, arxiv.org, docs.rs and the emulator sites do not resolve in this session.
- **[inferred]**: my reasoning or memory, not checked against a source.

---

## 0. Summary

1. **What limits the frame next is probably the card, about 11-12 ms below today's frame.** From the brief's numbers (RTX 5070, Series S 1080p): frame 48.5-49.3 ms, submitting thread busy 42.6-43.9 ms, card idle 10.7-13.3 ms (11.5 ms of it "behind us"), and the submitting thread waits 0.0 ms for the card. The card is therefore busy about 36-38 ms of a frame.
   - Every millisecond taken off the submitting thread's critical path should come off the frame 1:1, down to about 37-38 ms (26-27 fps).
   - Below that the card limits, and the relay or `late_most` waits start to show as "stood waiting for the card" on the card-clock line (lines 824-830).
   - The title's own threads are probably not next. Neo measured about 22 ms on a different machine (i9-12900K and RX 7900 XTX). Here, `VICTORY_ASYNC_SUBMIT=1` took the whole `submit()` off the title's thread and gave 0.0 fps across launches (CHANGES.md lines 664-666), so the title's own work on that thread is not what limits the frame. [code, page; the rest inferred]
   - Caveat: the card's 36-38 ms was measured while it was ~75% busy. It may run faster when fully fed (clocks). The card-pad experiment below measures the real floor.
2. **Measurement plan: three Coz-style "inverse" probes in one run each.** Coz pauses other threads to fake a speedup. Here we add a known delay instead and watch the slope.
   - Probes:
     - a pad on the submitting thread: expected slope 1.0, a sanity check;
     - a pad on the card: expected flat until a knee at about the card's slack, ~11 ms. **This knee is the most useful number**, because it is how much submitting-thread time is worth removing before the card limits;
     - pads on the relay and helper threads: these test whether those threads sit on the chain.
   - Binary-weighted switches (`_1`, `_2`, `_4` ms) give an 8-level sweep in one `VICTORY_AB` run, with 23 s phases.
   - Cross-check with the existing critical-path report (`VICTORY_TIMELINE`, `timeline/report.rs`), which already walks wake-ups and card fences in the same way as WPA's ReadyingThread analysis.
3. **Pipelining split of `submit()`:**
   - **P (prepare)** stays on the submitting thread: asking the write watch, stale settling, refreshes, the lists' steps, and snapshots.
   - **S (send)** goes to a new thread: everything now under `QUEUE_ORDER` (card_dirty, taking sends, recording the sync and compare lists, which today is the 10.6 ms of "copies in the card's memory"), the heaps-records wait, `make_waiting`, `ExecuteCommandLists`, `Signal`, `card_sent` and the push into `LINE`.
   - Expected stage sizes: S about 12.5-13 ms, P about 30-31 ms.
   - Best case the frame drops from ~49 to ~37-38 ms, and the card then limits.
   - With the drains the ordering rules force (every settle or relay wait on P must first wait for S to empty), a realistic result is 40-43 ms (23-25 fps).
   - Doing only the send stage (El1xr's `VICTORY_SEND_THREAD`) is about 1.5-2 ms.

---

## 1. Where the time goes now and what the numbers say

### 1.1 What "the submitting thread" is in this tree [code]

- In the default play set `VICTORY_ASYNC_SUBMIT` is off and `VICTORY_THIN=0` (`scripts/play-nvidia.ps1` lines 35-60, `queue/behind.rs` `on()` at line 638). `submit()` therefore runs on **the title's own thread that calls ExecuteCommandLists**. The 2026-11-28 notes call it "time-critical, 0-13, about 0.8 cores" (CHANGES.md lines 676-678).
- With the relay (`VICTORY_RELAY=2`, which turns on `late` stage 3), `submit(late=true)` returns once the lists are on the queue. Copy-back and landing run on the relay worker (`relay()` doc, lines 2640-2676). The 12.6 ms a frame of copy-back named in the brief therefore most likely runs on the relay thread [inferred from `relay()`'s doc]. The submitting thread waits for it only at `settle`/`relay_wait` points.
- The card clock is at lines 736-830. It reports idle "while the submitting thread was working" through `working()`/`worked()`, which assume *one* thread holds the submission lock (lines 750-772). A split must count both threads as "ours working".

### 1.2 The numbers and the floor they imply

| Resource | Busy per frame | Slack against a 49 ms frame | Source |
|---|---|---|---|
| Submitting thread (submit + copy-back on it) | 42.6-43.9 ms | ~5-6 ms not "working" | brief |
| Card | ≈ 49 - 12 = 36-38 ms | 10.7-13.3 ms idle (11.5 behind us) | brief, card-clock line |
| Thread waiting for the card | 0.0 ms | | brief |
| Title main thread | unknown here; Neo had 22 ms (12900K, 7900 XTX) | ? | Neo README lines 248-253 |

Neo's README says what limited its frame at 38.9 fps: "each at about 25 ms a frame: the title's own main thread (22 ms of its own work), the layer's thread that prepares the card's work (23 ms), and the card (23 ms). (A later test took the card off that list: with half the pixels to draw the frame rate is the same.)" ([raw README](https://raw.githubusercontent.com/KyleS98/VIctory-Neo/HEAD/README.md), lines 248-253) [src]. That last sentence is the same perturbation method this report proposes, applied to the card: change one resource's load and see whether the frame moves.

**Bound (Amdahl or critical path):** in a steady pipeline, frame ≥ max over resources of busy time, and also ≥ the longest per-frame dependency chain. Today the thread is at 88% (43/49) and the card at 76% (37/49).
- Shortening only the thread can gain at most about the card's slack, ≈ 11-12 ms. Beyond that, card work must shrink too.
- That is also why the last round's cuts on the title's threads (guard waits 13.1 → 5.7 ms) moved the frame only 0.4 ms: they were off the chain [brief].

**Open item: the ~6 ms a frame when the submitting thread is not working while the card is busy.** It is not the title's own work in series, because `ASYNC_SUBMIT` would then have gained (CHANGES.md 664: 0.0 fps, preparing -3.3 ms). Two candidates [inferred]:
- (a) the thread waits for the title to hand it the next submission (main or recording threads late);
- (b) the title blocks on a fence that the relay worker signals only after landing (`late_signal`), making the chain title → relay → card.

The timeline report separates the two (§2.2). It matters: under (b) the card's floor is not just "card busy", but card + landing latency for the part the title waits on.

### 1.3 Pipeline depth already in place [code]

title threads record → (optional `ASYNC_SUBMIT` line, `queue/behind.rs`: `VICTORY_SUBMIT_DEPTH` 64 runs, `VICTORY_SUBMIT_FRAMES` 1) → `submit()` → card ← relay worker lands flights (bounded by `late_most`).

So the "allow the submitting thread to work one submission ahead" idea already exists between the title and our thread (when on) and between our thread and the card (flights). What does not exist is overlap *inside* `submit()`.

---

## 2. Measurement plan for the `VICTORY_AB` harness

### 2.1 Background: Coz and virtual speedups [page, src, search]

- Coz is "Coz: Finding Code that Counts with Causal Profiling", Curtsinger and Berger, SOSP 2015, Best Paper ([repo README](https://github.com/plasma-umass/coz); arXiv 1608.03676, not reachable from here).
  - It "predicts what the impact of optimizing code will have on overall throughput or latency".
  - Progress points are `COZ_PROGRESS` for throughput and `COZ_BEGIN`/`COZ_END` for latency ([README](https://raw.githubusercontent.com/plasma-umass/coz/master/README.md)) [page].
- Mechanism, from `libcoz/profiler.cpp` ([raw](https://raw.githubusercontent.com/plasma-umass/coz/master/libcoz/profiler.cpp)) [src]:
  - Each sample that lands in the selected line adds `delay_size` to that thread's `local_delay` (lines ~736-745).
  - In `add_delays` (lines 678-735), a thread whose local delay is behind the global one "pauses this thread to catch up". A thread that is ahead raises `_global_delay` so the others pause.
  - The experiment's duration is wall time minus the inserted delay (lines 360-391). "Speedup" is `delay_size / SamplePeriod`.
  - Pausing everyone else by d whenever the line runs is, relative to them, the line running d faster.
  - Blocked threads are not paused (`is_blocked`), which is how waits on the line stay correct.
- Platforms: Linux (perf_event) and macOS (kperf). **There is no Windows port.**
  - The `coz` Rust crate is only the header shim (progress, begin, end, scope macros). It compiles for `x86_64-pc-windows-msvc`, but there is no sampler behind it ([docs.rs/coz](https://docs.rs/coz), [tracing-coz](https://lib.rs/crates/tracing-coz)) [search].
  - Coz cannot be used on this title. The idea can, done by hand.
- **Inverse virtual speedup, the method used here:** slow one resource by a known amount Δ and measure dFrame/dΔ.
  - Slope ≈ 1: the resource is on the critical path.
  - Slope ≈ 0: it has slack of at least Δ.
  - The Δ where the slope turns from 0 to 1 is that resource's slack. This is the useful number, and it needs no sampler.
  - The model is frame = max(A, B + Δ_B). Padding B leaves the frame flat while Δ_B < A - B. So the card's knee tells how much A (the submitting thread) can shrink before B (the card) limits.

### 2.2 Step 0: the critical-path report this tree already has [code]

`VICTORY_TIMELINE=<s>,<frames>,<file>` (`timeline.rs` lines 1-20) records:
- our spans, including every `stage.next("submit: …")` in `submit()`;
- the waits of the title's imports and of our own locks and condvars (through `WaitOnAddress`), each with its waker;
- the card's submission timestamps.

`report.rs` `Trace::chain` (lines 368-423) walks back from each present: what this thread did since its last wait, then who woke it ("woken, not running yet" is Ready time), or the card via fences (`card()`, lines 425-470: "the card running submissions", "sent, the card not started yet"). This is the same method as WPA's wait analysis:
- In WPA's CPU Usage (Precise), *ReadyingThreadId* is the thread that readied the current one, and *Ready* and *Waits* are the times in the ready queue and blocked. Following readying threads gives the critical path, "the longest chain of dependent operations" ([Microsoft Learn, WPT Exercise 3](https://learn.microsoft.com/en-us/windows-hardware/test/wpt/optimizing-performance-and-responsiveness-exercise-3), [Defrag Tools 156](https://learn.microsoft.com/en-us/shows/defrag-tools/156-critical-path-analysis-windows-performance-analyzer)) [search].
- Caveat from Microsoft's Tech Community: WPA sums overlapping wait and ready per thread, which overstates them ([post](https://techcommunity.microsoft.com/blog/askperf/understanding-lock-contention-in-windows-performance-analyzer-wpa/3507387/replies/3575164)) [search].
- `report.rs` avoids that problem, because it builds one chain end to end (the test at line 861 asserts `p[0].from == p[1].to`).

**Run** `VICTORY_TIMELINE=90+150,5,<file>` at the baseline (warm cache, `-NoSmoothMotion`) and read three sections:
1. "the chain back through all frames, per frame, by cause": the composition of the critical path.
   - Predicted: ~43 ms of `submit:` stages, plus some "woken, not running yet" and "outside our spans" on the title thread.
   - The ~6 ms gap from §1.2 shows as either the title's thread (case a) or "the card"/relay landing (case b).
2. "the card, per frame: … idle between them; of the idle time, by what the chain to the next submission was": names the `submit:` stages that keep the card idle. Expected: refreshes and "copies in the card's memory", about 11.5 ms in total.
3. "threads, per frame: running, waiting": the busy time of the title's main thread on *this* PC, which is the title's slack.

Other tools, if a cross-check is wanted:
- Intel VTune Threading analysis gives wait time with call stacks from context switches ([docs](https://www.intel.com/content/www/us/en/docs/vtune-profiler/user-guide/2023-2/threading-analysis.html)) [search].
- dotTrace's "Activated By" is the same idea ([docs](https://www.jetbrains.com/help/profiler/2022.2/Waiting.html)) [search].
- PIX timing captures have a "GPU Executions" lane per ExecuteCommandLists and a "GPU Work" lane. Gaps between execution bars are the card idle ([PIX timing captures](https://learn.microsoft.com/en-gb/windows/win32/direct3dtools/pix/pix-timing-captures), [PIX blog](https://devblogs.microsoft.com/pix/gpu-timing-data-in-new-timing-captures)) [search].
- Not verified here: Superluminal shows which thread unblocked a wait, Tracy records context switches through ETW (needs admin), and Nsight Systems puts CPU threads, D3D12 calls and GPU workload on one timeline [inferred, from memory].

The in-tree timeline already gives what these do, with our own stage names, so they are not needed.

### 2.3 Step 1: pad switches (new, diagnostics only)

Add the following switches. All are read through `crate::ab::pick`, so `VICTORY_AB` turns them on and off within a run.

| Switch (binary weights) | Where the pad goes | Meaning of the slope |
|---|---|---|
| `VICTORY_PAD_SUBMIT_1/_2/_4` (ms a frame) | in `submit()`, just before `stage.next("submit: sending")` (line 5963), per submission | sanity: should be 1.0. Proves the meter. |
| `VICTORY_PAD_SEND_1/_2/_4` | at the same place but inside `QUEUE_ORDER`, at the start of `card_before` (line ~4540) | same thread, so slope 1; also adds to relay fetch waits on `QUEUE_ORDER` |
| `VICTORY_PAD_CARD_2/_4/_8` (card ms a frame) | a calibrated copy between two card-local buffers, with barriers, in the present's own list (`execute_own`) | **knee = the card's slack = what cutting `submit()` can still buy** |
| `VICTORY_PAD_RELAY_1/_2/_4` | in the relay worker before each landing | slope > 0 means the title or our thread waits on landings (case b in §1.2) |
| `VICTORY_PAD_WIDE_1/_2/_4` | inside each `shadow::wide` job on the helpers | slope > 0 means the submitting thread waits on helpers (Blueyes' finding); 0 means helpers have slack |

Implementation notes [inferred]:
- **Spin, don't sleep.** Use a `QueryPerformanceCounter` loop with `std::hint::spin_loop()`. `Sleep` has 1 ms or 15.6 ms granularity on Windows 10 and gives the core away, which changes what the pad measures.
- **Spread the pad per frame in proportion, the way Coz scales delay with time in the line.** Pad per submission = `target_ms × (this submission's preparing µs) / (last frame's preparing µs)`, using `SUBMISSION_US[0]` from the last frame line. A single lump at one point can be absorbed differently from a spread one.
- **Count the pad on its own** (a new counter; `SPLIT` has all 16 slots used, lines 7731-7732). Print "padded X ms a frame" on the frame line, so the slope is computed against the *measured* pad, not the requested one.
- **Card pad.** A `CopyBufferRegion` of N MB between two default-heap buffers, with UAV or copy barriers on both sides so it serializes on the direct queue.
  - The RTX 5070 has about 670 GB/s, so roughly 0.35 GB per 1 ms of card time [inferred].
  - Calibrate N once with the timeline's card timestamps. Do not use `VICTORY_GPU_TIMING`, which switches `late` off (`late_stage`, line 2585).
  - A shader loop would be finer but needs a new pipeline.
  - A copy uses bandwidth, not ALU, which is fine for a pad.
- With three binary-weighted switches, `VICTORY_AB` phase bits 0-7 give pad levels 0, 1, …, 7 units in one run (`ab.rs`: switch n is on in phases whose number has bit n).

### 2.4 Step 2: the runs

Use AGENTS.md's harness and rules: diagnostics build, `autotest.ps1` from a copy of the same save, warm (not "warming"), phases of about 23 s (30 s phases lined up with a cycle in the title's scene and biased results).

```powershell
# one run per probe; 8 phases x 23 s = 184 s a cycle, 3 cycles ≈ 9.5 min
.\scripts\autotest.ps1 -Exe $gameExe -NoSmoothMotion -Seconds 560 -More @{ VICTORY_AB='23,VICTORY_PAD_CARD_2,VICTORY_PAD_CARD_4,VICTORY_PAD_CARD_8' }
.\scripts\autotest.ps1 -Exe $gameExe -NoSmoothMotion -Seconds 560 -More @{ VICTORY_AB='23,VICTORY_PAD_SUBMIT_1,VICTORY_PAD_SUBMIT_2,VICTORY_PAD_SUBMIT_4' }
.\scripts\autotest.ps1 -Exe $gameExe -NoSmoothMotion -Seconds 560 -More @{ VICTORY_AB='23,VICTORY_PAD_RELAY_1,VICTORY_PAD_RELAY_2,VICTORY_PAD_RELAY_4' }
```

(Check how `-More` reaches the launcher in `autotest.ps1` before relying on this exact form [not verified].)

For each phase, `ab.rs` already logs mean, median, p90 and draws per frame (lines 95-104). For each run:
1. Drop phases whose draws a frame differ by more than ~3% from the cycle's median. AGENTS.md: "compare against the scene's load (draws or list calls a frame), not frame time alone".
2. Fit median frame against measured pad: `frame = max(F0, c + s·pad)` (a hinge). Report s, the knee, and the 95% interval over the three cycles.
3. Check that the card-clock line moves as it should:
   - submit pad: "idle behind us" grows about 1:1.
   - card pad below the knee: idle shrinks 1:1 and the frame stays flat.
   - card pad past the knee: "stood waiting for the card" rises above 0.

**Expected results, if the model is right:**

| Probe | Expected slope | Expected knee |
|---|---|---|
| Submit pad | ≈ 1.0 | none |
| Card pad | ≈ 0 | ≈ 10-12 ms, then ≈ 1.0 |
| Relay pad | small if case (a), ≈ 0.3-1.0 if case (b) | |
| Wide pad | between 0 and 1: the share of refresh time the submitting thread waits on helpers (Blueyes said helpers are idle half the time, so expect < 0.5) | |

**Decision rule:** the card knee K is the budget.
- Moves on the submitting thread worth up to K ms show up 1:1 in frame time.
- Anything beyond K has to come with card-side savings (the hash and compare passes, copies; the brief rules out picture-lowering).
- If K is small (< 5 ms), the split in §3 is not worth its risk yet. Look at the card first.

A separate check of the card floor, measurement only and not a shipping change: like Neo, run `-Resolution 540` against 1080 across launches (resolution does not switch within a run). If the fps does not move, the card's pixel work is not limiting.

**Caveat on in-run phases.** CHANGES.md lines 664-668: `ASYNC_SUBMIT` looked like +2-10 ms within one run but 0.0 fps across launches. "Phases of one run suit switches that do not change how much is held in flight."
- Thread pads do not change how much is in flight.
- The card and relay pads do somewhat: more flights wait, and `late_most` may bind. For those, confirm the knee with one `ab.ps1` pair at a fixed pad (`-NewMore @{VICTORY_PAD_CARD_8='1'}`).

---

## 3. Pipelining in emulators and translation layers: how others overlap and stay correct

| Project | Split | Depth or bound | How later reads of CPU memory stay correct | Source |
|---|---|---|---|---|
| **Dolphin** dual core | CPU thread writes the GX FIFO; GPU thread `RunGpuLoop` consumes it | `SyncGPU` budget in ticks: `m_config_sync_gpu_min_distance`/`max_distance`; CPU waits when `now >= max_distance` (`WaitForGpuThread`) | "Deterministic dual core": the CPU thread *preprocesses* the FIFO and copies memory the GPU will read (display lists) into an aux FIFO (`OnDisplayList` → `PushFifoAuxBuffer(start_address, size)` when `is_preprocess`). The GPU thread later pops the snapshot, not live RAM. Register reads call `SyncGPUForRegisterAccess` | [Fifo.cpp](https://raw.githubusercontent.com/dolphin-emu/dolphin/master/Source/Core/VideoCommon/Fifo.cpp) lines 154-218, 538-594; [OpcodeDecoding.cpp](https://raw.githubusercontent.com/dolphin-emu/dolphin/master/Source/Core/VideoCommon/OpcodeDecoding.cpp) lines 143-170 [src] |
| **DXVK** | app thread → CS thread (`DxvkCsThread`, records Vulkan) → **submit thread** (`dxvk-submit`, `vkQueueSubmit`/present) → **finish thread** (`dxvk-queue`, waits on timeline semaphores) | `MaxQueuedCsChunks = 256` (the app syncs to seq - 256); D3D11 `MaxPendingSubmits = 6`, `MinFlushIntervalUs = 750`; submit queue bounded by `MaxNumQueuedCommandBuffers` | Data is copied into CS chunks at the API call. Readbacks call `SynchronizeCsThread(seq)`. **The submit thread signals `m_submitTimeline` for every entry whatever the submit status** (a fence value is never left unsignalled). It measures GPU idle as time the finish thread waits with an empty queue (`m_gpuIdle`) | [dxvk_queue.cpp](https://raw.githubusercontent.com/doitsujin/dxvk/master/src/dxvk/dxvk_queue.cpp) lines 47-60, 126-220; [dxvk_cs.cpp](https://raw.githubusercontent.com/doitsujin/dxvk/master/src/dxvk/dxvk_cs.cpp) lines 117-134; [d3d11_context_imm.cpp](https://raw.githubusercontent.com/doitsujin/dxvk/master/src/d3d11/d3d11_context_imm.cpp) lines 9-11 [src] |
| **PCSX2** MTGS | EE thread writes a ring buffer; GS thread renders | `VsyncQueueSize = 2` frames (Config.h line 850); the EE sleeps on `s_sem_Vsync` past it. Comment: "If the MTGS is allowed to queue a lot of frames in advance, it creates input lag" | GIF packets are copied *into* the ring (by value). GS reads that the EE needs (`InitAndReadFIFO`) send a packet then `WaitGS` (a full drain), unless the user picks unsynchronized download | [MTGS.cpp](https://raw.githubusercontent.com/PCSX2/pcsx2/master/pcsx2/MTGS.cpp) lines 262-296 [src] |
| **RPCS3** | RSX thread plus `dma_manager` offload thread (raw and vector copies, indexed emulation, backend control) | counter pair `m_enqueued_count`/`m_processed_count` | `dma_manager::sync()` spins until processed == enqueued before anything that must see the copies; a memory fault flag lets the offloader defer | [RSXOffload.cpp](https://raw.githubusercontent.com/RPCS3/rpcs3/master/rpcs3/Emu/RSX/RSXOffload.cpp) lines 16-200 [src] |
| **Xenia** | guest writes the ring buffer; `CommandProcessor::WorkerThreadMain` executes up to the write pointer | ring and write-pointer event | Reads guest memory *when executing*, as the console's GPU does. Correctness comes from the guest's own fences and from shared-memory watches. This is the same assumption as this tree's `late()` ("as on the console, where the card reads title memory when it runs") | [command_processor.cc](https://raw.githubusercontent.com/xenia-project/xenia/master/src/xenia/gpu/command_processor.cc) lines 196-245 [src]; host.rs lines 2570-2576 [code] |
| **yuzu** async GPU / Ryujinx threaded renderer | guest GPU commands to a GPU thread (`ThreadManager::SubmitList`); Ryujinx `ThreadedRenderer` queues backend calls | sync points and fences flush the queue | (not fetched: the official repos are gone; mirrors found at [Citron cgit](https://sillymon.ch/cgit/Citron/tree/src/video_core/gpu_thread.cpp?h=master), [openpunk](https://git.openpunk.com/OpenPunk/yuzu/src/commit/40dc893c372c81c687eca2d0b964220a8f8aeab4/src/video_core/gpu_thread.cpp)) [search only] |
| **This tree** | title threads → (`ASYNC_SUBMIT` lane) → `submit()` → card → relay worker | `VICTORY_SUBMIT_DEPTH` 64, `VICTORY_SUBMIT_FRAMES` 1, `late_most` lists | write watch and guards; the flight list `LINE.written`; per-range flight counts (`shadow::Flights`); `QUEUE_ORDER` numbering of sends against relay fetches | [code] |

Lessons that apply here [inferred from the above]:
1. **Every stage boundary needs a bound and a drain.** Dolphin has a max distance, DXVK 256 chunks and 6 submits, PCSX2 2 vsyncs, RPCS3 a counter sync. The drain is what every observer calls before reading: DXVK's `SynchronizeCsThread`, PCSX2's `WaitGS`, RPCS3's `sync`.
2. **Correctness when CPU memory is read later comes from one of two places.** Either copy at hand-off (Dolphin's aux FIFO, PCSX2's ring, DXVK's chunks), or accept console semantics of late reads plus watches (Xenia, this tree's flights).
   - The split proposed below keeps this tree's choice. The `card_before` code already says "The bytes as they are now, whatever later submissions put there" (line ~4570): sends can already carry bytes newer than their submission.
3. **A send thread must signal every reserved fence value, even on error** (DXVK). That is the brief's open risk for El1xr's send thread.
4. **Two stages of about half each give close to 2× throughput only if the drains are rare.** For a two-stage pipeline over k submissions:

   makespan = P₁ + Σᵢ max(Pᵢ₊₁, Sᵢ) + S_k

   In steady state across frames, frame ≈ max(ΣP, ΣS) + (drains × average S left in flight) + hand-off cost. With P = 30 and S = 13, the thread chain goes from 43 to ~30-31 ms (1.4×). That is capped here by the card at ~37 ms.

---

## 4. A two-thread split of `submit()`: stages and ordering rules visible in the code

### 4.1 Stages, in today's order (host.rs)

| # | Stage (span name) | Lines | Cost a frame (brief and CHANGES) |
|---|---|---|---|
| 0 | `close_pristine`; take the **submission lock** `self.submitted` (lines 5747-5751: "One submission at a time from preparation to copy-back: snapshots and the ranges shaders write are per host copy, not per submission") | 5745-5752 | lock wait (SPLIT[11]) |
| 1 | card steps planned (`card_steps`) | 5758-5765 | SPLIT[12] |
| 2 | waiting for flights it reads from: `settle`/`relay_wait(WHY_READ)` | 5766-5786 | SPLIT[13] |
| 3 | `begin_sync_heaps` (or after the asking) | 5791-5793 | |
| 4 | the sweep (only with nothing in the air or every 1.5 s) | 5800-5823 | |
| 5 | `STARTED++`, `shadow::preparing(n)` (a **global** `PREPARED`, shadow.rs line 978) | 5824-5827 | |
| 6 | asking the write watch once (`ask_once`) | 5846-5859 | part of 13.9 ms refreshes and asking |
| 7 | title bytes under flights' writes: `stale_under_flights` → `settle_stale` | 5861-5884 | |
| 8 | `air = line().written.clone()` | 5886 | |
| 9 | refreshes ahead of writes; the lists' steps (`run_deferred`); `batch.fill()`; the last refreshes `batch.flush()`; `ask_once_end` | 5887-5906 | refreshes 13.9 ms; copies and fills |
| 10 | snapshots (`take_snapshots`: global `SNAPS`, `wide` jobs) | 5908-5919 | SnapshotUs |
| 11 | `card_results_low` → `settle(WHY_MOST)`; `picked::declare`; `shadow.writing(at,len)`; `declared_writes` | 5921-5937 | |
| 12 | `card_before`: **takes `QUEUE_ORDER`** (line 4540), `card_dirty(sent_as)`, `send::take`, records the sync list with hash passes and **executes it at once** (line 4664), `drop(order)` (line 4673), then plans the compare (`check`) | 5938, 4527-4790 | **10.6 ms** "copies in the card's memory" (CHANGES line 540: what changed ~3, recording ~3, taking 0.8-1.4) |
| 13 | `placed_copy` (the sends are taken: references) | 5940-5943 | |
| 14 | compare list placed last; `drop(heaps_synced)` (the wait for the heaps' records); `make_waiting` | 5944-5961 | SPLIT[15] |
| 15 | sending: `*submitted += 1`, `ExecuteCommandLists` per part, compare, `Signal(fence, submitted)`, `awake::sent`, `card_sent` | 5963-6006 | **1.9-2.2 ms** (plus closing host lists 2.3-3.1 ms and ECL 2.7, CHANGES 540-542) |
| 16 | noting what is in the air (`back`, `texture_back_ranges`, `writes`), `Sent` → `send_late` pushes the `Flight` into `LINE`, `join_ranges(written, …)`, then perhaps `settle`/`relay_wait`, `land()` | 6007-6030, 5442-5490 | |

### 4.2 The split

- **P, the prepare thread** (today's submitting thread; with `ASYNC_SUBMIT` the lane thread): stages 0-11 and 13's bookkeeping for submission N+1.
- **S, the send thread** (new, FIFO, one submission at a time): stages 12, 14, 15 and 16 for submission N.
  - S is the part already fenced off by `QUEUE_ORDER` from the taking "until what is taken is on the queue" (lines 2720-2728). Moving it to its own thread keeps that critical section whole.
  - This is the "record card copies" and "send" stages together, the combination of El1xr's `VICTORY_CARD_RECORD_SEND` (fe16a09238) and `VICTORY_SEND_THREAD` (a8c53e9740). Another agent's report covers those commits.

Expected sizes: S ≈ 10.6 (card copies) + 1.9-2.2 (send) + heaps wait ≈ 12.5-13 ms; P ≈ 43 - 13 ≈ 30-31 ms.

### 4.3 Ordering rules the code shows (each needs a change or a check)

| # | Rule | Code evidence | What the split must do |
|---|---|---|---|
| R1 | **Shader-write ranges must be declared before the next submission's refreshes look.** `shadow.writing(at,len)` from `picked::declare` and the flight counts (`shadow::Flights`, shadow.rs lines 993-1002: "the next refresh would have put title bytes over what the second flight's shaders were writing") | lines 5933-5936 | keep `picked::declare` and `writing()` **on P**, at the end of P(N), before P(N+1) starts |
| R2 | **`air` for N+1 must include N's back ranges.** Today `join_ranges(written, sent.back …)` runs in `send_late` after `submit` returns (lines 5450-5460); P(N+1) reads `line().written` at line 5886 | 5886, 5450 | compute `back = picked::with(declared, …)` and `texture_back_ranges` on P and join them into `LINE.written` (or a "handed to S" set that `line().written` includes) **at hand-off**, before P(N+1) |
| R3 | **One submission at a time "from preparation to copy-back".** The submission lock guards `*submitted` and is passed to `settle(&mut submitted, …)` | 5747-5751, 5555 | split it into a prepare lock (P) and a queue lock that owns `*submitted` (S). Every `settle`/`relay_wait` that P calls (stages 2, 7, 11; `send_late` WHY_WRITES/WHY_READ/WHY_MOST) must **first wait until S is empty**, because "everything in the air" now includes what S has not sent. These are the drains that cost overlap. Count them a frame (the `LATE_STATS`/WHY counters) before building |
| R4 | **Queue order and fence values.** `*submitted += 1` then `Signal` (lines 5979-6001). The sync list is executed inside `card_before` ahead of the lists (line 4664). Relay fetches take `QUEUE_ORDER` too (lines 4980, 5031) | | S is the only thread that touches the direct queue for flights, FIFO. Reserve the fence value on S, not P. **Signal every reserved value even on error or panic** (DXVK does), else the title and relay hang |
| R5 | **Other queue paths order behind S.** `execute()` (sync submissions: present when not late, read-backs, maps, clears), `execute_own` (the present's copy), tile mappings, copy-back fallback, defrag reads, relay fetches on the drawing queue | 5402-5406, 5492-5520 | each first drains S (the tapin fix d86d0ebb: Present must wait for the send thread, device lost 5/5 → 0/46) |
| R6 | **Per-submission globals become per-submission state.** `shadow::preparing(n)` (`PREPARED`, a global), `SNAPS` (global list taken by `take_snapshots`), `Batch::reused()` (`batch.placed` drained at line 5941, `give_back` at the end), `copystat::submission_begins/ends`, `SPLIT` | shadow.rs lines 978, 1795; host.rs 5841, 5941, 6025 | double-buffer `Batch` (P fills one while S drains the other); give `placed`, the snapshot list and `PREPARED`'s count to S inside the hand-off packet |
| R7 | **Card copies: S takes while P refreshes the same copy.** `card_dirty` swaps `touched` and takes `dirty` per copy under a lock (shadow.rs lines 653-686); `send::take` copies "the bytes as they are now, whatever later submissions put there" | | allowed by design (late-read semantics), **if** a refresh writes the bytes *before* it pushes the range and sets `touched` (Release). Otherwise S can clear a mark for bytes P has not finished, and the update is lost. Check the refresh path for that order |
| R8 | **Heaps' records.** `begin_sync_heaps` begins on P(N); its wait (`drop(heaps_synced)`) and `make_waiting` must precede N's `ExecuteCommandLists` | 5793, 5956-5959 | move the guard to S. N+1's heap sync may write slots N's unsent lists read: the same late-read assumption as flights, but verify with `upcheck` |
| R9 | **The card clock's "working" assumes one thread** | 750-772 | count "ours working" while P **or** S works, else "idle behind us" reads low after the split |
| R10 | **The sweep needs nothing in the air** | 5800-5823 | also needs S empty |

### 4.4 Expected ms

| Step | Moves to S | Submitting-thread chain | Frame (expected) | Risk |
|---|---|---|---|---|
| A: send only (stage 15-16; El1xr `SEND_THREAD`) | 1.9-2.2 ms plus perhaps list closes | -1.5 to -2 ms | 49 → ~47 | R3-R5, R9 |
| B: A plus card copies (stage 12-14; El1xr `CARD_RECORD_SEND`) | +10.6 ms | -8 to -12 ms | best ~37-38 (card-bound), realistic 40-43 | plus R1, R2, R6-R8 |
| C: B plus refreshes on helpers (Q1) | — | — | no frame gain beyond the card floor unless card work also shrinks | |

"Realistic" assumes 60-80% of S overlaps P. Each drain under R3 costs about the S time still queued, on average ~half an S per drain [inferred]. The card-pad knee from §2 decides whether step B's last few ms can show at all.

---

## 5. What still needs an in-game run

- Every number in §2.4 and §4.4 is a prediction. None of the pad switches exist yet. The timeline chain on this PC has not been read for this report.
- Only the RTX 5070 / Ryzen 7 7700 / Windows 10 19044 figures from the brief were used. Neo's figures are from an i9-12900K with an RX 7900 XTX.
- Recommended order:
  1. timeline chain (no code change);
  2. card-pad knee (one diagnostics switch);
  3. relay pad;
  4. only then step A, then step B, each with `ab.ps1` pairs across launches.

## Sources

- Local: `crates/victory-gpu/src/host.rs` (lines given above), `crates/victory-gpu/src/ab.rs`, `crates/victory-gpu/src/timeline.rs`, `crates/victory-gpu/src/timeline/report.rs`, `crates/victory-gpu/src/queue/behind.rs`, `crates/victory-gpu/src/shadow.rs`, `CHANGES.md` (lines 540-542, 653-701), `docs/findings.md` ("What is next" item 1: "split what one submission does over two threads in a row"), `docs/testing.md`, `scripts/play-nvidia.ps1`.
- Coz: https://github.com/plasma-umass/coz ; https://raw.githubusercontent.com/plasma-umass/coz/master/libcoz/profiler.cpp ; https://docs.rs/coz ; https://lib.rs/crates/tracing-coz
- Neo: https://raw.githubusercontent.com/KyleS98/VIctory-Neo/HEAD/README.md (lines 248-253)
- Dolphin: https://raw.githubusercontent.com/dolphin-emu/dolphin/master/Source/Core/VideoCommon/Fifo.cpp ; https://raw.githubusercontent.com/dolphin-emu/dolphin/master/Source/Core/VideoCommon/OpcodeDecoding.cpp
- DXVK: https://raw.githubusercontent.com/doitsujin/dxvk/master/src/dxvk/dxvk_queue.cpp ; https://raw.githubusercontent.com/doitsujin/dxvk/master/src/dxvk/dxvk_cs.cpp ; https://raw.githubusercontent.com/doitsujin/dxvk/master/src/d3d11/d3d11_context_imm.cpp
- PCSX2: https://raw.githubusercontent.com/PCSX2/pcsx2/master/pcsx2/MTGS.cpp ; https://raw.githubusercontent.com/PCSX2/pcsx2/master/pcsx2/Config.h
- RPCS3: https://raw.githubusercontent.com/RPCS3/rpcs3/master/rpcs3/Emu/RSX/RSXOffload.cpp
- Xenia: https://raw.githubusercontent.com/xenia-project/xenia/master/src/xenia/gpu/command_processor.cc
- yuzu mirrors (not fetched): https://sillymon.ch/cgit/Citron/tree/src/video_core/gpu_thread.cpp?h=master ; https://git.openpunk.com/OpenPunk/yuzu/src/commit/40dc893c372c81c687eca2d0b964220a8f8aeab4/src/video_core/gpu_thread.cpp
- WPA (search snippets only): https://learn.microsoft.com/en-us/windows-hardware/test/wpt/optimizing-performance-and-responsiveness-exercise-3 ; https://learn.microsoft.com/en-us/shows/defrag-tools/156-critical-path-analysis-windows-performance-analyzer ; https://techcommunity.microsoft.com/blog/askperf/understanding-lock-contention-in-windows-performance-analyzer-wpa/3507387/replies/3575164
- VTune: https://www.intel.com/content/www/us/en/docs/vtune-profiler/user-guide/2023-2/threading-analysis.html ; dotTrace: https://www.jetbrains.com/help/profiler/2022.2/Waiting.html
- PIX: https://learn.microsoft.com/en-gb/windows/win32/direct3dtools/pix/pix-timing-captures ; https://devblogs.microsoft.com/pix/gpu-timing-data-in-new-timing-captures

Network note: learn.microsoft.com, arxiv.org, docs.rs and the emulator sites do not resolve in this session. Those claims rest on search snippets and are marked as such.
