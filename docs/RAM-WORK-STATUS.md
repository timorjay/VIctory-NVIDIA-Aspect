# RAM-WORK on the PC: findings so far and status (2026-11-29)

**Status: paused, not merged into `main`.** RAM-WORK ran on Windows and in the title for the first time. At its
defaults it is not an improvement: the frame rate is the same as `main`, and memory is not lower. Its switches that
could save memory (all off by default) are not measured yet. Read [RAM-WORK-HANDOFF.md](RAM-WORK-HANDOFF.md) first for
what the branch adds.

PC: RTX 5070, Ryzen 7 7700, 31 GB, Windows 10 19044, Agility SDK 620. The title ran at the baseline, Series S 1080p,
from a copy of the same save, with `VICTORY_PIPELINE_BOOK=0`.

## What this branch holds now

`main` at `be95ffd` is merged in, with no conflicts (`08467be`). Its commits since `5ce2ca0` are not on `origin/main`
yet:
- the profiler's unwind fixes (`bacb00c`, `3d83073`);
- `VICTORY_PAD_CLOSE_US` (`956c847`);
- the table view diagnostics (`2fcaf09`);
- `VICTORY_DEFERRED_POOL`, on (`cdf6873`, `b92288d`);
- `VICTORY_LIST_HOLDS`, off (`be95ffd`).

Merging this branch into `main` is a fast-forward while `main` stays at `be95ffd`.

`CPU-WORK-2` also has `main` at `be95ffd` merged in. Merging both branches into `main` will meet only their own
differences.

## Checks

- **Licence:** the two changes "after XCL" are this tree's own code on XCL's ideas, with no code copied from XCL (which
  is GPL-2): the shader cache buffer kept (`98df5dd`) and the fullest-block placement (`f2ede51`).
- **Build:** the diag build gives 7 warnings, as before.
- **Tests (`cargo test --workspace`):** everything passes but the environment's failures, which `main` has too:
  36 shader tests and `depth_bounds_pipeline_loads_and_filters_draws` find no SM 6.6 device in a test process here.
  The tests that had only been compiled pass on Windows:
  - `pool::` (11);
  - `shader_cache` (2, including `decode_owned` on the same bytes);
  - `host::send` (4, including the thin copy's arena cover);
  - `victory-pipeline` (8, including the parted cache key).
- **In the title at its defaults:**
  - a 180 s run: 20.3 fps, no errors, exceptions or device losses;
  - in the A/B below: no warning `main` does not have.

## The branch at its defaults against `main`

`ab.ps1`, `be95ffd` against the merge, 3 pairs of 300 s. Only the shader cache changes and `VICTORY_POOL_FULLEST`
(on) act.

| | `main` | RAM-WORK | Paired difference (95%) |
|---|---|---|---|
| fps (median) | 20.8 | 21.1 | +0.7 (-2.7 to 4.1): none |
| fps, lowest 5 % | 14.1 | 14.8 | +0.3 (-1.2 to 1.7) |
| preparing ms | 35.0 | 34.6 | -0.2 (-2.7 to 2.2) |
| private MB at the start of measuring | 19,679 | 19,955 | **+287 (+111 to +462)** |
| private MB a minute | 494 | 516 | +17 (-288 to 322) |
| texture blocks (card), "memory in blocks" | 4,096 / 4,224 / 4,544 | 4,224 / 4,480 / 4,800 | not lower |
| their staging (PC) | 128 / 144 / 240 | 208 / 224 / 240 | not lower |

- **fps:** the same. One `main` run started slowly (world at 144 s, 19.6 fps). The other two pairs match within 0.2
  fps.
- **Memory:** higher in all three pairs, not lower. That is within the ~300 MB that launches vary by (section 1 of
  the handoff), so it is not shown to be a loss either. It is no saving.
- **The likely cause is `VICTORY_POOL_FULLEST`,** the only change at the defaults that changes how memory is laid
  out. Filling the fullest block first leaves the blocks made ahead empty for longer, and they count as held.
  **Not confirmed:** the next step is the same build with `VICTORY_POOL_FULLEST=0`.

## What the thin copies have to give here

Read from the new line at the defaults (180 s run, in the world), "CPU sides of the host copies in the card's memory":
- title buffers: 170 MB no shader was declared to write, 775 MB shaders write;
- windows: 0 MB, since `VICTORY_CARD_WINDOWS_MB` is off by default.

So **`VICTORY_CARD_THIN=buffers` can take off at most 170 MB**, below the launches' spread, and it is the change with
picture risk. The larger case is windows: the handoff measured them at 3,552 MB of 5,400 MB shared in one run. They
reach the card only with `VICTORY_CARD_WINDOWS_MB` (then thin with `VICTORY_CARD_THIN=1`) or with
`VICTORY_WINDOWS_BAR_MB=auto`.

## Not measured yet

Every RAM-WORK switch is read once at start, so each needs runs of its own, not `VICTORY_AB`:

| Setting | What it could give | First look |
|---|---|---|
| `VICTORY_POOL_FULLEST=0` | Whether the pool change is the +287 MB | 3 pairs against the default |
| `VICTORY_CARD_THIN=buffers` | At most 170 MB less RAM | One run: the "CPU sides" line's "not kept" MB, "read out of title memory by the sends" near 0, captures |
| `VICTORY_CARD_WINDOWS_MB=1024` with `VICTORY_CARD_THIN=1` | Up to 1 GB of windows out of the PC's memory, onto the card | One run each, with and without `CARD_THIN`: the line's windows "not kept", shared GPU memory, peak VRAM, texture refusals, captures |
| `VICTORY_WINDOWS_BAR_MB=auto` | Windows in CPU-mapped card memory, up to 3,072 MiB | One run. The start of the log says whether the upload heap exists on Windows 10 19044; without it nothing changes |

## When this is picked up again

1. **One 300 s run for each of the four settings above** (about 35 minutes). Within one run the memory lines are
   exact, unlike fps between launches, so this shows which settings move memory at all.
2. **A 3-pair A/B, with captures,** only for a setting that shows a real saving with the frame rate intact. Before any
   default, run the checks of the handoff's section 3, step 6: `VICTORY_D3D12_DEBUG=1`, a long run, and a cold start.
3. **If `VICTORY_POOL_FULLEST` is the +287 MB,** turn it off by default (or drop it) before merging.
4. **Merge into `main`** (a fast-forward from here). This page and the handoff go with the merge. What stays goes into
   `CHANGES.md` and [settings.md](settings.md).
