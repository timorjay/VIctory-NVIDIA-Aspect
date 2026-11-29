# heap-churn

A standalone program that replays, without the title, the allocations of two hot paths of
`crates/victory-gpu`, each made anew (as before) or kept (the two switches of
`crates/victory-gpu/src/host/room.rs`):

- a host list's recording and reset (`Deferred`, `VICTORY_DEFERRED_ROOM`): its steps (56 bytes each)
  and hash tables, recorded on four threads standing in for the title's, reset on a fifth standing in
  for the reaper, the lists pooled and taken in turn. A frame records one list of 4,400 steps (the
  heap's buffer views), 12 of 400 and 90 of 40; kept, each table keeps room for 1,024 entries.
- a submission's own lists (`VICTORY_SUBMIT_ROOM`), 28 submissions a frame: the lists for the card,
  the copy of what flights write, the bottom-of-pipe writes gathered without a copy of each list's,
  `join_ranges` into a new list or in place, `bury`'s drain, `release_held`'s look at the queues and
  a flush's asking ranges.

Then the case that slowed a run in the title: about 4,400 blocks of about 52 KB freed once, small
blocks left between them, and 200 more rounds measured after it.

It is not a workspace member (it has its own `[workspace]`), so `cargo test --workspace` and
`cargo xtask policy` do not build it. Run it from the repository root:

```
cargo run --release --manifest-path tools/heap-churn/Cargo.toml
```

It runs each of the four ways (process heap or mimalloc, by `VICTORY_ALLOCATOR=mimalloc` as the
runtime; anew or kept) three times, each in a process of its own, and prints per round (frame): the
allocations and reallocations made, and the time spent recording (the four recording threads summed),
resetting and submitting, before and after the free.

## Output on Linux

Linux 6.18 x86_64, 4 cores of an Intel Xeon at 2.10 GHz, glibc 2.39, mimalloc 0.1.52, Rust 1.98.1:

```
system   anew a round:  3613 allocations, record 1814 us, reset  401 us, submit  224 us | after the free:  3613 allocations, record 2213 us, reset  551 us, submit  287 us
system   anew a round:  3613 allocations, record 1838 us, reset  430 us, submit  214 us | after the free:  3613 allocations, record 1761 us, reset  440 us, submit  199 us
system   anew a round:  3613 allocations, record 1789 us, reset  345 us, submit  324 us | after the free:  3613 allocations, record 1697 us, reset  314 us, submit  324 us
system   room a round:   272 allocations, record 1183 us, reset  162 us, submit   79 us | after the free:   270 allocations, record 1406 us, reset  202 us, submit  112 us
system   room a round:   272 allocations, record  971 us, reset  148 us, submit  104 us | after the free:   270 allocations, record  942 us, reset  138 us, submit   68 us
system   room a round:   272 allocations, record 1250 us, reset  171 us, submit   98 us | after the free:   270 allocations, record 1210 us, reset  177 us, submit  101 us
mimalloc anew a round:  3613 allocations, record 1280 us, reset   73 us, submit  358 us | after the free:  3613 allocations, record 1201 us, reset   47 us, submit  198 us
mimalloc anew a round:  3613 allocations, record 1012 us, reset   37 us, submit  125 us | after the free:  3613 allocations, record  985 us, reset   36 us, submit  132 us
mimalloc anew a round:  3613 allocations, record 1099 us, reset   50 us, submit  164 us | after the free:  3613 allocations, record 1044 us, reset   31 us, submit  196 us
mimalloc room a round:   272 allocations, record  945 us, reset  159 us, submit   85 us | after the free:   270 allocations, record  586 us, reset   72 us, submit   75 us
mimalloc room a round:   273 allocations, record  772 us, reset   96 us, submit   77 us | after the free:   270 allocations, record  837 us, reset  102 us, submit   70 us
mimalloc room a round:   271 allocations, record  766 us, reset   76 us, submit  101 us | after the free:   270 allocations, record  955 us, reset   83 us, submit   82 us
```

What it shows here:

- Kept, a round makes about 270 allocations instead of 3,613 (13 times fewer). That count does not
  depend on the allocator or the system.
- With glibc's heap, recording takes about a third less time (about 1.8 ms to 1.1 ms a round, the
  recording threads summed), resets about 60% less, the submissions' paths about 60% less.
- With mimalloc, recording takes about a quarter less and the submissions' paths about half, but a
  reset takes longer kept (about 50 to 100 us a round): emptying a table goes over all of its room,
  and mimalloc frees a block of the same thread's pages cheaply.
- The fragmentation case does not reproduce here: on Linux neither glibc nor mimalloc gets slower after
  the free. In the title, on Windows, every later allocation got 2 to 3 times slower (0.025 to 0.095 ms
  a round in a standalone program there). Windows' heap (the NT heap's low-fragmentation front end and
  its back end, or the segment heap) behaves differently from glibc's arenas and from mimalloc, so the
  times above say nothing about the size of the saving in the title; only the allocation count carries
  over. Run it on the Windows PC to see that heap.
- The numbers move by 20 to 40% from run to run on this shared machine: six threads on four cores.
