# heap-churn

A standalone program that replays, without the title, the allocations of two hot paths of
`crates/victory-gpu`, each made anew (as before) or kept (the two switches of
`crates/victory-gpu/src/host/room.rs`):

- a host list's recording and reset (`Deferred`, `VICTORY_DEFERRED_ROOM`): its steps (56 bytes each)
  and hash tables, recorded on four threads standing in for the title's, reset on a fifth standing in
  for the reaper, the lists pooled and taken in turn. A frame records one list of 4,400 steps (the
  heap's buffer views), 12 of 400 and 90 of 40. Four ways:
  - `anew`: made anew at each reset;
  - `room` (`VICTORY_DEFERRED_ROOM=1`): each table keeps room for 1,024 entries;
  - `adapt`: each table keeps room for the largest of what it needed in the list's last four
    recordings, an eighth more, within 1 MiB a list and 64 MiB for all (`Fit`, `grant`);
  - `fit` (`VICTORY_DEFERRED_ROOM=adapt` as the runtime does it): `adapt`, and each title list is given,
    of the 128 idle lists taken next, the one with the least room for steps that holds its last
    recording (`best_fit`; `crate::list` `fresh_list_for`).

  The pool is taken oldest first; `HEAP_CHURN_POOL=lifo` takes it newest first, as `crate::list`'s
  does. `HEAP_CHURN_LOOK=<n>` sets how many idle lists `fit` looks at.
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

It runs each of the eight ways (process heap or mimalloc, by `VICTORY_ALLOCATOR=mimalloc` as the
runtime; anew, room, adapt or fit) three times, each in a process of its own, and prints per round
(frame): the allocations and reallocations made, the times the 4,400-step list's steps grew while it
recorded, the time spent recording (the four recording threads summed), resetting and submitting, and
the room the idle lists keep, before and after the free. `cargo run --release -- fit` runs one way
once.

## Adapt and fit on Linux

The same machine as below. Lists taken oldest first (the default):

```
system   anew  a round:  3613 allocations, big list grew 12.0, record 1190 us, reset  144 us, submit  151 us, room   0.0 MB | after the free:  3613 allocations, big list grew 12.0, record 1784 us, reset  437 us, submit  198 us, room   0.0 MB
system   anew  a round:  3613 allocations, big list grew 12.0, record 2085 us, reset  471 us, submit  227 us, room   0.0 MB | after the free:  3613 allocations, big list grew 12.0, record 2253 us, reset  527 us, submit  237 us, room   0.0 MB
system   anew  a round:  3613 allocations, big list grew 12.0, record 1885 us, reset  395 us, submit  205 us, room   0.0 MB | after the free:  3613 allocations, big list grew 12.0, record 2085 us, reset  559 us, submit  150 us, room   0.0 MB
system   room  a round:   272 allocations, big list grew 3.1, record 1937 us, reset  182 us, submit  105 us, room  27.7 MB | after the free:   270 allocations, big list grew 3.0, record 1904 us, reset  213 us, submit   93 us, room  28.4 MB
system   room  a round:   272 allocations, big list grew 3.1, record 1800 us, reset  224 us, submit   86 us, room  28.0 MB | after the free:   270 allocations, big list grew 3.0, record 2060 us, reset  206 us, submit   81 us, room  28.6 MB
system   room  a round:   272 allocations, big list grew 3.1, record 1413 us, reset  183 us, submit   99 us, room  28.0 MB | after the free:   270 allocations, big list grew 3.0, record 1268 us, reset  119 us, submit   73 us, room  28.6 MB
system   adapt a round:   522 allocations, big list grew 4.3, record 2134 us, reset  534 us, submit   91 us, room   5.4 MB | after the free:   524 allocations, big list grew 4.3, record 1634 us, reset  389 us, submit   79 us, room   5.3 MB
system   adapt a round:   539 allocations, big list grew 5.0, record 1947 us, reset  450 us, submit  142 us, room   5.4 MB | after the free:   546 allocations, big list grew 4.3, record 1692 us, reset  404 us, submit  123 us, room   4.7 MB
system   adapt a round:   525 allocations, big list grew 4.3, record 1604 us, reset  416 us, submit  119 us, room   5.3 MB | after the free:   530 allocations, big list grew 4.2, record 1898 us, reset  452 us, submit  125 us, room   5.4 MB
system   fit   a round:   263 allocations, big list grew 0.0, record  533 us, reset   51 us, submit  116 us, room   1.5 MB | after the free:   262 allocations, big list grew 0.0, record  634 us, reset   76 us, submit   75 us, room   1.5 MB
system   fit   a round:   263 allocations, big list grew 0.0, record  622 us, reset   72 us, submit  112 us, room   1.5 MB | after the free:   263 allocations, big list grew 0.0, record  568 us, reset   61 us, submit  127 us, room   1.5 MB
system   fit   a round:   263 allocations, big list grew 0.0, record  524 us, reset   75 us, submit   69 us, room   1.5 MB | after the free:   263 allocations, big list grew 0.0, record  433 us, reset   54 us, submit   69 us, room   1.5 MB
mimalloc anew  a round:  3613 allocations, big list grew 12.0, record 1111 us, reset   29 us, submit  141 us, room   0.0 MB | after the free:  3613 allocations, big list grew 12.0, record 1047 us, reset   29 us, submit  137 us, room   0.0 MB
mimalloc anew  a round:  3613 allocations, big list grew 12.0, record 1007 us, reset   29 us, submit  118 us, room   0.0 MB | after the free:  3613 allocations, big list grew 12.0, record 1080 us, reset   36 us, submit  130 us, room   0.0 MB
mimalloc anew  a round:  3613 allocations, big list grew 12.0, record 1013 us, reset   35 us, submit  101 us, room   0.0 MB | after the free:  3613 allocations, big list grew 12.0, record 1228 us, reset   42 us, submit  128 us, room   0.0 MB
mimalloc room  a round:   271 allocations, big list grew 3.1, record 1293 us, reset   98 us, submit   79 us, room  26.8 MB | after the free:   270 allocations, big list grew 3.0, record 1211 us, reset   84 us, submit   85 us, room  28.0 MB
mimalloc room  a round:   272 allocations, big list grew 3.1, record 1250 us, reset   93 us, submit   83 us, room  27.3 MB | after the free:   270 allocations, big list grew 3.0, record 1679 us, reset  121 us, submit  128 us, room  28.4 MB
mimalloc room  a round:   272 allocations, big list grew 3.1, record 1143 us, reset   90 us, submit   98 us, room  27.5 MB | after the free:   270 allocations, big list grew 3.0, record 1423 us, reset  118 us, submit  100 us, room  28.2 MB
mimalloc adapt a round:   525 allocations, big list grew 4.5, record  895 us, reset   95 us, submit   76 us, room   5.1 MB | after the free:   521 allocations, big list grew 4.4, record  878 us, reset  104 us, submit   94 us, room   4.7 MB
mimalloc adapt a round:   541 allocations, big list grew 5.2, record  902 us, reset   93 us, submit  100 us, room   5.5 MB | after the free:   527 allocations, big list grew 4.3, record  856 us, reset   80 us, submit   97 us, room   5.1 MB
mimalloc adapt a round:   534 allocations, big list grew 5.0, record  872 us, reset   92 us, submit   72 us, room   5.3 MB | after the free:   533 allocations, big list grew 4.5, record  946 us, reset   92 us, submit   72 us, room   4.6 MB
mimalloc fit   a round:   263 allocations, big list grew 0.0, record  374 us, reset   59 us, submit   79 us, room   1.5 MB | after the free:   263 allocations, big list grew 0.0, record  487 us, reset   69 us, submit   81 us, room   1.5 MB
mimalloc fit   a round:   263 allocations, big list grew 0.0, record  497 us, reset   66 us, submit   88 us, room   1.5 MB | after the free:   263 allocations, big list grew 0.0, record  498 us, reset   72 us, submit  121 us, room   1.5 MB
mimalloc fit   a round:   263 allocations, big list grew 0.0, record  538 us, reset   63 us, submit  106 us, room   1.5 MB | after the free:   263 allocations, big list grew 0.0, record  548 us, reset   75 us, submit   95 us, room   1.5 MB
```

Newest first (`HEAP_CHURN_POOL=lifo`), the system heap (mimalloc gave the same counts):

```
system   room  a round:   270 allocations, big list grew 3.0, record 1213 us, reset  134 us, submit   69 us, room  23.0 MB | after the free:   269 allocations, big list grew 3.0, record 1211 us, reset  130 us, submit   70 us, room  23.0 MB
system   adapt a round:   554 allocations, big list grew 4.0, record 1564 us, reset  408 us, submit   73 us, room   4.4 MB | after the free:   555 allocations, big list grew 4.0, record 1640 us, reset  403 us, submit   81 us, room   4.6 MB
system   fit   a round:   263 allocations, big list grew 0.0, record  586 us, reset   76 us, submit   96 us, room   1.5 MB | after the free:   263 allocations, big list grew 0.0, record  545 us, reset   68 us, submit  117 us, room   1.5 MB
system   fit   a round:   263 allocations, big list grew 0.0, record  564 us, reset   77 us, submit   94 us, room   1.5 MB | after the free:   263 allocations, big list grew 0.0, record  487 us, reset   68 us, submit   91 us, room   1.5 MB
```

`fit` looking at fewer idle lists, newest first: 2.7 grows a round at 16, 1.2 at 32, 0.3 to 0.6 at 64
(`HEAP_CHURN_LOOK`); the pool here holds 128.

What it shows:

- `room` keeps 1,024 entries a table, so the big list's steps still grow three times every recording
  (1,024 to 8,192), and the idle lists keep about 28 MB.
- `adapt` alone is worse than `room`: about 530 allocations a round, and the big list grows four to
  five times. A pooled list records whichever title list resets next, so most often the big
  recording takes a list that last recorded a small one and kept little room.
- `fit` (what the runtime's `adapt` does) brings the big list's growth to 0 and the round's
  allocations to 263 (`room`'s 272 less the big list's), with the idle lists keeping about 1.5 MB
  instead of 28.
- Recording took about a third of `room`'s time here. Most of that is likely the cache: 1.5 MB of
  tables instead of 28. As below, the times say nothing about Windows' heap; the counts carry over.

## Output on Linux (first version: anew and room only)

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
