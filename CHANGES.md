# Changes for other forks

Small fixes made in this fork, one commit each, so other VIctory forks can
cherry-pick or adapt them. Each entry names its commit, the files it touches
and how it was checked. Most entries list the work that still needs an
in-game run before the change counts as measured.

To take a fix: `git cherry-pick <commit>` from this repository, or copy the
diff by hand where the surrounding code has diverged.

## 2 Dec, small hours: part 9, the night's ports, the slow list calls found, the overlay panel (2026-12-02)

Same PC and test spot as part 8 (RTX 5070, Ryzen 7 7700, Windows 10 19044, 1080p). In-run A/Bs are frame ms; launches
are fps, 200 s, order rotated. The night's measurements put the frame at 26.6-27.2 fps on the launcher (26.9 median,
lowest 5 % 26.3, p95 38.0 ms in the check run of the final set). The slow list calls (123 a frame of 50 us or more,
25.8 ms on the five recording threads) are tables made afresh because they reach past the end of the host's view heap:
the title's heap goes past 1.2 M slots, the host's holds 500,000 of them in place beside 499,999 dynamic slots, so
12,500 tables a frame are made again at every bind (tables 15 of those 26 ms; 1,182 views a frame made by the driver).

| Commit | Change | Default | Measured here | Source |
|---|---|---|---|---|
| `7fccc4ab` | Launcher: `GUARD_SHARDS`, `HEAP_RECHECK_JOURNAL`, `TEXTURE_BACK_READ`, `WC_PIECES`, `RANGE_MEMO` and `LEAN_EXCHANGES=3` on | **on** | in-run -0.45, -0.50, -0.53, -0.47, -0.10 ms; together +0.25 fps in launches (n.s.), preparing -0.5 and -1.4 ms, captures the same; `LEAN_EXCHANGES=3` +0.4 fps (n.s.) | below |
| `470219ce`, `affeeb8a` (part 8) | `VICTORY_GUARD_SHARDS`: the copy refreshes' askings take only their 4 MiB stripes | on | -0.45 +- 0.41 ms, CPU -12 ms | ported from Androtim (GPL-3.0) |
| `162bae9c`, `2b4b72e9` | The heap pass's slots by outcome; `VICTORY_HEAP_RECHECK_JOURNAL`: a look again asks the write journal instead of a fingerprint | on | -0.50 +- 0.30 ms | this tree |
| `4b870ae5`, `7d79701e` | A census of the textures copied back for the CPU; `VICTORY_TEXTURE_BACK_READ`: only those the title's CPU reads (a guard page per copy, probed every 2 s) | on | -0.53 +- 0.28 ms; 9 copies a frame kept, 7 never read skipped | this tree |
| `280cebf0`, `e141b230` | The copy-back by class (split placeholders apart); `VICTORY_WC_PIECES`: write-combined pieces of ranges over several classes left on the card | on | -0.47 +- 0.22 ms; picture the same | this tree |
| `5e99f50d` | `VICTORY_RANGE_MEMO`: copies remember every range they took whole | on | -0.10 +- 0.22 ms | after Stas Darevskiy |
| `8158ef0e` | `VICTORY_GUARD_PAGES`: a fault opens only its 4 KiB page | off | +1.73 +- 0.21 ms (the card waited on us longer): off | SandBar-developer |
| `44cfa7e5`, `03a66488` | `VICTORY_FAR_TABLES`: tables past the heap's end kept across frames | off | +9.5 ms: 15 % hits, the title's far tables are new each frame; off | this tree |
| `48f1a769` | `VICTORY_HEAP_PASS_AHEAD`: the texture pass's work that records nothing done on a thread of ours | off | +0.13 +- 0.15 ms (the list runs keep what records into lists): off | this tree |
| `87eb284e`, `fa507321` | `VICTORY_SAMPLE_MASK_RESET` (a pipeline set ends the sample mask, as the console does) and counters of the order and of masked draws drawn whole | off | -0.03 ms at the test spot, where the title sets every mask after its pipeline; the counters are for outdoor scenes | this tree |
| `71b026c2`, `86d8e9ff` | `VICTORY_PACKED_WORD_STORE` (black splotches: packed R9G9B9E5 words stored as integers) and `VICTORY_SHADOW_RAYS_OCCLUDED` (a grid of white dots in shade) | off | card tests pass; to see in play | ported from Saul5662; after Stas Darevskiy |
| `17b6ecdf` | The title's sync page (GPU-uncached) is never a write-combined region | always | a test | this tree |
| `e6d37b90` | The barrier census by shape only with `VICTORY_BARRIER_CENSUS` (it locked per barrier on the recording threads) | diagnostics | - | this tree |
| `4ac6aa8b` | Slow list calls by method, and by part with `VICTORY_SLOW_CALLS` | diagnostics | found the far tables | this tree |
| `91cbc014`, `9943cad2` | Waits for flights by the title's queues; page mapping calls over flights in the air | diagnostics | remaps never fall under flights; fill waits are 400-740-byte fills waiting 8-33 ms | this tree |
| `cd9050a3`, `b7f9d589` | The overlay as a two-column panel (build and time, card, sizes, fps and 1 % low, frame and longest, draws and pipelines due, CPU, submit, the busiest threads, GPU load, VRAM, RAM), read off the presenting thread | with `-Overlay` | - | this tree |

Also measured and left as they were: `SUBMIT_FRAMES=2` with `SUBMIT_DEPTH=128` (25.7 against 25.7 fps), the shader
switches `WAVE_MEETINGS_LEAN`, `DISJOINT_BARRIERS`, `WATERFALL_SHAPE` (+0.15 to +0.3, n.s.), `VIEW_THREADS=8` (0.0),
`WC_NO_BACK_KB=64` with `WC_BACK_ON_READ` (18.4 against 27.2 fps: our readers' fetches wait for the card),
`DYNAMIC_SLOTS` 393,216 (+0.5 n.s.) and 262,144 (-1 fps, slots short). The `watch` tests can fail one at a time in a
full parallel run (before the night's ports too); they pass alone.

Later the same morning:

| Commit | Change | Default | Measured here | Source |
|---|---|---|---|---|
| `434d048c` | Launcher: 1 GB of the title's memory windows on the card (`VICTORY_CARD_WINDOWS_MB=1024`; a window goes there only while a fifth of the card's budget is free) | **on** | launches, 2 rounds: 27.3 -> 28.15 fps (+0.9), lowest 5 % 27.0-27.5, video memory +0.9 GB; 2 GB 27.85 (+1.8 GB) | this tree |
| `4c15f5c4`, `5a959f8e` | `VICTORY_SMALL_FILL_ON_CARD`: small fills of upload memory done by the card's steps ahead of a copy at its place instead of waiting for flights; a random test of 60,000 submissions found a chain (a later copy reading the held copy's destination) and the rule now refuses it | off | the test spot's waits fall in warm-up only; for play | this tree |
| `3e28c010`, `50d8529b` | A counter of copies at their place reading what an earlier one keeps off title memory, and `VICTORY_PLACED_READS_TITLE` (such a submission waits, as an exact one would) | off | the shape is not seen at the test spot | this tree |

Also measured: `VICTORY_FORWARD_PLACED` alone in-run +0.13 +- 0.21 ms (its waits are in play, not at the test spot);
`DYNAMIC_SLOTS=393216` over 3 more rounds 26.4 against 27.0 fps (off). The playtest's shader cache was prepared with
the launcher's keyed settings.

## 2 Dec, night: part 8, the frame's chain found, twelve fronts, four ports, +1.9 fps (2026-12-02)

Where the frame goes, measured with new diagnostics at the test spot (RTX 5070, Ryzen 7 7700, Windows 10 19044, 1080p):
the card works 32 ms of a 40 ms frame, 31 of them on the title's lists, and stands idle 7-11 ms waiting for our
submitting thread; frame time does not follow resolution (1080p 26.0 fps, 540p 25.4); taking every title barrier
group's wait out saves 0.3 ms; title memory on the card cuts PCIe reads from 6.3 to 1.5 GB/s and the card's work by
2.4 ms, but not the frame; the title never waits on our completions (200 us added to each: +0.08 ms). The wait chain
each present came out of (`VICTORY_TIMELINE`) runs through two of our costs in turn: the recording threads in our list
calls (about 10.6 ms of it a frame) and the submission on the title's own thread (about 8 ms). A cut of either alone
moved nothing; both together: **24.7 -> 26.6 fps** (launches, 3 rounds, every one ahead), p95 41.5-44.4 -> 38.9-41.2 ms.

| Commit | Change | Default | Measured here | Source |
|---|---|---|---|---|
| `3cb30a17` | Launcher: `VICTORY_ASYNC_SUBMIT` and `VICTORY_CBV_IN_PLACE` on together (the submission's preparing off the title's thread; 15,600 constant-buffer tables a frame no longer made afresh) | **on** | 24.7 -> 26.6 fps (+1.9, rounds +1.9/+2.3/+1.6); a 2x2 the night before: alone 25.3 and 25.1, both 26.2, base 25.0; draws, drops, memory the same | this tree |
| `069b461d` | Launcher: `VICTORY_INDIRECT_LEAN` on (`79f620aa`: an indirect execution's window bookkeeping and launch-stage look skipped where they change nothing) | **on** | in-run frame -0.22 +- 0.14 ms, CPU -6.4 ms | this tree |
| `16c0745c` | Launcher: `VICTORY_LDS_ATOMIC_SUB_LOOP` on (`b6f0073e`: an LDS addition of a negated value as a compare-exchange loop; NVIDIA's compiler refused the weather particles' update 7f61193d2c0e5f22 all session) | **on** | card test passes; the title's pipeline still to be seen made outdoors | readmet3xt-lab/foxhound 10d0d7c, after Marvisak/VIctory #3619 (notquiteog) |
| `168f8733` | A UAV barrier on a depth-stencil texture waits for both plane twins, not the stencil plane's alone | always | tests; a fix of a race (dark blocky patches where tiled lighting reads material classes) | KyleS98/VIctory-Neo d533ce6d, from sub-north/Subsystem 664d7ec6 |
| `edc6155b` | `VICTORY_TEXTURE_STAGE_SHORT`: the pass over textures picked by index takes 6 ms (to 40) once the world has settled, not 250-750 | off | in-run at a still spot +0.74 +- 0.32 ms: off; for a turning camera, judge in play | ReZOnGithub/VIctory-lap e2bf3ae |
| `470219ce`, `affeeb8a` | `VICTORY_GUARD_SHARDS`: the guards' notes by 4 MiB stripe; the copy refreshes' askings take only their stripes (the guards' lock: 223 waits, 7.7 ms a frame) | off | in-run +0.19 +- 0.23 ms, refreshes -0.49 +- 0.11: not kept yet | ported from Androtim (GPL-3.0) |
| `81dc64e4`, `decd981f` | `VICTORY_LEAN_EXCHANGES`: a console wave64's host halves exchange with one meeting, their answers once a block (18 % fewer group barriers in those programs) | off | tests on the card; not yet measured in the title | this tree, after trustno1-coder/VIctory-NVIDIA 89cfae29 |
| `f0baf451`, `2bdd814f` | `VICTORY_GPU_TIMELINE`: the card's own timestamps per batch and pass, idle time by what was sent next | off (diagnostics) | found the 7-11 ms the card waits for us; passes named by their first pipeline | this tree |
| `e40e3342`, `e9aac4b2`, `7901359d` | `VICTORY_CARD_WAITS` (the title's waits for the card: none), `VICTORY_FRAME_LATENCY`, `VICTORY_PAD_TELL_US` (a probe) | off | the pad: +0.08 +- 0.11 ms for 6 ms a frame: the title does not wait on our completions | this tree |
| `19e2dc67`, `acebbba7`, `61cd33db` | The barrier census; `VICTORY_BARRIER_TEST` in-run; the title's barrier groups waited for as their scopes ask (`GROUPS_NOTHING_BEFORE`, `GROUPS_SCOPED`) | off | ceiling: all group waits out -0.31 +- 0.17 ms; `GROUPS_SCOPED` loses the device (an invalid barrier): stays off | this tree |
| `72142829`, `76b5ae4f`, `3f71db88` | `VICTORY_BARRIER_IDLE`, `VICTORY_DROPS_QUICK`, the indirect executions' counters and times (13 us of a 15 us call is the bind) | off | `BARRIER_IDLE` +0.17 and, on the new base, +1.86 ms: off | this tree |
| `e479b62c`, `c070a39f`, `262c3e60`, `66193305`, `41ec9d1f`, `a0030880` | The card's reads of host copies by memory class (704 windows, 2.9 GB, read over PCIe every frame); `VICTORY_CARD_WINDOWS_KEEP`; compares by class; card stamps by whose work | off | windows on the card (`CARD_WINDOWS_MB` 1024/2048): card -2.4 ms, frame the same; on top of the new base +0.1 fps for 1.7 GB of video memory: not taken | this tree |
| `8e126575` | `VICTORY_SEND_WAIT_SKIP`: the drawing queue's wait for the send copies left out when they are done | off | +1.94 +- 0.21 ms (preparing +3.9): off | this tree |
| `1e7a78eb`, `26eead63` | `VICTORY_BLOCK_DRAIN`, `VICTORY_RESIDENCY_PRIORITY` (video memory near its budget) | off | not yet measured past the budget | this tree |
| `c10d4538`, `532eaac0`, `98cd9339`, `73d6949f` | Pipelines: a run's new ones saved in pieces in the background (`LIBRARY_PIECES`), the book made cheap, three switches for first-build freezes, the early and slow lists kept when a save is skipped | off but the last | to measure on the ray-tracing route | this tree |
| `2d2b6048`, `8916c2a9` | `VICTORY_PLACED_SHELLS` (placed textures that never got a host copy let go: ~410 bytes each, 11,500 a minute); `forget` takes the readers' lock first | off; the second always | to measure on a long run | this tree |

Also measured and left off, in-run on the new base: `ASK_SHARED` +0.30, `ASK_WANTED` +0.23 (preparing +1.0), `WARM`
+0.57 ms (all three were waiting for `ASYNC_SUBMIT`). `CBV_IN_PLACE` and `LDS_ATOMIC_SUB_LOOP` are in the shader cache
key: the first run of this launcher translates again (`victory shaders` prepares a cache). The `replay` integration
test still fails in its own setup, before and after.

## 1 Dec, late: part 7, the recording threads, JOIN_HELD's slots, PGO, CI green (2026-12-01)

The frame is set by the title's five command-list recording threads (each ~28 ms a frame in our list calls, 54,000
calls a frame); the submitting thread waits 31 % of its samples since part 6. Same PC and method as part 6; in-run
A/Bs are now also fitted against the recording threads' list-call time (all five, about +-4-5 ms). Against the build
of the player's 30 Nov session (`98ee5d5d`), main measured +1.5 fps (-1.6 to 4.5), preparing -7.7 ms (-9.4 to -5.9),
4 pairs.

| Commit | Change | Default | Measured here | Source |
|---|---|---|---|---|
| `233d77cb` | `JOIN_HELD`'s fix: the bury lag counted landed flights, so a joined flight of up to 8 parts held up to 8 times the lists and their tables' dynamic slots; a joined flight now waits it out a part each, no part is joined that would leave a view heap short, and a line counts the slots held | with `JOIN_HELD` (off) | 0 dropped draws; but in-run +1.47 +- 0.62 ms of frame without the drops (preparing -2.73): `JOIN_HELD` off for good | this tree |
| `d2f78e06` | The recording threads, round 1: a list's table view found by its place, not hashed again (`VICTORY_LISTED_PLACE`); one list call in 16 timed (`VICTORY_RECORD_SAMPLED`); root SRV/UAV views refreshed through the map's own reference | on in the launcher (`8ae8bedb`); the last always | two in-run runs: frame -0.82/+0.44 and -0.09/-0.05 ms, list-call time -5.6/-3.3 and -6.3/-5.3 ms, CPU -11/+1 and -13/-19 ms | this tree |
| `d3ffe077` | `VICTORY_VIEWS_BY_RESOURCE`: buffer views kept per thread by host copy and description, copied on a hit | off | 28 % hits (10,000 copied, 25,800 made over evicted ones a frame); frame +1.12 +- 0.65 ms: off | this tree |
| `463fc78a` | Round 2: retirements counted in striped slots; a fresh table's readers kept in a small vector (no allocation per draw); `VICTORY_LISTED_CONSTANTS` (constant-view slots skip the view set); `VICTORY_CBV_COPY_ONE` (constant views made in a ring and copied with their table) | the first two always; the switches off | `CBV_COPY_ONE` frame +0.09 +- 0.54, list-call time -4.4 +- 5.3, CPU -8 ms (being confirmed); `LISTED_CONSTANTS` +0.22, +2.0: off | this tree |
| `752efc10` | CI's clippy passes with and without `--all-features`: mechanical fixes, dead code cfg-gated or removed (`Host::present`, `resource::hold`), targeted allows with reasons | - | all tests pass | - |
| - | PGO: a 300 s training run with the instrumented build, the build with its profile against the same commit built plainly | not taken | -2.1 fps (-3.1 to -1.1), preparing +2.5 ms | - |

Also: the overlay's DROPPED (about 400 a frame) is the ray-tracing work skipped on purpose, not missing picture. The
`replay` integration test fails in its own setup before and after; `timeline::report::tests::real_waits_are_recorded_with_who_ended_them`
can fail under a loaded full test run (a timing test; it passes alone).

## 1 Dec, evening: part 6, the winners in the launcher, the sorted list's ports, PlayStation prompts (2026-12-01)

Built and tested on this PC (RTX 5070, Ryzen 7 7700, Windows 10 19044); in-run A/Bs are ms of frame (`VICTORY_AB=23,...`,
900 s, fitted against draws a frame), launch A/Bs fps (`scripts\ab.ps1`, 150 s). Everything new is off unless the
table says so. Today's checkpoint, this morning's build and launcher (`943a8f83`) against main without `JOIN_HELD`,
4 pairs: **+0.8 fps (-0.3 to 1.9), preparing -4.0 ms (-4.4 to -3.6)**, no warning of one build only.

| Commit | Change | Default | Measured here | Source |
|---|---|---|---|---|
| `fdb2492b` | The launcher sets chain 15's winners (`SUBMIT_SPLIT` with `SEND_THREAD`, `LIST_FRONTS`, `ASK_HIGHEST`, `ASK_FIRST`, `SHAPE_NUMBERS`, `REFUSED_KEEP`), `WAIT_RESIDENT=textures`, `TEXTURE_START_HOT=0` and `TAKE_BLOCKS` | on (launcher) | together 5 pairs +0.6 fps (-0.9 to 2.1), preparing -1.8 ms; `TAKE_BLOCKS` in-run -0.39 and -0.67 ms | as earlier in this file; upstream 275044b, PR #4509; another fork |
| `25110a09` | `VICTORY_AB=keys,<up to 3 switches>`: F5-F7 flip them in a played session; the overlay's last line says which are on | diagnostics | - | this tree |
| `858e43a9` | `VICTORY_JOIN_HELD`: a queue's held parts that are free together prepared as one host submission (one asking, one refresh) | off | in-run -0.41 and -0.42 ms, preparing -2.1 ms; **draws dropped** for want of table slots (thousands while loading, 17-28 a frame in play), also with `ef4df32b`'s wait: off | plan M3 |
| `ef4df32b` | A view heap notes when it is short of dynamic slots; `JOIN_HELD` waits then; draws dropped for want of slots counted on the tables line | on (the counter in diagnostics) | 0 dropped without `JOIN_HELD` | this tree |
| `2a67ab60` | `VICTORY_VIEWS_SHARED` (one view cache across threads and frames, 64 shards of 1,024) and `VICTORY_ENTRIES_LOCAL` (table entries read without the lock) | off | in-run +0.38 (CPU +26 ms; cache full, 9,500 evicted a frame) and +0.75 ms: off | plan D2, D3 |
| `b7d9024c` | Placed-texture lookups counted by where they were answered | diagnostics | 7,400 a frame from the thread's cache, 160 through the map's lock: `PLACED_SHARDS` not ported | plan A4; another fork |
| `1d57f733`, `3d6a37da` | The guards counted by memory class and by why a block is guarded; the title's 8 clwb loops recorded (`VICTORY_FLUSH_SITES`) and compared with the guards (`VICTORY_FLUSH_VERIFY`); `VICTORY_RAW_NOT_CPU_ONLY` | off | guards 10.9 ms a frame in the handler, 6.2 of it cached non-coherent; the title writes back 15.5 MB a frame there, but of the blocks the guards found written 89 were written back and 79 not: write-backs cannot stand in for the guards | plan M2 |
| `7090eec2` | The title's fence signals and bottom-of-pipe writes by shape and their wait behind landing; copy-backs by memory class (`VICTORY_CACHED_READS`) | diagnostics | 26 plain signals a frame, 0.28 ms each behind landing, flush flags undecoded; cached non-coherent copy-back 0.14 MB a frame | plan M4, M5 |
| `cf6553b4` | `VICTORY_CBV_ONCE_CARD`: views of the same constant bytes share one fill, every slot re-pointed on the card | off | no stale copies; in-run +0.58 +- 0.43 ms: off | Another fork |
| `3960d2b5` | `VICTORY_SMALL_BUFFER_POOL`: upload and shared buffers up to 4 MiB placed in 64 MiB blocks | off | 3.6 such buffers a frame here (0.17 ms); in-run +0.09 ms: off | Another fork `pool/small.rs`; VIctory-lap 9e11324 |
| `4f7746a7` | `VICTORY_D3D12_BACKGROUND=world` (the driver's background shader work off while the world draws), `VICTORY_DETILE_BANDS`, `VICTORY_TEXTURE_BLIND_ONCE`, `VICTORY_PLACED_POOL` | off | background mode switches as meant (a fresh-translation A/B to do); detile bands -0.11 +- 0.55, blind once +0.95 +- 0.59 ms: off | Another fork, upstream PRs #4727, #4545, #4319; foxhound 3ec2d19 |
| `3f83fa63` | PlayStation button prompts: `VICTORY_PROMPTS=auto/xbox/playstation`, DualShock 4 / DualSense / Edge read over USB and Bluetooth, the title's prompt movie rebuilt with Kenney CC0 symbols and handed over at its read | `auto` (launcher) | with `playstation` the movie was found and rebuilt in 0.5 ms; in-game checks in the player's session | upstream PR #937 (abilliontokens; Marvisak PR #3399, anoyarou), upstream `gameinput/playstation.rs`, VIscosity d8db7a0, another fork docs |

Also: the overlay's DROPPED (about 400 a frame at the test spot, as before today) is the ray-tracing work skipped on
purpose: 217 stages of the structure builder and 189 shaders `rt_off_hashes.txt` lists. The `replay` integration test
fails in its own setup (a mesh pipeline the test makes is refused) before today's merges too.

## 1 Dec, later: part 5, constant buffers in place, the repo watch's ten ports, heap hooks removed (2026-12-01)

Ported, built and tested on this PC (RTX 5070, Ryzen 7 7700, Windows 10 19044); measured with in-run A/Bs
(`VICTORY_AB=23,...`, 900 s) or launch A/Bs (`scripts\ab.ps1`, 150 s, 2-3 pairs). Everything new is off unless the
table says so. Results that are not in yet say "measuring".

| Commit | Change | Default | Measured here | Source |
|---|---|---|---|---|
| `d9ee296f` | Device method 0x218's precompiled compute pipelines made from the title's containers, where the call failed before | on | smoke clean | part 5 |
| `8c36a9b2` | `VICTORY_LOCK_SPREAD`: descriptor heap slot locks spread by hash | off | launch -0.4 fps (-4.8 to 4.1) | part 5 |
| `e5eaaa67` | `VICTORY_RELAY_EACH`: the title told as soon as the work ahead of its signal lands | off | in-run +0.09 +- 0.65 ms | part 5 |
| `7a3ab144` | `VICTORY_TABLED_BITS`: a table's texture slot read without the queue's lock when not queued | off | in-run +0.34 +- 0.69 ms | part 5 |
| `988c501b`, `e659def7`, `3fbe2c9e`, `49d85641` | `VICTORY_CBV_IN_PLACE`: tables holding a constant buffer view kept in place, the constants read as raw bytes through the view heap (the shader cache keys on it) | off | -0.3 fps with `DYNAMIC_SLOTS=262144` (fresh tables 69 % -> 37 % of those bound; preparing +1.9 ms; a few dropped draws) | this tree, docs/bindless-cbv.md |
| `d9412816` | Tables past the host heap's end counted by title slot; `DYNAMIC_SLOTS` down to 2^16 with `CBV_IN_PLACE` | diagnostics | - | this tree |
| `8e5abac6` | `AddressHash`'s wide form ends with a round of the slice's length (its spread test: 897 of 1,024 buckets before) | with `HASH_WIDE` | `HASH_WIDE` launch -0.1 fps (-2.7 to 2.4) | this tree |
| `49bb46a8` | `VICTORY_FILL_TITLE` switchable in-run | off | in-run -0.13 +- 0.58 ms; the bodies near people to look at | victory-rx580 `rx580/NOTES.md` |
| `24d4d1b9` | `VICTORY_TITLE_HIGHEST=<-2..2>`: the title's "highest" threads given another priority | unset | launch -1.2 fps (-4.7 to 2.4) at -1 | victory-rx580 `bfe525a7f` |
| `4275911e` | `VICTORY_HEAP_HOOKS` removed (revert of `5018b9f0`): launch -0.8 fps (-1.4 to -0.1), and its generated site tables failed the asset policy | removed | - | - |
| `c6aaa24f` | The frame account says how many list resets ran off `victory-reaper`, their time, and the title's Resets that found the list pristine | diagnostics | - | plan T5 |
| `203ce1fb` | `VICTORY_HEAP_ASK_LINES`: the heaps' round asks the write watch only about the lines its bits do not know | off | in-run +0.06 +- 0.64 ms, CPU +6.6 ms: stays off | upstream PR #4653 (fe909ee1, 101Leafy) |
| `af715d7f` | `VICTORY_TAKE_BLOCKS`: a card copy that held a page sends only the 4 KiB blocks the title changed (direct path) | off | in-run -0.39 +- 0.67 ms; again on the launcher candidate (chain 22) | NotRexed |
| `f630f843` | `VICTORY_SLOTS_BESIDE`: lists' dynamic table slots given back on a thread of their own; a heap waits for them before it goes | off | in-run -0.71 +- 0.70 ms; again on the launcher candidate (chain 22) | naixue2233 (xue) |
| `8ab844df` | Placed copies hand their destination back to COMMON after the copy; a same-buffer copy's source goes back to COMMON before the copy into it | on | checkpoint of merged main against `7ab85fa3`: +0.4 fps (-0.8 to 1.5), CPU -10 ms a frame, no warnings of its own | upstream PR #4589, another fork, TaynanGT, victory-rx580 45d0008ed |
| `5d1554b4` | `VICTORY_WAIT_RESIDENT=textures`: plain buffers made resident without a wait, textures still waited for | off | launch +0.5 fps (-0.2 to 1.3); in the launcher candidate (chain 22) | upstream 275044b |
| `8e36381b` | `VICTORY_FULL_REFUSE_EARLY`: on a full card, a placed texture slot with no host copy that cannot be admitted is refused before `VirtualQuery` | off | in-run +0.31 +- 0.66 ms, CPU +12 ms: stays off | upstream PR #3832 (the draw.rs half) |
| `11710c9d` | `VICTORY_DIGEST_AES`: the texture digest in AES rounds where the processor has AES-NI (read once) | off | launch -0.2 fps (-1.9 to 1.5): stays off | Another fork |
| `29d96b80` | `VICTORY_QUEUE_HIGH`: the direct queue at high priority and the process in the card's high scheduling class (read once) | off | launch +0.2 fps (-1.5 to 1.9): stays off | upstream PR #4655 |
| `9c694752` | The pipeline library stamped with the adapter and driver (`host-pipelines.driver`); another driver's library is discarded (`VICTORY_LIBRARY_DRIVER_CHECK=0`: as before) | on | in the same checkpoint (+0.4 fps, -0.8 to 1.5) | Another fork |
| `f4e84279`, `40462507`, `707f9052`, `d1f8e8a4` | `VICTORY_PAGE_MAP_ASIDE`: the title's page mapping batches mapped by a thread of ours, in order; submissions of every queue stand behind them (held, or in the line), the title's own mapping calls wait for batches over their pages (`VICTORY_PAGE_WAIT_ALL=1`: for all) | off | smoke clean (62 batches a 5 s, at most 1 on its way); in-run +0.23 +- 0.57 ms, refreshes +0.38 ms: stays off | Biskwit/VIctory-reloaded ba4528a, a305f3d, e4a238d, 8184782, 412ee35 (on there from 8b99a1f) |
| `0cbc6f89` | Three clippy errors where clippy stops first | - | - | - |

Tests: the precompiled index, the wide hash's spread, the highest priority's mapping, the page batches (numbering,
waits by overlap, a batch over its own pool), the digest's one-bit collisions and avalanche, the 4 KiB take. The
full victory-gpu suite passed 4 runs of 4 after `d1f8e8a4` (before it the aside tests held other tests'
submissions: `resource::tests::buffer_data_reaches_the_host_texture` failed in 3 of 4).

Not ported from the repo watch: upstream PR #4635's even present pace (smoothness, not mean fps; it meets the send
thread's present). Still failing in CI: clippy's older lints in victory-gpu (dead code, manual `is_multiple_of`).

## Memory over a long run: dead host copies, the heap trim with mimalloc, the slope that levels off (2026-12-01)

Logs of 15-minute runs: private memory rose about 3 GB in the first ten minutes, then levelled off. The idle sweep
keeps host copies of textures the title fills for 600 s while the card is under 88 % of its budget, and the title
places 1,000-2,900 textures at new (address, description) keys every ~20 s; at minute 8 about half of what was kept
was dead (41,956 copies, 1,644 MB, sharing their memory's start with a texture of another description; 1,211 MB whose
title memory was no longer mapped; dead render-target copies 789, 1,737 MB; depth twins 24 -> 88 MB). Branch
`memory-fixes`; files `crates/victory-gpu/src/resource.rs`, `resource/dead.rs` (new), `copystat.rs`, `heap.rs`,
`scripts/autotest.ps1`, `scripts/ab.ps1`. Not built or run here: build, run the tests and measure before taking.

| Commit | Change | Default |
|---|---|---|
| `69fd4b70` | `VICTORY_DEAD_COPIES=1`: the idle sweep lets go, after `VICTORY_DEAD_COPIES_MS` idle (30000), placed host copies held by no list and no slot that are dead whatever the card's fill: re-described (another description at the address used after them; for a render-target or host-written copy, another texture the host writes, since a filled view at a target's memory can read the target) or with title memory not mapped. Filled copies go as the sweep lets one go, targets with their twins as `dead_targets` does. At most one pass a second over 8,192 textures; the later uses by address found on a thread of its own. Counted in the "memory, placed textures" line | **Off**; `VICTORY_AB` can switch it |
| `7415c004` | The process heap's trim (`VICTORY_HEAP_TRIM_S`) runs with `VICTORY_ALLOCATOR=mimalloc` too: the driver's, the D3D12 runtime's and the title's allocations stay in the process heap (its segments 2,132 -> 2,353 MB in a run) | Unchanged: `VICTORY_HEAP_TRIM_S` unset or 0, no trim |
| `b0052743` | `autotest.ps1`: "private memory: A -> B (X MB/min; last third: Y MB/min)", and `private_mb_per_min_last_third` in summary.json; `ab.ps1` adds the row to its report and runs.csv | Always (a report field) |

Tests: the dead-copy decision (re-described without asking about memory, unmapped asked last, held, recently used or
unplaced copies kept), the later-use map by address, a target re-described only by a later target, the idle time's
parsing and bounds.

Looked at, not changed: the save module's "an old version could not be removed; it stays" (about once a minute in
long runs). Our process keeps no handle to a save version: every read is `std::fs::read` (opened with delete
sharing and closed before it returns), every write is closed before the commit's rename, nothing is mapped, and the
title reaches saves only through that module. Unchanged blobs of a new version are hard links to the old version's
files, so anything outside opening the new version's file (a scanner, an indexer, a sync client) also stops the old
name's removal; a version that failed is not tried again before the next start.

To measure: a 15-minute `autotest.ps1` run with `-More @{ VICTORY_DEAD_COPIES = '1' }` against one without (private
memory's last-third slope, the memory lines, captures for textures that go missing); then
`VICTORY_AB=23,VICTORY_DEAD_COPIES` for frame time against the scene's load; `VICTORY_HEAP_TRIM_S=60` with mimalloc
for what the trim gives back and how long it holds the heap.

## The submitting thread: heap hooks, lists' fronts and five more (2026-11-30)

A played session of 65 minutes on this PC (RTX 5070, Ryzen 7 7700) put the frame's wall on the title's submitting
thread, 87 % of it inside our `queue::execute`; 4.8 % of that thread waited for the heaps' records round. These are
the submitting-thread ports of part 3's #14 and #21 and part 4's #5, each behind its own switch, all off. Branch
`port-fronts-heap`; files `crates/victory-gpu/src/heap_hooks.rs` (new), `host/fronts.rs` (new), `descriptor.rs`,
`descriptor/host.rs`, `watch.rs`, `inplace.rs`, `titlewrite.rs`, `land.rs`, `shadow.rs`, `host.rs`, `host/send.rs`,
`host/card_rec.rs`, `crates/victory-loader/src/heap_sites.rs` (new, with `heap_sites/frame_users.rs`,
`pool_users.rs`), `descriptor_sites.rs` (new), `crates/victory-hle/src/host.rs`, `lib.rs`, `apps/victory/src/run.rs`.
Not built or run here (a measurement was running on the PC): build, run the tests and measure before taking.

| Commit | Change | In-run A/B | Source |
|---|---|---|---|
| `5018b9f` | `VICTORY_HEAP_HOOKS=1`: 340 places of the title's stores into its view heap, its `memcpy`/`memmove`/`memset` and our own record writes go through our view of the heap's pages and note their slots; a round of the heaps' records reads only those slots, not every opened 64 KiB block (upstream: about 25 ms a frame of scan). A write no hook took faults on the guard, is traced to `heap-writers.tsv` and noted (`VICTORY_HEAP_HOOKS_STRICT=1` stops instead). A site whose bytes differ leaves the title alone | no (patched at load): launch A/B | trustno1-coder/VIctory-NVIDIA 2840358105 (derkoch1337) |
| `f1f81f5` | `VICTORY_SETTLE_UNLOCKED=1`: with the relay, `settle_now` waits until what was in the line when called has landed, without the submission lock | yes | 101Leafy 3a943dad3d |
| `80a80fc` | `VICTORY_LAND_WAIT_SPIN=1` (`VICTORY_LAND_WAIT_SPIN_US`, 500): `land::Pool::each`'s caller waits awake for the helpers' last calls before it sleeps (the half of upstream's `VICTORY_WAIT_SPIN=500` ours lacked; `VICTORY_WIDE_WAIT_SPIN` is the other half) | yes | upstream `land.rs` |
| `cf62cae` | `VICTORY_SHAPE_NUMBERS=1`: each thread keeps the numbers of placed views' shapes it met; the shared table's lock and map are asked only for new shapes (at most 16,384 a thread) | yes | Leslie-d-a/VIctory-NVIDIA-HWRT 05054212 |
| `27890dd` | `VICTORY_LIST_FRONTS=1`: a list's per-copy spans and folded touches found once at its close; a submission joins them instead of going through every step twice (`VICTORY_LIST_FRONTS_CHECK=1` compares both ways) | yes | ReZOnGithub/VIctory-lap 0ced255, via another fork |
| `517fd4f` | `VICTORY_SEND_TAKE_BESIDE=1`: the CPU's copies of `send::take` (512 KiB and more) run on the kept threads and are waited for before the sync list closes (`VICTORY_SEND_TAKE_BESIDE_CHECK=1` compares) | yes | VIctory-lap 003e55a, via another fork |

Tests: the landing spin's microseconds; the shape hasher and a thread's number against the table's; lists folded
apart and joined against the whole submission (3,000 random submissions, lists named twice); copies beside done when
joined or dropped.

Not taken: `FRONTS_LEAN` (VIctory-lap 91ca3fd) is how `LIST_FRONTS` joins here already (copies through the one
asking's `spans_at`; fronts let go of at the list's reset); `PORT_DESCRIPTORS` (renderer port #2) hooks the same six
record stores to replace the same page scan, which `HEAP_HOOKS` does with 334 more; `COPY_SCOPED` is in the tree
(`VICTORY_COPY_SCOPED`, on); `PORT_GUARD` (renderer port #6: the guards' lock shared by faults, claims by block) is
a rewrite of `watch.rs`'s guard lock and fault path, which differ here (`FAULT_UNLOCKED`, `OPEN_DONE`, the title's
stores put beside): left for a branch with a build at hand.

To measure: `HEAP_HOOKS` by launch A/B (the "heap hooks ... per frame" line, `heap-writers.tsv`, the picture);
the others with `VICTORY_AB=23,<switch>,...`, the frame line's preparing and submitting-thread figures, and for
`LIST_FRONTS` and `SEND_TAKE_BESIDE` one run with their check switches first.

## The submitting thread's set: work moved off the thread a frame waits for (2026-12-01)

A played session (65 min, RTX 5070 + Ryzen 7 7700) had the title's submitting thread as the frame's wall, 87 % of it
inside `queue::execute`. Seven ports from the forks that measured this thread, each behind its own switch, all off
and all switchable while the title runs (`VICTORY_AB`). Branch `port-submit-split`; files
`crates/victory-gpu/src/host.rs`, `host/sender.rs`, `host/card_steps.rs`, `watch.rs`, and new `host/off_line.rs`,
`host/prelude_line.rs`, `host/one_walk.rs`, `watch/first.rs`. Not built or run here: build, run the tests and measure
each in-run before taking.

| Commit | Change | Default / source |
|---|---|---|
| `21e2517` | `VICTORY_SUBMIT_SPLIT=1` (with `VICTORY_SEND_THREAD`): a late submission's heaps' records waited for, and the slots waiting for textures made, by the send thread before its calls | **Off**. Biskwit/VIctory-reloaded d5bd9d8 via Leslie-d-a/VIctory-NVIDIA-HWRT 0f953c09 and readmet3xt-lab/foxhound 662ed959 (upstream PR #1066, yeedgrthfgv); +4-6 % on an RTX 5080 with the whole split |
| `339ae65` | `VICTORY_OFF_LINE=1` (with `VICTORY_SEND_THREAD`): the card steps' slots made by the send thread after the heaps' records | **Off**. Biskwit 821867c via foxhound 1af17abf; 39.7 -> 38.0 ms a frame there |
| `104d6a4` | `VICTORY_ASK_FIRST=1`: a late submission's write-watch asking begun on its own thread beside the first steps | **Off**. foxhound 1af17abf (upstream edbf86e8, 1mosce) |
| `f469ef5` | `VICTORY_ASK_HIGHEST=1`: that thread at the highest priority | **Off**. foxhound PR #93; the submitting thread's wait for it 5.93 -> 3.11 ms a frame |
| `23a73f9` | `VICTORY_PRELUDE_OFF_LINE=1`: preludes decided in order, recorded on their own thread | **Off**. foxhound PR #89 (Biskwit 75daf09); about -1 ms of frame median |
| `df976e2` | `VICTORY_PRESENT_OFF_LINE=1` (with `VICTORY_SEND_THREAD`): `Present` made by the send thread behind the present's copy | **Off**. Biskwit a82c8c6; 35.9 -> 35.0 ms a frame |
| `38d75d6` | `VICTORY_ONE_WALK=1`: the asking's walk also takes what the refreshes in front need | **Off**. Biskwit 0217262; -0.55 and -0.60 ms a frame |

Tests: the asking begun first is made and more is asked for (after foxhound's), the missing range, a list named twice,
the one walk against `front_spans`.

## Coherence, refresh and table-slot ports from part 3 (#23, #12, #16) (2026-12-01)

Part 3 of the performance research found the submitting thread 87 % in `queue::execute` (6.6 % in the write watch's
kernel calls) and lock waits in the recording threads' table binding. Six ports from upstream
trustno1-coder/VIctory-NVIDIA, ReZOnGithub/VIctory-lap and voidopcode/vilocity, each written for this tree and each
behind its own switch, off and switchable while the title runs (`VICTORY_AB`). Branch `port-coherence-recycle`;
files `crates/victory-gpu/src/watch.rs`, `watch/refused.rs` (new), `shadow.rs`, `texture.rs`, `descriptor/host.rs`,
`draw.rs`, `list.rs`, `host.rs` (frame lines). Not built or run here (a measurement was running on the PC): build,
run the tests and measure each in-run before turning any on. What was skipped, and why, is in
[cpu-switches.md](docs/cpu-switches.md) section 17.

| Commit | Change | Default / source |
|---|---|---|
| `83512d9` | `VICTORY_REFUSED_KEEP=1`: a range the kernel refused a write-watch asking for is answered as refused without the call until the next 64-frame stand, or until the title is given memory over it (a thread-local set; given ranges noted through a MiB hash) | **Off**; upstream 897b0f92 (101Leafy) |
| `04ccbcd` | `VICTORY_TAKE_LEAN=1`: a refresh's changed runs noted for the card and its send/echo counters added once a call, not once a page; no journal parts asked when no page is taken again; parts by runs; the copy's watch state stored only when it changes | **Off**; upstream f37bf099 (qlfu), 9780f5c4 (Brazzo978) |
| `0fe1800` | `VICTORY_COPY_RUNS_WIDE=1`: `copy_all` spreads 64 or more copies over the helpers once they make two pieces of work | **Off**; upstream abf4fe07 (wrq2007) |
| `b3d872b` | `VICTORY_TEXTURE_ASK_SCRATCH=1`: a texture's refresh asks the write watch into the thread's buffer, a page list only where one is used | **Off**; upstream 06ff01a6 (ghptc) |
| `0e9ebf1` | `VICTORY_KEEP_BY_LIST=1`: as `VICTORY_LIST_HOLDS`, with the recording thread remembering by list and epoch what it had the list keep | **Off**; VIctory-lap 1641cb6 (ReZ), measured in another fork |
| `71144bc` | `VICTORY_LIST_BLOCKS=1`: a list takes its dynamic descriptor slots 1,024 at a time, hands its tables out of them without the heap's lock, gives the unused end back at its close and the rest whole | **Off**; vilocity d52fdcb (voidopcode) |

Tests: the refusals' stand, overlap and given ring; `part_runs` over every 16-bit mask and `by_parts` the same lean
or not; the rule for spreading short copies; the thread's memory of kept resources; a list block's hand-out and
end given back.

## The overlay in every test, half seen through; the window title set once (2026-11-30)

The overlay below was an opaque black box, copied onto the swap chain's buffer, shown only with `-Overlay`, and the
window's caption was rewritten every second with the same numbers. Tests now show the box, so whoever watches a run
sees its numbers. Files `crates/victory-gpu/src/host.rs`, `host/overlay.rs`, `host/font.rs`, `scripts/autotest.ps1`,
`ab.ps1`, `play-nvidia.ps1`. `a9d259b` left the diagnostics build uncompiled; `14cdbec` fixes that. The box has not
been looked at in each swap-chain format.

| Commit | Change | Default / source |
|---|---|---|
| `9615efd` | `scripts/autotest.ps1` and `ab.ps1` set `VICTORY_OVERLAY=1` in every run; `-NoOverlay` turns it off, `-Overlay` is still accepted. It is set in the run's settings, so an older build's launcher takes it and a build without the overlay ignores it. The cost (one small draw a present, a repaint a second) is the same on both sides of an A/B, and the captured PNGs are taken before it is drawn | **On in tests**; in play only with `play-nvidia.ps1 -Overlay`. Ours |
| `a9d259b` (merge `45b705e`) | The box is drawn instead of copied: black at 50 % opacity, so the scene shows through, with opaque white letters each ringed by one dot of opaque black. Each present records one triangle over a viewport of the box's size, whose pixel shader reads the dot under the pixel from the painted upload buffer (a root shader-resource view; no descriptor heap or texture) and blends source alpha, writing red, green and blue only. One pipeline per swap-chain format (R8G8B8A8, B8G8R8A8, R10G10B10A2, R16G16B16A16_FLOAT); a format the host refuses is logged once and not drawn. Four lines (FPS and FRAME, DRAWS and DROPPED, VRAM and SHARED, PIPELINES BEING MADE), 414 x 76 pixels at 1080p: the CPU preparing / GPU waiting line is gone | Ours. Tests: the painted dots, each kind's alpha and the blend's result, the root constants' layout, both shaders compiling |
| `14cdbec` | The log's frame line gets its "preparing" and "on the GPU" figures again: `a9d259b` took their reckoning out with the overlay's line, the diagnostics build did not compile, and `autotest.ps1` parses them. The overlay still leaves them out | |
| `a91ec5f` | The window reads `<title's caption> \| VINA`, set once (the same text is not set again). `VICTORY_TITLE_STATS=1` gives ` \| VINA <fps> fps <ms> ms/frame <draws> draws/frame` every second, as before. No script reads the title; `autotest.ps1` parses the log | **Off**: the caption and VINA only. Ours |

## The submitting thread after a played session: four switches on, mimalloc in the launcher (2026-11-30)

A 65-minute played session from a new game (CPU samples of the busiest threads every 20 ms) found the title's
submitting thread to be the frame's wall, 87 % of it inside our `ExecuteCommandLists`: 6.6 % in `NtGetWriteWatch`,
4.4 % in `card_dirty`'s walk over every copy in the card's memory, 4.0 % in the process heap. Measured on an RTX 5070,
Ryzen 7 7700, 31 GB, Windows 10 19044, Series S 1080p, warm cache, from a copy of the same save: in-run figures are
`VICTORY_AB=23`, 900 s, fitted against draws a frame; launch figures are `scripts/ab.ps1`, three 300 s pairs. Files
`crates/victory-gpu/src/wc.rs`, `shadow.rs`, `watch.rs`, `host.rs`, `host/copy_scoped.rs`, `draw.rs`,
`draw/heap_sweep.rs`, `texture.rs`, `scripts/play-nvidia.ps1`.

| Commit | Change | Default / source |
|---|---|---|
| `60e6bb2` (switch from `9bc5625`, merge `8de0ec9`) | `VICTORY_GPU_READ_ONLY_NO_BACK`: shader writes declared over title memory the title made GPU read-only are not kept, compared, fetched or landed; the console cannot have written there. The title splits its 185 MB graphics heap into five parts, three of them GPU read-only (protections 0x1004, 0x1404, 0x8404: its command and argument memory), and unordered-access views reach over them. `XMemVirtualAlloc` now reports a placeholder part's protection. Measured: in-run -1.50 +- 0.54 ms, then -3.41 +- 0.83 ms of frame (waits behind the card -1.38 ms); at launch +1.2 fps (0.5 to 1.9), lowest 5 % +0.7 fps, p95 -1.5 ms, no warning in one build only, the same picture at matching times | **On** (`=0`: copied back as before). NotRexed |
| `bdfc82b` | `VICTORY_CARD_TOUCHED_LIST`: a copy in the card's memory goes on a list at its first touch since its mark was last taken, and `card_dirty` asks only those, not all of some 3,700 a submission. Copies gone are taken out every 64th asking. The mark still decides; the list is taken whole before any copy is asked, so its lock is never held with a copy's; the old walk (`=0`, or `VICTORY_CARD_DIRTY_FLAGS=0`) empties the list, so switching in-run misses nothing. In-run -1.23 ms of frame | **On**. Ours |
| `2dc1805` | `VICTORY_WATCH_RESERVATION` on by default: each submission's write-watch asking cut at reservation ends. In-run -0.78 +- 0.78 ms of frame, preparing -0.78 +- 0.44 ms | **On** (`=0` off). stellarr-studio/kelvaroq patch 0045 |
| `4d29cff` (merge `c5ff3d5`) | `VICTORY_COPY_SCOPED`: a title buffer copy or a copy at its place forgets only the copies refreshed ahead whose range it touches (or a 64 KiB page the title shows at another address too), while the submission's one write-watch asking stands, instead of all of them. `Step::Run`, a page in too many views, or more than 256 such pages forget all as before. In-run -0.51 ms of frame, preparing -1.31 ms | **On** (`=0` off). ubiquitarianism (-2.2 ms median frame on an RX 6800 there) |
| `706e0b7` (merge `5f1a4f9`) | `VICTORY_INDEX_HEAP_SPANS`: the heap buffer pass keeps each host copy's span indexed with its slots and makes it again only when a range that held an end goes, instead of a hash table built from every slot's range (72,000 to 236,000) at every pass. The same spans either way (tests over 320 passes of random slot changes, and switching between and within passes) | **On** (`=0` off; `VICTORY_AB` too). ubiquitarianism, built there on NotRexed after XaviFortes/VIctory-RDNA f8eb38d; -1.6 ms median frame on an RTX 4060 Ti there |
| `5bbaf2e`, `ee1acc9` | `VICTORY_TEXTURE_TURN_MAX`: a guarded texture whose blind hash on its turn finds nothing doubles its interval, up to the cap; a change found sends it back to every 8th frame and it turns hot as before. In-run (cap 64): -0.38 +- 0.60 ms of frame, texture refreshes -0.58 +- 0.31 ms, the submitting thread's waits behind -1.05 +- 0.42 ms, CPU -16.6 ms a frame over all threads | **64** (`ee1acc9`; 8 gives the old behaviour; `VICTORY_AB`: 64 and 8). readmet3xt-lab/foxhound PR 83 (mgrein, open); another fork |
| `1a60ceb` | The launcher sets `VICTORY_ALLOCATOR=mimalloc`: the runtime's own heap is mimalloc instead of the process heap. Measured before at about +0.5 fps and -2.5 ms on the submitting thread, for about 1 GB more private memory; in play the memory levels off at about 18.9 GB. Taken for this 31 GB PC | **Launcher** (`autotest.ps1`, `ab.ps1` too); `VICTORY_ALLOCATOR=system`: the process heap |

**Not taken:**
- `VICTORY_ONE_JOIN`: -0.15 +- 0.80 ms of frame, then +1.09 ms in a second run. Off.
- `VICTORY_HEAP_SYNC_FIRST` +0.20, `VICTORY_WATCH_HOT` +0.50 ms. Both stay off.
- Thin lists (`VICTORY_THIN=1`) with `VICTORY_DYNAMIC_SLOTS=393216`: the dynamic slots ran out, draws were dropped and
  the picture flickered. Rejected; the launchers keep `VICTORY_THIN=0`.

## Pipelines: saves in play, the warm pre-pass, the shader cache's key, the on-card tests (2026-11-30)

A played session saved the 1.35 GB pipeline library 50 times, each save holding the store lock. `victory warm` (the
pre-pass `scripts/ab.ps1` runs before each side) took 550-665 s for about 4,000 pipelines after any translator change,
and an edit to tests alone threw away every cached translation. On Windows 10 the on-card tests failed for want of a
Shader Model 6.6 device. Files `crates/victory-gpu/src/pipeline/library.rs`, `pipeline/known.rs`,
`pipeline/samplers.rs`, `pipeline/host.rs`, `shader_cache.rs`, `build.rs`, `lib.rs`, `apps/victory/src/warm.rs`,
`crates/victory-shader/build.rs`, `src/test_agility.rs`, `scripts/ab.ps1`, `play-nvidia.ps1`.

| Commit | Change | Default / source |
|---|---|---|
| `f533e3b` | `VICTORY_LIBRARY_SAVE_PLAY_MB`: a save that is not the one at exit skips a library larger than this; what was added stays counted, so the save at exit writes it. Logged at powers of two. Frame lines within 6 s of a save had a median of 18.2 fps against 20.4 elsewhere (new pipelines arriving in bursts may account for part of it) | **256** (0: every save, as before). Another fork, where a 1.2 GB save froze one frame for 8.9 s |
| `097cf5d` | `victory warm`: translation timed apart from the driver's compile (`warm-translations.txt` lists translations of 250 ms or more and the forms they tried; the first look found the time is the driver's). Its processes load the runs' own pipeline library read-only: no save, no rename, no letting go. A repeat pass over 200 pipelines: 74 s of work without it, 47 s with it | `VICTORY_WARM_LIBRARY` **on** (`=0`: not used). Ours |
| `3d09ce1` (merge `bc3e4ea`) | `victory warm` also marks a pipeline done by its library name (the hash of its translated code, root signature and graphics state), so after a translator change only pipelines whose translation changed are made again. The first warm after this build makes everything once; `warm-done.txt` stays readable and is rewritten past 8 MB with the current two fingerprints' lines; `--again` ignores both marks | trustno1-coder/VIctory-NVIDIA dc31a059b9 (PR #2731, dyshay; merged there as 633d62395c). Written while measurements ran; its tests are `warm::` and `pipeline::library` |
| `329a59c` | Static samplers: a process given the runs' sampler list to read never writes it. Since `097cf5d` the warm processes had a library folder and so took the read-and-append path; sixteen at once could have reordered the list's tail and so the numbers pipelines name samplers by. The lists in the A/B caches were checked: 22 lines, 22 unique | Ours; found while porting dc31a059b9 |
| `216cb65` | `scripts/ab.ps1`: a new build's cache starts as a copy of the A/B build cache a run used last (else the user's), so a change that leaves the shaders alone warms neither side. `play-nvidia.ps1 -Warm` passes `--jobs` with every logical core (no title runs beside it; idle priority) | Ours |
| `f7221e8` | `scripts/ab.ps1`: with no cache to copy, a build starts with an empty one and says so (robocopy failed the comparison) | Ours |
| `60a5228` | The translator's fingerprints (`VICTORY_TRANSLATOR`, `VICTORY_SHADER_SOURCE_HASH`) leave out files shown to be compiled only into tests (every `mod` or `#[path]` declaration of the file gated by `#[cfg(test)]`); anything not shown so still counts. Translations are unchanged; the key changes once with this commit. A/B sides warmed for about 11 minutes instead of 1.5 after a test-only edit | Ours |
| `79db605` | The on-card tests export `D3D12SDKVersion` (620) and a `D3D12SDKPath` to `target\diag\D3D12`, so they take the runtime `cargo xtask agility` installs. Set only on Windows/MSVC where that runtime exists; the exports are asked for by a `.drectve` linker directive from a `#[cfg(all(test, victory_test_agility))]` module, so integration tests and benches are untouched. victory-shader `--lib` 322 passed, victory-gpu `--lib` 624 passed (before: 36-37 on-card tests failed) | Ours |
| `925e855` | `lower.rs`'s unit tests moved to `lower_tests.rs` (671,642 bytes, past the 655,360-byte limit of `cargo xtask policy`; 643,950 after) | Ours |

## Picture faults from the played session: black glass, rain, the sun, lamps, hair (2026-11-30)

The played session noted clear glasses, engine smoke and raindrops on glass drawn black; white grain on glossy surfaces
indoors; car blinker lamps unlit while their glow showed; objects through characters' hair; 201 textures picked by
index that changed after their upload with nothing to tell of it. After the caches were rebuilt every run showed the
sun's disc black. Fourteen compute pipelines were refused by the driver in every run (64-lane waves kept). Files
`crates/victory-shader/src/resource.rs`, `emit/lower.rs`, `emit/mod.rs`, `emit/pixel_mask.rs`,
`crates/victory-gpu/src/descriptor.rs`, `draw.rs`, `pipeline.rs`, `pipeline/make.rs`, `list.rs`, `shader_cache.rs`,
`scripts/play-nvidia.ps1`.

| Commit | Change | Default / source |
|---|---|---|
| `d268b44` | `VICTORY_GUARDED_DESCRIPTORS`, the black-glass fix: the descriptor tracer counts an access's own EXEC guard among what is known of the lanes that read the descriptor. Without early-outs, lanes that would have left walk on with EXEC clear, so the tracer saw two ways into a join for a sampler built in a skipped branch and refused the 32-lane form. `alphaResolve:CS_AlphTransmissionPrefilterMip` (2da4beb386509b77) was dropped every frame, the transmission image stayed empty, and the dual-source glass, particle and eye shaders drew black. In the shader cache's key | **On** (`=0`: the tracer as it was). edsuuu; trustno1-coder/VIctory-NVIDIA 545f89019e's tracer part (codec_d). To see in a run: the refusal gone, glass and smoke in captures |
| `59215cb` | `ds_sub_u32` and `ds_sub_rtn_u32` lowered as a compare-exchange loop, as `ds_max_f32` already is; DXIL has no atomic subtraction and NVIDIA's compiler refuses one (pipeline creation fails with E_OUTOFMEMORY). The rain particles' `weatherParticle:CS_BeginUpdate` (7f61193d2c0e5f22) was refused in every run here and is no longer. Test on the card | trustno1-coder/VIctory-NVIDIA f1e81b43 (mizzied), after Marvisak/VIctory 47bdeca (notquiteog); also cool_fox 5b8e20ce, vilocity 5c8149fd, another fork |
| `5d32641` | The launcher sets `VICTORY_WAVE64_PAIRED=1`: a wave64 program refused after every other retry is tried once more with two console lanes per host lane. Only programs that would be refused change. Three 150 s pairs: refused compute pipelines 7 -> 1 (the one left is the glass program above), fps +1.1 (-1.1 to 3.3), lowest 5 % +3.9 fps, p95 -27.8 ms, no device loss; the shallow water near the shore turns turquoise (the water's tiled light is now made) | **Launcher**. stellarr-studio/kelvaroq patch 0052 |
| `63dfab5` | The launcher sets `VICTORY_NAN_SCRUB=3`. Mode 1 turned infinities into 0 as well as NaNs: the sun's disc black, its glint on the water a black block, a white haze about the player, in old and new builds alike. Mode 3 still makes NaN 0 (the black blobs the scrub is for) but an infinity the largest value (+-64512) with its sign. One pair with captures: the sun and water right, no blobs 100 s on; 24.2 against 24.8 fps in one 60 s pair, its side having just translated afresh | **Launcher** (was 1). Mode 3 is ours (`dc39878`) |
| `19ad0a0` (switch from `59c18e4`, merge `8de0ec9`) | The launcher sets `VICTORY_AMBIENT_ALPHA=4`: after `CS_SpatialFilterAlpha` the light the transparent layer and particles take from around them is held to 4 times the light around, by the air's bounding pass. Acts only with the stand-in estimate on. Against the sparkly white grain on glass and glossy surfaces indoors; to be seen indoors here | **Launcher** (unset or 0: as the title has it). KyleS98/VIctory-Neo a6e85c6 (Kyle Soderlund); NotRexed run it at 4 |
| `96a082a` (merge `86c1436`) | `VICTORY_EARLY_DEPTH` on by default: pixel programs whose console code tests depth first keep D3D12's early test (a played session logged given=0 off=498, and the transparent pass's depth atomics landed behind characters' heads). `VICTORY_EARLY_DEPTH_COVERAGE_LATE` keeps the late test for programs that write their coverage (hair, foliage, fences); `VICTORY_EARLY_DEPTH_KILL_LATE` for programs that may discard and write no unordered views (dithered fade-ins flashed black). Depth and stencil exports stay late; the masked form drops the early test. In the shader cache's key | **On**, all three (`=0` off). trustno1-coder/VIctory-NVIDIA 41b4a056; PR #2043 (NotADonky43, merge 1683d1699d, from fxceless/victory-fork#907); duckey-dev/VIctory-Duckey e762481474. Not built or tested at the merge |
| `2ae2d32` (merge `f7ac4f4`) | `VICTORY_WAITING_AGAIN=1`: a texture whose view is written into a slot that already waits for it, again in a later frame, gets its host copy then (the blinker lamps' glass takes its texture by index from a per-frame slot written every other frame). Targets are left out unless `VICTORY_WAITING_AGAIN_TARGETS=1` (any) or `VICTORY_WAITING_AGAIN_WRITES=1` (unordered access written again). A log line counts the textures made so | **Off**, all three, pending a played check (video memory 10.6-11.3 GB of 12 in play). ReTerryDavis/ReVIctory e3444a65, 86f8a946, 68f1e639a6, 15c3179f (zeex64) |
| `81196f3` | `VICTORY_PAINTED_EVERY`: once a texture picked by index has had its five looks (4 to 400 frames after upload), memory a look found changed (at most 4,096 start addresses) is looked at every n frames under any slot, reading the texture's fingerprint (about 48 KiB). The look count now saturates | **16** (at most 120; 0: no more looks, as before). trustno1-coder/VIctory-NVIDIA cbf5d68d, 76db3ec3 (Chris James; off there); part 3's P12 |
| `f2a703d` (merge `98ee5d5`) | `VICTORY_SAMPLE_MASK`: `OMSetSampleMaskX` (newer lists' slot 142) is followed. Under a mask that leaves pixels of a quad out, the draw takes a twin pipeline whose pixel program discards them (made by a worker on first use; the plain pipeline draws meanwhile). The title fades between levels of detail this way; both levels drew every pixel. The masked form has cache keys of its own | **On** (`=0`: slot 142 ignored, as before). trustno1-coder/VIctory-NVIDIA 0938dd9, with another fork's corrections. Not yet confirmed in a run |

## Translator and texture fixes from parts 3, 3.5 and 4 of the research (2026-11-30)

Fixes from the research reports' parts 3, 3.5 (tshadofr/Leila) and 4 (foxhound and others); their triage is in
[docs/PERF-SWEEP-PLAN.md](docs/PERF-SWEEP-PLAN.md) sections 9, 9.5 and 10. Every switch below that changes
translations is in the shader cache's key. Checked: part 3's P1, P2 and P4 against the build before them, +0.3 fps
(-0.5 to 1.0), captures alike; main with the four translator fixes against `0ea02f6`, +0.1 fps (-0.3 to 0.5), captures
alike; part 4's P1 against the build before it, -0.1 fps (-0.5 to 0.2), no warning in one build only. The others are
covered by unit or on-card tests and are still to be seen in a run.

| Commit | Change | Default / source |
|---|---|---|
| `2d318be` (merge `ea7244e`) | `VICTORY_MESH_LOOP_EXITS` (P7): a mesh program's loop closed by an unconditional jump stops at the loop limit through its own exit branch, not a `ret` to the abort block, which cost the group its triangles on NVIDIA | **On**. trustno1-coder/VIctory-NVIDIA 6bbb6bca (the loop exits only) |
| `10e9ccc` (merge `ea7244e`) | `VICTORY_NAN_SCRUB_STORE_INF` (P10): under the NaN scrub, image stores keep their infinities (NaN still 0); the water's volumetrics store one for "no surface along this ray", and scrubbed it drew a black disc where the sun is | **On**. voidopcode/vilocity 767369a1; NotRexed |
| `0d2e755` (merge `ea7244e`) | `VICTORY_HDR_CLAMP` (L2): float colours a pixel program exports are held to +-65,024 after the scrub (16-bit host targets store past 65,504 as infinity, which the tonemap makes black); NaN is written as it is | **On**. tshadofr/Leila patches 0011 and 0013 (ALi) |
| `133711b` (merge `ea7244e`) | `VICTORY_SCALAR_MINMAX_SCC` (L3): `s_min_*` and `s_max_*` set SCC when the first source wins (was "result nonzero") | **On**. tshadofr/Leila patch 0011 |
| `b6ffc11` | Part 4's P1: indirect mesh records run as their first count alone, `(n, 0, 0)` as `(n, 1, 1)`, in the single, batched and bench clamps; a record asking for no groups still gives zeros. The terrain tessellation's records drew nothing: black beaches, no shore sand, no plants on the water | No switch. ReVIctory f165475, by way of eikkapine/victory-amd 803a301c and Slaktarn700 |
| `56e8a86` | Part 4's P5: the four GPU particle emitters from models (`GpuParticleEmit:CS_Emit_Dynamic_Model_Skinned`, `_AttachMesh_Skinned`, `_EdgeHashGrid`, `_AttachMesh`) take the wave-wide branch form by default (`WIDE_BY_DEFAULT`, by container digest), where it is exact: a group is one console wave. They were refused in every run, so those particles were missing | **On** for the four; `VICTORY_WAVE_WIDE=0` turns them off too. readmet3xt-lab/foxhound 4ec928a6 |
| `d7473d0` | Part 4's P3: a texture the host writes through unordered access alone, of at most `VICTORY_UNORDERED_NOW_KB` with its levels, gets its host copy when a view of it is written into a view heap. The terrain's page table is read by index and was never made: ground beside water drawn from one atlas tile, black patches | **1024** (0: as before). foxhound 39e33eb0, a port of VIctory-NVIDIA cfa18bfb (seabed-dev) |
| `e0d9a5d` | Part 4's P2: `VICTORY_WATER_ALL_WRITE` makes every lane store the water's tiled light column (the one lane chosen often held none on 32-lane hosts: dark 16x16 blocks); `VICTORY_WATER_LOCAL_PLAIN=1` sends the tiles with lamps to the plain list, for a host where the local-lights program loops to its limit (it drops the lamps' glow in the water's volume). Both patch only the programs as built | `WATER_ALL_WRITE` **on**, `WATER_LOCAL_PLAIN` **off**. foxhound 85b56b99. Both light programs were among the refused pipelines until `VICTORY_WAVE64_PAIRED=1` |
| `2c0ddcc` | Part 4's P4: the ocean's 256x256 R32_FLOAT height map, which the title's CPU reads back, is tiled in its console layout `SW_64KB_R_X` (pipe XOR, Series S 8 pipes and Series X 32). Every run logged "a texture copied back could not be tiled" once and the CPU read stale waves. Golden digests of both consoles from XCL 85e3826's tiler match | No switch. DoubleGhosty (cool_fox d9f3ea6f8), kibagami-nc (trustno1-coder/VIctory-NVIDIA PR 892), foxhound PR 71. Not yet seen in a run |
| `cc0bd12` | Part 3's P5: wave64 programs named in `VICTORY_PAIRED_FOR` (16 hex digits of the container's BLAKE3, comma separated) take the paired form first, whether or not `VICTORY_WAVE64_PAIRED` is on | **None named**. Another fork (41 programs named there) |
| `eba25d1` | `VICTORY_LSHL_ADD_SCC`: `s_lshl{1..4}_add_u32` set SCC to the carry of the 64-bit sum (SCC was left stale) | **On**. ReTerryDavis/ReVIctory 9c99926, by way of voidopcode/vilocity eaa934e and another fork |
| `6e78bca` | `VICTORY_CVT_SATURATE`: float-to-integer conversions clamp their operand first, as RDNA 2 saturates (NaN 0, past the range its end); DXIL leaves an out-of-range conversion undefined | **On**. ReVIctory a892756, by way of vilocity eaa934e and another fork |
| `69695ef` | `VICTORY_DIV_FIXUP_ZERO_FIRST`: `v_div_fixup_f32` gives the zero cases before a NaN quotient (infinity came out where 0 belongs) | **On**. DoubleGhosty/cool_fox 2b2b00fa and trustno1-coder/VIctory-NVIDIA feb90ade (Shawn), by way of vilocity 83bcc2a and another fork |
| `6fa4bb2` | `VICTORY_PARTIAL_WRITTEN`: a partly mapped texture is read again the frame after the guards see a write to it (it kept a previous texture's bytes for up to 30 frames: blocks of noise on a close-up's shirt) | **On** (`VICTORY_AB` too). trustno1-coder/VIctory-NVIDIA dbba4ad7 (101Leafy; off there), on in another fork |
| `ea87e6a` | `VICTORY_NULL_VIEW_SIZE` (L4): a null view's size fields read as one texel and one level, as the console's empty descriptor (they read as 65,536 texels, sixteen levels and a type of all ones) | **On**. tshadofr/Leila patch 0011 |
| `d5badf4` | `VICTORY_LEGACY_FMA`: `v_mac_legacy_f32` and `v_mad_legacy_f32` lowered fused, as RDNA 2 runs them: subnormal sources flushed, a zero factor gives +0 + addend, one rounding | **On**. tshadofr/Leila patch 0011 |
| `bead87f` | Part 3's P1: BCPack's BC7 dictionary entries after the first read all 32 words as indices (the word after the widths was skipped). 73 % of the title's BC7 blocks differed from Microsoft's decoder | No switch. trustno1-coder/VIctory-NVIDIA f9de61c5, checked there against BCPack.dll |
| `030cf7e` | Part 3's P2: the face network's 25 programs keep LDS accesses past their header's size (bounded, their results were zeros and cutscene faces drew only eyes and teeth). `VICTORY_LDS_BOUNDS_EXEMPT=<hash>[,..]` replaces the list, `=0` exempts none | **The 25 programs** (`=0`: none). trustno1-coder/VIctory-NVIDIA 9eb44fa6 (Victorywillbeours222). The test scene has no cutscene |
| `39f07ff` | Part 3's P4: `VICTORY_UPLOAD_GUARD`: a texture upload's copies are predicated on a word its submission sets, skipped if a list submitted ahead wrote the texture on the host (the title's old bytes went over the copy: a face in noise or black about one launch in three). Direct and compute lists | **On** (`=0` off). trustno1-coder/VIctory-NVIDIA e530c003 (aventureroestelar-source, after ZigZagBoi1) |
| `bc70fa6` (merge `6b25977`) | Part 3's P3: `VICTORY_THIN_BAKE`: with thin lists, a list binding a pipeline of the clothing bake waits until what it (level 1) or every live list (level 2) handed over is translated, then translates its calls at the title's call; the bake budget now covers three more pixel shaders and the two shared geometry stages whatever `VICTORY_THIN` is | **2**; acts only with `VICTORY_THIN=1`, which the launchers leave off. edsuuu; trustno1-coder/VIctory-NVIDIA 1586707f (kp) |

## Toward 30 fps: the drain, the title's masks, raw twins, sweeps (2026-11-30)

Section 8 of [docs/PERF-SWEEP-PLAN.md](docs/PERF-SWEEP-PLAN.md) (`0ea02f6`) and parts 3 and 3.5 of the research. Once
a frame the submitting thread waited 5 to 8 ms for every flight to land; the title's recording threads shared two and a
half cores; NVIDIA's heaps hold no raw twins, yet one was made for every buffer view a list named; and with the present
sent ahead a sweep settled every flight every 1.5 s (36 to 82 ms frames on an RTX 5070 Ti elsewhere). The PC and
method are as in the submitting-thread section above. Files `crates/victory-gpu/src/host/place.rs`, `cores.rs`, `descriptor/host.rs`,
`host.rs`, `crates/victory-hle/src/modules/kernel.rs`, `scripts/play-nvidia.ps1`.

| Commit | Change | Default / source |
|---|---|---|
| `f2360f1`, `7c9b869` | `VICTORY_PLACED_SHARED=1`: constants that only another list's copy at its place wrote are copied at the draw's place out of the destination's host copy, behind a barrier; `7c9b869` gives later draws of the same bytes the same copy. The settle went (0.9 -> 0.0 a frame), but the frame was +6.64 +- 0.67 ms, and +1.94 +- 0.40 ms with one copy a list | **Off**. Ours |
| `9d3fcf8`, `3584df3` | `VICTORY_TITLE_AFFINITY=spread`: each processor a title mask names becomes one of this PC's by its cores, the title's 0-7 the first logical processor of every core and the rest the second ones; the processors no mask names go to the helpers (`VICTORY_HELPER_CPUS=auto`). A mask of every processor is kept. Launch A/B: +0.5 fps (-0.2 to 1.1), lowest 5 % +0.8 fps, p95 -1.3 ms, preparing -1.3 ms, each new run faster than its pair | **Launcher** (`3584df3`); unset, the masks are kept as asked. Ours |
| `0cf811a` | A list's buffer views take a raw twin slot only where heaps hold twins (`probe_view_limit`'s answer kept); on NVIDIA (heaps of 1,000,000 views) a twin was made through the driver for every buffer view a list's tables named and never read. No fps change | No switch. Part 3's #6, after upstream issue #3807 |
| `7059853`, `24a0fc8` | `VICTORY_SWEEP_EVERY_MS`: the sweep that settles every flight comes every 15 s, and every 1.5 s while memory is pressed: the card past the share textures are made up to, the PC's memory 90 % used, or (`24a0fc8`) under 4 GB of commit left | **15000** (1500: as before). tshadofr/Leila patch 0007 (ALi), where the slowest 1 % of frames went from 60 to 39 ms |
| `814af5e` (merge `8de0ec9`) | `VICTORY_NULL_COPY=1`: null views copied from ones made once in a heap the card does not see, instead of made by the driver each time; byte-equal by test. In-run -0.50 +- 0.55 ms: noise | **Off**. CubeB/paradise-fork f34b36d1 (a port of POMXARK 7b3fec43); kylepelham/El1xr a5a801f3 (Kyle Pelham) |


## On-screen overlay: the run's numbers at the top left (2026-11-30)

The fps, ms a frame and draws were only in the window's caption, and whether host pipelines were still being made only
in the log. Another fork shows the frame rate at the top left of the picture, with "SHADERS COMPILING: n LEFT"
while pipelines are being made. Branch `port-overlay`; files `crates/victory-gpu/src/host/overlay.rs` and
`host/font.rs` (new), `host.rs`, `host/panel.rs`, `scripts/play-nvidia.ps1`, `autotest.ps1`, `ab.ps1`. Not built or
run here (a measurement was running on the PC): build, run the tests and look at the box in a run before taking.

| Commit | Change | Default / source |
|---|---|---|
| `07e32a6` | `VICTORY_OVERLAY=1` (`-Overlay` on the three scripts): five lines in white on a black box at the top left, made again once a second: fps and ms a frame, draws and those dropped without a host pipeline, ms preparing submissions and waiting for the GPU, video memory in use of the budget (and shared), host pipelines being made. Painted on the CPU into an upload buffer and copied onto the swap chain's buffer in the present's list (no shader). Captures never show it; the F3 panel takes the corner while shown. The dot font moves to `host/font.rs` | **Off**: off, nothing is made or recorded. NotRexed (from trustno1-coder/VIctory-NVIDIA 22c6be2) (TheGeogeo), GPL-3.0 |

Tests: the lines fit the box and use drawable characters for any numbers (huge, negative, NaN), the formatted lines,
the number forms, the dot scale and box size, a painted box, the font's pictures and colours.

## Video memory: room by what the system counts, and a pipeline library that shrinks (2026-11-30)

A played session on an RTX 5070 (12 GB): video memory 10.6 GB median, 11.3 GB at the peak, a budget of about
11.1 GB; once "10686 MB in use of a budget of 11174 MB ... 1765 MB of texture blocks free; room for new textures:
yes", once "textures picked by index: the card has no room for more; they wait", and low-detail models. The room
rule and the idle sweep take every free byte inside our texture blocks off the card's use, though a hole in a block
gives nothing back to the system's count (upstream trustno1-coder/VIctory-NVIDIA issue #3680). The pipeline library
grew from 987 MB to 1,357 MB in the session, against the 448-512 MB NVIDIA's driver keeps of pipelines' machine
code, with no way to prune it. Branch `port-vram`; files `crates/victory-gpu/src/resource.rs`, `pool.rs`,
`pipeline.rs`, `pipeline/library.rs`, `scripts/ab.ps1`. Not built or run here (a measurement was running on the
PC): build, test and measure before taking.

| Commit | Change | Default / source |
|---|---|---|
| `8c3bc9a` | `VICTORY_ROOM_REAL=1` (`VICTORY_AB` too): no room for new textures while the card's memory in use as the system counts it is within 256 MB of its budget, whatever is free in the blocks. The first such asking and every 20,000th are logged either way | **Off**: within the margin it refuses textures that would fit a hole and take no more of the card, which then wait or are made small, and the sweep (without the next switch) may not free a block for them. readmet3xt-lab/foxhound 4349ab56 (on there; frame times unchanged on a 12 GB RTX 4070 SUPER) |
| `e0205ea` | `VICTORY_ROOM_BY_BLOCKS=1` (`VICTORY_AB` too): the idle sweep takes off the card's use only empty blocks and the holes of blocks at least half held (`pool::texture_room_reusable`), so it goes on letting idle copies go while the system counts the card at its budget | **Off**: more copies let go means more made again. Pull request #3754 (Trillazill, open, not measured there). #3454 (Cooperos) has nothing to port: our slot eviction weighs the system's count already |
| `1f34d4a` | `VICTORY_LIBRARY_KEEP_MB` (1024; 0: never): at the end of a title's run a library past it is rebuilt with the pipelines that run loaded or made (1,000 at least), renamed over the old one as a save is. Never with the library only read (`victory warm`) | **On**, as upstream. 34ebdcaffd (0xkn0wh3r3) with 1c9331584d (#2577, steven-seagull27: each name once, the temporary file removed on a failure); #2577's writer lock and #3895's preload marker (Trillazill) have nothing to act on here |
| `3cdcf5f` | `scripts/ab.ps1`: the warm-up run of each build sets `VICTORY_LIBRARY_KEEP_MB=0` (issue #3883: one short walk cut a 1,158 MB library to 164 MB) | |

To measure: `VICTORY_AB=23,VICTORY_ROOM_REAL,VICTORY_ROOM_BY_BLOCKS` in a busy scene with the card near its budget;
compare the "room for new textures by what lies free in texture blocks alone" count, the "no room; they wait" line,
textures made small, copies let go and made again, the card's use against its budget, and the picture. For the
library: the "host pipeline library rebuilt" line (before, after, kept), and the next run's pipelines made against
loaded.
## Audio: the DSP's convolutions, and the XMA decoder under load (2026-11-30)

Two faults in a played session on this PC: in phone calls the caller's voice was silent unless the caller was on
screen, and under heavy CPU load (pipelines compiling) the audio cut out and lagged behind the picture. The title
sends the caller off screen, TVs, radios and its reverb through the audio DSP (`chad.dll`), whose outputs were zeros;
and the XMA decoder thread ran at normal priority, with a voice that ran dry once staying silent. Branch `port-audio`;
files `crates/victory-hle/src/modules/dsp.rs`, `dsp/convolve.rs` (new), `audio.rs`. Not built or run here (a
measurement was running on the PC): build, run the tests, and listen to a phone call with the caller off screen and to
a loaded scene before taking.

| Commit | Change | Source |
|---|---|---|
| `46bc0b1` | `VICTORY_DSP_CONVOLVE` (**on**; `=0` off): mono convolutions of 1024-frame blocks computed on the CPU, reading the coprocessor's impulse-response layout (2048-point FFT windows, partitioned overlap-save); the 2048-point FFT is written here (no crate). `VICTORY_DSP_GAIN=<f>` scales the result (default 2). Stereo and 512-frame convolutions and other transforms still give zeros | trustno1-coder/VIctory-NVIDIA PR #77 (Omnicrash, eca45ac2fd, merge be2e203c); also foxhound 4349ab56 (issue #24), TaynanGT, RAZDA4A-XEN #58/#75, Marvisak#3545, fxceless #1491 |
| `33742c5` | A command's output ramps from its begin scale to its end scale across the block (only the begin scale was applied, as a constant) | capibawa 03183b829a |
| `9e1b3f8` | The status block's words are atomics, published (Release) after the output block; a stream's submits are serialised under a lock; a block convolved in place has its input copied first | fuzeofficial fba29a4a9b (PR #2426) |
| `df13dc6` | `VICTORY_XMA_PRIORITY=<-2..2>` (default 1, above normal; clamped, never time-critical): the XMA decoder thread's priority | ablmontazer2 867a153475 (PR #1985, merge a30e4a72) |
| `ded9d70` | A warning "XMA rings read past what was decoded", at most every 5 s, when the title takes blocks of a voice still decoding before they were written | the log line from vilocity ef5db24 (not reachable; the counting is ours) |
| `193f7cb` | `VICTORY_XMA_REFILL` (**on**; `=0` the old behaviour): an ended voice resumes when the title makes an input valid again while it is enabled; up to 8 decode steps a block, and only whole blocks but an ended voice's tail are written | cool_fox fabb872a (codec-d), upstream 3bcc96f9bb |

Tests: the convolution against a direct convolution (an impulse, six blocks of noise, a delay across a block
boundary), a block convolved in place, the ramp, concurrent submits' tickets and their wrap, the gain and priority
parsing, the ring's ready blocks, and the refill rule (a voice run to its end, refilled, decoding again).

## Glossy surfaces indoors: holds after the reflections' resolves and history (2026-11-30)

With ray tracing off, the estimate put in after `CS_RayMiss` (`VICTORY_AMBIENT_SPECULAR`) runs, yet indoors a phone's
screen, a varnished table, wooden floors and eyes stayed blown-out white with a sparkly grain; out of doors was right.
The extra light enters after the miss stage, in the temporal resolves and the history they keep. Three switches, each
**off by default**, to be judged by eye indoors; each can be turned on and off while the title runs by `VICTORY_AB`
(diagnostics builds), at the value set or the default named. Branch `port-reflect-hold`; files
`crates/victory-gpu/src/ambient.rs`, `ambient/hold.rs`, `draw.rs`, `draw/hold_views.rs`. Not built or run here (a
measurement was running on the PC): build, test and judge before taking.

| Commit | Change | Source / evidence there |
|---|---|---|
| `03caf40` | `VICTORY_AMBIENT_REFLECT=<n>` (`VICTORY_AB`: n or 1), with `VICTORY_AMBIENT_REFLECT_IN=<names>` (default `CS_TemporalResolve2_Opaque,CS_TemporalResolve1_Alpha`): after those resolves an 8x8 pass caps each texel of their R9G9B9E5 image (table places (1,128), (1,136)) at n times the light around it (the four points about it, with a fifth of the room's slow mean), hue kept. Direct and indirect dispatches; not after one of no groups or a counted indirect one | trustno1-coder/VIctory-NVIDIA PR #818 (Ahyildiz), TaynanGT (CowboyBingus), KyleS98/VIctory-Neo 3aca295c24, kylepelham/El1xr PR #111. Floor median luma 212 -> 96 (RTX 4070 Ti SUPER); floor 180 -> 48, table 248 -> 32, frame time unchanged (RTX 5070 Ti) |
| `ba7293e` | `VICTORY_REFLECT_MOST=<f>` (`VICTORY_AB`: f or 0.5): after `CS_UpdateHistory` (dispatched indirectly; the history, R9G9B9E5 at (1,40)) colours more than twice their grey pulled to it and each texel capped at f times the room's mean | NotRexed, 0.5 from maren-halv/VIctory-DXR 6c30d58. Floors' oily sheen and glowing eyes gone, outdoors the same |
| `8a87853` | `VICTORY_AMBIENT_TYPICAL_BOUND=1`: the raise bounds the title's diffuse light at `VICTORY_AMBIENT_MOST` times the estimate or times the title's own median light this frame, whichever is more, so a frame whose estimate dips (dark asphalt below) does not darken the world (a one-frame flicker) | ReTerryDavis/ReVIctory 8236863be1 (zeex64): its bound alone |
| `10c2bec` | The two holds: an indirect execution of no records counts as a dispatch of no groups | |

## Performance sweep, part 2: the second list (2026-11-30)

The second scored list (Broadside-RT, RAZDA4A XEN, TaynanGT, ViceTux, upstream picture fixes;
[docs/PERF-SWEEP-PLAN.md](docs/PERF-SWEEP-PLAN.md) section 6). It was ported by four workers in parallel worktrees and
merged as groups A to D (`fa07285`, `806e505`, `0a69d91`, `62d3745`). The PC and method are as in the first list.

Part 2 as a whole against the end of the first list (`scripts/ab.ps1`, `7ce7137` against `003098b`, three 300 s
pairs): median fps -1.4 (-4.7 to 1.9: no clear difference), lowest 5 % +0.7 fps (0.4 to 1.0), p95 frame -3.8 ms;
no warning in one build only, and the frames at matching times show the same picture.

**On by default**

| Commit | Change | Measured here / why |
|---|---|---|
| `003098b` | `VICTORY_DIRECT_MEMO` (#22): direct table entries left as the list had them while nothing they depend on changed (RAZDA4A-XEN PR #10, 6d62e1f5) | -1.11, -1.76, -2.45 ms of frame (all phases), CPU -22 and -27 ms a frame |
| `b2f3634` | Reflections, P1 + P2: rays that find nothing take the light estimate along the reflected direction, not the sky. Fixes glass, the phone, eyes and floors mirroring the sky indoors (upstream 2db59d48, 9f6fb779, 88e34a4c, a45bea7d). `VICTORY_AMBIENT_SPECULAR` (set by the launcher), `_ALPHA` on, `_BOUND` (P17) off | Picture fix |
| `3b765ab`, `f164b44` | Dark rooms, P9: a floor under the light estimate (`VICTORY_AMBIENT_FLOOR`, 0.1, ViceTux 4e724959's launcher value) and a mean that settles by the clock (`VICTORY_AMBIENT_SETTLE=4000,0`, TaynanGT) | Picture fix; 0.1, not the research's 0.35, until judged by eye |
| `841d395` | P5 `VICTORY_AHEAD_REQUEUE`: failed or empty uploads ahead are made due again, not left grey (RAZDA4A 75333d7b's queue part) | Fault path only |
| `72c44eb` | P6: the console's formats 189 and 190 laid out (191 not: its size cannot be justified) | |
| `25d554b` | P14 `VICTORY_TILED_CLAMP_KEPT`: `ResourceMinLODClamp` kept when a tiled view's first level moves (RAZDA4A 25476f32) | Exact by the D3D12 spec |
| `d7ab815` | P15 `VICTORY_SRGB_CAST`: an sRGB or linear view keeps its format where the card casts fully typed (TaynanGT, Marvisak #331) | |
| `88b6be3` | #17 `VICTORY_PLACED_CANONICAL`: view words 12-15 left out of placed views' shapes (RAZDA4A 5e19c4a3) | Exact (the host reads none of them) |
| `332b07c`, `a6d250e` | P16: `v_fmac_f32`'s accumulator modifiers; wave64 `ds_bpermute_b32` within each half (TaynanGT) | Correctness |
| `234d31f` | P10 `VICTORY_WATER_TILE_SLOTS`: the water light's tile lists one slot a lane on 32-lane hosts (TaynanGT) | Dark blocks on water |
| `eac4fcd` | P3 `VICTORY_LDS_LOOP_ATOMICS`: looped LDS atomics get a fence, not a meeting (upstream 64d4931b, foxhound 9f8838b) | White boxes after cuts |
| `18c32fd` | R3 `VICTORY_PLACE_TAKEN`: a placed page keeps the stamp it was taken with (Broadside) | A real bug; the builder only |
| `b82d52b` | P7: freed physical page numbers given again past the title's 21 bits (RAZDA4A 06c48b53) | Long sessions |
| `460cfac` | #29 `VICTORY_DSTORAGE_STAGING_ALL`: the staging cap counts zlib output and bounce buffers (RAZDA4A PR #33) | Correctness |
| `80d3330` | #28: XMA's eight-byte peeks | Tested equal |

**In, off:**
- Under the umbrella `VICTORY_SWEEP_LOW`: `VICTORY_WRITTEN_UNGUARDED` (#32), `VICTORY_UNDER_PARTS` (#19) and
  `VICTORY_XMA_VOICE_BITS` (#28). With the first list's three, the umbrella measured about -1.4 +- 0.7 ms of frame;
  split, only `DIRECT_MEMO` held.
- `VICTORY_MEMORY_LAND_SENT` (R2).

**Settings:**
- `VICTORY_FILE_BUFFERED=1` (the first list's #941) is set by the launcher (`4942c44`): the world comes up at 43-45 s
  instead of 51-67 s, fps unchanged. `VICTORY_LAND_THREADS=6` and `VICTORY_UNDER_THREADS=8` with it added nothing.
- `VICTORY_CARD_STEPS=1` (#2) against the launcher's 2: +0.4 fps (-2.0 to 2.8), no difference; the launcher keeps 2.
- `VICTORY_PLACED_SNAPSHOT` (#3): -0.35/-1.70 and -0.39/-1.01 ms. Left off; check the picture first.
- `VICTORY_PLACED_ORDER`: -0.59, -1.06 ms. Left off.

**Not taken or do not apply:** see the plan. Upload heaps (#15, #25) are missing on Windows 10 19044; #1 has no pool
here; the memory-by-address items serve the builder only.

**Decisions for the user:** HDR output (P18), DLSS Ray Reconstruction (P11), a per-pixel miss stand-in (P8, new
work), and Broadside's native ray tracing against the nightmarecatt route already in (R1).

## Performance sweep, batches 2 to 5: the rest of the first list (2026-11-30)

The rest of the first scored list ([docs/PERF-SWEEP-PLAN.md](docs/PERF-SWEEP-PLAN.md) sections 4 and "Batch 5"). RTX
5070, Ryzen 7 7700, 31 GB, Windows 10 19044, Series S 1080p, warm cache, from a copy of the same save; in-run figures
are `VICTORY_AB=23`, 900 s, fitted against draws a frame (each run resolves about +-1.1 ms of frame).

**On by default**

| Commit | Change | Measured here |
|---|---|---|
| `2f25eda` (`f6631d6`) | `VICTORY_CARD_DIRTY_SHARED`: the ranges `card_dirty` takes shared by `Arc` with the sends' notes; the rehash skip; `flush_one`'s early return (the rest of upstream #1345, qlfu) | -1.08 +- 1.22 and -1.66 +- 1.19 ms of frame |
| `0a93cf8` | P7 `VICTORY_RECHECK_HOT` (cxchhh) and P10 `VICTORY_RECHECK_PARTLY` (nightmarecatt e3b717c7): picture fixes for textures picked by index | Cost within the noise (-0.45, +1.27; +0.20, +0.72 ms) |
| `b88bb91` | P12 `VICTORY_STALE_FOOTPRINT`: the stale-view rule bounded by a texture's footprint (nightmarecatt e308469a) | Exact for views that overlap; a picture fix |
| `7f22f44` | P1 `VICTORY_SMALL_WHEN_FULL`, `VICTORY_SHRINK_UNREAD`: small levels instead of the neutral texture on a full card (cxchhh) | Acts only past the card's line; this scene never gets there |
| `2532a52` | P6 `VICTORY_XG_TAIL_SURFACE`: a tail mip reports the surface's own mode (MystifiedSky 77e3e6b, via cxchhh) | A picture fix |
| `fe78228`, `10ae978` | An idle texture let go is passed by until used again (foxhound #12); the staging table not held while a staging is made (cxchhh) | Long sessions and camera turns; not visible in 900 s here |
| `dccd32f` | P3, P4: the title's probe light dropped when violet or off the estimate's hue (upstream 826ba150, cxchhh; `VICTORY_AMBIENT_HUE`) | Captures unchanged in this scene |

**In, off** (each `=1` turns it on)
- **Ray-tracing builder fixes R1-R4:** `47a28c3`, from nightmarecatt. They act only with `VICTORY_BVH_BUILDER=1`.
  - The builder runs here only with `VICTORY_FIRSTLANE_OWN=1` as well; otherwise 3 of its 53 programs do not translate.
  - With both on: 19.0 fps against about 21.4, no crash, captures right.
- **Batch 5, the lower-scored items, under the umbrella `VICTORY_SWEEP_LOW` (`fe7e389`):**
  - `VICTORY_OPEN_DONE` (#1908) and `VICTORY_KEEP_GUARD_LOCK` (#653), merged in `47539b5`.
  - `VICTORY_FORWARD_PLACED` (#1786), merged in `868097d`.
  - `VICTORY_CBV_ONCE` (#1848): +4.7 to +7.3 ms of frame, so it was taken out of the umbrella.

  The umbrella without `CBV_ONCE` measured +0.11 and -0.93 ms of frame in two runs: no gain.
- **Batch 2's ports:**
  - `VICTORY_SHADOW_FUSED_UPDATE`, `VICTORY_STALE_LINEAR` (#1637).
  - `VICTORY_SAFE_COPY_AVX2`, `VICTORY_RECYCLE_ONE_LOCK` (#1298). `RECYCLE_ONE_LOCK` costs +42 ms of CPU a frame.
  - `VICTORY_BATCH_SPARES` (#1441).
- **Others:**
  - `VICTORY_FILE_BUFFERED` (#941; load time).
  - `VICTORY_SHOW_MAPPED` (P9) and `VICTORY_BOUND_BUFFER_REFRESH` (P11), as their sources ship them.

**Not taken**
- CPU-WORK-2's switches for the title's threads, all 16, measured four a run. None helped. `GUARD_OPEN_KB` is +3.47
  ms; `MAP_SAME_SKIP` acts on nothing here.
- Fat LTO with one codegen unit: -0.1, +1.0 and -0.5 fps over three pairs.
- `RELEASE_BESIDE` and `FENCE_WAIT_EXACT`.

**Do not apply to this PC or scene:** see the plan (streaming, camera turns, VRAM pressure, GPU time, Reflex,
Streamline).

**Still open:**
- The watch tests fail about 2 in 30 parallel runs since the batch's new tests, in older tests (races).
- One crash in the first cold builder-on run was not reproduced.

## Performance sweep, first batch (2026-11-29)

The first batch of the plan in [docs/PERF-SWEEP-PLAN.md](docs/PERF-SWEEP-PLAN.md), which takes the scored list of
changes from upstream and five other forks in an order fitted to this PC. RTX 5070, Ryzen 7 7700, 31 GB, Windows 10
19044, Series S 1080p, warm cache, from a copy of the same save. Every in-run figure: `VICTORY_AB=23`, fitted against
draws a frame; all of them in [docs/cpu-switches.md](docs/cpu-switches.md) section 14.

| Commit | Change | Measured here |
|---|---|---|
| `d530c6e`, `876693e` | Branches `CPU-WORK-2` and `RAM-WORK` merged, all their new switches off | Against `main` before them: -0.3 fps (-1.7 to 1.1), 4 pairs of 300 s |
| `1574b73` | `VICTORY_POOL_FULLEST` off by default | `RAM-WORK` at its defaults held +287 MB (+111 to +462) at the start |
| `e28ff43` | `VICTORY_TABLE_COPY_ONE` on: a fresh table's descriptors in one call | -2.61 +- 0.53 and -1.79 +- 1.22 ms of frame |
| `5a79e11` | `v_mad_f32`/`v_mac_f32` round their product before the add (kais7654, fxceless #1920; via cxchhh) | Correctness; translator tests |
| `41776b7` | LDS accesses past a program's allocation read 0 and drop writes (cxchhh) | Correctness; its test |
| `e3112ab` | An empty or NaN ray-tracing box is a miss (fxceless/victory-fork #814; via edsuuu, cxchhh) | Correctness; BVH tests |
| `c730a21` | `VICTORY_CODE_TABLE_AFTER=1`: constant table after the instructions (upstream #1880, #550), off | -0.9 fps, the card's memory 0.4-0.8 GB higher: off |
| `f1f39cc` | `VICTORY_HEAP_LOOK_QUIET=1`: the heap buffer pass's own look leaves slots unwritten (upstream efc721780), off | -1.69 +- 0.94 and -0.42 +- 1.00 ms: leans faster, not clear |
| `9b1fdd1` | `VICTORY_LISTED_AGAIN`: a diagnostic set on the recording threads only when asked | It cost the merge 0.5 fps at its defaults |

- **Not taken:** `VICTORY_TEXTURE_HASH_EVERY=64` (+0.86 ms of frame, +38 ms of CPU a frame), `REFRESH_MEMO` (-2.62,
  -0.01, +1.00 ms in three runs), and the other `CPU-WORK-2` switches measured (section 14).
  - **`VICTORY_SPIN_LESS` slows the frame by 13.7 ms.** Find why before any work on it.
- **Deferred:** item #43 (pipelines left out; picture risk, card time only), #25 (helps while driving; the test save
  bakes 8 times a run), P1 (acts with the card full; this scene peaks at 8.6 of 11.2 GB).
- **Does not apply here:** P8 and #27/#65 (no Streamline or Reflex in this tree).
- **Where the frame is set now** (delays, 600 s):
  - In the title's list closes (`VICTORY_PAD_CLOSE_US`): -0.45 +- 1.35 ms of frame. Before the batch the same delay
    reached the frame 1:1.
  - On the submitting thread (`VICTORY_PAD_US`): +3.72 ms of preparing gave +0.99 +- 1.14 ms of frame, about 27 %
    (5 % before).

  With the recording threads shorter, no one chain sets the frame.
- **To check:** cxchhh keeps `VICTORY_WC_NO_BACK` off. With it on, far vehicles' and boats' paint, read
  through the title's tint records, came out flat lime green. It is on here (CPU-WORK), and this test scene shows no
  far traffic: look at a street or harbour with it on and off.
- **Licences:** all eight repositories read are GPL-3.0, this one included. XCL went from GPL-2.0-only to
  GPL-3.0-or-later on 2026-11-27 (06f90c1), so XCL code from then on may be taken, with credit.

## CPU-WORK-2, third round: recording threads, task queues, lookups, spinning (2026-11-29)

Five packages (`Merge cpu7/CA` to `Merge cpu7/CE`):
- **Recording threads:** dynamic descriptor slots in blocks a thread (`DYN_BLOCKS`), repeated refreshes skipped by a
  memo exact to the list's generation (`REFRESH_MEMO`), a fresh table written in one call (`TABLE_COPY_ONE`), and
  views kept across recordings while their stamps hold (`VIEW_STAMPS`).
- **Lookups and the write watch:** lookups remembered by the range they serve (`SHADOW_MEMO`, `SHADOW_RING`); our own
  copy steps no longer end the submission's asking (`WATCH_RUN_TOLD`). Audit: `docs/lookup-watch-audit.md`.
- **Task queues:** async calls sharded (`XASYNC_SHARDS`), one timer thread for delayed callbacks (`XTASK_TIMER`),
  monitors shared (`XTASK_MONITORS_ARC`), the process queue without its lock (`XTASK_LEAN`).
- **Our threads' spinning:** learnt spins then parks, fewer card-awake sends (`SPIN_LESS`, `SPIN_US`), and GameInput's
  poll interval (`INPUT_POLL_MS`). Audit: `docs/spin-audit.md`.
- **Fixes:** the `ASK_WANTED` thread stops waking every 2 ms once `VICTORY_AB` switches it off. An older race found
  by review: a waiting `XAsyncGetStatus` could answer `E_PENDING` for a call that failed (`VICTORY_XASYNC_WAIT_GONE`,
  off until measured; worth making the default once it is).

Every switch is off and can be flipped by `VICTORY_AB`; each has a frame line. **None was run in the title.**
Warnings and clippy keep `main`'s counts. Switches are in `docs/cpu-switches.md` section 13.

## CPU-WORK-2, second round: the calls the title's threads make (2026-11-29)

Five packages (`Merge cpu6/BA` to `Merge cpu6/BE`) that cut what the title's own threads pay inside our calls:
- **File reads and DirectStorage:** reads into unguarded memory take a lock-free slot instead of the guards' lock
  (`IO_UNLOCKED`); enqueues stay in the queue until the scheduler's lock is needed (`DSTORAGE_BATCH`).
- **Physical page mapping:** pages a view already shows are not unmapped and mapped again (`MAP_SAME_SKIP`);
  placeholders are booked so no split fails (`MAP_KEEP_SPLITS`); fewer `VirtualQuery` calls (`MAP_LOOKUPS`); notices
  and locks per stretch, not per page (`MAP_BATCH`).
- **Recording threads:** unchanged root arguments are not set again (`BIND_DIRTY`), bind vectors are reused
  (`BIND_SCRATCH`), a thread keeps the views of its last four recordings (`LISTED_KEEP`), and a list's tables keep
  what its last recordings needed (`DEFERRED_ROOM=adapt`). An audit is in `docs/bind-audit.md`.
- **Write faults:** a fault opens its read-only neighbours too (`GUARD_OPEN_KB`, `GUARD_ADAPT`); a re-guard over
  several views makes one change a view (`GUARD_BATCH`). One fault's full cost is audited in `watch::fault_line`.
- **The sweep:** its 1.5 s settle moved off the title's submitting thread (`SWEEP_BESIDE`).

Every switch is off and can be flipped by `VICTORY_AB`; each has a frame line. **None was run in the title.** The
Windows-target type-check and clippy keep `main`'s warning counts; the policy and Linux tests pass. Switches are
listed in `docs/cpu-switches.md` section 12, and the order to test them in `docs/CPU-WORK-2.md`.

## CPU-WORK-2: the title's threads, heap churn, near-misses (2026-11-29)

Six packages for the six directions of the results page (`docs/CPU-WORK-2.md`), plus `main` at 5ce2ca0 merged in.
- **Asynchronous submission:** audited and finished (`ASK_SHARED`'s floors, `ASK_WANTED`, `WARM`), with two shorter
  title waits (`RELEASE_BESIDE`, `FENCE_WAIT_EXACT`).
- **Heap churn:** host lists' tables keep their room (`DEFERRED_ROOM`), submission buffers are reused (`SUBMIT_ROOM`),
  and `tools/heap-churn/` replays the allocations offline.
- **`REFRESH_STAMPS`:** its two disagreements found and fixed.
- **The flaky watch test:** its race closed.
- **`WC_NO_BACK`:** its readers listed, counted (`WC_READS`) and brought back for our readers (`WC_BACK_ON_READ`).
- **HLE calls:** an audit, two fast paths, and delay switches for the title's threads (`PAD_TITLE_SUBMIT_US`,
  `PAD_HLE`).
- **Read-once switches:** a checklist for each.

Every new switch is off. **None was run in the title.** The Windows-target type-check and clippy match `main`'s
warning counts, and the policy and Linux tests pass. Switches are listed in `docs/cpu-switches.md` section 11.

## RAM-WORK: what carries over from XCL (2026-11-29, branch `RAM-WORK`)

XCL ([xcl-dev/xcl](https://github.com/xcl-dev/xcl), a different emulator) was read at `d8bd9a3` for its memory work since
2026-11-01. Its announcement's "1,024 pending pipelines shared 80 KiB of shader payload instead of 80 MiB" is not in its
public code; this tree already keeps one container per content hash for every pending pipeline. Its largest video-memory
gains (sparse windows of the page pool in the card's memory) belong to a design this tree does not have. What applies,
and keeps to the lesson of the measured merge above (no churn of blocks past the low-fragmentation heap's sizes):

| Commit | What it does | From XCL | Switch (default) |
|---|---|---|---|
| `98df5dd` | A shader read from the cache keeps the file's own buffer as its code (moved to the front) instead of copying the code out of it | 3ceadfb6 (about half the heap's peak while warm caches load there) | |
| `8699e1f` | A cache lookup hashes the build and the container as two parts (the same key) and puts them together only to translate: no copy of the container per hit | in the spirit of 3ceadfb6 | |
| `f2ede51` | A piece of the texture or staging pools goes to the fullest block with room, empty blocks last, so draining blocks empty out and go back | 8cf249e5 (peak commit -224 MB, pools -64 MB, 17% fewer tile mappings there) | `VICTORY_POOL_FULLEST` (on) |

**Not measured here** (no Windows PC): checked with `cargo check` for `x86_64-pc-windows-msvc`, with and without
diagnostics, `victory-pipeline`'s tests (a new one for the parted key) and the pool's tests run on their own.

### Title memory on the card with no copy in the PC's memory (`VICTORY_CARD_THIN`, off)

XCL mirrors the title's page pool on the card and keeps no host copy of it (sparse windows: per-64-byte hashes decide
what goes up). This tree's copies in the card's memory (title buffers past `card_limits`, and windows with
`VICTORY_CARD_WINDOWS_MB`) each keep a full CPU side in the PC's memory. While no shader is declared to write a copy,
nothing compares with that side (`VICTORY_SEND_CHANGED` is off), and it only stands between title memory and the
sends. With `VICTORY_CARD_THIN=1` (`buffers` or `windows` for one kind):

- such a copy has no CPU side: its refresh copies the pages the title wrote straight into the sends' arena, on the same
  helper threads, and the send takes them from there (one copy of each sent byte fewer, and no copy-engine copy);
- what the arena holds no note for is read out of title memory by the submitting thread, by the fault-safe copy;
- when shaders are first declared to write the copy (a dispatch's view, a range they pick, a copy in a list, the
  structure builder's stores), it gets its side then, filled from title memory, and all of it goes up with the next
  sends. Every such declaration comes before that submission's sends are taken, so both sides are the same when its
  shaders start, as the compare and merge assume. Without memory for the side, its shader writes stay on the card (as
  for write-combined memory) and the log says so.

The memory line now has a "CPU sides" line: bytes of title-buffer copies and windows nobody declared a write for (what
the switch leaves out), of those shaders write, and of those left out. With the switch, `VICTORY_CARD_WINDOWS_MB`
moves windows, most of the memory the card shares, off the PC's memory entirely. That is the step from "a copy on the
card" to XCL's "the card holds title memory".

| Commit | What it does | Switch (default) |
|---|---|---|
| `8a0f234` | `VICTORY_WINDOWS_BAR_MB=auto`: windows in card memory the CPU maps sized as on a small-RAM PC (3,072 MiB, a quarter of the budget at most), on any PC | (number or unset, as before) |
| `a152ec2`, `86f2fac` | Thin copies in the card's memory, the "CPU sides" memory line | `VICTORY_CARD_THIN` (off) |

**To measure** (31 GB PC, baseline profile, `scripts/ab.ps1`, warm cache; the new lines are in every build):

1. `-More @{VICTORY_WINDOWS_BAR_MB='auto'}` against none: private memory, shared GPU memory, frame times, captures.
2. `VICTORY_CARD_THIN=buffers` against off: the "CPU sides" line gives the RAM it takes off; check the frame times,
   that "read out of title memory by the sends" stays near 0, and captures (skinned bodies, the world heap).
3. `VICTORY_CARD_THIN=1` with `VICTORY_CARD_WINDOWS_MB=1024`, against `VICTORY_CARD_WINDOWS_MB=1024` alone and against
   neither: the windows' bytes leave the PC's memory with the switch, and the card's budget takes them.

**Not done: XCL's sparse windows themselves.** They replace windows with one mirror of the page pool in reserved
(tiled) buffers on the card, made resident as touched (XCL `XCL_SPARSE_LAZY`: 7,503 -> 3,022 MB of card memory on a
3060 Ti). That is about 15,000 lines there (`sparse.rs`, `uma.rs`) and touches how every view of title memory is bound,
which no check here can stand in for. Tile mappings are also a known risk in this tree: into an opened heap they remove
the device (`inplace.rs`). Thin windows above give the RAM half of it within this design. The other half, one copy of
memory several windows overlap, is worth doing only if run 3 shows windows on the card pay.

**Not measured here** (no Windows PC): `cargo check` and `cargo clippy` for `x86_64-pc-windows-msvc`, with and without
diagnostics (no new warnings), and the arena's cover test run on its own.

### Looked at in XCL, not taken

- Already here in another form: allocator spares and idle resets (`VICTORY_ALLOCATOR_TRIM_S`), DirectStorage and Opus
  scratch reuse, commit-aware pipeline workers (`VICTORY_PIPELINE_COMMIT_GATE`), the memory line by owner, small (4 KiB)
  texture placements, and the video-memory budget in the memory line.
- Not applicable: per-namespace allocator pools (bf42a6ee), the RAM cap of driver blobs (our library is a mapped file),
  sparse-window and tile-pool work (our page pool stays in the PC's memory; `tiles.rs` levels on demand is off).
- Not taken: evicting compute pipelines under pressure (a hitch to rebuild; no measurement there), a bounded cache of
  translations (dropping and re-reading code is the churn the merge measured), dropping top mips (picture).
- To try on a test PC, no code: the Segment Heap for `victory.exe` (Image File Execution Options,
  `FrontEndHeapDebugOptions` = 0x08, as administrator), against the process heap's fragmentation that the merge's A/B
  found slowing allocations.

## CPU-WORK, measured and merged (2026-11-29)

Branch `CPU-WORK` (rounds one to four below, made without a Windows PC) ran in the title here for the first
time and is merged, with eight of its switches on by default. RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044,
Series S 1080p, warm cache, from a copy of the same save.

| Comparison | fps | Other |
|---|---|---|
| `CPU-WORK` at its defaults against its base `4d19562` (3 pairs, 300 s) | +0.3 (-1.3 to 1.9) | no new warnings |
| `main` after the merge (`4980381`) against `main` before it (`c1922cf`), 3 pairs of 300 s | **+1.6 (0.3 to 2.9)**: 20.8 -> 22.2 | p95 frame -3.4 ms, preparing -4.9 ms, CPU -43 ms a frame; no warning only one side logs; frames at the same times match |

The defaults, one commit each (each `=0` turns it off): `VICTORY_WC_NO_BACK` (`f4db3b8`, -2.2 ms of frame on its
own), `VICTORY_SEND_DMA` (`55d96e6`), `VICTORY_PLAN_ONCE` (`7ade028`), `VICTORY_QUEUE_DUE_KNOWN` (`02d36da`),
`VICTORY_TEXTURE_IN_PLACE_READ` (`86b00c9`), `VICTORY_RESET_ASIDE` (`79845e8`), `VICTORY_REFRESH_SCRATCH`
(`960b364`) and `VICTORY_HELPER_CPUS=auto` (`4980381`). Every A/B-able switch was measured by `VICTORY_AB` in groups
of three; the results, the rejected switches and the checks are in [docs/cpu-switches.md](docs/cpu-switches.md)
("Measured on the PC").

- **The submitting thread is no longer the whole limit.** A delay of 3.41 ms added there lengthened the frame by
  0.99 ms (`VICTORY_PAD_US`): about 30% of time taken off that thread shows in the frame now. Several switches
  that shorten it (`VICTORY_SEND_THREAD`, `VICTORY_CARD_RECORD_SEND`, `VICTORY_HELPER_PRIORITY`) do not move the frame.
- **Fixed in testing:** the mesh launch stage declared the wrong shader flags and the validator refused it
  (`ddf55f3`); the masked pass was compiled on the submitting thread with `VICTORY_UNDER_MASKS` off (`d418fae`).
- **Rejected:** `VICTORY_REFRESH_STAMPS`, whose `=check` mode found stamped looks that disagree with the journal.
- **Merged with the RAM branch:** texture staging that is let go and taken again now serves CPU-WORK's card
  detiling, write-back staging, banded and partial detiling (partial only while the memory is held); `main`'s
  allocator trim and budget packing stay, and CPU-WORK's duplicates are removed (its trim now renews preludes only,
  off by default).
- **Not checked:** the opening cutscene with `VICTORY_WC_NO_BACK` (upstream saw near-black frames; the test save
  starts in the world). **Open:** `what_the_kernel_writes_through_is_not_guarded_for_another_view` fails in 1-3% of
  parallel test runs since the branch's watch tests (never on one thread).

## The RAM and VRAM branch, measured and merged (2026-11-28)

The three RAM passes below were made without a Windows PC. Measured here
before the merge (RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044, Series S
1080p, warm cache, `scripts/ab.ps1`, 3 pairs of 300 s runs against `main`,
`VICTORY_PIPELINE_BOOK=0` on both sides):

| Build | fps against main (95% interval) | Private memory | Card memory |
|---|---|---|---|
| The branch as it came | -1.1 (-1.8 to -0.4) | no measurable change | no measurable change |
| The branch, `VICTORY_SHADER_PACK=0` | -0.7 (-1.2 to -0.2), about 0.2 of it main's CPU commits | -373 MB | -327 MB |
| Merged, packing and allocator trim off | +0.1 (-0.3 to 0.5) | about -140 MB (runs vary by 300 MB) | about -80 MB |
| `main` as merged (`30e7d5d`: packing removed, trim on), against `4d19562` | -0.5 (-1.5 to 0.6); preparing +0.7 ms (0.2 to 1.3) | +80 MB (-7 to 167): no saving measured | no change measured |

Two changes made every allocation of the process slower after them, mostly
on the submitting thread: they free and remake many blocks past the
low-fragmentation heap's sizes, and the holes stay on the process heap's free
list. Shader packing (`57020f8`, `70fead9`, `5f815e4`) is removed in
`30e7d5d`: it gave back about 80 MB and cost about 1.1 fps. Allocator trim
(`e0b654f`, `2692ac1`, `0abdae3`) stays on: about 250 MB of the PC's memory
for about 0.5 fps here; `VICTORY_ALLOCATOR_TRIM_S=0` turns it off.

What the rest gave here: texture staging 107-180 MB less (staging release),
card memory less by the idle texture blocks and lists' indirect buffers in
some runs. The total of private memory varies by about 300 MB from launch to
launch, more than these savings, and in the last A/B it showed none; the
allocator trim's 250 MB showed in one A/B and not in the other. Not
tried here: the defaults for PCs under 24 GB, the small shared memory
defaults and the commit-limit changes, which act only on smaller or fuller
PCs. No errors, device losses or warnings that only one build logs.

## The submitting thread, rounds three and four (2026-11-28, branch `CPU-WORK`)

**Round three:** six packages (M to R) from trustno1-coder/VIctory-NVIDIA's commits since the split:
- card room from the budget, the heap-record round at submit, wider helper priority;
- exact texture refreshes, texture queue batching;
- the placed-constant snapshot;
- early depth, lean wave meetings;
- soft views (`copies`);
- the memory stack.

**Round four:** eight packages (S to Z) from stellarr-studio/kelvaroq's public patches:
- constants shown on host copies, write-watch askings by reservation, trimmed submit clocks, a draws-off mode;
- asynchronous present;
- batched residency, short and scoped remap locks, staging classes;
- mesh launch by an amplification stage, scoped compare barriers, joined fetch copies;
- read-only copies in CPU-visible VRAM, a second fetch queue;
- PC-size settings, the high-performance adapter, paired wave64;
- the title's page pool in committed slabs opened for the card (UMA).

Every new switch is off by default. They are listed with their sources and in-game checks in
[docs/cpu-switches.md](docs/cpu-switches.md) (sections 9 and 10). How each was measured here, and which became
defaults: "CPU-WORK, measured and merged" above.

Two changes act without a switch being set:
- `VICTORY_PLACED_WAITS` is on: with card steps, a copy at its place that waits for flights refuses the plan. `=0`
  restores the old behaviour.
- The CLZERO emulation no longer crashes on a guarded line (`console_insn.rs`; Kelvaroq issue #14).

**None was run in the title.** Each was type-checked for `x86_64-pc-windows-msvc`, with and without diagnostics and
with the tests, and checked with clippy; no new warnings. The `xtask`, `victory-formats` and `victory-shader` tests
pass.

## The submitting thread, second round: every finding behind a switch (2026-11-28, branch `CPU-WORK`)

The rest of the research's findings, made in 13 packages and merged one by one. Each package is a merge commit,
`Merge cpu/<letter>: ...`, with one commit per change under it. The switches, defaults, sources and in-game
checks are in [docs/cpu-switches.md](docs/cpu-switches.md). **None was run in the title.** Each was type-checked
for `x86_64-pc-windows-msvc`, with and without diagnostics and with the tests, and checked with clippy: no new
warnings. `cargo xtask policy` passes, and so do the `victory-formats` and `victory-shader` tests (Linux). The
pure logic of each package was tested on Linux in scratch copies. Every new switch is off by default.

| Package | What | Main switches |
|---|---|---|
| A | Shader results in write-combined title memory left on the card; changed bytes found 64 at a time | `VICTORY_WC_NO_BACK`, `VICTORY_CHANGED_RUNS` |
| B | Neo's lazy compare of big card copies (upstream PR 501); the card passes as one ExecuteIndirect | `VICTORY_LAZY_COMPARE_MB`, `VICTORY_CARD_INDIRECT` |
| C | The card copies' lists recorded on the send thread (El1xr fe16a092) | `VICTORY_CARD_RECORD_SEND` |
| D | Hot pages out of kernel askings; upstream GUARD_HOT; early asking retargeted; VIctory-lap ASK_SHARED (partial) | `VICTORY_WATCH_HOT`, `VICTORY_GUARD_HOT`, `VICTORY_ASK_EARLY_ONCE`, `VICTORY_ASK_SHARED` |
| E | Write stamps, batched checks (upstream PR 1373, 1278), title copies flush what they overlap, Kemerd's look-ups | `VICTORY_REFRESH_STAMPS`, `VICTORY_NOTHING_NEW_BATCH`, `VICTORY_TITLE_RANGE`, `VICTORY_SEND_COPIED_FIND`, `VICTORY_DECLARE_ACROSS_LISTS`, `VICTORY_BATCH_DECLARED` |
| F | Faster digest, cooling, hash skips, pieces, partial detiling, hash behind, write-back staging, in-place reads | `VICTORY_TEXTURE_*` |
| G | One-pass send planning, streaming stores, the copy engine for sends, masks under shader writes, sends written by the refreshes | `VICTORY_SEND_ONE_PASS`, `VICTORY_STREAM_COPY`, `VICTORY_SEND_DMA`, `VICTORY_UNDER_MASKS`, `VICTORY_SEND_FUSED` |
| H1 | El1xr's RESET_ASIDE, FLUSH_BESIDE, COPIED_SHARED, RESULT_RING, HEAP_WARM | same names |
| H2 | Helper count and placement, helpers kept awake, chained wakes, HEAP_SYNC_FIRST, TEXSPK_PASS_MS, queue marks, plan once | `VICTORY_WIDE_THREADS`, `VICTORY_HELPER_CPUS`, `VICTORY_PASSES_HOT`, `VICTORY_WIDE_CHAIN`, ... |
| I | Waterfall loops proven by shape (Neo 37b0ace); disjoint LDS barriers left out (VIctory-Hydra) | `VICTORY_WATERFALL_SHAPE`, `VICTORY_DISJOINT_BARRIERS` |
| J | One helper join per submission; the next asking harvested early | `VICTORY_ONE_JOIN`, `VICTORY_ASK_AHEAD_NEXT` |
| K | Texture detiling in a compute shader | `VICTORY_CARD_DETILE` |
| L | Carded copies opened in place and refreshed on the card (partial) | `VICTORY_CARD_MERGE` |

Not done:
- Kemerd's `REFRESH_SET`: a new kind of step that every walk would have to know.
- Biskwit's single step walk.
- Xenia-style sparse mirror of title memory: a rewrite, not a switch.

Partial items are listed in the switch page.

## The submitting thread: research and switches (2026-11-28, branch `CPU-WORK`)

A research pass on what keeps the submitting thread busy (19 reports on this tree, the VIctory forks and
other emulators; findings and sources in [docs/cpu-research.md](docs/cpu-research.md)). **None of these was
run in the title:** this pass was made on a PC without Windows or a card. Each was checked with `cargo check`
and `cargo clippy` for `x86_64-pc-windows-msvc`, with and without diagnostics; the helper pool also ran its
new test 200 times on Linux in a copy of it. New behaviour is behind switches `VICTORY_AB` can flip.

| Commit | What it does | Switch (default) |
|---|---|---|
| `a2c6922` | A caller of the helper pool (`shadow::wide`) runs only its own call's jobs, not the relay's or an outer call's (Victory-Blueyes caada68); the join waits on a counter of its own; textures due in a refresh go largest first. Off-by-default: a probe before waking helpers (Kemerd), the caller from the back (VIctory-lap 6a3fef39), a caller-only spin (El1xr 65acbc8a), helper priority seen per job and switchable in-run (upstream 80c70b7), and a deliberate delay to measure the critical path. A frame line gives the time waited for helpers | `VICTORY_WIDE_OWN` (on), `VICTORY_WIDE_PROBE_US`, `VICTORY_WIDE_TWO_ENDS`, `VICTORY_WIDE_WAIT_SPIN`, `VICTORY_HELPER_PRIORITY` (now 0-3), `VICTORY_PAD_US` (off) |
| `38f3794` | `VICTORY_ASK_EARLY` can be switched by `VICTORY_AB` (it could not, and the launchers clear it unless given with `-More`: the 0 pieces of the last run); its count is settable and the frame line says why pieces were left | `VICTORY_ASK_EARLY`, `VICTORY_ASK_EARLY_MIN` (16) |
| `b9e066c` | The turn-hash interval of guarded textures is settable (VIctory-lap went to 64) | `VICTORY_TEXTURE_HASH_EVERY` (8) |
| `baaf811` | Resetting write-watch askings one at a time, for a race reported on upstream pull request 38 (not seen here) | `VICTORY_ASK_SERIAL` (off) |
| `39c1e63` | A late submission's lists and signals are sent by `victory-send`; every other use of the drawing queue (the present, `card_before`'s sync list, the waited copy-back and submission, the relay's drawing-queue fetch, tile mappings, the up-copy check, `ResizeBuffers`) waits for it first (El1xr a8c53e9740, tapin d86d0ebb) | `VICTORY_SEND_THREAD` (off) |

The research's largest items not done yet are, by estimate:
- write-combined copy-back skipped above 1 MiB (El1xr `SKIP_WC_BACK`, prep -7 ms there);
- Neo's lazy compare of big card copies (upstream PR 501, submitting thread 49.5 -> 45.8 ms);
- card lists recorded on the send thread (El1xr `CARD_RECORD_SEND`);
- a lock-free "nothing new" check;
- hot pages left out of the write-watch asking.

The order to measure them in is in the research page.

## A CPU pass: write faults without the guards' lock (2026-11-28)

The second round of the CPU list (`target/reports/cpu-list-2026-11-28.md`,
with the addendum on other forks). Measured on an RTX 5070, Ryzen 7 7700,
Windows 10 19044, Series S 1080p, warm cache, from a copy of the same save.
Switches were compared by turns within one run (`VICTORY_AB=23,...`, 16
measured phases of 23 s), against the scene's load. None changes the picture.

| Commit | What it does | Measured | Switch (default) |
|---|---|---|---|
| `97a97be` | A write fault that waits for a block another thread is opening asks whether its one page is writable (`QueryWorkingSetEx`), not the whole region around it (`VirtualQuery` walks hundreds of MB of alike pages). From KyleS98/VIctory-Neo 0fb1e38e (Kyle Soderlund) | all-thread CPU -5.8 +- 3.6 ms a frame, frame -0.57 +- 0.27 ms | `VICTORY_PAGE_ASK` (on; 0: the region) |
| `d4de863` | A write fault opens its block without the guards' lock: it changes the protection and the bits itself, and the next holder of the lock brings the guards' notes up to date. Ported from trustno1-coder/VIctory-NVIDIA 3f55056 (readmet3xt-lab) with the issue-817 `took` fix (Machad3x 3175c5dc, PR 834 by GRG-DA) and PR 516's default (henriazz10); a failed or foreign protection change counts as not taken (review of the port) | with the one above: waits for the guards' lock 470 (13.1 ms) a frame → 182 (5.7 ms), time in faults 7.7 → 4.5 ms, frame 50.0 → 49.6 ms. Alone it gains nothing: its wait asks about the region | `VICTORY_FAULT_UNLOCKED` (on; 0: under the lock) |
| `1a73ebc` | `harness` feature: a release build gets the scripted keys, the world mark and `VICTORY_SKIP_PIPELINES`, so `scripts/autotest.ps1 -Build release` can measure it | release 19.6/19.7/21.1 fps against diagnostics 19.0/19.6/19.3, alternated: about 3-4% | `-Build` (diag) |
| `a85b802` | Card keep-awake can be switched by `VICTORY_AB` | no effect here: frame -0.9 +- 1.4 ms | `VICTORY_CARD_AWAKE` (off) |

Tests: the watch tests 60 times in a row with the defaults and 10 with both
switches off; the whole victory-gpu suite with and without diagnostics, but
for `depth_bounds_pipeline_loads_and_filters_draws`, which fails here without
these changes too. Every test now runs the unlocked way, as a run does.

### Measured, not changed

- The diagnostics build against release: a profile put the diagnostics-only
  code at 1.3% of samples (a lower bound), and other forks quoted 15-26%. Here
  it is about 3-4%, so measurements stay on the diagnostics build.
- `VICTORY_STORE_BESIDE`, `VICTORY_COPY_BESIDE` (both off): frame -0.11 and
  +0.12 +- 0.27 ms. The stores cut texture refreshes by 1.7 ms of thread time,
  but they decode and emulate the title's own store instructions: not worth the
  risk without a frame-rate gain. Left off.
- x86-64-v3 with one codegen unit: +0.2 fps, inside the noise (-3.8 to 4.2%).
  Not kept.

### Not done yet

- The send thread with present waiting for it (crbns/victory-tapin d86d0ebb)
  is a fix to El1xr's send thread, which this tree does not have: it needs
  that thread ported first.
- `VICTORY_HEAP_WORKER` is another fork's; there is nothing of it here.
- Gating the card's clock signal in release builds (victory-bygone) saves a
  signal, a lock and a wake per submission; small, and the frame line uses it.

## A third pass: RAM and the card's memory, with the addendum (2026-11-28)

Further work on the same branch, partly after the addendum "RAM and
video-memory findings from port-tracker-listed repositories". As before, **none
was measured in game** (no Windows PC or card here): each was checked with
`cargo check` for `x86_64-pc-windows-msvc`, with and without diagnostics, and
the texture pool's rule by its tests, run on their own. Each has a switch back.

| Commit | What it does | Memory | Switch (default) |
|---|---|---|---|
| `e3d61c3` | A texture's staging memory (the PC's, the texture's size) goes once the host copy holds it and the texture has not changed for 10 s; a change takes memory again from the pool | the staging of every unchanged texture in view (run 24: 2.1 GB of staging before the idle rule) | `VICTORY_STAGING_QUIET_S` (10; 0: kept while sampled) |
| `649ed5a` | Empty 64 MB blocks of texture memory past those made ahead go after a minute empty (up to 64 were kept with `keep_freed`) | up to about 3.3 GB of the card's | `VICTORY_TEXTURE_BLOCK_IDLE_S` (60; 0: kept) |
| `fe50f4a` | On PCs with under 24 GB, windows on a 64 KiB grid with tails (VIctory-Lite: shared 4.79 to 4.08 GB at the same fps) | shared memory on 16 GB PCs | `VICTORY_SMALL_RAM_WINDOWS` (by the PC) |
| `d431c8a`, `cb16be6` | At the 30 s allocator trims, a list's indirect-argument buffer and batch buffers past what recent recordings needed go | the card's memory of lists that once ran large batches | with `VICTORY_ALLOCATOR_TRIM_S` |
| `65a1d02` | The memory line counts host copies of placed textures sharing their memory with another of another description | (diagnostics) | |
| `eb6b750` | The title can be told its own memory as what it uses (victory-tapin: an 8 GB card over budget 0 of 292 s, against 155 of 272) | | `VICTORY_XMEM_USED=title` (off) |
| `314198c` | Idle lists of the card copies' sync and check pools past eight go after 30 s | the PC's memory of their allocators | |
| `2692ac1` | An idle host list in the pool gets a fresh allocator once its allocator is 30 s old (a few a recycle) | the PC's memory of idle lists' allocators | with `VICTORY_ALLOCATOR_TRIM_S` |
| `57020f8` | Shader containers that waited a minute untranslated (about four in five) are packed (zlib) on a background thread; a translation unpacks first | the untranslated containers less their packed size | removed in `30e7d5d` (it slowed the process heap) |
| `70fead9` | A translation's code is packed while no pipeline has asked for it in a minute; a pipeline made later unpacks it (the same bytes) | the idle translations less their packed size | removed in `30e7d5d` |
| `d467059` | A host pipeline's state summary is made in diagnostics builds only | some 250 bytes a pipeline | |
| `6126e09` | Over the card's line, render-target copies that are dead (placed, title memory unmapped, unused 30 s, held by nothing) go before live textures are evicted | the card's memory of dead targets (run 197: targets 2,319 to 3,075 MB, never shrinking) | `VICTORY_DEAD_TARGETS` (on) |

A second read-only review, of the packing and idle-list commits, found no
change to the bytes or library names pipelines are made from. Fixed from it
(`5f815e4`, `0abdae3`): the packing thread runs at the lowest priority rather
than in background mode (it takes locks the title's threads wait for) and
passes over a busy table; packs are checked by unpacking them before they are
kept, and one that will not unpack is never given as code; a translation that
packs poorly is tried once; the "saved" figure goes down when a packed
container goes; an idle list's allocator is made again only once after a
recording, in place in the pool, and a list left unfit is let go.

A review of the riskier commits of the second and third passes (read only)
found no use of memory the card may still read and no lock taken out of
order. What it found was fixed: a texture change detiled into no staging
memory (none to be had) was taken for done (`b8a578a`: looked at again); the
small-shared rule put send memory on the card too, at some 5 ms a frame of
the submitting thread (`073e6f1`: sends back off by default); a list without
a card budget shared a slab with lists that copy into it (`a7ff21b`: a buffer
of its own); the commit-limit report could lose its error code (`fdb1195`);
and staging over 8 MB now waits 60 s before its memory goes (`5e27f55`), as
making it again is a buffer of its own on the submitting thread.

### Looked at from the addendum, not done

- `VICTORY_CARD_BLOCK_REUSE` (El1xr): its README calls it freed GPU memory
  pieces "zeroed and reused instead of allocated again"; here card copies are
  buffers of their own, and the texture pool already uses freed pieces again.
- Window eviction under shared-memory pressure (VIctory-Lite) and tiled
  residency (Blueyes): larger changes that need runs on a card.
- Heap size classes (TRIDENT): a second set of blocks made ahead would cost
  the card's memory up front; the idle-block rule above gives back what the
  churn empties.
- `VICTORY_TEXTURE_POOL=0`: each texture an allocation of its own again,
  which slowed making the world's textures (the pool's reason).
- Card copies' "before" twins: hashes, 16 bytes a 64 KiB piece.
- Quality trades (mip drops, top-level demotion) left out, as the addendum
  advises.

## A second RAM pass, from a research report on trustno1-coder's tree (2026-11-28)

The report ("VIctory-NVIDIA: RAM usage optimization research") read
trustno1-coder/VIctory-NVIDIA at `63b902f`, its pull requests and issues. Its
code could not be read from here, so each item below was written anew for this
tree from the report's description, naming the pull request it follows. **None
was measured in game** (no Windows PC or card here): each was checked with
`cargo check` for `x86_64-pc-windows-msvc`, with and without diagnostics, and
the parts that run on their own (the spare pool, the page-file parser) by their
tests. Each has a switch back.

| Commit | What it does | From the report | Switch (default) |
|---|---|---|---|
| `e0b654f` | A host list's command allocator 30 s old is made again at its reset (an allocator's reset keeps its peak; findings.md: 9 GB of allocators on an AMD PC) | memory stack, `VICTORY_ALLOCATOR_TRIM` | `VICTORY_ALLOCATOR_TRIM_S` (30; 0 never) |
| `f707413` | A full scratch pool lets its oldest chunks go for the one given back; a list's small first chunk may be a kept 4 MiB one | 973 (415 MB/s of new buffers to none there), 700 | `VICTORY_SCRATCH_EVICT` (on) |
| `e583c93` | PCs with 32 GB or less keep 128 MiB of spare scratch, not 1 GiB | `limited_host_ram` | `VICTORY_LIMITED_RAM` (by the PC) |
| `f97db46` | An opt-in hard minimum working set | 568 | `VICTORY_KEEP_RAM_GB` (off) |
| `2e7c1bc` | Commit headroom counts what page files can still grow by (the registry's `PagingFiles`, `REG_MULTI_SZ` or `REG_SZ`), for the library's pressure rule | 339 | `VICTORY_PAGEFILE_GROWTH` (on) |
| `c57234a` | With under 10 GiB of shared memory and CPU-mapped card memory, windows (3,072 MiB, at most a quarter of the card) go to card memory the CPU maps, for every launcher (sends too at first; taken back for the submitting thread's 5 ms a frame) | 6, 293 | `VICTORY_SMALL_SHARED` (by the PC) |
| `d9d77fb` | At the commit limit, the title's commit is tried again after the layer lets go of its spare scratch, sends and snapshot pool | 1118, 953 | |
| `68c4851` | Indirect budgets are 256-byte slots of shared 64 KiB slabs (about 37 MB) | memory stack, `VICTORY_BUDGET_PACK` | `VICTORY_BUDGET_PACK` (on) |
| `33e62bb` | The start warns of no page file, or one that can grow to under 8 GB | configuration (windows-memory.md) | |
| `f02e76c` | Pipeline workers past the first wait while commit headroom is under 2 GiB plus 512 MiB a worker | configuration (fxceless) | `VICTORY_PIPELINE_COMMIT_GATE` (on) |

### In the report, not done here

- Growing windows (477, about 0.9 GB): a window replaced by a longer one needs
  every slot showing it moved to the new one; finer windows broke textures for
  want of that, here and there. It needs runs on a card to be safe.
- Releasing host textures whose title memory is gone (394): card memory here,
  and its review found bugs; the memory stack's slot eviction: card memory.
- Bury lag 16 on small PCs: `VICTORY_BURY_LAG=16` was rejected in this tree's
  A/B before. Library rebuild past 1 GB (919): its file is mapped, not private
  memory, and compacting it was rejected here (hitches).
- Already so here: Series S is the launcher's default; staging blocks are 16 MB
  with 2 kept; the library is saved less often under pressure; the room kept
  for render targets follows their peak.
- Quality trades (dropping top mips, 196) and frame generation on 8 GB cards are
  the player's choice.

## A RAM pass: what was kept for the run without need (2026-11-28)

A read of the tree for private memory held past its use, after the earlier
passes (staging blocks, idle lists, send memory, the snapshot pool). Each is
one commit; none changes the picture. **None was measured in game:** this pass
was made on a PC without Windows or a card. Each was checked with `cargo check`
for `x86_64-pc-windows-msvc`, with and without diagnostics, and where a part
could run on its own (the spare-chunk and fetch-buffer rules, BCPack's
release), by its tests. The memory lines (`VICTORY_MEMORY_MAP=1` for the map)
are where an A/B shows each.

| Commit | What it does | Size (estimate) | Switch (default) |
|---|---|---|---|
| `818d0bd` | A DirectStorage worker idle for 2 s lets go of its source, zlib and BCPack buffers | up to 16 MiB a worker (a worker a physical core) | |
| `eb4b650` | Spare scratch chunks past 128 MiB that no list took for 60 s are let go (with `keep_freed` up to 1 GiB stayed for the run) | up to about 900 MB after loading | `VICTORY_SCRATCH_SPARE_S` (60; 0: kept) |
| `979b7be` | A host list's tables of textures and twins keep room for 1,024 entries over a reset, not the most any recording named | tens of MB | |
| `5939771` | A title shader container is let go once its translation is made (kept with `VICTORY_PIPELINE_BOOK=1` or `VICTORY_PICKED_WRITES`); the builder check is made once per container | the translated containers' bytes (memory line "shader containers") | |
| `1f94cc2`, `0b35af0` | A made host pipeline and a translation are boxed, not inline in each of the 84,000 pending pipelines and 25,000 shaders | about 10 and 6 MB | |
| `5451326` | Pending pipelines with the same graphics state (by its full description) share one | about 50-80 MB | |
| `88b0ca3` | A fetch buffer (relay, card compares) much larger than fetches needed for 10 s is made again smaller | what the largest fetch left | |
| `a42f521` | A submitted title list gets its next host list at its reset, not at once: host lists of lists the title never resets stay in the pool, whose idle trim lets them go | about 0.76 MB or more a title list that waits unreset | `VICTORY_LIST_AT_RESET` (on; 0: as before) |
| `4919c13` | `census.rs` held a raw NUL in a char literal, which failed `cargo xtask policy` | | |

### Looked at, not done

- Small host copies (about 240 MB in 64 KiB committed buffers for 12 MB of
  title memory) and the lists' 256-byte indirect budgets (about 35 MB): packing
  either into shared buffers puts several lists' shader writes and copies in
  one resource across queues, which the state rules do not allow without
  barriers; it needs a run on a card.
- Snapshots of shader-written copies take room for the whole copy (committed
  whole); with the launcher's card copies only small copies and windows have
  them. Worth it on 8 GB cards, where big copies stay in the PC's memory.
- Texture staging kept for five minutes with 12 GiB free (`keep_freed`): the
  owner's trade; on 16 GB PCs it is 10 s already.
- Texture read scratch (32 MiB a refreshing thread): used every frame in the
  world, so an idle release would rarely fire; a shared pool would bring back
  the page faults it was made to avoid.
- `VICTORY_SEND_MIN_MB` lower, `WINDOW_KB`: measured before, private memory no
  lower. `IDLE_KEEP` (256 lists): left as tuned.

## Launcher: -More values are written with the invariant culture

- Commit: `ef3d31e`
- Files: `scripts/play-nvidia.ps1`, `scripts/play.ps1`
- Problem: on a system that writes decimals with a comma (German, French and
  others), `-More @{VICTORY_RENDER_SCALE=0.6}` reached the runtime as `0,6`.
  The loader refused it and skipped the render-scale patch without an error,
  while the launcher still printed the expected resolution. The same affected
  any number passed through `-More`.
- Fix: each `-More` value is converted with
  `[Convert]::ToString($v, [Globalization.CultureInfo]::InvariantCulture)`.
  Strings, whole numbers, booleans and `$null` behave as before.
- Tested: Windows PowerShell 5.1 with the culture set to de-DE.

## Launchers: the resolution wrappers report a failed start

- Commit: `e620f00`
- Files: `scripts/play-S-*.ps1`, `scripts/play-X-*.ps1`
- Problem: when PowerShell refused `play-nvidia.ps1`'s parameters (an unknown
  switch, or `-Resolution` given twice), the wrapper exited 0 although nothing
  was launched.
- Fix: set `$global:LASTEXITCODE = 1` before the call and
  `exit $global:LASTEXITCODE` after it. Use the global variable: assigning a
  plain `$LASTEXITCODE` in a script creates a local copy that the child
  script's exit code does not update.
- Tested: Windows PowerShell 5.1. A missing file, an unknown switch and a
  repeated switch all exit 1, and a runtime exit code passes through
  unchanged.

## Launchers: a stray RUST_LOG no longer changes the run

- Commit: `da560f3`
- Files: `scripts/play-nvidia.ps1`, `scripts/play.ps1`
- Problem: the launchers clear every `VICTORY_*` variable, but the runtime
  falls back to `RUST_LOG` when `VICTORY_LOG` is unset. In the diagnostics
  build a leftover `RUST_LOG=debug` logs every title path and DirectStorage
  request and slows the measured run.
- Fix: the launcher removes `RUST_LOG` for the run, prints a note, and
  restores it afterwards. Use `-More @{VICTORY_LOG='...'}` to set a log level.
- Tested: Windows PowerShell 5.1. `RUST_LOG` is removed for the run and
  restored afterwards, and the exit code passes through.

## GPU: the ray-tracing skip list is looked up once per pipeline

- Commit: `80e0f90`
- Files: `crates/victory-gpu/src/pipeline.rs` (`Pipeline`, `skipped_shader`)
- Problem: with `VICTORY_SKIP_PIPELINES` set from `rt_off_hashes.txt` (1,034
  hashes, the NVIDIA launcher's default in the diag build), every draw and
  dispatch compared each of its shaders with every hash on the list.
- Fix: a diagnostics-only `skipped: OnceLock<Option<usize>>` on `Pipeline`
  holds which shader is on the list, worked out at the first draw from a
  `HashSet`. The same pipelines are skipped, and the drop reasons are
  unchanged.
- Testing notes: not measured in game. Compare recording-thread time with the
  default launcher before and after. Forks without a skip list gain nothing
  from it.

## GPU: card steps keep holder lookups that a new copy does not touch

- Commit: `9fec973`
- Files: `crates/victory-gpu/src/host/card_steps.rs` (the plan's `held` cache)
- Problem: each copy added to a plan's writers cleared the whole cache of
  which host copy holds a source range, so later fills rescanned every writer.
  There are about 2,800 fills a frame.
- Fix: `held.retain(|&(s, l), _| !meet((s, s + l), (dst, dst + len)))` instead
  of `held.clear()`. `holder()` only depends on writers that meet the range,
  so the plan is the same.
- Origin: the card steps of avatarmanz/VIctory-7900XTX. Forks that carry them
  can take this directly.
- Testing notes: not measured in game. Compare the frame line's card-step time
  before and after.

## GPU: pipelines made during a library save are stored after it

- Commit: `a0f8b98`
- Files: `crates/victory-gpu/src/pipeline/library.rs` (`pipeline`, `save`,
  new `store`, `store_later`, `LATER`)
- Problem: while `save()` held the `saving` lock to write the whole library
  (about 1.3 GB, seconds), every pipeline that finished compiling waited for it
  before it was returned. Draws that wait for pipelines
  (`VICTORY_PIPELINE_WAIT_MS`) waited too.
- Fix: the store step uses `try_read()`. When a save is running, the pipeline
  goes on a `LATER` list. That list is stored by the next store that gets the
  lock and at the start of every `save()`, including the final save of a run.
- Testing notes: not measured in game. Check the first-visit stalls with a cold
  cache, and that the library's file still grows across two runs.
- Take with `eaa5480` (below), which fixes a gap this commit left in
  `VICTORY_LIBRARY_LOCK=1` mode.

## Runtime: the idle streaming thread is lifted when it maps memory

- Commit: `e898e79`
- Files: `crates/victory-hle/src/modules/xmem.rs` (`lift_thread`)
- Problem: the launchers set `VICTORY_TITLE_PRIORITIES=0`, so the title's
  streaming pager keeps its idle priority (-15). `lift_thread` only lifted
  priorities -2 and -1, so the pager stayed at idle behind the busy frame
  threads. The code's notes record loads done 1.1 s late on average.
- Fix: match `-15..0` instead of `-2..0`. It only affects threads that map
  title memory, and gives them the priority they already get when the runtime
  maps priorities itself.
- Testing notes: not measured in game. Compare texture pop-in on a fixed route
  with the default launcher. `VICTORY_STREAM_PRIORITY=0` turns the lift off
  for an A/B run.

## Runtime: DirectStorage requests reuse their buffers

- Commit: `9d134b5`
- Files: `crates/victory-hle/src/modules/dstorage.rs` (`execute`, `read_source`,
  new `zeroed`, `keep_small`)
- Problem: every compressed request read from a file allocated a new source
  buffer, and every zlib-then-BCPack request a new intermediate buffer. Buffers
  of this size come from the system on each allocation, which means page faults
  and the address-space lock that title memory mapping also waits on.
- Fix: two thread-local buffers per worker, zeroed to the request's size as
  `vec![0; n]` did. A buffer larger than 4 MiB is freed after its request.
  Decoding sees the same bytes.
- Testing notes: not measured in game. Compare streaming hitches on a fixed
  city route. The dstorage unit tests cover raw, zlib, memory-source and
  zlib-then-BCPack requests.

## Formats: BCPack reuses its records buffer

- Commit: `43a9a17`
- Files: `crates/victory-formats/src/bcpack.rs` (`decode`)
- Problem: each texture allocated a records buffer 1.5 to 2 times its size.
- Fix: a thread-local buffer, zeroed to the size needed and freed after use if
  it grew past 8 MiB. The output is the same.
- Testing notes: measure together with the DirectStorage buffer change above.
  Self-contained: any fork with this decoder can take it alone.

## GPU: target variants cover a depth view of another depth format

- Commit: `dbf9782`
- Files: `crates/victory-gpu/src/pipeline/host.rs` (`formats_differ`, new
  `depth_differs`, `formats_for`, `GraphicsState::with_formats`)
- Problem: a draw whose depth view had a different depth format from the
  pipeline's `DSVFormat` went out with the title's pipeline, which is invalid
  on the host. Only the eight render-target slots were compared.
- Fix: depth counts when the pipeline declares a depth format and the bound
  view has another real depth format (D32S8, D32, D24S8, D16). Typeless
  formats taken from the texture are still ignored, because a pipeline cannot
  declare them.
- Origin: extends the target variants ported from fxceless/victory-fork
  `a35c557393`. It only applies to forks that carry those.
- Testing notes: unit test added. In game, look for variant log lines that
  differ only in the depth entry, and check shadows and depth-tested effects
  there. If such lines never appear, the change does nothing on that title.

## Shaders: `VICTORY_NAN_SCRUB=2` leaves integer image data alone

- Commit: `ea71ffb`
- Files: `crates/victory-shader/src/emit/lower.rs` (new `nan_scrub_mode`, the
  image store path, `scrub_nan` docs)
- Problem: with `VICTORY_NAN_SCRUB=1`, image store data is scrubbed as a float
  whatever the image's format, so integer words with a NaN's bits (packed
  RGBA8 with alpha 255, bright R9G9B9E5) become 0.
- Fix: an opt-in mode `2` that scrubs an image store channel only if a float
  operation made it. Modes `0` and `1` are unchanged, and colour exports were
  never affected.
- Why opt-in: the translator does not track floats carried by moves, loads or
  guarded operations, so making this the default could bring back the black
  blobs the scrub fixes.
- Testing notes: A/B the same scene with `-More @{VICTORY_NAN_SCRUB='2'}`.
  Look for black specks in packed data that disappear and for NaN blobs that
  return. The shader cache keeps separate entries per value. The on-the-card
  shader tests need a Shader Model 6.6 device and did not run on the machine
  that made this change.

## GPU: anisotropic samplers from `CreateSamplerX` keep point mips

- Commit: `f6f5755`
- Files: `crates/victory-gpu/src/sampler.rs` (new `aniso_point_mip_supported`,
  `Fields::host_with`)
- Problem: every anisotropic sampler made through `CreateSamplerX` used filter
  `0x55` (linear mips), even when the console asked for point mips. Immediate
  samplers in shader code already used `0x54` where the host supports it.
- Fix: use `0x54` when the sampler is anisotropic, its mips are not linear, and
  `D3D12_OPTIONS19.AnisoFilterWithPointMipSupported` is set. Otherwise nothing
  changes.
- Testing notes: unit test added. In game, compare distant ground textures at
  shallow angles. Hosts without the option behave as before.

## Shaders: `VICTORY_F16_NEAREST` covers packed half operations

- Commit: `8f64928`
- Files: `crates/victory-shader/src/emit/lower.rs` (the packed 16-bit path)
- Problem: `VICTORY_F16_NEAREST=1` rounded single-half results to nearest, but
  `v_pk_*_f16` results still used the host's conversion, which rounds toward
  zero on NVIDIA.
- Fix: the packed path calls `f16_nearest` when the switch is on. It is off by
  default, so the default output is unchanged.
- Testing notes: A/B `-More @{VICTORY_F16_NEAREST='1'}` for smearing or slow
  darkening, and watch frame times. The shader cache already keys on the
  switch.

## Shaders: `VICTORY_FLOAT_SHORTCUTS` tries two RDNA float shortcuts elsewhere

- Commit: `8b35830`
- Files: `crates/victory-shader/src/emit/lower.rs` (`host_rdna`, new
  `other_host_float`)
- Problem: on NVIDIA every legacy multiply costs about 5 operations and every
  `v_med3` about 14, because the `VICTORY_RDNA_FLOAT` shortcuts only apply on
  AMD hosts. Two of them do not rely on AMD hardware.
- Fix: `VICTORY_FLOAT_SHORTCUTS=6` enables `LEGACY` (2) and `MED3` (4) on
  other hosts. It is off by default. `MAX_MIN` and `FRACT` stay AMD-only.
- Testing notes: A/B GPU time and the picture in lit interiors and fog. Small
  gain on a CPU-bound RTX 5070, likely more on smaller GPUs. The shader cache
  keys on it through `host_settings()`.

## GPU: library lock mode covers pipelines stored after a save

- Commit: `eaa5480` (fixes `a0f8b98`)
- Files: `crates/victory-gpu/src/pipeline/library.rs` (`save`, `store_later`
  docs)
- Problem: the pipelines `a0f8b98` leaves on `LATER` were stored at the start of
  `save()` without `one_call()`. That is the lock `VICTORY_LIBRARY_LOCK=1` puts
  around every library call, so in that mode a store could overlap another
  library call. The default mode was not affected. Found in the review of this
  series.
- Fix: `save()` holds `one_call()` around `store_later()`. The lock is taken by
  the caller, not inside `store_later`, because `pipeline()` already holds it
  when it calls `store_later` and the lock is not reentrant.
- Testing notes: library unit tests pass. In game with
  `VICTORY_LIBRARY_LOCK=1 VICTORY_NO_WATCHDOG=1`, a 5-minute run saved the
  library 11 times and kept rendering to the end, so there is no deadlock. See
  the test results below for lock mode and the title's watchdog.

## GPU: frame captures show the interface as well as the game

- Commit: `8524ca1`
- Files: `crates/victory-gpu/src/host.rs` (the present's capture),
  `crates/victory-gpu/src/capture.rs` (docs)
- Problem: with `VICTORY_CAPTURE`, frames were read from the game plane. The
  title draws its start screen, intro video and first-start screens on the
  Series S interface plane, so every capture before the world was black.
- Fix: capture the texture `compose::record` lays the interface over the game
  into, when there is one. It is left in the copy-source state, as the read-back
  expects. Without an interface plane the game plane is captured as before.
- Testing notes: captures of the loading screen, the video, the brightness
  screen, the legal notices and the in-game HUD came out as shown.

## Runtime: scripted keys can stop once the world is shown

- Commit: `75a847a`
- Files: `crates/victory-gpu/src/capture.rs` (`steady`, `world_for`),
  `crates/victory-gpu/src/lib.rs` (`world_shown_for`),
  `crates/victory-hle/src/modules/gameinput.rs` (`until_world`)
- Problem: `VICTORY_KEYS` presses at set times, but the time to the world
  varies from run to run. A key that lands in the game does whatever A does
  where the player stands.
- Fix: with `VICTORY_KEYS_UNTIL_WORLD=<seconds>`, the scripted keys stop for
  good once every frame has run 500 draws or more for that long. The runtime
  logs "the world is shown: scripted keys (VICTORY_KEYS) stop" with `after_s`
  and `shown_s`. Menus, videos and loading screens run tens of draws, the world
  thousands. Diagnostics builds only, as `VICTORY_KEYS` is.
- Testing notes: on an existing save the world showed about 73 s after start,
  the mark came at `after_s=91.4 shown_s=20.0`, and no key was pressed after it.
  20 s covers this title's establishing shot during loading. Another title may
  need another value.

## Scripts: an autotest launcher

- Commit: `b0b5ae7` (documented in `bd9823e`)
- Files: `scripts/autotest.ps1`
- What it does:
  - copies the saves (`victory.exe config`'s `data_dir`) to a folder outside
    the clone and runs on the copy;
  - starts `play-nvidia.ps1` with Smooth Motion off, Enter every 3 s, and the
    stop at the world above;
  - waits for the world mark (`-Timeout`), measures `-Seconds`, and ends the
    title;
  - writes `summary.txt` (time to the world, fps and ms/frame quantiles,
    preparing and GPU time, error and crash counts) and `run.log`;
  - optionally saves frame PNGs (`-Captures`);
  - returns exit code 0 for a pass and 1 for a failure.
- Limits: it needs a save past the title's first start. A new save stops at the
  legal terms (Privacy Policy, Terms of Service), which the player accepts
  themselves; the script never clicks through them. It does not walk a route.
- Testing notes: Windows PowerShell 5.1, RTX 5070, existing save.
  - Default settings, 60 s: world after 93 s, 11.8 fps median, 88.5 ms p95, pass.
  - `-Quality`, 30 s: world after 97 s, GPU 29.4 ms median, pass.
  - A missing title file and an output folder inside the clone fail with 1
    before anything is copied.
  - The default settings report no GPU time; the summary says so.

## Test results (2026-11-27)

One PC: Windows 10 IoT Enterprise LTSC 21H2 (build 19044), RTX 5070 12 GB
(driver 32.0.16.2101) plus an AMD integrated GPU, 31 GB RAM, diag builds with
the app-local Agility SDK 620. Shader dumps, caches and saves for every run
were kept apart from the player's (`VICTORY_CACHE_DIR`, `VICTORY_DATA_DIR`
in a scratch folder), starting from a copy of the same pipeline library.

| Check | Result |
|---|---|
| Launchers against a stand-in `victory.exe`, German locale, a title path with spaces and brackets | `-More` numbers arrive as `0.6`. `RUST_LOG` is left out of the run and restored after. The runtime's exit code (3 in the test) passes through `play-nvidia.ps1`, `play.ps1` and the wrappers. A bad or repeated switch and a missing file give 1. The Smooth Motion copy is still made. |
| `victory translate --list` with `VICTORY_EMIT_DUMP`, `ebf4096` against this series, launcher settings (`VICTORY_NAN_SCRUB=1`, `VICTORY_BVH_MISS=1`) | All 25,782 emitted shaders (from 26,177 programs) are byte-identical. With the default settings, nothing in this series changes a translated shader. |
| The same with `--validate` for each opt-in setting | `VICTORY_NAN_SCRUB=2`, `VICTORY_F16_NEAREST=1` and `VICTORY_FLOAT_SHORTCUTS=6` change about 2,070, 6,140 and 23,545 shaders. The same number validate as without them (14,232 vertex and pixel, 2,758 compute, 8,673 mesh), so none adds a validation failure. |
| `bcpack_throughput` benchmark (`--release`), two runs each | 2-5% faster than `ebf4096` for BC1, BC4 and BC7. Its 256 KB textures are too small to show the saved system allocations, so this only shows that nothing got slower. |
| In game: old (`ebf4096`) against new, `-Quality -Resolution 720 -NoSmoothMotion -Adapter 5070`, 330 s each, cold shader cache, no input | No errors, panics, device losses or DirectStorage failures in either. About 3,600 pipelines were loaded from the library, and saves wrote it normally. No target or depth variants were made in these scenes. New reached the first heavy scene 72 s after start, the old build 143 s. Over that scene's first 200 s: median 9.7 fps against 8.9, 10th percentile 7.5 against 6.6. One run each: promising, not conclusive. |
| In game, lock mode (`VICTORY_LIBRARY_LOCK=1`) | With the title's watchdog on, one run of this series was ended by the watchdog 36 s in, while `D3D12CreateDevice` took over 30 s; it normally takes 2 to 4 s. `ebf4096` in lock mode ran 4 minutes without that but stalled at 0.3 and 0.7 fps twice. With `VICTORY_NO_WATCHDOG=1` this series ran 5 minutes with one stall of about a minute. Lock mode is slow on its own. Pass `VICTORY_NO_WATCHDOG=1` with it. |
| Three more boots of this series, default launcher settings | All clean: device ready in 1.5 to 2.3 s, first frames 7 to 9 s after start. The long device creation above happened once in seven runs of this series. It is not explained, and nothing in this series runs before the device is made. |
| Unit tests and lints | Every package's tests give the same result as before the series. Two sets fail the same way before and after. 36 shader tests need a Shader Model 6.6 device for the test binaries, which this Windows 10 build without the Agility SDK does not give them. One GPU test (`depth_bounds_pipeline_loads_and_filters_draws`) fails because this machine refuses its root signature. Clippy reports no new warnings. |

Not tested here:
- the on-card shader tests (Windows 11, or Windows 10 22H2 where the test
  binaries get Shader Model 6.6);
- picture checks that need a person (sampler filtering at shallow angles,
  NaN blobs and specks, darkening, smearing);
- a fixed gameplay route with input;
- 16 GB PCs;
- AMD cards.

Notes from the review:
- `zeroed()` (DirectStorage) and the BCPack records clear the reused buffer on
  every request, while a fresh `vec![0; n]` got zeroed pages from the system
  for free. Every byte is overwritten before it is read, so the clearing could
  go. It was kept so the bytes are exactly as before.
- The anisotropic sampler change (`f6f5755`) has no switch: comparing it with
  the old filtering needs a build without it. Its commit message names RTX 20
  series and later as having the option; that was not checked. The runtime
  asks the device (`D3D12_OPTIONS19`).
- The depth variants (`dbf9782`) never triggered in the runs above. On a title
  that binds depth views of another depth format, each such pipeline is made
  once more, with a first-use hitch.

## CPU list, first round (2026-11-28)

From the separate CPU list (`target/reports/cpu-list-2026-11-28.md`, merged from eight research reports), highest
expected gain first. Every change was measured in the title, and only those with a gain or no cost were kept.

| Item | Commit | What it does | Switch (default) |
|---|---|---|---|
| 4 | `1ed26e3` | Copies that are title memory in place leave a refresh batch before anything is asked or scheduled (Pyxasis, Kajcsi) | |
| small | `fa933ab` | A refresh with no shader writes pending takes no lock (Marvisak/VIctory pull request 2848) | |
| 8 | `225af0d` | The journal's write lock is taken only when a submission's asking stands or not as needed; a pipeline bound before is not written again | |
| 2 | `93d32e7` | A title list's next host list is left open and its reset skipped (about a hundred empty closes and resets a frame) | `VICTORY_PRISTINE_LISTS` (on) |
| 18 | `744e9d3` | The heap buffer pass looks at a slot once when it is both due and written (Pyxasis, Kajcsi) | |
| 19 | `72d8e21` | The heap pass's ranges kept by part, not by slot: its spans 1.1-1.4 -> 0.8-0.9 ms a frame (tiadiff a18910fb) | |
| 13 | `51b31a5` | A contiguous descriptor copy is mirrored with one heap lookup (Marvisak pull request 3265) | |
| profile | `f4243e4` | Texture read-back buffers kept and used again: 3% of the title threads' samples went to making them | `VICTORY_TEXBACK_POOL` (on) |

### How it was measured

- In-run A/B (`VICTORY_AB`) with 30-second phases lined up with a cycle of the scene: the title's draws a frame went
  from about 5,600 to 11,400 and back, and the phases with a switch on had more or fewer of them by chance. With
  23-second phases and a least-squares fit of each switch's effect beside the scene's load (list calls or draws),
  the effects come out with an error of about 1-3 ms a frame of recording.
- A CPU profile of the title's busiest threads (`VICTORY_PROFILE`, 2 ms samples over 30 s of the world, named with
  the PDB through dbghelp): our binding is a third of their samples (`State::bind`, mostly under
  `execute_indirect`), the submission on the title's thread 12%, descriptors made for indirect draws
  (`make_listed`, `buffer_srv`) 14%, the Opus audio decode 3%; our own threads are mostly waiting.

### Tried and taken out (no gain that could be measured)

- One hold of the guards' lock for a refresh batch (Marvisak pull request 3585, ported): lock rounds 775 -> 440 and
  waits 3.5 -> 1.2 ms a frame, but more blocks guarded and more time changing protections; frames the same.
- Refresh cost by dirty pages (TaynanGT, ported, 1,080 lines): no stale copy with
  `VICTORY_REFRESH_CHECK=1`, but refreshes and recording no faster here (their 21-54 ms was not this tree's cost).
- The guards' spin only for faults and the submitting thread; a thread-local view cache; a draw's vertex and index
  views kept; the targets' states skipped when the list changed nothing (`b05f743`, reverted in `13c203f`); a lock
  skip in `keep_ref` (dynamic slots hold another resource at nearly every draw); lists' deferred work cleared in
  place (bigger sets cost more to clear and fill than small ones to grow).
- Not applicable here: pooling upload buffers (406 made in a whole run), skipping the hash of textures written by
  the guard's account (none are; all hashing is turn hashes).

## The list, third pass: memory, correctness, load time, picture options (2026-11-28)

The rest of the open list that needed no precise measurement (the PC was in use), easiest first. Each change was
checked in a run of the title or by a test that compares it with what came before.

| Item | Commit | What it does | Switch (default) |
|---|---|---|---|
| H-3 | `8e2b645` | XMA prefix codes read through a table of their first ten bits: 20-25 -> about 7 ns a read, every read ending at the same code as the search | |
| | `f099d17` | autotest counts only lines of the ERROR level as errors (an INFO line's "os error 32" counted) | |
| E5 | `0af85c3` | A window ask with tails or a finer grid chooses under the shared lock first (zys, ZigZagBoi1, by hand) | |
| CC-5 | `4cf6465` | The smallest send-memory block can be set | `VICTORY_SEND_MIN_MB` (8) |
| Q4 | `8540354` | Each display's HDR state, bits and brightness logged ("host display") | |
| N8 | `bda49d6` | Host copies under 64 KiB counted in the memory lines | |
| Q6 | `5cfa12e` | Opt-in sharpening (RCAS, as FSR 1.0.2 does it) of the game plane before the interface is laid over it | `VICTORY_SHARPEN` (off; 0 to 1) |
| PL-2 | `d7e7571` | `victory warm`'s processes make the static samplers in the cache's order (read only), as a run does | |
| SH-6 | `1171200` | A wave64 program's other forms are made when first tried | |
| SH-7 | `b8a453c` | Every join that cannot be filled is found in one lowering, not one lowering each | |

SH-6 and SH-7 change the translator: the first launch after them translates the shaders again (about 80 s more before
the world is ready). Every shader of the title was translated before and after them: the 25,776 programs are the same
byte for byte.

### Measured or found

- Memory settings (2 pairs of 90 s, the same build): 1 MiB windows with tails kept 3,003 MB in 2,147 windows against
  3,032 MB in 730 with the defaults, and private memory was no lower with them or with 1 MB send blocks. The defaults
  stay.
- Small host copies: 4,076 copies of under 64 KiB copy 12.0 MB of title memory in at least 255 MB of committed
  buffers. Packing them into shared buffers could give back about 240 MB (not done yet).
- This PC's two displays are 1920x1080, 8 bits a channel, about 254 nits, HDR off: native HDR output (Q4) would show
  nothing here, and is not done.
- A2 (null raw twins of views off 16 bytes): giving each such view a copy of its own bytes cut the null twins from
  about 770 to 8.5 a frame, but made about 540 new committed buffers a frame, and the title fell to 3 fps. Not
  committed; it needs those views' bytes in a sub-allocated ring instead.
- `victory warm`'s processes had made the static samplers in their own order, so pipelines warmed before this could
  have been kept by the driver with other sampler numbers than a run's. If a run after `-Warm` ever samples with the
  wrong samplers (the kind of fault `pipeline/samplers.rs` describes), clearing NVIDIA's shader cache clears that.

### Looked at, not done

- Q1 (DLSS/FSR 3.1 through the title's FidelityFX calls): a port of about 5,000 lines (`3236af66`, `21d8bec0`) that
  needs NVIDIA's DLSS library, which is not on this PC and is not downloaded here. Left for a go-ahead.
- X16 (hold back very large driver compiles): no device removal from the shader-code heap was seen; the library-size
  warning (`c9ae205`) stays the check.
- TR (texture twins on demand, about 125 MB) and E6 (about 60 MB): larger changes for little memory.
- X7/X15: their warnings never fire in the runs.
- A11 (500 lines that conflict here), A13, X17 and SH-C (they need card tests, which have no SM 6.6 device in the test
  process here).

## The list, continued while the PC was in use (2026-11-28)

The open list of the session report, easiest first, leaving out what only a precise measurement could justify (the PC
was in use: frame times were noisy). Each change was checked in a run of the title (no errors, frames as before), most
with `VICTORY_AB` switching it in the same run.

| Item | Commit | What it does | Switch (default) |
|---|---|---|---|
| T-0 | `5aeabd6` | Textures hashed per frame, by why (diagnostics) | |
| T-3 | `a1225d1` | A guarded texture's turn hash is taken once in its turn frame: hashed 34-44 -> about 7.5 MB a frame, frame-time p90 lower in every phase | `VICTORY_TURN_ONCE` (on) |
| PL-3 | `e1fd1a3` | A pipeline a draw waits for goes ahead of the other requested ones (1,062 in a launch after a translator change) | `VICTORY_PIPELINE_URGENT` (on) |
| SH-4 | `01043d2` | Stores through flat global addresses count as UAV writes for group barriers (a fence they lacked) | |
| BOOK | `df3c45f` | The device-loss book decodes texture addresses on AMD only (elsewhere it found nothing) | |
| H-5 | `bf279f1` | Opus packets decode into a buffer the thread keeps (46 KB made and zeroed a packet before) | |
| H-4 | `76acb3e` | Delayed task-queue callbacks counted (fewer than 64 in a run: no timer thread needed) | |
| RC-4 | `17e38c6` | A list's draw state keeps its maps' room over a reset | |
| RC-4 | `2be1720` | Command signatures kept for the process and by each thread (no lock or reference per indirect call) | |
| RC-4 | `2e8719f` | Draw and dispatch counters striped over cache lines | |
| RC-3 | `d51237e` | Placed views made from the thread's own copy of the shapes (no read lock per view) | `VICTORY_SHAPES_LOCAL` (on) |
| RC-1 | `7dcae46` | A texture with no render target at its memory is not looked up again while the targets' table stands | |

### Measured or found

- The first launch after a translator change (this batch changed it): ready 81.5 s after the world, against 221-227 s
  before the slow-list fix (`49e760e`) and the urgent queue.
- Textures hashed in the world: all of the 34-44 MB a frame were turn hashes, none written by the guard's account
  (T-0): hashing only written parts (T-1) would save nothing, and is not done.
- Late banding (around frame 4,800 in runs of 2026-11-27): not seen at frame 8,708 of a 360-second run today with
  `VICTORY_BVH_MISS=1`, so the A3 test was not run.
- View splits (H-2): with the streaming log on, the title's mapping calls in the world are about 1,100 a second (about
  30 ms of all threads' time a second) and view splits 0-14 a second (142,825 while loading): not worth changing.
- What the submitting thread's 10 ms of "copies in the card's memory" are, from a timeline of five world frames
  (`VICTORY_TIMELINE`), on the frame's critical chain: what changed (`card_dirty`, taking and joining the changed
  ranges and the relay's notes) about 3 ms, recording the sync and compare lists about 3 ms, taking the sends 0.8-1.4
  ms; beside them closing host lists 2.3-3.1 ms and `ExecuteCommandLists` 2.7 ms a frame. A queue of the copies with
  something to go up (review CC-2) gave nothing (-0.05 ms): the walk is not the cost, the taking is.

### Looked at, not done

- SH-3 (why 14 compute pipelines are refused): telling WaveSize(64) from shared memory over 32 KB needs both carried in
  the translation, a change of the shader cache's format; the refusals are the same before and after this session.
- G2 (the card's queue-gap meter, fxceless 0672327): built on a module this tree does not have.
- D-4 (stop at the first refused table): tables are refused only when slots run out, which they do not with the
  defaults.
- M-1b/c (lists never recorded into, preludes from a pool): preludes are made only when needed, and the idle-list trim
  (`42dedd6`) lets go of lists holding them; a pool would need the card's fences.
- LIB (compact the pipeline library to what a run used): it would drop the pipelines of every area not visited in
  that run, to be compiled again there with hitches. The library's size is not what fills NVIDIA's shader-code heap
  (pipelines loaded are), so the size warning (`c9ae205`) is cautious.
- SP-5, W3 (fewer walks over the steps, one asking under one hold): changes on the submitting thread whose worth only a
  precise measurement could show; left for an idle PC.

## A review of this tree, and what came of it (2026-11-28)

Twelve read-only reviews of this tree (submission, write watch, host and card copies, descriptors, recording,
textures, pipelines, memory, relay, the HLE, the shader translator, threads and locks) gave the ideas below; the easy,
low-risk ones are done, one commit each, the rest are on the list (session report). Each was switched inside one run
with `VICTORY_AB` where it does not change what is in flight (10 s phases, compared within the same cycle once no
pipeline was left to make), then all of them together against `2f28be5` across launches (below).

| Item | Commit | From | What it does | Switch (default) |
|---|---|---|---|---|
| D-1 | `98ef224` | review | The heap sync asks about and reads only the title slots that have host slots (32 of the 47 MB read a frame were past NVIDIA's 500,000-slot mirror) | `VICTORY_SYNC_MIRRORED_ONLY` (on) |
| L-1 | `611689f` | review | A submission begins the heap sync after its write-watch asking (they waited for each other every submission) | `VICTORY_SYNC_AFTER_ASK` (on) |
| H-1, C6 | `c6cb3f1` | review | Ranges in the title's placeholder reservations are not asked of the kernel: refused askings 375 -> 6 a frame, kernel askings 5.6 -> 4.4 ms | `VICTORY_PLACEHOLDER_LIST` (on) |
| SH-3 | `31f9f23` | review | The thread counter (A8) gives partial host waves their threads from the top of the group: right for any number of them | |
| | `d272db6` | ours | A shader whose cache entry cannot be used (file held, os error 32) is translated without it, not dropped for the run | |
| PL-1 | `49e760e` | review | The slow list keeps what the driver last took and forgets what is quick now: 1,890 -> 177 entries | `VICTORY_SLOW_BY_DRIVER` (on) |
| RC-1 | `837d693` | review | Placed textures found through a cache of the recording thread's own; a lock skipped for textures a list has seen | `VICTORY_PLACED_CACHE` (on) |
| M-2, T-2 | `a16ccc4` | review | Staging buffers from blocks of 16 MB, not 64: 704 -> 240 MB of staging blocks | `VICTORY_STAGING_BLOCK_MB` (16) |
| M-3 | `489c32b` | review | Spare send memory no submission took for 10 s is let go | `VICTORY_SEND_SPARE_S` (10) |
| L-3 | `cf018a3` | review | The helpers a submission joins can run above normal or at highest | `VICTORY_HELPER_PRIORITY` (off) |
| RL-1 | `1061aef` | review | The echo check of landed pages reads title memory once | `VICTORY_ECHO_ONE_PASS` (on) |
| M-1 | `42dedd6` | review | Idle host lists that waited more than 30 s are let go, 256 kept | `VICTORY_LIST_IDLE_S` (30) |
| SP-2 | `a4c4b08` | review | `CopyMemoryToMemoryX` deferred as a buffer copy (keeps the submission's asking); within the noise, so off | `VICTORY_MEMORY_COPY_STEP` (off) |
| | `e63f668` | ours | Game saves: an old version that cannot be removed no longer fails the save ("COULDN'T AUTOSAVE") | |
| A8 | `833b766` | regiumlepidi 854f57f (by hand) | Console lanes in groups of several host waves take their threads from a group counter | `VICTORY_THREAD_TICKET` (on) |
| Q3 | `dc39878` | ours | `VICTORY_NAN_SCRUB=3`: an infinity becomes +-64512, not 0 (off; see below) | `VICTORY_NAN_SCRUB` |
| | `c9b458c` | ours | The asking line says how long refused askings took | (diagnostics) |
| | `83877f6` | ours | `watch-run.ps1` reads a log's size through an open handle (a listing's size lags) | |

### Measured

In one run each, phases with VICTORY_AB, median ms a frame, on minus off within a cycle:
- mirrored-only heap sync -0.1 to -0.8; sync after the asking: no difference of its own; all three of D-1, L-1, H-1
  -0.1 to -0.7;
- placed-texture cache: -0.1 to -1.0, about -0.4 on average;
- echo check in one pass -0.17; `VICTORY_SYNC_IN_PLACE` +0.21 and `VICTORY_SYNC_FINE` -0.09 (both stay off);
- a queue of touched card copies for `card_dirty` (review CC-2): -0.05, so it was not kept.

Memory: staging blocks 704 -> 240 MB; private memory when measuring starts about 19.95-20.1 GB against 20.5-21.2 GB in
the runs before.

All of it together against `2f28be5` (4 pairs of 120 s; the PC was in use during the last two and a half pairs):
private memory when measuring starts **-700 MB (95% interval -940 to -459)**, 20.7 to 20.1 GB; fps +0.6 (-1.3 to
2.6), the undisturbed first pair 20.0 against 19.8; preparing -3.0 ms (-8.9 to 3.0); no warning only the new build has;
frames at the same moments alike but at the world's first seconds (the old build's black frame of the fade, as in
every run) and once at the end (the autosave message below).

### Found

- **COULDN'T AUTOSAVE.** The title's timed autosave, about two minutes into the world, failed in every 120-second run
  whose saves lay under %LOCALAPPDATA% (both builds, and once the night before); 60-second runs ended before it. An old
  save version's folder is held open by something inside the title's process while it runs (removed at once after
  the run); removing it was part of the next save and failed it. Fixed (`e63f668`); checked over three autosaves.

- The library grew to 733 MB in the tests of this batch (a test of `VICTORY_NAN_SCRUB=3` and the pipelines A8 made
  again were stored beside the default ones); runs load only what they draw with.
- `VICTORY_NAN_SCRUB=3` at exactly 1,080 lines: the railings are no longer black, but white blocks showed on a window
  at night in a run with 644 pipelines still to make: not settled; 1,079 lines stays the default.
- The 14 compute pipelines the host refuses with E_INVALIDARG at every start predate this batch (14 before and after).
- Translator tests that run shaders on the card (36) fail here for want of a Shader Model 6.6 device in the test
  process (no Agility SDK beside the test executables), with and without these changes; the other 247 pass.

## The list's easy items, second pass (2026-11-28)

The list is section 3 of the session report of 2026-11-28 (codes: X xcl, N NVIDIA and D3D12, O operating system,
P profiling, Q picture, R RAM, S stutter, with the older A-G). Easiest and lowest-risk first, one commit each;
picked commits keep their authors and name their sources.

| Item | Commit | From | What it does | Switch (default) |
|---|---|---|---|---|
| X4 | `00fee86` | ours (idea: xcl 7881dbc) | BCPack: the first BC7 dictionary entry keeps its first index; it read its indices one place early (`[1, 0, ..]` for the stored `[2, 1, ..]`), and blocks predicted from it inherited that | |
| N1 | `1833edf` | ours | "host capabilities": the D3D12 features and Windows settings the switches depend on | |
| O2 | `e38178d` | ours | The title's `SetThreadGroupAffinity` masks logged; `none` leaves them unset | `VICTORY_TITLE_AFFINITY` (as the title asks) |
| P1 | `fc7fe07` | ours | The busiest threads every sixth memory line: cores, name or start, priority, processors | `VICTORY_THREAD_METER` (on, diagnostics) |
| X14 | `236d523` | ours (idea: xcl pso_async) | A pipeline worker a draw waits for runs at normal priority until it is done | `VICTORY_PIPELINE_BOOST` (on) |
| R5 | `ea4ec27` | ours | The process heap's free pages given back every so many seconds | `VICTORY_HEAP_TRIM_S` (0: never) |
| X13 | `c9ae205` | ours (finding: xcl issues 2403, 2590) | A warning when the pipeline library nears NVIDIA's shader-code heap (about 448-512 MB) | |
| Q5 | `af62622` | ours | Each kind of sampler filtering the title asks for, logged once | (diagnostics) |
| C1 | `1c4a0dc` | Grein (SrGoes/victory d0c5fe0, by hand) | Landed lists reset and retired objects dropped on a reaper thread | `VICTORY_REAPER` (on) |
| C14 | `66033b6` | readmet3xt-lab 19720fe | A submission's bookkeeping kept for the next one; its spans found in one walk | |
| Q2 | `8ad236c` | ours | The interface plane filtered by its alpha when scaled down (no dark fringes) | `VICTORY_PLANE_WEIGHTED` (on) |
| X15 | `e869dcc` | ours | A warning when a direct dispatch asks for more than 65,535 groups (the fold is made only if a run needs it) | |
| P2 | `560ef62` | ours | The reaper and the helpers' spin switch inside one run (`VICTORY_AB`) | (diagnostics) |
| | `190cf88` | ours | `ab.ps1`: git's and cargo's progress on stderr no longer stops it when its output is redirected | |

### Measured

RTX 5070, Series S 1080p, `scripts\ab.ps1`, 60 s runs once no pipeline is left to make.

This batch against `724b8ba` (4 pairs): **+1.5 fps (95% interval 0.9 to 2.1)**, 18.4 to 19.8 median; preparing
-1.0 ms (-1.4 to -0.5); lowest 5% +1.1 (-1.2 to 3.4); private memory the same; no new warnings; frames at the same
moments as alike as two runs of one build.

In one run with `VICTORY_AB=10,VICTORY_REAPER,VICTORY_WIDE_SPIN,VICTORY_ASYNC_SUBMIT` (240 s, all eight combinations,
three cycles; median ms a frame in the world, cycle by cycle):

| | cycle 1 | cycle 2 | cycle 3 |
|---|---|---|---|
| all off | 53.1 | 55.6 | 64.5 |
| reaper | 52.3 | 52.5 | 61.4 |
| helpers' spin | 54.5 | 55.5 | 64.3 |
| async submission | 51.3 | 52.5 | 54.4 |
| async submission and reaper | 51.2 | 52.0 | 54.2 |

The same switch across launches tells otherwise: `VICTORY_ASYNC_SUBMIT=1` against off (same build, 4 pairs) 0.0 fps
(-0.6 to 0.7), preparing -3.3 ms (-3.9 to -2.6) but about 1 GB more private memory (708 to 1,282 MB), and only with it
"no free dynamic descriptor slots" and draws dropped for it (list item K2: rejected as a default). Switched on in the
middle of a run it finds the descriptor heap and the lines in flight as the run without it left them: phases of one
run suit switches that do not change how much is held in flight.

`VICTORY_TITLE_AFFINITY=none` against the title's masks (same build, 4 pairs): -0.1 fps (-0.5 to 0.2), CPU the same.
All ten launches were in the low CPU state; the high state has not been seen since `eff5f2e`.

### Found

- The title pins its threads (Ryzen 7 7700, 16 logical processors): eight job threads at "highest" on processors
  0-7, five on 8-12, its main thread at time-critical on 8-12, another time-critical thread alone on 13, the rest on
  0-13; 14 and 15 are left to the system, as on the console. The thread that most likely submits (time-critical,
  0-13) is the busiest at about 0.8 cores; the five on 8-12 about 0.6 each.
- On the RTX 5070 under Windows 10 19044 with SDK 620: GPU upload heaps **no** (`VICTORY_SEND_BAR`,
  `VICTORY_WINDOWS_BAR_MB` and the card keep-awake's mapped buffer fall back here), enhanced barriers yes, existing
  heaps yes, hardware GPU scheduling not set.
- After rebuilds that leave the shader translator alone every pipeline comes from the library (made 0 of 3,883):
  no stable launcher is needed (S1). The library is 488 MB.
- The title's samplers ask for anisotropy 1, 2, 4, 8 and 16, and plain trilinear: it picks per sampler, so no
  override (Q5).

### Looked at, not done

- S3 (warm before every launch): `victory warm --used` knows what it made by the translator's source fingerprint,
  not what the library holds, so after any edit of the translator it made all 4,700 pipelines again (10 minutes
  and more before the title started) while the library already had them. `play-nvidia.ps1 -Warm` stays a step by hand.
- N6 (spin on fences): the submitting thread waits 0 ms a frame for the card here; the relay thread waits.
- C3 (shadow::exact in shards): views that need a copy of their own bytes are asked for 1.4 times a frame here
  (9,300 in the profile behind it).
- C14's other half (a7b8667, lists left open for the next reset): needs list fields this tree lacks.
- E4 (pooled upload buffers): about 4 a frame wait to be resident here, 0.4 ms in all.
- E2 (idle list trims): for 16 GB PCs and `VICTORY_THIN`.
- N7/X12 (residency priority): VRAM is at 6.6 of 11.2 GB here; for an 8 GB card.
- RT2 (box expansion in the ray test): rays miss on NVIDIA (`VICTORY_BVH_MISS=1`); for AMD with the builder on.
- The helpers' spin (`VICTORY_WIDE_SPIN`): no effect in the run above.
- K2 (`VICTORY_ASYNC_SUBMIT=1` without `VICTORY_THIN`): see Measured; it stays off.

## Progress you can see (2026-11-28)

- Runtime: the console window's title says what it is doing: "making the host
  device", then every 5 s the frame rate, time a frame, draws, and the pipelines
  still being made. `VICTORY_CONSOLE_TITLE=0` leaves the title alone.
- Scripts: `ab.ps1` shows a progress bar for its phases (build, cache copy,
  pipelines made ahead, warm-ups, pair n of m), and `autotest.ps1` one for its run
  (waiting for the world, pipelines still being made, seconds measured).
- Looked at, not taken: xcl's (`nvidia-dev`) preparation screen, drawn with GDI in
  the game's own window before the swap chain exists and before the title starts;
  much more invasive than a status line for the same information.
- Found along the way: the runtime already has `VICTORY_AB=<seconds>,<switch>..`
  (`crates/victory-gpu/src/ab.rs`), which switches the switches that call
  `ab::pick` back and forth inside one run and logs each phase's frame times: the
  in-process A/B the testing list asked for, for the switches wired to it
  (`VICTORY_SYNC_IN_PLACE`, `VICTORY_SYNC_FINE`, `VICTORY_JOIN_PARTS`,
  `VICTORY_METER_THREAD`).

## Easy items of medium risk from the list (2026-11-28)

The two items rated easy with medium risk (E/M), each A/B'd on the same build
with its switch (RTX 5070, Series S 1080p, 3 alternating pairs of 60 s).

### DirectStorage workers sized to physical cores (B11)

- Commit: `cba740e` (Key, upstream pull request 1044, 0bba762)
- Files: `crates/victory-hle/src/modules/dstorage.rs`, `Cargo.toml`
- The pool reads, inflates and unpacks in parallel; it ran one worker per logical
  processor (16 here) beside the submitting thread and the copies. Now one per
  physical core (8), or `VICTORY_DSTORAGE_WORKERS=<n>`.
- Fixed in the port: the source read each processor record's length at offset 0
  (its `Relationship`, 0 for a core), so it always fell back to half the logical
  processors (8 here, by luck); `Size` is at offset 4. A test checks the count.
- Measured against `VICTORY_DSTORAGE_WORKERS=16`: CPU a frame −9 ms (95% interval
  −15.6 to −2.4), fps +0.2 (−0.4 to 0.7), memory the same. Time to the world was
  too spread out (52-108 s) to show an effect on loading either way.

### Title copies make due again only the textures they write (C11), opt-in

- Commits: `34ff37e` (FernandoHaeser/ztrx eea590f, by hand), `95a6bb4`
- Files: `crates/victory-gpu/src/host.rs`, `inplace.rs`
- `Batch::title_written` made every texture of the submission due again at each of
  the ~13,000 copies into title memory a frame. With `VICTORY_COPY_OVERLAP=1`, a
  copy makes due again only the textures whose memory it overlaps, and those over
  the other views of its pages: this tree shows the same physical pages at
  several addresses, which the source's address test alone would miss
  (`inplace::other_views`; all textures when a page is in more than 64 views).
- Measured against `=0`: +0.1 fps (−1.1 to 1.2), −8 ms CPU a frame (−42 to 26),
  frames at the same moments alike. No measurable gain, and a missed texture would
  show stale, so it is off by default.

## Series S at 1080p: the start-up crash fixed, and the new default (2026-11-28)

- Commits: `0202004` (the fix), `6db1bb8` (the launcher default), `b8d129e` (docs)
- Files: `crates/victory-loader/src/hooks.rs`, `windows.rs`, `scripts/play-nvidia.ps1`
- Problem: Series S at render scale 1.0 stopped at a breakpoint (`int 3`,
  0x80000003) about 7 s after the host device was made, on a 12 GB card too. Two
  of the title's own memory budgets were too small for render scales above
  Series S's own (up to 0.667):
  - its allocation wrapper (image `+0x4fac3c0`) failed a 1 MiB block at 64 KiB
    alignment and called the out-of-memory handler (`+0x2219620`), which breaks.
    The title's pools come from a budget table in `.rdata` (`+0x6186250` Series S,
    `+0x61862a0` Series X: a total and its pools, u64 bytes); its third pool is
    1,277 MB on Series S and 2,199 MB on Series X;
  - with that pool larger, the title asserted at `+0x2473e88`: 432 MB in use
    against a budget chosen in code at `+0x1d488ac` (297 MB on Series S, 710 MB on
    Series X).
- Fix: `VICTORY_SERIES_S_POOLS=targets` gives Series S that pool and that budget at
  Series X's sizes (the total grown by as much); `=x` gives it Series X's whole row
  (about 0.7 GB more private memory, not needed). Checked against the 1.0.2.1
  hash, Series X's row and the exact bytes, like the other title patches.
- Default: `play-nvidia.ps1` starts Series S at `-Resolution 1080` and sets the
  patch whenever the Series S scale is above 0.667. 1080 is drawn 1,079 lines
  high (render scale 0.999): drawn exactly 1,080 high (1.0 or 0.9999), foreground
  railings were solid black. The title then leaves infinities in a colour target,
  and the NaN scrub (`VICTORY_NAN_SCRUB=1`, which also clears infinities) makes them
  0. With the scrub off they were right, and at 0.999 and 0.9 they are right with
  it on (frames compared at the same seconds after the world mark).
- Measured (RTX 5070, 31 GB): the world after 52-93 s, 18.3-18.9 fps (540p was
  about 18: the CPU is the limit), no exceptions in five runs, about 20.6-21.0 GB
  private memory against about 18.0 GB at 540p.
- Not tested: 720p (0.667, where the patch is not set), 16 GB PCs at 1080p (the
  extra 3 GB may be too much there: use `-Resolution 720` or `540`), a gameplay
  route at 1080p.

## Easy, low-risk items from the list (2026-11-28)

Every item rated easy and low-risk (E/L) on the research list, one commit each.
Picked commits keep their authors and name their sources; where a source had
to be adapted, its message says how. Nothing here changes the picture.

| Item | Commit | From | What it does | Switch (default) |
|---|---|---|---|---|
| B12 | `567974d` | harrisotiropoulos-jpg (trustno1-coder pull request 81) | The pipeline library is saved at most every 180 s while pipelines are still being made, and every 600 s while the PC is short of memory (a local check with trustno1's thresholds stands in for its `residency` module) | `VICTORY_LIBRARY_SAVE_BUSY_S` (180; 20 as before) |
| B13 | `0616998`, `bc9e697` | ours | autotest closes the title as its close button does (the library is saved on the way out) and takes its frames through `VICTORY_CAPTURE_TRIGGER` at set seconds outside the measured window | `VICTORY_CAPTURE_TRIGGER`, `VICTORY_CAPTURE_POWERS_UNTIL` |
| B9 | `ae3defa` | ours | Thin LTO for release and diag builds (build time unchanged here) | |
| B10 | `9c5162c`, `96450e7` | ours | mimalloc as an option for the runtime's own heap; off by default (see below) | `VICTORY_ALLOCATOR=mimalloc` (off) |
| C10 | `c9ce659` | notquiteog d305c18, ec3bd56 | Objects let go are queued per thread, not in one locked list | `VICTORY_RETIRE_SHARDS` (on) |
| C2 | `f6d10a7` | PiloteCode ad64182 | Card copies with nothing to send are passed over by their mark alone | `VICTORY_CARD_DIRTY_FLAGS` (on) |
| C8 | `c6817de` | Dastano 2218714 | Card-step fills next to each other are read by one copy | `VICTORY_HEAVY_CARD_RUNS` (on) |
| C9, C4 | `12398e0` | Dastano 37c75f2 (its `host.rs` half needs code we lack) | Refreshes that copy nothing, and ranges asked ahead, found by binary search; ZigZagBoi1's change for C4 did the same and was dropped | `VICTORY_REFRESH_SKIP` (on) |
| C13 | `e7991d1` | readmet3xt-lab 769fe52, 96dfd9b | Heap-record sync in place, spans' lock spared, finer jobs. Measured only on AMD | `VICTORY_SYNC_IN_PLACE`, `VICTORY_SPANS_QUICK`, `VICTORY_SYNC_FINE` (off) |
| B8 | `8895bc6` | readmet3xt-lab 8c1fa5d, 2de963d | Helpers woken only for the jobs there are; the texture queue sorted outside its lock | |
| A12 | `7c21c45` | beloooo (Belobug) e942896, by hand | Card memory by address counted right; array views of held copies show the right levels | |
| B6 | `150b39d`, `2fae3b5`, `0cf9607` | Esteban Viera 74eda3b, ca7e76a, c9ce62f | Cheaper per-draw map hashing; the early texture pass's frame looked at before swapping; placed texture sizes without filler words | |
| B7 | `ae7d01e`, `364923a` | Pavel ee0338a; FADZIII deee2d4 (its keep part) | A list keeps each object once; descriptor slots take a reference only when they view another resource | |
| C7 | `1ae1a27` | Henrique Bueno aaf98d7 | Dynamic descriptor slots searched a word at a time | |
| B3 | `73a3aa6`, `570541d` | ours; f36a0fc (its meter half) | Memory map walked every 60th memory line (was 6th); the frame meter's lines written on a thread of ours | `VICTORY_METER_THREAD` (on) |
| B4 | `0981acd` | Esteban Viera a96549d | DirectStorage walls-trace list kept only with the trace; compressed bytes let go once inflated | |
| B5 | `9943a3c` | Esteban Viera (cool_fox pull request 47) | Title memory reads zero only the bytes no run covers | |
| D1 | `ec581a7` | Gooseman (NitricAcidDev) c9c31c7 | The guards' lock is spun on for 200 µs before sleeping | `VICTORY_GUARD_SPIN` (200) |
| E3 | `d8e4d51`, `01a104d` | welisonzika14-jpg df6447c; soldsawn (pull request 5) e3da461 | The idle snapshot pool let go; texture read scratch capped at 32 MiB a thread; a heap's buffer ranges live and die with the heap | |

Not done, and why:
- **A10** (`!reserved` for levels on demand, ZigZagBoi1): in our tree it
  would switch levels on demand on, and when the card has no room that drops levels
  a draw samples (our own `tiles.rs` test shows it). Not picture-neutral.
- **C12** (threads off the title's processors, Biskwit): it moves only threads that
  exist with `VICTORY_THIN=1`, which the launchers turn off.
- **A3** (`VICTORY_BVH_MISS=0` against the late banding): tested separately below.

### Measured

RTX 5070, Series S 540p, the default launcher set, `scripts\ab.ps1` (60 s runs
measured once no pipeline is left to make, alternating, warm caches).

This batch against `4dc8595` (5 pairs, the process heap):

| | paired mean (95% interval) |
|---|---|
| fps | +0.3 (−0.4 to 1.0) |
| fps, lowest 5% | +1.0 (−0.4 to 2.4) |
| ms/frame p95 | −3.7 (−8.9 to 1.5) |
| preparing ms | −1.4 (−2.9 to 0.1) |
| cores busy | +0.3 (0.0 to 0.7) |
| private MB at start | −56 (−213 to 102) |
| private MB a minute | −40 (−113 to 34) |

Within noise: the gains the source forks measured do not show above this setup's
spread of about 0.5 fps, and nothing got worse. No warning kind is new, and the
frames match. The fixes among them (card memory counted right, array views,
destroyed heaps no longer keeping their copies) count on their own.

mimalloc, on the same build against the process heap (3 pairs each):
+0.5 fps (0.0 to 1.0) and 2.5 ms less preparing (1.3 to 3.8), but 1,068 MB more
private memory (942 to 1,194). With `MIMALLOC_PURGE_DELAY=0` and
`MIMALLOC_ARENA_EAGER_COMMIT=0` still 1,095 MB more and no fps gain. So it is an
opt-in.

The guards' lock spin (D1), on the same build against `VICTORY_GUARD_SPIN=0`
(3 pairs): +1.0 fps (−1.3 to 3.2), CPU a frame −4 ms (−53 to 45); cores busy
+0.4 (−0.2 to 0.9), in step with the frames. Kept on.

### Notes for whoever builds this

- Adding the mimalloc crate changed `Cargo.lock`, which is part of the shader
  translator's fingerprint (`crates/victory-gpu/build.rs`): the first launch
  translates every shader again and makes its pipelines anew, once.
- After any rebuild of `victory.exe`, the first launch made about 900 early
  pipelines again (NVIDIA's own cache did not serve them for the new executable),
  for several minutes; the next launch of the same build was ready at once.
  autotest waits for that and `ab.ps1` warms each build first.
- `ab.ps1` builds a commit in `%TEMP%\victory-ab-target\<sha>`: in
  `%LOCALAPPDATA%\victory\ab` the build failed every time with os error 32 (files
  rustc had just written held open by something else).

## Faster, fairer testing (2026-11-28)

An A/B on 2026-11-27 took about three hours, less than half of it measuring.
Where the time went, and what changed:

| Cost | Seen | Change |
|---|---|---|
| A new build measured while it still built pipelines | 450-800 queued in the world for several launches, about 50% more CPU, a slower-looking build | `autotest.ps1` measures once the queue is empty (`fc79c3b`); `play-nvidia.ps1 -Warm` makes the known pipelines offline, about 7 a second instead of 0.2 (`b60deab`) |
| Making the host device | 4 s to 2.5 min, worst late in a series of launches, in every build | NVIDIA's shader cache was 37 GB, its index for `target\diag\victory.exe` 16 GB. With its files moved aside: 0.2-0.9 s in all 13 launches since |
| The intro video | about 15 s a launch | `VICTORY_SKIP_BINK` (`85dcaae`, below), set by `autotest.ps1` |
| Long holds and windows | 20 s world hold, 120 s measured | 10 s and 60 s by default |
| Comparing by hand | greps over 3.7 MB logs | `summary.json`, `warnings.txt` and `scripts/ab.ps1` (`520f3e7`) |

### Skip the title's Bink movies (`VICTORY_SKIP_BINK`)

- Commit: `85dcaae` (C-GDev, fxceless/victory-fork pull request 613; idea from
  XCL pull request 1053; carried by CuteBooty/victory-8gb and trustno1-coder
  e31f474)
- Files: `crates/victory-hle/src/modules/bink.rs`, `apps/victory/src/run.rs`
- `=1` skips the movies that play once, `=all` the looping ones too. The title's
  Bink DLL still opens each movie; the player-loop exports are wrapped, put a
  skipped movie on its last frame and return without decoding, so the title's
  own end-of-movie check ends it. Off by default.
- Two simpler ways failed here, for other forks to avoid: `BinkOpenWithOptions`
  returning null leaves the title on a black screen for good, and `BinkGoto` to
  the last frame right after the open crashes inside the title's Bink DLL.
- Tested: RTX 5070, Series S, 5 launches with it. The 3840x2160, 450-frame movie
  is logged as skipped each time and the start screen follows. Without it, about
  15 s of the movie precede the start screen. The time to the first world frame
  still varies by 0-20 s from two other causes: when the title first takes input,
  and a loading screen after the start menu that some runs have.

### `autotest.ps1`: measured once ready

- Commit: `fc79c3b`
- Waits after the world until the pipeline queue the frame lines report is empty
  twice (`-ReadyTimeout`, 300 s), else reports "warming". Reports the host
  device time, CPU a frame and cores busy, private memory and its growth,
  pipelines queued, and writes `summary.json` and `warnings.txt`. Sets
  `VICTORY_PIPELINE_BOOK=1` (`-NoBook`) and `VICTORY_SKIP_BINK=1`
  (`-WatchIntro`). `-Root` runs another clone's build and launcher.

### `ab.ps1`: two builds, one report

- Commit: `520f3e7`
- Worktree and diag build per commit, a copy of the player's cache per build,
  warm-up, alternating pairs until the paired 95% interval of the fps difference
  leaves 0 out (2-5 pairs), `report.md` with medians, paired differences,
  warnings only one build has, and frames paired by time with their difference.
- First use, `eff5f2e` against this tree (warm, RTX 5070, Series S, 60 s
  runs): new faster by 6.2 fps (95% interval 1.1 to 11.3) over 2 pairs; p95
  62 ms against 107; 7.6 cores busy against 12.3 (the old build ran in its
  high-CPU state). About 25 minutes, 455 s of it a one-time warm of 2,248
  pipelines.

Not tried: an A/B in one process switching settings back and forth, which would
remove launch time and the between-launch CPU states for settings; and frame
replay for renderer changes.

## Settings, picture and leak fixes from other forks (2026-11-27)

One batch, measured as a whole against `eff5f2e` (below). Picked commits keep
their authors and name their source (`git cherry-pick -x`); where a pick needed
changes here, its message says so.

### Launcher defaults

- Commit: `e885010`
- Files: `scripts/play-nvidia.ps1`
- `VICTORY_CARD_BUFFERS_MIN_KB=64`, `VICTORY_CARD_BUFFERS_MB=2048` (were
  `MIN_MB=1`, `MB=1536`): memory compares on the card for every title buffer
  of 64 KiB or more. In the Tier 1 A/B (43 runs) about 15-20% more frames in
  the same CPU state, with the same picture and VRAM.
- `VICTORY_TEXTURE_NO_WAIT=0` in every set, not only `-Quality`: the fix for
  rainbow, pixelated skin, with no measurable frame-rate cost.
- `VICTORY_D3D12_DRED=faults`: device-removed data records the faulting address
  only, no breadcrumbs on every submission.
- Rejected in the same A/B, not changed: `VICTORY_THIN=1` (washes the scene out
  on NVIDIA), `BURY_LAG=16`, `SNAPSHOT_POOL=64`, `PIPELINE_WORKERS=4`,
  `WINDOW_KB`; `KEEP_FREED=0` trades RAM for CPU. `CARD_AWAKE=0` and
  `MEMORY_MAP=0` were within noise.

### Picture and correctness fixes

| Commit | From | What it fixes |
|---|---|---|
| `c9f2812` | saintXzero 40aa02a | Cached descriptor tables kept the half-bit view override: 16-bit views read through a cached table were made without it |
| `9aaa621` | edsuuu | The room kept on the card for render targets follows their peak plus a quarter (384 MB to 3 GB) once the world has drawn 300 frames. `VICTORY_CARD_ROOM_FOR_TARGETS_MB` still fixes it. The old build had 2 pipelines refused for lack of memory per run, this batch none. |
| `bd5b69f` | edsuuu | A slot still showing a texture 120 frames after its swap was lost is made again from its new view (`VICTORY_KEPT_SWEEP`, `=0` counts only). 4-18 slots repaired per run here. |
| `34f106d` | exotiquee 96fc904 (trustno1-coder pull request 72) | Indirect list budget 2^27 to 2^30: large indirect lists were clamped |
| `9b7e7bd` | KyleS98 0b568e5 (trustno1-coder pull request 69) | Static samplers reach the host in the same order in every launch (`pipeline/samplers.rs`, `static-samplers.txt`). **The first launch drops the pipeline library once.** |
| `0064cf8` | DoubleGhosty e7a40a4 (cool_fox) | SDWA 16-bit sign extension and BC7 mode rotation |
| `9a9e725` | lhnizdo 32aceeb (upstream 2462) | No typed unordered view in a format the host cannot store to (B5G5R5A1 removed the device on NVIDIA). Adapted: `typed_store()` from cool_fox e19543d. |
| `7933758` | cccw c9f654e (upstream 1320) | A split submission's lists give their descriptor tables' slots back |
| `46d6ab5` | DoubleGhosty 6d813b4 (cool_fox) | Interface-plane upload barrier; overwritten host copies are retired. Its thin-LTO `Cargo.toml` hunk was left out. |
| `ed5066a` | cccw 94f35b7 (upstream 1336) | The texture a placed view aliases is pinned while its copy is recorded (use after free). Needed `object::add_ref_alive` from cool_fox 28ebb28. |
| `727522b` | Matsvey Makushenka 3f858d0 (upstream 2449) | A null constant-buffer description writes a null view. The source commit had a stray `<<<<<<< HEAD` line, removed here. |
| `a989003` | 13e600d (upstream 2493) | f16 inline constants in the whole-wave `v_add_f16` simulation |
| `6ed726f` | Dmitrii 87ed9d3 (upstream 2186) | Full-width unsigned integer conversions round once |
| `4171f46` | denkencar-sketch 2ae8a6e (upstream 2301) | A pipeline stream's shader bytecode is read unaligned. Its test was adapted as in cool_fox e19543d. |
| `5731be4` | superboynick caec503 | The unused LOD slot of an array texture size query is left undefined |
| `e2489f6` | simon0302010 1febfd8 | One back edge per loop header in the shader translator |
| `b34407c`, `ffbd0c2` | whiteh4cker-tr bb46747, 6efeeee (VIctory_sm86) | A list upload arena falls back to the blocks a request needs, in halving steps, and makes its reservations outside its lock (a null upload late in a run crashed the title's ray builder) |

### Leak fix

- Commit: `be12cdd` (tuffn3ss ca45cfb, victory-plus; its README hunk left out)
- Placed-view shapes no longer key on the stack filler and padding the title
  leaves in unused words (resource words 1 and 13, the view's padding and the
  union words its dimension does not use; checked against D3D12's layouts, so no
  view changes). Indirect notes are trimmed when a list is cleared, the placed
  raw descriptions are capped at 65,536, and 2 idle 64 MB staging blocks are
  kept instead of 8. `VICTORY_PLACED_FILLER=1` restores the old keys.
  `VICTORY_HEAP_SAMPLE=<KiB>` (diagnostics) logs who holds the heap.

### Measured

One PC: Windows 10 IoT Enterprise LTSC 21H2 (19044), Ryzen 7 7700, 31 GB RAM,
RTX 5070 12 GB, diag builds with the Agility SDK 620. `scripts/autotest.ps1`
with the default launcher set (Series S, 540p, no Smooth Motion),
`VICTORY_NO_WATCHDOG=1`, an existing save, no input in the world. Each build had
its own cache: the old one the player's, the new one a copy of it.

After the new build's pipeline library was rebuilt (see below), alternating
150 s runs:

| | `eff5f2e` | this batch |
|---|---|---|
| fps, median | 14.7, 14.1 | 17.3, 18.6 |
| CPU a frame, all threads | 495, 530 ms | 472, 429 ms |
| private memory when measuring starts | 19.5, 19.0 GB | 18.1, 17.9 GB |
| ms/frame p95 | 92, 85 | 72, 106 (a slow start, see below) |
| pipelines refused by the host | 14 (2 for lack of memory) | 14 (12 in earlier runs) |

Earlier alternating 120 s runs, with the new build still rebuilding its
library: 11.3-13.2 fps (old) against 14.2-14.9 (new) once past its first two
launches. One 420 s run each: 13.3 against 15.0 fps; private memory 18.8 to
20.9 GB (old) against 18.1 to 20.0 GB (new). Memory still grows by about 0.25
GB a minute in both.

Frames at the same moments of the opening scene matched in geometry, textures
and light. No errors, panics or device losses in any run.

The one-time cost: after `9b7e7bd` and the shader changes, the new build loaded
314 of about 4,700 pipelines from its library at first and built 2,715. In the
next launches it still had 450-800 pipelines queued in the world, built at
about 0.2 a second while the title ran (that used about 50% more CPU in those
runs). Once the driver's disk cache held them, one session finished them at
about 3 a second.

Not tested: AMD cards; 16 GB PCs; a gameplay route with input; Windows 11.

Also seen: making the host device (`D3D12CreateDevice`) took 4 to 158 s, in
both builds alike, more often late in a series of launches. NVIDIA's shader
cache here is 37 GB, its index for `target\diag\victory.exe` 16 GB.

## Looked at, not changed

Candidates from the same review that were left alone, with the reason.

- **Late-submission checks run twice** (`crates/victory-gpu/src/host.rs`
  `late_blocked`, `relay_wait`; `host/card_steps.rs` `card_steps`). The second
  `blocked_by` scan, and the scan done while holding the `LINE` lock, look
  redundant. Reusing the first answer is only safe if the line's written ranges
  can only shrink between the two checks, and that was not confirmed. A stale
  answer can make a submission wait for every flight (`settle`) where it would
  have gone on. This needs a profile to show it is worth the change.
- **Comparison samplers inferred from the compare field**
  (`crates/victory-gpu/src/sampler.rs`). Any compare function from 2 to 7 makes
  a host comparison sampler. If titles set less-or-equal on plain samplers, a
  plain sample through one is undefined. Count `CreateSamplerX` descriptions with
  compare 4 that shaders sample without a comparison before changing anything.
  Guessing the other way breaks shadows.
