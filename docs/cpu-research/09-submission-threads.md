# 09: Taking queue submission off the critical thread (prior art, D3D12 call costs, our queue paths)

Research question 3 from the brief, approached from prior art: how DXVK, vkd3d-proton and Xenia take queue work
off the thread that prepares it, what ExecuteCommandLists (ECL) and Signal cost, and which design fits
`crates/victory-gpu`.

Legend: **[read]** = I read the source or page myself. **[search]** = a search-result summary only, because the
page host was blocked from this session (developer.nvidia.com and learn.microsoft.com do not resolve here; they
have to be allowed in the session's network settings before anyone can read those pages directly).
**[inferred]** = my reasoning, not measured.

Sources were fetched 2026-11-28 from the default branches:
- DXVK `master`. The last commit touching `src/dxvk/dxvk_queue.cpp` is `4f1781c` (2026-11-06). `1cad6cd`
  "Rework submission synchronization" (2026-10-09) and `852d454` "Improve hang detection" (2026-10-08) are the
  relevant recent ones. <https://github.com/doitsujin/dxvk/commits/master/src/dxvk/dxvk_queue.cpp>
- vkd3d-proton `master`. The last commit touching `libs/vkd3d/command.c` is `7a7565c` (2026-11-23). The
  device-removed fence change is `750061a` (2026-10-05), "Signal ID3D12Fence to UINT64_MAX when device is
  removed". <https://github.com/HansKristian-Work/vkd3d-proton/commits/master/libs/vkd3d/command.c>
- Xenia `master`: `src/xenia/gpu/d3d12/d3d12_command_processor.cc` and `src/xenia/ui/d3d12/d3d12_presenter.cc`.
- crbns/victory-tapin `HEAD`: `crates/victory-gpu/src/host/send_thread.rs`, plus commit `d86d0ebb`.

---

## 1. DXVK

### 1.1 The CS thread: `DxvkCsThread` (src/dxvk/dxvk_cs.cpp) [read]
<https://raw.githubusercontent.com/doitsujin/dxvk/master/src/dxvk/dxvk_cs.cpp>

- **How the queue works.** The D3D11 front end records *closures* ("CS chunks") instead of Vulkan commands.
  `dispatchChunk` pushes a chunk with a rising sequence number (`++m_queueOrdered.seqDispatch`) into a
  mutex-guarded vector and calls `notify_one`.
- **Backpressure.** If `seq >= MaxQueuedCsChunks` (256, `dxvk_cs.h:514`), the producer calls
  `synchronize(seq - MaxQueuedCsChunks)`, so it never runs more than 256 chunks ahead.
- **The worker.** `threadFunc` swaps the whole queue out under the lock (two vectors, "to potentially reduce lock
  contention") and runs every chunk in order. After a chunk with a sequence number it stores `m_seqOrdered` and
  calls `notify_all` on `m_condOnSync`.
- **Waiting.** `synchronize(seq)` skips the lock entirely when `seq <= m_seqOrdered` ("Avoid locking if we know
  the sync is a no-op"). This is a ticket wait, not a drain.
- **High-priority queue.** `injectChunk(HighPriority, …)` can jump ahead of the ordered queue for work that has
  no ordering dependency.
- **Errors.** The whole loop sits in `try { … } catch (const DxvkError&)`, which only logs. After an exception
  the thread has exited and `m_seqOrdered` never moves again, so any later `synchronize` would block for good.
  The "every ticket must complete" rule matters for exactly this reason. Our code must not copy this weakness.

**What it means here:** DXVK moves the *recording* off the app thread, not only the submission. That is the
same direction as El1xr's `VICTORY_CARD_RECORD_SEND` (research question 2): an op that is "record these hash
passes, then execute" fits a closure FIFO naturally (section 5).

### 1.2 The submission queue: `DxvkSubmissionQueue` (src/dxvk/dxvk_queue.cpp, dxvk_queue.h) [read]
<https://raw.githubusercontent.com/doitsujin/dxvk/master/src/dxvk/dxvk_queue.cpp>

- **Two threads.** `dxvk-submit` (`submitCmdLists`) and `dxvk-queue` (`finishCmdLists`).
- **One FIFO holds both kinds of entry.** `std::queue<DxvkSubmitEntry> m_submitQueue` holds both **submissions**
  (`submit()`) and **presents** (`present()`). `DxvkSubmitEntry` is either `submit.cmdList` or
  `present.presenter`. Present is therefore just the next entry in the same FIFO: it can never overtake the
  frame's command buffers.
- **Backpressure.** `submit()` waits until `m_submitQueue.size() + m_finishQueue.size() <=
  MaxNumQueuedCommandBuffers` (32, `dxvk_limits.h:17`).
- **The submit thread holds the queue lock for each call.** It takes the front entry, then, under
  `m_mutexQueue` (the lock that also protects the `VkQueue` for outside users through
  `lockDeviceQueue()`/`unlockDeviceQueue()`), calls `cmdList->submit(...)` or `presenter->presentImage(...)`.
- **The timeline is signalled whatever happened** (`dxvk_queue.cpp:168-169`):
  ```cpp
  if (entry.timeline)
    m_submitTimeline.signal(entry.timeline);
  ```
  This runs after the submit whether it succeeded or not. After `VK_ERROR_DEVICE_LOST` nothing more is submitted
  ("Don't submit anything after device loss so that drivers get a chance to recover"), but entries are still
  popped and their tickets still signalled. A waiter in `synchronizeSubmission(id)` (`m_submitTimeline.wait(id)`)
  therefore cannot hang.
- **How errors spread.** The thread stores the status in `std::atomic<VkResult> m_lastError` and the front end
  reads it later. A non-device-lost error calls `m_device->waitForIdle()`.
- **The finish thread.** It waits on the timeline semaphores with a timeout (`m_submissionTimeout`, 5 s by
  default, configurable since `6820e92`) and treats `VK_TIMEOUT` as `VK_ERROR_DEVICE_LOST` ("Sometimes we just
  don't get DEVICE_LOST from the driver"). It then releases resources (`notifyObjects`) and recycles the command
  list.
- **Three ways to wait.** `synchronizeSubmission(id)` waits for one ticket (DXVK's equivalent of "wait until my
  op was sent"). `synchronize()` waits until the submit FIFO is empty. `waitForIdle()` also waits for the
  finish FIFO.

### 1.3 Present ordering (src/d3d11/d3d11_swapchain.cpp, src/dxvk/dxvk_device.cpp) [read]

`D3D11SwapChain::PresentImage` does not present on the app thread. It `EmitCs`'s a closure ("Present from CS
thread so that we don't have to synchronize with it first", lines 514-570). On the CS thread the closure
blits into the swap image, `ctx->flushCommandList(...)` (that submission goes into the submission FIFO), then
`cDevice->presentImage(...)`, which is `m_submissionQueue.present(presentInfo)` (`dxvk_device.cpp:589-603`). The
order is therefore: frame command buffers, then the blit command buffer, then the present, all in one FIFO. The
app thread only calls `FlushCsChunk()`.

**What carries over:** whatever thread puts the frame's last ECL on the queue should also be the thread that
calls Present, or Present must be an entry in the same FIFO. "Present waits for the send thread to drain"
(tapin `d86d0ebb`) is the minimal version of this.

## 2. vkd3d-proton

### 2.1 One FIFO of typed queue operations (libs/vkd3d/command.c, vkd3d_private.h) [read]
<https://raw.githubusercontent.com/HansKristian-Work/vkd3d-proton/master/libs/vkd3d/command.c>

`vkd3d_private.h:3769-3779`:
```c
enum vkd3d_submission_type {
    VKD3D_SUBMISSION_WAIT, VKD3D_SUBMISSION_SIGNAL, VKD3D_SUBMISSION_EXECUTE,
    VKD3D_SUBMISSION_BIND_SPARSE, VKD3D_SUBMISSION_STOP,
    VKD3D_SUBMISSION_QUEUE_USING_CALLBACK, VKD3D_SUBMISSION_DRAIN, VKD3D_SUBMISSION_RESOURCE_RETAIN };
```

- **Every queue-facing D3D12 method only enqueues.**
  - `d3d12_command_queue_ExecuteCommandLists` (command.c:24057) builds `sub.execute` and calls
    `d3d12_command_queue_add_submission`.
  - `d3d12_command_queue_Signal` (24476) and `d3d12_command_queue_Wait` (24493) enqueue `SIGNAL`/`WAIT` and
    return `S_OK` at once. `Wait` registers a pending GPU wait ticket first.
  - `UpdateTileMappings` (23682) and `CopyTileMappings` (23877) build sparse binds and enqueue `BIND_SPARSE`. The
    resource is incref'd, which keeps it alive until the worker runs.
- **Enqueueing.** `d3d12_command_queue_add_submission` (26468) takes `queue_lock`, appends to the
  `submissions` array, increments `inflight_submissions` and calls `pthread_cond_signal`. Before the lock it
  issues a non-temporal store barrier, so `CopyDescriptors` writes are ordered with the submit thread.
- **The worker.** `d3d12_command_queue_submission_worker_main` (26529, thread name `vkd3d_queue`) pops the front
  entry and switches on its type:
  - `WAIT`/`SIGNAL` call the fence code.
  - `EXECUTE` builds the initial-transition command buffer and calls `d3d12_command_queue_execute`.
  - `BIND_SPARSE` calls `vkQueueBindSparse`. Consecutive binds are batched: every other type first calls
    `d3d12_command_queue_flush_bind_sparse`.
  - `DRAIN` increments `queue_drain_count` and signals the condition.
  - `QUEUE_USING_CALLBACK` runs an arbitrary callback on the queue thread.
- **Present is a callback op.** `dxgi_vk_swap_chain_present` (swapchain.c:1214-1216) comments "Need to process
  this task in queue thread to deal with wait-before-signal. All interesting works happens in the callback." It
  calls `d3d12_command_queue_enqueue_callback(chain->queue, dxgi_vk_swap_chain_present_callback, chain)`. The blit
  and the `vkQueuePresentKHR` both happen on the queue thread, in FIFO order behind the frame's ECLs.
- **Exclusive outside access is "drain, then hold the lock".** `d3d12_command_queue_acquire_serialized` (26481)
  enqueues a `DRAIN` op and waits on `queue_drain_count` *while keeping `queue_lock`*, so nothing new can be
  enqueued. `vkd3d_acquire_vk_queue` uses it for interop (26845). This is exactly our "Present / ResizeBuffers
  must wait for the send thread" case, done as a FIFO op rather than as a special wait.

### 2.2 Fences and device loss [read]
- **On removal, every fence completes.** command.c:531-541: if the device is removed,
  `vkd3d_waiting_fence_signal_fence` still retires the pending update and then
  `d3d12_fence_signal_cpu_timeline_semaphore(info->fence, UINT64_MAX)`. The comment reads: "A removed device
  completes every fence to UINT64_MAX, which also releases any CPU waiters, events and queued GPU waits that
  would otherwise never wake up. Retire the pending update first so that ordered signals do not wait on it
  forever."
- **Completed values on a removed device.** 1408-1410 and 1436 make `GetCompletedValue` return `UINT64_MAX` on a
  removed device and treat any value as reached (commit `750061a`, 2026-10-05). This copies native D3D12
  behaviour. [read, as vkd3d's own description of native D3D12]
- **How errors spread.** Errors after a submit are reported with `VKD3D_DEVICE_REPORT_FAULT_AND_BREADCRUMB_IF(...,
  vr == VK_ERROR_DEVICE_LOST, vr)` and `d3d12_device_mark_as_removed` (24088, 24238). There is no unwinding to
  the caller: ECL is `void`, as in native D3D12.

**What carries over:** (a) Signal, Wait, tile mappings and Present are all ops in one FIFO, so the order is
program order by construction. (b) A removed device completes fences to `UINT64_MAX`. Native D3D12 already does
this, so our only hang risk is a value that *we* never signalled while the device was alive.

## 3. Xenia D3D12 [read]
<https://raw.githubusercontent.com/xenia-project/xenia/master/src/xenia/gpu/d3d12/d3d12_command_processor.cc>

- **No submit thread under the command processor.** Xenia's whole command processor already runs on its own GPU
  thread, separate from the guest CPU threads. It records into a CPU-side `DeferredCommandList` and replays it
  into one real list at `EndSubmission` (2755-2830).
- **Exactly one ECL per submission.** Source comment: "Only one deferred command list must be executed in the
  same ExecuteCommandLists - the boundaries of ExecuteCommandLists are a full UAV and aliasing barrier"
  (2798-2809). Then `completion_timeline_->SignalAndAdvance(direct_queue)`.
- **Tile mappings.** Queue operations done directly, such as UpdateTileMappings, are tracked with
  `queue_operations_done_since_submission_signal_`, and "will be awaited alongside the last submission".
- **The presenter.** `ui/d3d12/d3d12_presenter.cc` runs on the UI thread on the *same* direct queue. It does ECL,
  then Signal, then `swap_chain->Present`, then Signal again (1074-1094). Its comment: "Even if presentation has
  failed, work might have been enqueued anyway … [so the signal goes in regardless]". The guest output refresh
  also signals "even if the refresher has returned false … better to put an excessive signal and wait slightly
  longer … than to destroy the resource while it's still in use" (437-446).

**What carries over:** always signal, even on failure. ECL boundaries are semantic (barriers and state decay),
so lists cannot be merged across them freely. Our code relies on that too (host.rs ~5945: "Buffers decay to
COMMON between ExecuteCommandLists calls, so submit the compare separately").

## 4. What D3D12 submission calls cost

| Claim | Source | Status |
|---|---|---|
| Aim for 5-10 ECL calls a frame, with enough GPU work in each to hide the OS scheduling overhead of each call | NVIDIA, "Advanced API Performance: Command Buffers" <https://developer.nvidia.com/blog/advanced-api-performance-command-buffers/> and "DirectX 12 Do's and Don'ts" <https://developer.nvidia.com/dx12-dos-and-donts-updated> | [search] |
| That OS scheduling overhead is about 50-80 µs per ECL. If a call's lists finish faster, a bubble forms in the hardware queue (visible in GPUView) | NVIDIA Command Buffers blog (above) | [search] |
| 15-30 command lists and 5-10 ECLs a frame; avoid short command lists | NVIDIA GDC 2016 deck <https://developer.download.nvidia.com/gameworks/events/GDC2016/AdvancedRenderingwithDirectX11andDirectX12.pdf> | [search] |
| Each ECL has a fixed CPU cost and triggers a flush. Put at least 200 µs, preferably 500 µs, of GPU work in each | AMD/GPUOpen "Practical DX12" <https://gpuopen.com/wp-content/uploads/2016/03/Practical_DX12_Programming_Model_and_Hardware_Capabilities.pdf> | [search] |
| Microsoft publishes no µs figure for ECL. Measure it with QPC around the call, and use GPUView or PIX for queue gaps | <https://learn.microsoft.com/en-us/windows/win32/direct3d12/executing-and-synchronizing-command-lists> | [search] |

**Our own figure, the one that matters.** Sending costs 1.9-2.2 ms a frame (brief, RTX 5070 / Ryzen 7 7700 /
Win10 19044). That covers ECL of the parts, the compare ECL, `Signal`, `card_sent` (a second Signal on the card
clock fence, a mutex and a `notify_one`), `awake::sent` and the timeline stamp. Over about 64 flushes a frame
that is **about 30-34 µs per submission** on the CPU. With 1-3 ECLs plus 2 Signals each, that is roughly 8-15 µs
per D3D12 queue call. [inferred from the brief's numbers, not measured per call]

**How many ECLs we issue.** We make about 64 submissions a frame, each with 1 + (title parts) + (compare) ECLs.
On top of that, `card_before` issues its own ECL of the sync list (host.rs:4664). A rough estimate is 130-200
ECLs a frame, 15-40 times NVIDIA's guidance. [inferred] While the card is idle 11.5 ms a frame waiting for us,
the 50-80 µs per-ECL GPU-side gaps hide inside that idle time. Once the submitting thread is shorter (research
question 7), they may start to show on the card. That is a later lever, and it is constrained by the
state-decay rule above.

## 5. Patterns for ordering safely

### 5.1 A FIFO of queue ops versus "wait for the send thread"

**A. Wait for the send thread** (El1xr `VICTORY_SEND_THREAD` `a8c53e9740`, fixed in tapin `d86d0ebb`) [read]
<https://raw.githubusercontent.com/crbns/victory-tapin/HEAD/crates/victory-gpu/src/host/send_thread.rs>, commit
<https://github.com/crbns/victory-tapin/commit/d86d0ebb.patch>

- **What moves.** Only the *tail* of a late submission becomes a `Job`: ECL of the parts, Signal of the
  reserved value, `awake::sent`, the timeline stamp and `card_sent`. A `VecDeque` holds the jobs, with
  `handed`/`done` counters and `wait_idle()`.
- **Order rule 3.** Everything else that puts work on the queue must come after the thread's jobs.
  `card_before` calls `wait_idle()` right before its sync-list ECL. "The other paths settle first, and a settle
  waits for the fences, which only this thread signals."
- **Order rule 4.** The thread always signals. The job runs in `catch_unwind`, and on a panic with
  `!job.signalled` it calls `queue.Signal(fence, job.fence)`. `done += 1` and `IDLE.notify_all()` happen *before*
  `fail(...)`.
- **The fix in `d86d0ebb`.** Two missing `send_thread::wait_idle()` calls before `swap_chain.Present` (normal and
  FSR frame-generation paths). The commit message reports a startup failure, `DXGI_ERROR_ACCESS_DENIED` (device
  removed), on an RTX 3070 without it. The brief quotes 5/5 failed starts before the fix and 0/46 after. The
  commit itself gives no fps figure.
- **Weakness: correctness rests on a list of call sites.** Each direct queue user must remember to call
  `wait_idle()` or to settle first. The Present bug is the proof: one site was missed and the device was lost
  every time.

**B. A FIFO of every operation on the queue** (vkd3d-proton, and DXVK's submit-or-present entries)
- **Program order becomes queue order by construction.** Every call on the host drawing queue becomes an op
  (`Execute`, `Signal`, `TileMap`, `Present`, `Callback`) pushed in program order, and one thread performs them.
  Nobody has to remember to wait.
- **The few CPU-side needs use a ticket.** Only callers that need the queue drained in CPU order (ResizeBuffers,
  GetCurrentBackBufferIndex if Present stays inline, tests) wait, and they wait for *their* ticket (DXVK
  `synchronizeSubmission`, vkd3d `DRAIN`), not for "idle".
- **Proof can be mechanical.** A grep in `cargo xtask policy` can refuse `ExecuteCommandLists`, `.Signal(`,
  `UpdateTileMappings`, `CopyTileMappings` or `.Present(` on the host queue outside the ops module (tests and
  rigs with their own queues exempt).

### 5.2 Every reserved fence value gets signalled
- **On the producer side,** use a `Reserved { value }` guard taken under the submission lock (`*submitted += 1`).
  It is consumed by pushing the op. If it is dropped unconsumed (an early return or an unwind between
  reservation and push), its `Drop` pushes a bare `Op::Signal(fence, value)`. Because the drop happens under the
  same lock, the order stays monotonic. Declare it *after* the `MutexGuard`, so it drops first.
- **On the worker side,** run each op in `catch_unwind`. If the op's signal was not issued, issue
  `queue.Signal(fence, value)` (tapin rule 4). If even that fails, the device is gone. Native D3D12 then reports
  `UINT64_MAX` on every fence (vkd3d models this, commit `750061a`), so GPU-side waiters wake. Last resort before
  `fail()`: a CPU `ID3D12Fence::Signal(UINT64_MAX)` on our own fences, so that CPU waiters (`SetEventOnCompletion`
  + `WaitForSingleObject(INFINITE)`, used in about 10 places) wake.
- **If the worker thread dies,** a guard on the worker sets `DEAD`, signals every queued op's value, and calls
  `notify_all`. Ticket waits check `DEAD` and fall back to running the op inline. Without this, a dead thread is
  DXVK's CS-thread weakness all over again (1.1).
- **Never signal out of order on one fence.** Our flights, the synchronous submits and `card_back` share
  `self.fence`. A higher value signalled inline while a lower one waits in the thread would reach the fence
  first. I believe D3D12's Signal *sets* the value rather than taking the maximum, so `GetCompletedValue` could
  move backwards and `FINISHED`/`bury`/landing would misjudge. [inferred, unverified because learn.microsoft.com
  was blocked] With a FIFO this cannot happen. With design A it is avoided only because `card_back` and the
  synchronous submit run under the submission lock *after* a settle.

### 5.3 Present must follow the frame's ECL
- **Present is itself a queue operation** on the queue the swap chain was made on (`CreateSwapChainForHwnd(&
  self.queue, …)`, host.rs:9628). If it is issued before the ECL that copies into the back buffer, DXGI presents
  a buffer the card writes afterwards. tapin saw device removed / `DXGI_ERROR_ACCESS_DENIED` at start-up, 5/5.
- **The back-buffer index has its own constraint.** `GetCurrentBackBufferIndex()` advances at Present. If Present
  became an op, the *next* frame's `GetCurrentBackBufferIndex` must first wait for the previous Present op's
  ticket (almost always already passed).
- **Recommended in two steps.** Step 1: keep Present inline and drain (or ticket-wait for the frame's copy op)
  right before `swap_chain.Present`. Step 2: make Present an op and ticket-wait at the next frame's
  `GetCurrentBackBufferIndex`. That takes the DXGI Present call itself off the submitting thread too. Its cost is
  in the existing timeline span "the host's Present" and is not yet measured here.

## 6. Every path in this tree that touches the host drawing queue (`Host::queue`)

Verified by grep and reading in `crates/victory-gpu/src` at `4d19562`. In the
normal configuration the submitting thread is `victory-submit` (`queue/behind.rs`, `VICTORY_ASYNC_SUBMIT`), and
the title's Present runs on it as `Job::Present` (behind.rs:395, 572, 814).

| # | Path | File:line | Thread | Fence and value | Needs under A (wait) | Under B (FIFO) |
|---|---|---|---|---|---|---|
| 1 | Late submission tail: ECL of parts, compare ECL, `Signal(self.fence, *submitted)`, `awake::sent`, `card_sent` | host.rs:5985-6010 | submitting thread; `execute_own` from Present and `card_steps` | main fence, reserved `*submitted += 1` at 5970 | **the** job | `Op::Execute{lists, cuts, compare, Reserved}` |
| 2 | Synchronous submit: ECL, Signal, `SetEventOnCompletion`, wait | host.rs:6050-6070 | any caller of `Host::execute` (queue.rs:171/246/399/639, pipeline/host.rs:1580, descriptor/host.rs:5554, texture/ahead.rs:409, capture.rs:519, card_steps.rs:1352) | main fence | safe only because `settle(WHY_SYNC)` waits for fences that the thread signals | op plus a fence wait; no special case |
| 3 | `card_before` sync list (hash passes recorded, then ECL) under `QUEUE_ORDER` | host.rs:4540-4664 | submitting thread | none of its own; ordered ahead of the lists of #1 | `wait_idle()` before the ECL (tapin rule 3) | `Op::Execute` with no signal. The `QUEUE_ORDER` hold ends at the push, not after the ECL. Later this can be `Op::Record+Execute` (El1xr `CARD_RECORD_SEND`) |
| 4 | `card_back` fetch: ECL, `*submitted += 1`, `Signal(self.fence)`, wait | host.rs:5270-5340 (called from settle 5642 and the synchronous path 6147) | submitting thread under the submission lock | **main fence**, reserved inline | safe only because it runs after a settle (the FIFO is empty) | op plus a ticket wait; monotonic by construction |
| 5 | Relay fetch on the drawing queue: ECL, `card_sent`, `Signal(f.fence)` under `QUEUE_ORDER` | host.rs:5031-5045 (`relay_card_back`, thread `victory-relay`) | relay thread | its own fence | unordered relative to queued jobs. Allowed today because it waits for its flights' fence first, but `after = *order` assumes the sync lists of #3 were ECL'd under the lock | `Op::Execute` pushed under `QUEUE_ORDER`: `after` = the count at push = the count on the queue |
| 5b | Relay fetch on the copy queue (`VICTORY_RELAY_COPY=1`) | host.rs:5019-5028 | relay thread | own copy queue | unaffected | unaffected |
| 6 | `UpdateTileMappings` (tiled textures), submission-time steps of a list | tiles.rs:557 via `Tiled::uploaded` / `card_wrote` (tiles.rs:358, 393) from texture.rs:1007, 1167 | submitting thread *while preparing the next submission* | none | **not covered by tapin**: the mapping can reach the queue ahead of pending jobs. Hazard: an earlier submission reading a not-yet-mapped level sees the new tile's old contents instead of no tile. Small, but a picture risk | `Op::TileMap{texture, regions, runs}`; the bookkeeping in `given` stays on the caller |
| 7 | `swap_chain.Present(0, 0)` | host.rs:9587 | submitting thread | none | `wait_idle()` before it (tapin `d86d0ebb`) | step 1: ticket wait; step 2: `Op::Present` |
| 8 | `ResizeBuffers` | host.rs:9471 | submitting thread | after `settle_now(WHY_SYNC)` | settle covers it | drain op |
| 9 | Card clock `Signal(clock.fence)` in `card_sent` | host.rs:4424-4440 | wherever #1, #2, #4 and #5 run | clock fence | moves with the job (tapin) | part of the op; can be gated off in release (victory-bygone, CHANGES.md "Not done yet") |
| 10 | Diagnostics: `upcheck::run` (host/upcheck.rs:502), `stamps` test (host/stamps.rs:173), `Host::span_lists` | | | own fences | drain first | ops |
| — | Separate queues, unaffected: `aside` copy queue (host.rs:334), keep-awake (host/awake.rs:154/211), test rigs in `indirect.rs`, `inplace.rs`, `tiles.rs` tests (`#[cfg(test)]`) | | | | | |

The title-facing `Signal`/`Wait` (queue.rs:678-760) never touch the host queue. They are held in the `Lane`
(`queue/behind.rs`), or set on the CPU after landing (`late_signal`, `crate::fence::signal`). This tree already
uses the FIFO pattern one level up: `behind.rs` puts submissions, signals, waits and presents in one line. The
proposal is the same idea for the host queue.

## 7. Recommendation

**Build design B: one `QueueOps` FIFO that owns every call on `Host::queue`.** Add one new file,
`crates/victory-gpu/src/host/queue_ops.rs`.

1. **Step 0, a pure refactor with no behaviour change.**
   - Add `enum Op { Execute { lists, cuts, compare, signal: Option<Reserved> }, Signal(fence, value),
     TileMap {...}, Present {...}, Callback(Box<dyn FnOnce(&Host) + Send>) }`.
   - Add `QueueOps::push(op) -> Ticket`, and initially run the op inline.
   - Route paths #1-#9 through it. `tiles::give_locked` takes a `&dyn QueueSink` so that test rigs keep their own
     queue inline.
   - Add the `cargo xtask policy` grep (5.1 B).
   - This step alone proves that every path is covered, which design A cannot.
2. **Step 1, threaded behind `VICTORY_SEND_THREAD=1`.**
   - Worker `victory-send` on fast cores (as in tapin). Wait on a condvar with a short spin (≤20-50 µs) before
     blocking, to keep wake latency off each submission's start on the card.
   - Backpressure of about 8 ops (DXVK uses 32; `late_most` already bounds flights).
   - `catch_unwind` per op, the `Reserved` drop guard and the `DEAD` guard (5.2).
   - `Ticket::wait()` with a lock-free check first (DXVK `synchronize` skips the lock when already passed).
   - Present: step-1 variant (ticket wait right before `Present`).
3. **Step 2.**
   - `Op::Present`, with a ticket wait at the next `GetCurrentBackBufferIndex`.
   - Move `card_before`'s sync-list ECL into the op (it already is one in step 0). After that, move the
     *recording* of hash and compare passes into a `Callback` op, as El1xr's `VICTORY_CARD_RECORD_SEND` does.
     That is where the 10.6 ms of card copies are (research question 2), and the FIFO is the safe place to do it.

**Why B is the less error-prone choice here:**
- It removes the class of bug tapin hit: a missing wait, as at Present.
- It fixes #6 (tile mappings), which design A as shipped leaves unordered.
- It makes the shared main fence monotonic by construction (#2 and #4 today rely on "settled first").
- It shortens the `QUEUE_ORDER` hold, which is also taken by the relay thread.

The extra cost over A is one enum and moving the `UpdateTileMappings` argument arrays into an op (a few `Vec`
copies per mapping).

## 8. Estimate of submitting-thread ms saved

Each line below is [inferred] from the brief's figures; none is measured.

| Item | Today on the submitting thread | After | Saved a frame |
|---|---|---|---|
| Send tail #1 (ECL + compare + Signal + `card_sent` + `awake::sent` + stamp) | 1.9-2.2 ms | 64-70 pushes × 2-5 µs (lock, `VecDeque` push, notify) = 0.15-0.35 ms | **1.6-2.0 ms** |
| Waits for the thread | — | jobs take ~30 µs; preparation between pushes averages ~0.66 ms (42.6 ms / 64), so waits are nearly always 0. Present ticket wait ≤ 1 job | ≤ 0.05 ms lost |
| `card_before` sync-list ECL #3 (step 0/1 of B; under A it stays inline) | not split out in the logs; est. 1 ECL × ~10-15 µs × up to 64 | push | **0.3-1.0 ms** (measure: add a span around host.rs:4664) |
| Host DXGI `Present` (step 2) | span "the host's Present", not reported | push | **0.1-0.5 ms**, unmeasured |
| Card clock Signal in release (victory-bygone gating) | part of the send tail | gone | only when the thread is off (inside the 1.6-2.0 ms when it is on) |

- **Expected gain:** about **1.6-2.0 ms** a frame on the submitting thread from the send tail alone (design A or
  B). With B's extra moves, **about 2.0-3.0 ms**.
- **Effect on the frame:** the card is idle 11.5 ms a frame while this thread works, so the frame should follow:
  roughly 49.0 → 46.5-47.4 ms, **20.3 → 21.1-21.5 fps**. [inferred]
- **Card-side cost:** each submission reaches the card one wake-up later (about 5-30 µs). That costs nothing
  while the card waits for us, and the short spin limits it.
- **Picture:** unchanged by design. Nothing about what is sent changes, only which thread calls the queue and in
  what (identical) order.
- **How to check it:** in a `VICTORY_AB=23,VICTORY_SEND_THREAD` run, look at the "submit: sending" stage of
  the preparing line and at tapin's per-frame line ("jobs, ms in the sends on it, the submitting thread waited …
  ms, … sent out of order"). Expect zero out-of-order sends and waits under 0.05 ms. Also check the start-up
  device-removed count over 40+ starts (tapin's 0/46 test) on this RTX 5070.

## 9. Still open / not verified
- The NVIDIA, AMD and Microsoft numbers are search summaries only; those hosts are blocked here.
- I found no published per-call ECL CPU cost in µs. Our ~30-34 µs per submission comes from the brief's own
  logs.
- Whether D3D12's queue Signal can move a fence backwards was not verified. Design B avoids depending on it.
- I found no fork that shipped the send thread on by default with an fps figure. tapin `d86d0ebb` gives only the
  device-removed fix. Research question 3 for other forks is covered by the fork-survey agents.
