# Reads of write-combined title memory after shaders wrote it

With `VICTORY_WC_NO_BACK` on, what shaders write into a declared range of a
host copy in the card's memory stays on the card when the range is at least
`VICTORY_WC_NO_BACK_KB` (1 MiB by default) and lies in one write-combined
region (`crates/victory-gpu/src/wc.rs:213`, the early return in
`Shadow::gpu_writes`, `crates/victory-gpu/src/shadow.rs:4418`). Title memory
keeps the older bytes, and the range is never declared: no flight's list of
what it writes holds it, so nothing that waits for flights waits for it. Every
CPU read of those bytes after the shaders wrote them sees the older ones.
Upstream saw near-black cutscenes with every such range left
(trustno1-coder/VIctory-NVIDIA, run xd-wcnoback).

This page lists, from the code at the commit that adds it, every place that
reads title memory on the CPU and could read such bytes, whether it can
happen with the switch, and what sees it now:

- **counted**: `VICTORY_WC_READS=1` counts it on the frame line
  ("reads of shader writes left on the card per frame");
- **brought back**: `VICTORY_WC_BACK_ON_READ=1` fetches the pages it reads
  from the card and merges them into title memory before it reads
  (`crates/victory-gpu/src/host/wc_back.rs`).

Line numbers are of that commit.

## 1. Steps of a submission (our readers, on the submitting thread)

These run in `HostList::run_deferred` (`crates/victory-gpu/src/host.rs`, from
line 8230), after the write-watch asking, before the lists go to the card.
`late_blocked` (`host.rs:3342`) waits for flights whose declared writes they
read; the ranges left on the card are not among those.

| Reader | Where | Can it happen | Seen by |
| --- | --- | --- | --- |
| A title buffer copy done on the CPU (`Step::Copy`): `CopyBufferRegion`, `CopyMemoryToMemoryX` with `VICTORY_MEMORY_COPY_STEP=1`, copies not done at their place | recorded `crates/victory-gpu/src/list.rs:963`, `list.rs:1571`, `host.rs:7736`; done `host.rs:8276` | Yes. A source in a left range is read old, and the destination's title memory and host copies get the old bytes. This is how a GPU-made value (exposure, a luminance average) copied into a constant buffer reaches the card old: the most likely cause of the black cutscenes | counted, brought back |
| A fill of upload memory from title memory (`Step::Fill`): constant buffers in descriptor tables, the start of an uploaded buffer, `fill_scratch` | recorded `host.rs:7761`, `host.rs:7785`, `host.rs:7798`, `crates/victory-gpu/src/host/direct.rs:220`; done `host.rs:8301`, `host.rs:9889` (wide fills), `crates/victory-gpu/src/host/uma.rs:154` (`VICTORY_UMA`: the card reads title memory itself) | Yes. A constant buffer view over a range a compute pass wrote reads the old constants. Fills shown on the host copy (`VICTORY_DIRECT_CONSTANTS`, `direct.rs`) read the card's side and are right | counted, brought back |
| A texture's memory uploaded from title memory (`Step::Texture`, `Staging::refresh`) | `crates/victory-gpu/src/texture.rs:1744` (`refresh_timed`), `texture.rs:2005` (`refresh_watched`), `texture.rs:2072`, `texture.rs:2087`, `texture.rs:929` (`with_title`) | Only where a texture lies over bytes a shader writes through a buffer view (aliasing). The texture is made from the old bytes | counted, brought back |
| A copy at its place whose source goes up through upload memory (`Step::Placed`, `Placed::prepare`) | `crates/victory-gpu/src/host/place.rs:212` | No: such a source is memory no shader was declared to write (`source_on_cpu`), and a left copy is marked written. A copy at its place out of a left copy copies its card side, which is right; its destination's title memory takes the old source first and the landing then puts the card's result in | counted, brought back (for completeness) |
| Work of ours that reads a range (`Step::Host` with a range): rect lists' vertices expanded on the CPU | `crates/victory-gpu/src/draw.rs:3951` | Yes, for vertices a compute pass wrote into a left range (GPU particles drawn as rects) | counted, brought back |
| A refresh of another host copy over the same bytes (`Step::Refresh` of a copy that did not write them: a smaller buffer's copy inside a window, a copy made again) | `Shadow::update` `shadow.rs:5117`, `Shadow::take` `shadow.rs:5607`, `Shadow::copy` `shadow.rs:5679` | Yes. That copy is filled from the old title bytes | counted, brought back |
| A refresh of the same copy (the title wrote a page of the range) | as above | Yes, and it is no read of shader bytes: the page goes up whole from title memory and takes back what shaders wrote in it ("mixed pages", `wc.rs` file comment). Bringing the page back first would cost a fetch per title-written page | not covered |
| `CopyMemoryToMemoryX` done as a step of ours (`Step::Run`, the default) | `list.rs:1574` | Yes, as a buffer copy. Its source is known only inside the step, after the look for this submission | counted, not brought back (`VICTORY_MEMORY_COPY_STEP=1` makes it a `Step::Copy`) |

## 2. Our reads outside a submission's steps

| Reader | Where | Can it happen | Seen by |
| --- | --- | --- | --- |
| A queue's wait for a memory value (`ValueWait::holds`), and `late_met` | `list.rs:2146`, `host.rs:3749` | Only if a shader writes the value a queue waits for into a left range. Bottom-of-pipe values are written by us on the CPU (below) and are right | counted |
| Texture uploads and looks while a list is recorded (copies out of a texture the title fills, textures picked by index) | `texture.rs:1118` (`upload`), `texture.rs:1701` (`look_behind`) | As for `Step::Texture` (aliasing only) | not covered |
| Descriptor heaps in title memory, read for the host's heaps | `crates/victory-gpu/src/descriptor.rs:543`, `crates/victory-gpu/src/descriptor/host.rs:1605`, `descriptor/host.rs:4321`, `descriptor/host.rs:6113` | Only if a shader writes descriptors through a buffer view over the heap: not seen | not covered |
| Title memory by address for ray tracing (arena pages) | `crates/victory-gpu/src/memory.rs:536`, `memory.rs:644` | No: arena pages lie outside buffers, and a page inside a buffer is read through that buffer's copy on the card | none needed |
| Copy-backs and the relay's merges (`Shadow::copy_back_with`, `relay_merge`, `card_merge`, `card_merge_relay`, `merge_under_writes`) | `shadow.rs:4566`, `shadow.rs:4667`, `shadow.rs:6138`, `shadow.rs:6203`, `shadow.rs:4904` | They read title memory only as the base a merge keeps beside the card's bytes; a left range never reaches them. What the relay waits for (`Line::blocking`) leaves left ranges out, which is why the steps above do not wait | none needed |
| Diagnostics dumps (`~raw` lines, fingerprints, `upcheck`, `inplace` checks, the walls trace) | `draw.rs:3191`, `draw.rs:3249`, `draw.rs:4753`, `texture.rs:2397`, `crates/victory-gpu/src/inplace.rs:1572`, `crates/victory-gpu/src/host/upcheck.rs` | Yes: they show the old bytes | not covered (diagnostics only) |
| Probes whether memory is there (`card_steps.rs:767`, `texture.rs:2585`, `titlewrite.rs:344` reads code) | | Not of shader data | none needed |

Writes of ours into title memory, not reads: bottom-of-pipe values, query
results and timestamps (`list.rs:1619`, `host.rs:7864`), texture read-backs
(`host.rs:7859`, `crates/victory-gpu/src/texback.rs:332`). They are right, but
a page of a left range they write goes up whole at the next refresh and takes
back what shaders wrote in it (mixed pages, as above).

ExecuteIndirect's arguments are read on the card from the host copy and
clamped there (`crates/victory-gpu/src/indirect.rs`): right.

## 3. HLE (victory-hle)

No HLE call was found that reads data a shader wrote:

- `ReadFile`, `fread` (`crates/victory-hle/src/modules/files.rs:531`,
  `files.rs:572`), DirectStorage (`dstorage.rs:1721`-`1752`), the title's
  physical pages (`xmem.rs:1049`), Media Foundation and Bink (`media.rs`,
  `bink.rs`, which skips movies) and GameInput (`gameinput.rs:670`) **write**
  title memory. Into a left range that is the mixed-page case. `WriteFile` is
  not wrapped: the title's own read (section 4).
- `XApuEnqueueCommand` and the SHAPE contexts (`apu.rs:241`, `apu.rs:336`,
  `audio.rs:193`) read audio data in `ApuAlloc` memory, a heap of its own that
  no shader writes.
- `XGameSave` blob writes (`xgamesave.rs:948`), `sendto` / `WSASendTo` /
  `WSASendMsg` (`net.rs:440`-`492`) read buffers the title fills on the CPU.
  A title could hand them write-combined memory a shader wrote (a save
  thumbnail rendered in place); the console's rule is that results the CPU
  reads go to cacheable memory. Not covered.
- `XMemVirtualQuery` and the other XMem calls read no title data. There is no
  `XMem` copy call; the title's `memcpy` is its own code (section 4).

## 4. The title's own reads

Write-combined memory is not guarded for reads. The write watch only learns of
writes (the kernel's write watch, or read-only guards, `watch.rs`), so a title
load from a left range is seen by nothing and reads the old bytes. On the
console the CPU reads such memory uncached; results the CPU reads are meant to
lie in cacheable memory. Upstream's black cutscenes were put down to small
results the title reads back (exposure); with this page's section 1 in mind,
a copy or a constant fill of ours is at least as likely. `VICTORY_WC_READS`
tells the two apart in game: if it counts reads of ours while the picture is
wrong, section 1 is the cause, and `VICTORY_WC_BACK_ON_READ` should fix it.

### A read guard: not safe, not implemented

The guard would be PAGE_NOACCESS on the pages of each left range, with a
fault handler that brings the range back and opens it. By reasoning (nothing
here could be run in the title):

- **It also traps writes and our own reads.** Write-combined memory is what
  the title's CPU writes, every frame. The ranges left are the largest of the
  frame: of what a gameplay frame compared upstream, about 360 of 730 MB lay
  in two write-combined regions of 2.2 and 3.2 GB, about 92,000 pages of
  4 KiB, which hold the 174 MB heap whose command memory and ring of
  constants the title writes while the card runs (`shadow.rs`, `copy_back`).
  Every first touch of a page after the guard is set would fault: the title's
  writes, our refreshes of those copies on several threads (20,000 refreshes a
  frame), the steps of section 1, list translation. A fault through the
  vectored handler and a change of protection costs some microseconds (the
  exception's way through the kernel, `VirtualProtect`, and the TLB shootdown
  to the cores the title's threads run on). At 10% of those pages a frame that
  is about 9,000 faults, some 25-45 ms of CPU a frame: more than the 2.2 ms
  the switch saves.
- **The fault would wait for the card.** Bringing a range back needs the
  flights in the air settled and a fetch: up to the card's whole frame of
  work (the card is about 70% busy), on whatever title thread read.
- **It can deadlock.** The fetch needs the submission lock. A fault on the
  submitting thread itself (its refreshes read the same pages) would wait for
  itself; a title thread that faults while holding a lock of the title's that
  the submitting title thread waits for, waits for ever.
- **It fights the write watch.** The guards change protections of the same
  64 KiB blocks (`watch.rs`): a block opened for a write would lose the read
  guard, and the guards' handler would take our faults for its own.
- **The kernel fails instead of faulting.** `ReadFile` into a guarded page
  fails with `ERROR_NOACCESS` (`files.rs:524`-`529`): every kernel call that touches
  a guarded page (`WriteFile` from it, a socket send) would fail where the
  title expects it to work.

Only our readers' side is implemented. What could tell whether the title
itself reads left ranges, without a guard: a run with `VICTORY_WC_NO_BACK_KB`
raised (fewer, larger ranges left) or the switch off for the cutscene, and
captures of the same scene compared.

## Checking in game

- Count only, nothing changes: `VICTORY_WC_READS=1`. The frame line "reads of
  shader writes left on the card per frame" gives, per reader, reads and KB
  that landed on what is left, and how much is left. Booking costs a step per
  range left and list; the look costs one binary search per step (some 33,000
  steps a frame).
- Bring back: `VICTORY_WC_BACK_ON_READ=1` (counts too). The same line gives
  the fetches, pages, KB put into title memory and the milliseconds the
  submitting thread waited for flights and the fetch. One fetch a frame for
  a small copy costs a wait for the flights in the air: expect it to take
  back part of the 2.2 ms the switch saves, on the submitting thread.
- A/B: `VICTORY_AB=23,VICTORY_WC_BACK_ON_READ` (phases of about 23 s, as
  `AGENTS.md` asks). What was left before a switch came on is booked from the
  next submission that writes it.
- Picture: captures of the opening cutscene and a gameplay route
  (`scripts/autotest.ps1`) with `VICTORY_WC_NO_BACK` on, with and without
  `VICTORY_WC_BACK_ON_READ`, against the switch off. Exposure, black
  cutscenes, particles and reflections first.
