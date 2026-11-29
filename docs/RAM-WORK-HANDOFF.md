# RAM-WORK handoff: findings, changes, and what is left to do

This page is for the agent that tests branch `RAM-WORK` and takes it from here. It says:
- what the RAM work found so far, measured and not;
- what the branch changes;
- how to test it on the Windows PC;
- what to read in the log and what to watch for;
- what is left, and how to merge.

Read [AGENTS.md](../AGENTS.md) first: it covers setup, the baseline profile and the testing rules. This page replaces
the earlier "RAM and VRAM branch: test handoff" document, which was for the first RAM branch. That branch is now
measured and merged (section 1).

**State on 2026-11-29.** `RAM-WORK` is pushed, with 8 commits on `main` at `5ce2ca0`. `main` has not moved since, so
the branch merges as a fast-forward:
- **Round 1, from XCL:** three small changes (shader cache, pools) and their notes.
- **Round 2, "mirror title memory on the card":**
  - `VICTORY_WINDOWS_BAR_MB=auto`;
  - thin copies in the card's memory (`VICTORY_CARD_THIN`), with a review's fixes;
  - a new memory line.

**None of it has run in the title.** It was made on a Linux machine without Windows or a card. It was checked as
follows:
- `cargo check` and `cargo clippy` for `x86_64-pc-windows-msvc` on `victory-gpu`, with and without `diagnostics`,
  all targets. There are no new warnings: victory-gpu has 14, 7 with diagnostics, and 8 in lib tests.
- `cargo xtask policy`.
- `cargo test -p victory-pipeline` (it has a new test for the parted cache key).
- Linux runs of the pure logic in scratch copies:
  - the pool tests in `pool.rs` (5, with the new `pieces_go_to_the_fullest_block_with_room`);
  - the arena's cover test in `host/send.rs` (`a_thin_copys_run_takes_every_piece_its_notes_make`).

The other `victory-gpu` tests only compile here; run them on Windows (step 1 of section 3).

## 1. What the RAM work found (brief)

Full notes are in [CHANGES.md](../CHANGES.md): "The RAM and VRAM branch, measured and merged", then "RAM-WORK".

- **The first RAM branch, measured** (RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044, 3 pairs of 300 s):
  - **Shader packing cost about 1.1 fps for about 80 MB** and is removed (`30e7d5d`).
  - **Allocator trim stays on:** about 250 MB for about 0.5 fps (`VICTORY_ALLOCATOR_TRIM_S=0` turns it off).
  - **Staging release gave 107-180 MB.**
- **Private memory varies by about 300 MB from launch to launch.** That is more than most single savings. A
  saving of less than that needs 3 pairs or more and the memory lines, not the private total alone.
- **Freeing and remaking large blocks slows every later allocation.** This is how packing cost its fps: blocks past
  the low-fragmentation heap's sizes (about 16 KB) leave holes on the process heap's free list, mostly felt on the
  submitting thread. The rule for this branch is no new churn of large blocks. The pools change (`f2ede51`) is meant
  to reduce churn, not add to it.
- **XCL's big wins mostly belong to a design this tree does not have.** XCL ([xcl-dev/xcl](https://github.com/xcl-dev/xcl),
  read at `d8bd9a3`) mirrors the title's page pool on the card in reserved (tiled) buffers. It keeps no host copy, and
  per-64-byte hashes decide what goes up. `XCL_SPARSE_LAZY` measured 7,503 -> 3,022 MB of card memory on a 3060 Ti.
  - The announcement's "80 KiB instead of 80 MiB" for pending pipelines is not in XCL's public code. This tree
    already keeps one container per content hash.
- **Where this tree keeps two copies of title memory:**
  - Every copy in the card's memory keeps a CPU side as big as itself in the PC's memory. That covers title buffers
    past `card_limits`, and windows with `VICTORY_CARD_WINDOWS_MB`.
  - While no shader writes such a copy, nothing compares with that side (`VICTORY_SEND_CHANGED` is off). Pages go
    title memory -> CPU side -> send memory -> card. The CPU side only stands in between.
  - This is what `VICTORY_CARD_THIN` removes.
- **Windows are the largest part of the memory the card shares** (run 104: 861 windows, 3,552 MB of 5,400). By
  default they stay in the PC's memory:
  - `VICTORY_CARD_WINDOWS_MB` is 0, and `VICTORY_CARD_ROOM_AUTO` is off.
  - `VICTORY_WINDOWS_BAR_MB` is 0 unless the shared memory is under 10 GiB.

## 2. What the branch changes

Defaults:
- **On by default:** `VICTORY_POOL_FULLEST`; `=0` goes back to the old block order.
- **No switch:** the two shader-cache changes. The cache's bytes are the same; only the copies are fewer.
- **Off by default:** everything else.
- **New in every build:** a memory line, "CPU sides of the host copies in the card's memory".

### Commits (oldest first)

| Commit | What | Switch (default) |
|---|---|---|
| `98df5dd` | Shader cache: a cache file's own buffer becomes the shader's code (moved to the front), not a copy of it. From XCL 3ceadfb6 | none |
| `8699e1f` | Shader cache: a lookup hashes the build and the container as two parts of one key; they are joined only to translate. No copy of the container per hit | none |
| `f2ede51` | Texture and staging pools: a piece goes to the fullest block with room, empty blocks last, so draining blocks empty out and go back. From XCL 8cf249e5 | `VICTORY_POOL_FULLEST` (on) |
| `6938d3d` | CHANGES.md: what carries over from XCL, and what does not | |
| `8a0f234` | `VICTORY_WINDOWS_BAR_MB=auto`: windows in card memory the CPU maps, sized as on a small-RAM PC (3,072 MiB, at most a quarter of the card's budget), on any PC | (number or unset, as before) |
| `a152ec2` | Thin copies in the card's memory: no CPU side while no shader is declared to write them; the "CPU sides" memory line | `VICTORY_CARD_THIN` (off) |
| `86f2fac` | Review fixes for thin copies (section 4) | |
| `412ff62` | CHANGES.md: the commits of the thin copies | |

### How thin copies work (`VICTORY_CARD_THIN`)

Values: `1` turns on both kinds, `buffers` only title buffers' copies, `windows` only windows on the card.

- **A thin copy has no CPU side.** Its `data` is title memory itself.
- **Refresh:** `Shadow::copy` -> `copy_thin` copies the pages the title wrote straight out of title memory into the
  sends' arena (`host/send.rs` `fused_room`, the `VICTORY_SEND_FUSED` notes), on the same helper threads. `take` sends
  those runs from the arena and does not copy them again. A thin copy's run may take any number of arena pieces.
- **Fallback:** a run with no arena note is read out of title memory by the submitting thread with the fault-safe
  copy. The memory line counts these bytes; they should stay near 0.
- **First declared shader write:** this can be a dispatch's view, a range shaders pick, a copy in a list, or the
  structure builder's stores (`Shadow::card_declared`). The copy then gets its side as any copy has it (`card_side_made`):
  1. the side is filled from title memory;
  2. all of it goes up with the next sends;
  3. from then on it is an ordinary copy.

  Every declaration comes before the sends of its submission are taken (`card_before`), so both sides match when its
  shaders start.
- **Locking:** refreshes hold the new `Card::side` lock shared; making a side holds it alone.
- **No memory for a side:** it is tried again at the next declaration. Meanwhile its shaders' writes stay on the card,
  as for write-combined memory, and the log warns.
- **Sends that cannot be made** (`send::take` gives nothing): each thin copy of that submission gets its side and goes
  up whole with the next submission (warned). That submission's shaders read what the card held before.
- **Left off, with a warning,** unless `VICTORY_SEND_OWN` is on and `VICTORY_CARD_RECORD_SEND`, `VICTORY_CARD_MERGE`,
  `VICTORY_SEND_CHANGED` and `VICTORY_REFRESH_CHECK` are off. Those are the defaults.

Code changes it rests on:
- `Shadow::data` is an `AtomicPtr` behind `data()`.
- `Card` has a constructor, and `Card::staging` is a `OnceLock`.
- `card_sides()` is `None` while a copy is thin, so neither the copy engine nor a recording path reads a side that is
  not there.

## 3. Testing steps (Windows PC with the card)

Hardware of record: RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044. Baseline profile: Series S at 1080p, warm cache,
`-NoSmoothMotion`. Use the diagnostics build. Set the switches through `-More`, `-OldMore` or `-NewMore`: the
launchers clear `VICTORY_*` otherwise.

1. **Get the branch and build.**
   ```powershell
   git fetch origin; git checkout RAM-WORK
   cargo xtask agility          # Windows 10
   cargo build --locked --profile diag -p victory --features diagnostics
   cargo test --workspace --locked
   ```
   Report any failing `victory-gpu` test by name. `depth_bounds_pipeline_loads_and_filters_draws` fails on this PC
   without the branch (the machine refuses its root signature), and 36 shader tests need a Shader Model 6.6 device.
   These tests were never run, only compiled:
   - `shader_cache` (`decode_owned`);
   - the pool tests;
   - `host/send.rs` tests.
2. **The branch at its defaults against `main`.** Only the shader cache and `VICTORY_POOL_FULLEST` act.
   ```powershell
   $gameExe = 'D:\My Games\My Title\game.exe'   # the user's exact path; check it with Test-Path
   .\scripts\ab.ps1 -Exe $gameExe -Old 5ce2ca0 -New . -MinPairs 3 -Seconds 300 -More @{ VICTORY_PIPELINE_BOOK='0' }
   ```
   Expected:
   - fps within noise;
   - peak commit and texture-pool memory the same or lower;
   - the "memory in blocks" line no higher.

   If fps drops, run `-NewMore @{ VICTORY_POOL_FULLEST='0' }` on the same build to see whether the pools change is the
   cause. A cold-cache start is worth one look too: the cache changes act while the shader cache loads.
3. **Windows in CPU-mapped card memory, on the 31 GB PC.**
   ```powershell
   .\scripts\ab.ps1 -Exe $gameExe -Old . -New . -MinPairs 3 -Seconds 300 -NewMore @{ VICTORY_WINDOWS_BAR_MB='auto' }
   ```
   Read:
   - private memory, shared GPU memory, peak VRAM and frame times;
   - the start of the log for "windows of title memory in card memory the CPU maps, up to";
   - any "a shader is declared to write a window in card memory the CPU maps" warning.

   On Windows 10 19044 the GPU upload heap may be missing. If so, nothing goes there and the run equals the base; say
   so.
4. **Thin title-buffer copies.**
   ```powershell
   .\scripts\ab.ps1 -Exe $gameExe -Old . -New . -MinPairs 3 -Seconds 300 -NewMore @{ VICTORY_CARD_THIN='buffers' }
   ```
   Read the "CPU sides" line on both sides (section 4): the "not kept" MB is the RAM it takes off. Check that:
   - the frame and the submitting thread's time hold;
   - "read out of title memory by the sends" stays near 0 MB a frame;
   - nothing in the log says the sends could not be made.

   Captures are mandatory: the opening cutscene and a fixed route with skinned bodies.
5. **Thin windows on the card, the XCL-like case.** Three settings on the same build: `VICTORY_CARD_WINDOWS_MB=1024`
   alone, the same with `VICTORY_CARD_THIN=1`, and neither.
   ```powershell
   .\scripts\ab.ps1 -Exe $gameExe -Old . -New . -MinPairs 3 -Seconds 300 -OldMore @{ VICTORY_CARD_WINDOWS_MB='1024' } -NewMore @{ VICTORY_CARD_WINDOWS_MB='1024'; VICTORY_CARD_THIN='1' }
   .\scripts\ab.ps1 -Exe $gameExe -Old . -New . -MinPairs 3 -Seconds 300 -NewMore @{ VICTORY_CARD_WINDOWS_MB='1024'; VICTORY_CARD_THIN='1' }
   ```
   - With thin windows, the windows' bytes on the card should leave the PC's memory: the line's "windows ... not kept"
     MB, and shared GPU memory lower by about as much.
   - The card's budget takes them. Watch peak VRAM and texture refusals ("no card copy for a title buffer").
   - If windows on the card pay, try 2048.
6. **Required checks before any of these switches can become a default:**
   - **Captures** of the opening cutscene and a fixed gameplay route, switch off and on.
   - **`VICTORY_D3D12_DEBUG=1` once** with `VICTORY_CARD_THIN=1`.
   - **A long run** (20 min or more) with `VICTORY_CARD_THIN=1` and windows on the card. Windows are let go and made
     again as the title moves, so watch for growth, hitches and device removal.
   - **A cold start** with `VICTORY_CARD_THIN=1`. Copies are made in a burst when the world loads, and the first
     declared write makes a side: one copy of the whole buffer (about 20-40 ms for the 174 MB heap, once).
7. **Record for each result:** the Windows build, CPU, GPU, RAM and driver; median and p95 frame ms; the submitting
   thread's ms; private memory at the start of measuring and its growth a minute; shared GPU memory; peak VRAM;
   crashes; visual defects. A leaner or faster run with missing draws fails.

## 4. What to read, and what to watch for

The memory lines come every 5 s. The figures that belong to this branch:

| Line | Figure | Change it shows |
|---|---|---|
| "CPU sides of the host copies in the card's memory" | title buffers: MB no shader was declared to write, MB shaders write, MB not kept; the same for windows | What `VICTORY_CARD_THIN` can take off (the first number of each kind) and what it took off ("not kept") |
| the same line | per frame: MB taken straight into the sends, MB read out of title memory by the sends; sides made since the start | Thin copies working as meant: the second should stay near 0, the third small |
| "host copies in the card's memory" | copies and MB, per-frame MB sent up | The copies themselves, unchanged by the switch |
| "memory in blocks" | MB of texture and staging blocks | `VICTORY_POOL_FULLEST` |
| start of the log | "windows of title memory in card memory the CPU maps, up to" | `VICTORY_WINDOWS_BAR_MB` |

Before any thin run, read the first number of each kind in the "CPU sides" line at the defaults (step 2). If it is
small, the switch has little to give.

| Symptom | Most likely cause | Confirm with |
|---|---|---|
| Stale or wrong vertices, flickering geometry, skinned bodies wrong with the switch on | A thin copy's send lost or late | `VICTORY_CARD_THIN=0`; then `=buffers` and `=windows` apart. Read "sides made" and the warnings |
| Frame time up, submitting thread up, with "read out of title memory by the sends" well above 0 | Runs with no arena note fall back to the submitting thread | Report the MB a frame. The fix is in `copy_thin` (section 5) |
| Shader writes lost after a "got no CPU side for want of memory" warning | Thin copy left without a side | Free memory; compare with the switch off |
| "the sends of a submission could not be made" | No memory for send buffers, or the scatter pass failed to build | Report the first lines around it |
| Hitches on the first frames of the world | Sides made at the first declared write (one copy of each buffer) | One-time cost; report its size |
| Slower allocations after the pools change, or more blocks | `VICTORY_POOL_FULLEST` | `VICTORY_POOL_FULLEST=0` |

## 5. What is left

Follow the same rules as before:
- a switch, off by default;
- no `cargo fmt`, because the tree is not rustfmt-clean;
- a doc comment with the source and its numbers;
- the source credited in the commit;
- no churn of large blocks.

1. **The results of section 3 decide the next step.**
   - If thin copies hold the picture and the frame, make `VICTORY_CARD_THIN` the default. Change its reading in
     `card_thin_mode` and update its doc comment, [settings.md](settings.md) and `CHANGES.md`.
   - If windows on the card pay, consider a default for `VICTORY_CARD_WINDOWS_MB` together with thin windows.
2. **If "read out of title memory by the sends" is large:**
   - Raise `PIECE_MOST` in `Shadow::copy_thin` (4 MiB) or the arena's chunk size (`VICTORY_SEND_MIN_MB`).
   - Or let `fuse` take the covered parts of a run and copy only the rest. Today it falls back for the whole run.
3. **Thin copies and `VICTORY_SEND_FUSED`:** thin copies rest on the same arena notes as `VICTORY_SEND_FUSED`, which
   has not run in the title either. If thin copies look wrong, test `VICTORY_SEND_FUSED=1` alone with
   `VICTORY_REFRESH_CHECK=1`.
4. **XCL's sparse windows themselves are not done.** They replace windows with one mirror of the page pool in reserved
   buffers on the card, made resident as touched. That is about 15,000 lines in XCL (`sparse.rs`, `uma.rs`), and it
   changes how every view of title memory is bound. Tile mappings are also a known risk here: into an opened heap
   they remove the device (`inplace.rs`). Thin windows give the RAM half within this design. The other half, one copy
   of memory that several windows overlap, is worth starting only if step 5 shows windows on the card pay. Measure
   first how much overlap there is: the "memory, placed textures" line, and the windows' asked against copied bytes.
5. **Not taken from XCL, with reasons** (also in `CHANGES.md`):
   - evicting compute pipelines under pressure: a hitch to rebuild;
   - a bounded cache of translations: the churn the merge measured;
   - dropping top mips: picture.
6. **To try on the test PC, no code:** the Segment Heap for `victory.exe` (Image File Execution Options,
   `FrontEndHeapDebugOptions` = 0x08, as administrator), against the heap fragmentation found in the first branch's A/B.
   Measure fps and private memory against without.
7. **Left from the first RAM branch** (still open):
   - evicting idle windows under pressure: slots that show a window must be remade first;
   - one host copy for placed textures over the same memory;
   - tiled residency for texture levels (Blueyes, about 5 GB of card memory there);
   - packing small host copies (about 240 MB in 64 KiB buffers for 12 MB of data);
   - a shorter bury lag (`VICTORY_BURY_LAG=16` was rejected before).

## 6. Merging steps

1. **Into this repository's `main`.** `main` is still `5ce2ca0`, so `RAM-WORK` fast-forwards. Do this only when the
   user asks. Open a pull request with the repository's template (if any), the results of section 3, and any default
   that changed. Before measuring, only the shader cache and `VICTORY_POOL_FULLEST` change behaviour, so step 2's
   A/B comes first. This page goes with the merge, as CPU-WORK's did (`0de5dc8`): what stays is in `CHANGES.md`,
   [settings.md](settings.md) and the code's doc comments.
2. **Merging one change only** (for other forks): `git cherry-pick <commit>`.
   - The thin copies (`a152ec2`, `86f2fac`) need the CPU-WORK sends (`VICTORY_SEND_OWN`, the fused arena), which are
     on `main`.
   - Conflict hot spots:
     - `shadow.rs`: `Card` and its constructors, `lookup`, the window maker `loose`, `copy`, `Drop`;
     - `host/send.rs`: `take` and `fuse`;
     - `host.rs`: the card line in the 5 s lines, and `card_before` after `send::take`.
3. **If `main` moves before the merge:** merge `main` into `RAM-WORK`, not a rebase, because the branch is pushed.
   Then re-run the type checks below, or a real Windows build, and step 2.
4. **Pushing:** pushes to the renamed repository's URL were refused from the Linux machine. The old name
   (`victory-nvidia-megafork`) redirects.

Type-checking the Windows target on Linux: the C and asm build scripts (blake3, mimalloc) need `cl.exe`, `ml64.exe`
and `lib.exe`. Set `CARGO_FEATURE_PURE=1` for blake3. For mimalloc, point `CC_x86_64_pc_windows_msvc` and
`AR_x86_64_pc_windows_msvc` at shims that only create the output file. Then run
`cargo check --locked --target x86_64-pc-windows-msvc -p victory-gpu --all-targets [--all-features]`; `cargo clippy`
works the same way. This is a type check only; it builds nothing that can run.

## 7. Credit and references

All ports keep the source's terms and name the source in the code and the commit.

- **XCL** ([xcl-dev/xcl](https://github.com/xcl-dev/xcl), read at `d8bd9a3`):
  - 3ceadfb6: cache buffers kept as code;
  - 8cf249e5: fullest-block placement (there: peak commit -224 MB, pools -64 MB, 17% fewer tile mappings);
  - its sparse windows (`sparse.rs`, `uma.rs`, `XCL_SPARSE_LAZY`): the idea behind thin copies;
  - its announcement by Prime.
- **trustno1-coder/VIctory-NVIDIA PR #6:** the 3,072 MiB cap for windows in CPU-mapped card memory.
- **VIctory-Lite (didgori):** 64 KiB windows with tails, and window eviction (not done).
- **Vaximous/Victory-Blueyes:** tiled residency for texture levels (not done).
- **The first RAM branch's research** came from a report on trustno1-coder's tree and its addendum (the user's notes,
  27-28 November). The measured results are in `CHANGES.md`.
