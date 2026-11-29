# Calls the title makes on its own threads

What our runtime costs the title's threads in the calls they make every frame, and the cheaper paths for them. Round 5 of the CPU work: a delay of 3.41 ms a frame on the thread that prepares our submissions made the frame only 0.99 ms longer, so another chain is nearly as long, most likely the title's own threads (simulation, command-list recording, submitting). The card idles 9-11 ms a frame, and about 8.7 of 8 cores are busy. On these threads, a saving pays only where the title's code waits for our code: in calls we answer, in faults and guard waits, and in locks we share with our own threads.

Audited on CPU-WORK at 504d059 (branch `cpu5/AE`). Nothing here has run in the title yet.

## How a call reaches us

Each import of the title is bound once, when its image is mapped (`HleResolver::resolve`, `crates/victory-hle/src/lib.rs`). The resolver tries these in order:

1. **Ours:** a function in `crates/victory-hle/src/modules` exported under the imported name.
2. **The host's own:** a DLL that `HostPolicy` passes through (`crates/victory-hle/src/host.rs`: `api-ms-win-core-*`, `kernel32.dll`, `ntdll.dll`, the CRT, and others). The title calls the system's function directly, with nothing of ours in between, except in two cases:
   - With `VICTORY_TIMELINE`, the waits, wakes, locks and memory calls are wrapped (`crates/victory-gpu/src/timeline/hooks.rs:107`). While nothing is being recorded, a wrapper costs a load and a jump.
   - With `VICTORY_COPY_BESIDE=1`, the title's `memcpy`, `memmove` and `memset` are ours (`crates/victory-gpu/src/titlewrite.rs:95`).
3. **Runtime objects:** what `QueryApiImpl`, `GameInputCreate` and `DStorageGetFactory` hand out. Their methods are ours and are never imports.

So most of the calls in the brief are not ours at all in a default run:

- `WaitForSingleObject(Ex)`, `WaitForMultipleObjects`, `Sleep`, `SleepEx` and `SwitchToThread`.
- `SetEvent` and `ResetEvent`.
- Condition variables, SRW locks, critical sections and `WaitOnAddress`.
- `QueryPerformanceCounter` and `QueryPerformanceFrequency`, `GetTickCount(64)` and `timeGetTime`.
- `TlsGetValue`, `FlsGetValue`, fibers, `VirtualQuery` and `HeapAlloc`.

These cost the title exactly what they cost a PC game. We have no cheaper path for them, because the cheapest path is the one they already take. A wrapper would add cost. There is one exception: `QueryPerformanceFrequency` could be answered from a cached value, but kernelbase already reads it from shared user data, without a call into the kernel.

## Is a disabled log line free?

Mostly. `tracing::debug!` and `trace!` evaluate their arguments only after two cheap checks: the global level, which is a load, and the call site's cached interest. The filter is set at start (`crates/victory-core/src/logging.rs`). A `format_args!` or a `%value` inside the macro is free while its level is off.

Not free:

- Work done before the macro, such as building a string to log. The `OutputDebugString*` functions convert the text, but they always log at info.
- `QueryApiImpl` with `VICTORY_LOG` at debug, in diagnostics builds. It walks the stack and searches a list of strings on every runtime call (`xgameruntime.rs:222`). Keep debug off for timing runs.
- `missing::<SLOT>` (`xgameruntime.rs:122`) logs a warning on every call of a runtime method we lack. A title that calls one every frame writes a log line every frame. Check the log for repeated `runtime method not implemented` lines.

## The audit

Ranking columns are left blank for the profile's hot-call list. Fill in **calls/frame** and **µs/call** from the profile, then sort by their product.

The **switch** column names the switch that turns on a cheaper path. All switches are off by default. `VICTORY_AB` can flip any of them while the title runs, in diagnostics builds. The frame-rate line counts the paths taken ("the title's threads per frame: ..."). Two other values appear in that column:

- **always**: a cleanup with no change in behaviour, done unconditionally.
- **—**: no cheaper path is worth having.

| calls/frame | µs/call | function | where | cost now (locks, kernel calls, allocations, logs) | cheaper path | switch |
|---|---|---|---|---|---|---|
| | | `XTaskQueueDispatch` (timeout 0) | `modules/xasync.rs:367` | An atomic add and subtract on the queue's count. The port's mutex. `Condvar::wait_timeout_while` reads the clock, and calls the system's wait for a time of zero when the clock has not moved. A null handle also takes the process queue's mutex. | Borrows the title's handle. Takes the lock and the first task, with no clock and no condition variable (`dispatch_now`). Its behaviour is the same. | `VICTORY_HLE_FAST_WAIT` |
| | | `XTaskQueueDispatch` (timeout > 0) | `modules/xasync.rs:367` | A real wait on the port's condition variable. Its time belongs to the title's own design. | — | — |
| | | `XTaskQueueSubmitCallback` / delayed | `modules/xasync.rs:427` | The port's mutex, a notify, and a clone of the monitor list under its mutex (one allocation when monitors exist). A delayed callback starts a thread each time: 2 MB of reserved stack, and every DLL is told of the new thread. Counted in the log from 64 callbacks on. | One timer thread with a deadline heap for delayed callbacks; the monitor list kept as a shared `Arc`, so a submit clones only that. | `VICTORY_XTASK_TIMER`, `VICTORY_XTASK_MONITORS_ARC` |
| | | `XAsyncGetStatus` (no wait) | `modules/xasync.rs:748` | An atomic load from the block. | — | — |
| | | `XAsyncBegin`, `XAsyncComplete`, `XAsyncGetResult` | `modules/xasync.rs:611`, `:701` | The `CALLS` mutex, which every async call in the process shares, up to three times. An `Arc` and a `HashMap` insert or remove. | Calls filed in 64 shards by block address; a call on a block with no call is filed under one lock. The process queue taken without its lock while the title never set one, and waits on finished blocks answered from the block. | `VICTORY_XASYNC_SHARDS`, `VICTORY_XTASK_LEAN` |
| | | `QueryApiImpl` (every runtime API call) | `modules/xgameruntime.rs:222` | A linear search of about 25 GUID pairs. The task-queue area is first, so its calls find it at the first compare. | A per-thread cache saves under 0.1 µs on the other areas, so it was tried and dropped. | — |
| | | GameInput `GetCurrentReading` | `modules/gameinput.rs:670` | The hub's state mutex, which the 8 ms poll thread also takes. An atomic add on the reading. A `trace!` whose arguments are evaluated only when tracing is on. | — (an uncontended lock, about 20 ns) | — |
| | | GameInput reading `Release`, `GetGamepadState` | `modules/gameinput.rs:1065`, `:1111` | An atomic subtract, and a copy. | — | — |
| | | GameInput poll thread (not the title's) | `modules/gameinput.rs:470`, `:1274` | Every 8 ms, about 244 `GetAsyncKeyState` calls and `focused_window` twice. Empty pad slots are asked again once a second. This is total CPU on another core, about 1% of one. | Read the keyboard with one call. Not done: the async state is per key. | — |
| | | `SetThreadPriority` | `modules/kernel.rs:446` | A `OnceLock` read and one kernel call, about 1 µs. | When a thread sets itself (pseudo handle) to the priority it set last through us, the call is skipped. A call through any other handle forgets every thread's last priority. Modes always go through. | `VICTORY_HLE_FAST_THREAD` |
| | | `SetThreadGroupAffinity` | `modules/kernel.rs:606` | A kernel call, an atomic add, and `title_affinity`, which does an atomic OR and logs a new mask. The first 64 calls are logged with the thread's name (allocations, two kernel calls). | — (the title pins about 14 threads once) | — |
| | | `GetProcAddress`, `GetModuleHandle*`, `LoadLibrary*` | `modules/kernel.rs:153`, `:16`, `:317` | Allocated a lower-case copy of the name for every module and pattern, and built the host policy's list (about 40 strings) on each `find_module`. `host_override` cloned the image's path and asked `GetModuleFileNameW`, which takes the loader lock. | No copies: `registry::dll_matches`, the policy kept in a static, and `runtime::is_image`. The loader-lock call stays. | always |
| | | `XMemAlloc` / `XMemFree` | `modules/xmem.rs:314`, `:326` | A `OnceLock` read and a call of the title's own hook. | — | — |
| | | `XMemVirtualQuery` | `modules/xmem.rs:238` | `materialize_for`: one atomic load while no view is kept in the books alone. Then `VirtualQueryEx`, a kernel call. Today the BVH builder is the only caller. | A lookup in our books. Not done: the title's `VirtualAlloc` and `VirtualProtect` (host) and our own guards change what the kernel reports without our books seeing it. | — (not done) |
| | | `VirtualFree` | `modules/xmem.rs:2541` | `materialize_for`. Then the GPU side's books: `title_memory_freed` and `title_memory_unprotected` (their locks). Then the kernel call. | — (needed for correctness) | — |
| | | `XMemMapPhysicalPages(Scatter)` | `modules/xmem.rs:1176` | The `PHYSICAL` mutex. Map and unmap calls of the host's, about 45 µs and 93 µs each, which wait on a kernel lock our guards' protection changes also take. The GPU side is told. | Already behind `VICTORY_MAP_THREADS` and `VICTORY_SOFT_VIEWS`. | (existing) |
| | | `ReadFile` / `fread` | `modules/files.rs:531`, `:572` | `kernel_writing` (`victory-gpu/src/watch.rs:3908`) takes the guards' mutex, the same one the submitting thread holds while it guards a submission ("ms waiting for the guards" in the frame line). It also calls `descriptor::host::remapped`. | Memory no guard covers takes a lock-free slot instead. | `VICTORY_IO_UNLOCKED` |
| | | `CreateFile*`, `fopen`, `_wfopen` | `modules/files.rs:263` | Path translation: the drives' mutex, and the path decoded and rewritten (allocations). | — (opens are not every frame) | — |
| | | DirectStorage `EnqueueRequest` | `modules/dstorage.rs:1346` | The scheduler's mutex, taken for each request: up to 4,095 requests a batch, on the title's thread. It waits while the queue is full. | Enqueues staged in the queue; the scheduler's lock taken only when the lane's room runs out. | `VICTORY_DSTORAGE_BATCH` |
| | | DirectStorage `Submit`, `IsComplete` | `modules/dstorage.rs:1433`, `:487` | `Submit`: the scheduler's mutex and a notify. `IsComplete`: an atomic load. The title polls it in a `Sleep(1)` loop. | — | — |
| | | `XApuEnqueueCommand`, `XApuDequeueResult` | `modules/apu.rs:241`, `:396` | The connection's mutex. | — | — |
| | | the title's `ExecuteCommandLists` | `victory-gpu/src/queue.rs:582` | All of our preparation, unless `VICTORY_ASYNC_SUBMIT` moves it to our thread. | (other packages) | — |
| | | waits, events, timers, locks, TLS, `VirtualQuery`, `HeapAlloc` | host | Nothing of ours; see above. | — | — |

## Delay tests on the title's threads

Diagnostics builds only, off unless asked for. They follow the plan's step 3, and the pattern of `VICTORY_PAD_US`. Each is a deliberate spin. If the frame grows by the spin's whole length, the thread is the limit. If it grows by less, another chain takes up the difference.

- **`VICTORY_PAD_TITLE_SUBMIT_US=<us>`:** spins for `<us>` µs on the title's thread at the start of its `ExecuteCommandLists`, before any work of ours (`victory-gpu/src/titlecalls.rs`, `title_submit`). With `VICTORY_ASYNC_SUBMIT`, our preparation is on our own thread, and the spin delays only the title's chain. Compare it with `VICTORY_PAD_US`, which delays only ours.
- **`VICTORY_PAD_HLE=<function>:<us>`:** spins for `<us>` µs inside one function (`crates/victory-hle/src/pad.rs`). It can be any function the title imports by name, ours or the host's, for example:
  - `Sleep:200`
  - `WaitForSingleObject:50`
  - `QueryPerformanceCounter:5`
  - `XMemAlloc:20`
  - `QueryApiImpl:20`, which pads every runtime API call.

  It also covers any function the title looks up with `GetProcAddress`. The import is bound to a stub. The stub saves the argument registers, spins, and jumps on with the stack as it was.

  It also accepts these runtime methods: `XTaskQueueDispatch`, `XAsyncGetStatus`, `GetCurrentReading`, `DStorageEnqueueRequest` and `DStorageSubmit`. The spin keeps the caller's last error. A function the host resolves at two addresses is padded only at the first, and a warning names it.

Both switches work with `VICTORY_AB`. Name the variable in the list, for example `VICTORY_AB=23,VICTORY_PAD_HLE`, and the phases alternate between the asked delay and none. With no value given, the delay is 100 µs. The frame-rate line reports the delay as ms a frame and the calls it was in:

```text
the title's threads per frame: X ms of delay asked for in N of its ExecuteCommandLists (...), Y ms in M calls of <function> (VICTORY_PAD_HLE); ...
```

The stub has no unwind information. A sampling profiler's stack walk that starts inside the spin may stop there, so do not profile and pad in the same run.

## What to check in the title

- **`VICTORY_HLE_FAST_WAIT`:**
  - The frame line counts dispatches with no wait. Zero means the title does not dispatch its manual ports with a timeout of 0.
  - Callbacks still run: async results, saves and the user still arrive.
- **`VICTORY_HLE_FAST_THREAD`:**
  - The count of priorities left as they were.
  - That the title imports no `AvSetMmThreadCharacteristics` (MMCSS) and no `NtSetInformationThread` for its threads. Our books do not see those calls; with them present, keep this off.
- **`VICTORY_PAD_HLE` / `VICTORY_PAD_TITLE_SUBMIT_US`:** measure in A/B phases of about 23 s and compare the frame time grown with the delay asked for.
  - The ratio says how much of a saving on that function or thread reaches the frame.
  - Check that the draws a frame stay the same, so the phases show the same scene.
