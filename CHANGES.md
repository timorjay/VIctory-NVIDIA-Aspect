# Changes for other forks

Small fixes made in this fork, one commit each, so other VIctory forks can
cherry-pick or adapt them. Each entry names its commit, the files it touches
and how it was checked. Most entries list the work that still needs an
in-game run before the change counts as measured.

To take a fix: `git cherry-pick <commit>` from this repository, or copy the
diff by hand where the surrounding code has diverged.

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
