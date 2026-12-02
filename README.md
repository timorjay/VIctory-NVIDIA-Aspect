<a id="readme-top"></a>
<h1 align="center">VIctory NVIDIA Aspect</h1>

<p align="center"><b>A Windows compatibility layer that runs Xbox Series X|S titles, from your own files, natively on NVIDIA graphics cards.</b></p>

<p align="center">
  <img alt="Platform" src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4?logo=windows&logoColor=white">
  <img alt="Graphics" src="https://img.shields.io/badge/GPU-NVIDIA%20RTX-76B900?logo=nvidia&logoColor=white">
  <img alt="Rust toolchain" src="https://img.shields.io/badge/rust-1.98.1-orange?logo=rust">
</p>

<p align="center">
  <a href="#for-users">For users</a> ·
  <a href="#for-developers">For developers</a> ·
  <a href="docs/settings.md">Settings</a> ·
  <a href="CHANGES.md">Changes</a> ·
  <a href="#credits">Credits</a>
</p>

> [!NOTE]
> This repository contains no game files, code or assets. You need your own copy of each title you run. The project
> is not affiliated with or endorsed by Microsoft or by any title's developer or publisher.

# For users

## What this is

VIctory NVIDIA Aspect is an experimental build of [VIctory](https://github.com/Marvisak/VIctory) that runs Xbox
Series X|S titles, from files you own, on a Windows PC. It implements the console's system services, Direct3D 12 and
shader translation for titles in general; its few title-specific patches check the executable's bytes first and leave
any other title alone. This build is tuned for NVIDIA cards: it draws everything on them and runs fastest there.

> [!IMPORTANT]
> Compatibility differs from title to title. Most testing, tuning and the measurements below so far come from one
> title; others may not start, or may start with missing or wrong pictures. Reports of other titles are welcome.

- **It draws the whole picture on NVIDIA**, with menus, subtitles, video and the second interface plane.
- **It runs titles with their Series S settings at 1080p by default**: the most-tested title runs at about 19-22 fps
  on an RTX 5070 (as of November 29, 2026)
- **One script starts everything**, with simple options for quality, resolution and graphics card.
- **It works on Windows 10 and 11.**

## What you need

- Windows 11, or Windows 10 22H2 or LTSC 2021 (run `winver` to check).
- An NVIDIA RTX graphics card with a current driver, and an x64 processor with AVX2.
- 16 GB of RAM at least; 32 GB is better.
- Your own copy of an Xbox Series X|S title's files, in a folder outside this one.
- To build it: [Rust](https://rustup.rs), and Visual Studio's **Desktop development with C++** tools (they include
  the Windows SDK).

## How to use it

1. **Download it.** On [this repository's page](https://github.com/Aspect12/VIctory-NVIDIA-Aspect), click the green
   **Code** button, then **Download ZIP**.
2. **Extract it.** Right-click the ZIP, choose **Extract All**, and extract it to a short path such as `C:\VIctory`
   (not inside OneDrive). You get a folder named `VIctory-NVIDIA-Aspect-main`.
3. **Make your settings file.** In that folder, copy `victory.example.toml` and paste it in the same folder, then
   rename the copy to `victory.toml`. Open `victory.toml` in Notepad and set `game_dir` under `[paths]` to the folder
   with the title's files.
4. **Open PowerShell in that folder.** Click File Explorer's address bar, type `powershell` and press Enter. Run the
   commands below in that window.
5. **Windows 10 only:** If you are on Windows 10, get the Direct3D 12 runtime it needs; otherwise, skip this step:
   ```powershell
   cargo xtask agility
   ```
6. **Build it** (the first build takes a few minutes):
   ```powershell
   cargo build --locked --profile diag -p victory --features diagnostics
   ```
7. **Play.** Use the full path of the title's executable:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\play-nvidia.ps1 -Exe 'D:\Games\Example\game.exe'
   ```
   (`-ExecutionPolicy Bypass` lets this one script run; Windows blocks scripts from downloaded files otherwise.)

The first time a title reaches a new place, it pauses briefly while its shaders are made; later visits are smooth.

To update, download and extract the new ZIP the same way, copy your `victory.toml` into the new folder, and build
again (step 6).

### Options

Add these to the `play-nvidia.ps1` line, after the `-Exe 'D:\Games\Example\game.exe'` part:

| Option | When to use it |
| --- | --- |
| `-Quality` | Faces or bodies look wrong (slower: about 13 fps instead of 20). |
| `-Resolution 720` | You have 16 GB of RAM, or want more speed: draws the world at 720p (480 and 540 also work). |
| `-NoSmoothMotion` | Turns off NVIDIA Smooth Motion's generated frames, to see the real frame rate. |
| `-Adapter 5070` | Your PC has multiple graphics cards: picks one by part of its name. |

### Button prompts

In the most-tested title (other titles keep their own prompts), with a PlayStation controller (DualShock 4, DualSense
or DualSense Edge) connected when the title starts, the HUD and menus show its buttons: cross, circle, square and triangle, L1, L2, R1 and R2, and the touchpad. Otherwise they show
the title's own Xbox buttons. The controller works over USB or Bluetooth without Steam Input or DS4Windows. Choose
with `VICTORY_PROMPTS`, added to the `play-nvidia.ps1` line as `-More @{VICTORY_PROMPTS='playstation'}`:

| Value | Prompts |
| --- | --- |
| `auto` (default) | PlayStation if a PlayStation controller is connected when the title first shows a prompt (a few seconds after the start), even beside an Xbox controller; else Xbox. |
| `playstation` | PlayStation, with or without a controller. |
| `xbox` | The title's own, untouched. |

The choice is made once per start: connect the controller (or wake it, over Bluetooth) before starting the title, or
use `playstation`. With DS4Windows hiding the controller (HidHide), `auto` sees only the Xbox one: use
`playstation`. With a PlayStation controller connected but an Xbox one in your hands, use `xbox`. Settings, Controls
still shows the Xbox controller picture. The title's files are not changed. The PlayStation symbols are Kenney's [Input Prompts](https://kenney.nl/assets/input-prompts) (CC0).

### If something goes wrong

| Problem | Try this |
| --- | --- |
| "Running scripts is disabled on this system" | Start the title with the whole command in step 7, including `powershell -ExecutionPolicy Bypass -File`. |
| It cannot find your title, or `victory.toml` | Check the file is named `victory.toml`, not `victory.toml.txt` or `victory.example - Copy.toml` (in File Explorer, **View**, then **File name extensions**, shows the full name). |
| An error about Shader Model 6.5 | Do step 5, then build again (step 6). |
| Black loading screens or missing faces | Add `-Quality -Resolution 720 -NoSmoothMotion`. |
| A long wait before anything shows | Your NVIDIA shader cache may be very large: close the title and move the files out of `%LOCALAPPDATA%\NVIDIA\DXCache`. |
| The frame rate falls over time | Add `-Resolution 720` or `540` to use less memory. |

Known issues in the most-tested title: some dim rooms look darker and some windows look hazy (its ray tracing cannot run on NVIDIA),
fast camera turns smear a little, and the first run after an update stutters while shaders are made again.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

# For developers

> [!IMPORTANT]
> This fork of VIctory is primarily meant to be cherry-picked and cannibalized by other projects, for faster
> development and iteration, rather than to be used on its own. Each change is one commit with a detailed message
> and its measurements, credited to its source, and listed in [CHANGES.md](CHANGES.md); most new behaviour has a
> `VICTORY_*` switch to turn it off, so it can be compared on any tree.

## What it changes

The tree is [VIctory](https://github.com/Marvisak/VIctory) with the NVIDIA tuning of
[trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA), the work of
[avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX), and fixes from many other forks. The main
changes for NVIDIA:

- **No skipped draws.** NVIDIA caps the shader-visible view heap at 1,000,000 views, below what a large title asks for;
  the dynamic descriptor pool can now take half of it (`VICTORY_DYNAMIC_SLOTS`), where 1,100-4,800 tables a frame
  were refused before.
- **Series S at 1080p.** The Series S profile with a pinned render scale (0.999: drawn 1,079 lines high), a title's
  own temporal upscaler instead of FSR, and Series X memory budgets above Series S's own scales.
- **Interface plane.** The second present plane (menus, subtitles, 4K) is laid over the title's picture (`VICTORY_COMPOSE`).
- **Integer views.** 16-bit values passed through integer views are read as integers (animated faces depended on it).
- **Ray tracing off where it breaks the picture.** The structure builder cannot run on NVIDIA; ray walks end at the
  root (`VICTORY_BVH_MISS`) and the passes that turned misses into white haze are skipped.
- **CPU and memory work** on the submission, the write watch, host copies and recording, each measured in a title.

Every change, setting and measurement: [docs/settings.md](docs/settings.md). One commit each, with how it was tested:
[CHANGES.md](CHANGES.md).

## Build and run

```powershell
cargo xtask agility                                      # Windows 10: app-local D3D12 Agility SDK 1.620.2
cargo build --locked --profile diag -p victory --features diagnostics
.\target\diag\victory.exe config                         # resolved paths; "app-local SDK 620" on Windows 10
.\scripts\play-nvidia.ps1 -Exe 'D:\Games\Example\game.exe' -NoSmoothMotion
```

The `diag` profile with the `diagnostics` feature is the build the launchers expect. The baseline for tests and
screenshots is the launcher's default: Series S at 1080p, without `-Quality`.

| Launcher option | What it does |
| --- | --- |
| *(none)* | Series S at 1080p (`VICTORY_RENDER_SCALE=0.999`), Smooth Motion through `victory_sm.exe` |
| `-Quality` | `VICTORY_RELAY=1`, `VICTORY_CARD_STEPS=0`: no stretched bodies, about 7 fps slower |
| `-Resolution <h>` | World height: 480, 540, 720 or 1080 on Series S; up to 2160 with `-SeriesX` |
| `-SeriesX` | Series X profile: 4K output, 1080p world |
| `-NoSmoothMotion` | Starts `victory.exe` itself; measure with this |
| `-Adapter <name or #n>` | Picks the card (`VICTORY_ADAPTER`) |
| `-Overlay` | The run's numbers at the top left of the picture (`VICTORY_OVERLAY=1`, off by default): card, sizes, fps and 1 % low, ms a frame, draws and those dropped, pipelines still being made, CPU, GPU load, video memory and RAM, in two columns of anti-aliased letters (Consolas, drawn by Windows) laid over the scene without a box, over a soft shadow (`VICTORY_OVERLAY_SHADOW=0`: none) |
| `-More @{NAME='value'}` | Any other setting; the launcher clears other `VICTORY_*` variables left in the window |
| `-Warm` | Makes the pipelines earlier runs used before starting (`victory warm --used`) |

Cache and saves default to `%LOCALAPPDATA%\victory\cache` and `%LOCALAPPDATA%\victory\data`; `VICTORY_CONFIG`,
`VICTORY_GAME_DIR`, `VICTORY_CACHE_DIR` and `VICTORY_DATA_DIR` override `victory.toml`. Keep game files, caches,
dumps and saves out of Git ([docs/asset-policy.md](docs/asset-policy.md)).

## Windows 10 setup

Windows 10's own Direct3D 12 runtime can stop at Shader Model 6.5, and VIctory needs 6.6 for direct descriptor heap
indexing. `cargo xtask agility` downloads Microsoft's
[D3D12 Agility SDK](https://devblogs.microsoft.com/directx/gettingstarted-dx12agility/) `Microsoft.Direct3D.D3D12`
1.620.2 from NuGet, checks its SHA-512 and puts the x64 DLLs in `target\diag\D3D12\` (and `debug`, `release`),
without administrator rights. Keep the `D3D12` folder next to the executable, and rebuild an executable made before
installing the SDK. It is optional on Windows 11. Tested in game on Windows 10 LTSC 2021 (19044) with an RTX 5070.

From [rorodev6/victory](https://github.com/rorodev6/victory/commit/bdd68c2), based on
[domints' Agility SDK change](https://github.com/fxceless/victory-fork/pull/402).

## Testing and measuring

- `scripts\autotest.ps1` gets the title to the world from a copy of your save, waits until no pipeline is left to
  make, measures and writes `summary.txt`/`summary.json` (exit code 0 for a good run).
- `scripts\ab.ps1 -Old <commit> -New .` builds both sides in worktrees and alternates runs until the fps difference
  is clear, then writes `report.md` (fps, CPU, memory, warnings only one side has, frames side by side).
- In one run, `VICTORY_AB=<seconds>,<switch>,...` cycles switches through every combination. Use phases of about
  23 s: 30 s phases lined up with a cycle in the title's scene here and biased the comparison.
- `VICTORY_PROFILE=<from>,<to>,<ms>,<file>` samples the busiest threads' stacks.

Details: [docs/testing.md](docs/testing.md). What to record in a report: [NVIDIA-TESTING.md](NVIDIA-TESTING.md).
Coding agents: [AGENTS.md](AGENTS.md).

## Performance and known issues

On an RTX 5070 at the default (Series S, 1080p) the most-tested title runs at about 17-19 fps and holds about 20 GB of private
memory (Windows 11 with a Ryzen 7 9800X3D; Windows 10 LTSC 2021 with a Ryzen 7 7700). The CPU preparing each frame is
the limit, not the card: a profile puts a third of its busiest threads in our descriptor binding (mostly for
indirect draws) and about a tenth in our submission.

- Without the ray-tracing structure builder, bounced light is lost: some dim rooms are darker, and sunlit windows can
  turn the common room beige and hazy.
- Fast camera moves smear (a title's temporal upscaler at this frame rate).
- With the default relay settings skinned bodies can stretch for a frame; `-Quality` avoids it.
- Textures can appear late while a title streams; the first run with a new driver or build stutters.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Shader Model 6.5, or `D3D12_ERROR_INVALID_REDIST` | The Agility SDK layout: `victory.exe config`, and the `D3D12` folder next to the executable. |
| A white 3D scene with the HUD showing | The diagnostics build and `play-nvidia.ps1` (`VICTORY_THIN=0`). Report the GPU, driver, command and where it turns white. |
| Minutes before anything shows | A very large `%LOCALAPPDATA%\NVIDIA\DXCache` slows making the device (37 GB took up to 2.5 min here). |
| Falling fps, high VRAM, or `0x8007000E` | The card named in the log, dedicated and shared GPU memory, a lower `-Resolution`. |

## Documentation

| Document | What is in it |
| --- | --- |
| [docs/settings.md](docs/settings.md) | Every change and setting, resolutions, multiple cards, what was measured |
| [docs/testing.md](docs/testing.md) | `autotest.ps1`, `ab.ps1` and `watch-run.ps1` |
| [NVIDIA-TESTING.md](NVIDIA-TESTING.md) | How to measure and report a run |
| [CHANGES.md](CHANGES.md) | Each change, one commit each, with how it was tested and what was tried and left out |
| [AGENTS.md](AGENTS.md) | A guide for coding agents working on this tree |
| [docs/architecture.md](docs/architecture.md) | How the runtime is put together |
| [docs/findings.md](docs/findings.md) | What the 7900 XTX fork learned, with measurements |

<p align="right">(<a href="#readme-top">back to top</a>)</p>

# Credits

This is a tree of other people's work with more on top. The history is kept: commits taken from elsewhere keep
their author, and ports name their source's author. `git shortlog -sn` lists every author.

**Code in this tree**, by cherry-pick, merge or port:

| Repository | What came from it |
| --- | --- |
| [Marvisak/VIctory](https://github.com/Marvisak/VIctory) | The compatibility layer itself: loader, runtime services, Direct3D 12 back end, shader recompiler; ideas from pull requests 2848, 3265 and 3275 |
| [trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA) | The NVIDIA base, launch scripts and RTX 5070 benchmarks |
| [avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX) | Threading, the write relay, card fills, the copy queue, texture read-back, frame record and replay |
| [fxceless/victory-fork](https://github.com/fxceless/victory-fork) | Many pull requests: the Series S interface plane (Tissma95), moving faces (tippythetaidum), marked constant buffers (GamingRipperDoc), pipeline job recovery (Filip722), skipping Bink movies (C-GDev), the Agility SDK change (domints) |
| [rorodev6/victory](https://github.com/rorodev6/victory) and [rorodev6/victory-nvidia-megafork](https://github.com/rorodev6/victory-nvidia-megafork) | The Windows 10 Agility SDK setup, and the repository this one started from |
| ZigZagBoi1 | Title patches for render scale, the own upscaler and the watchdog (through victory-perf); a window lock fix by zys |
| [DexNom/VIctory](https://github.com/DexNom/VIctory) | Ray-tracing fixes, cube gradients, sparse textures |
| [Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD) | The ambient light idea, pipeline workers, work by romainhedouin |
| [FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY) | Fixes carried through the 7900 XTX fork |
| [myokex/victory-amd](https://github.com/myokex/victory-amd) | The guard over every view of a page (with Spexivus, joroyt and tightfall), Joshua Odom's reads into title memory |
| [SrGoes/victory](https://github.com/SrGoes/victory) | The reaper thread (Grein) |
| [tuffn3ss/victory-plus](https://github.com/tuffn3ss/victory-plus) | Placed-view shapes without filler words, heap sampling |
| edsuuu | The kept-slot sweep, render-target room by peak |
| [CuteBooty/victory-8gb](https://github.com/CuteBooty/victory-8gb) | Fixes carried for 8 GB cards, including skipping Bink movies |
| [Quat3rnion/victory-xasync-payload](https://github.com/Quat3rnion/victory-xasync-payload) | XAsync task payloads for nonnegative results (merged pull request 520) |
| [stellarr-studio/kelvaroq](https://github.com/stellarr-studio/kelvaroq) | The first piece of parallel card compares (its patch 0009) |
| Kajcsi | Placed copies out of refresh batches, heap-pass slots once (Pyxasis) |
| [tiadiff/VIctory-NVIDIA-LowStutter](https://github.com/tiadiff/VIctory-NVIDIA-LowStutter) | Heap ranges kept by part |
| readmet3xt-lab, regiumlepidi, KyleS98, Geckomacabre, cxy0072019-sketch | A submission's bookkeeping kept and heap records in place; console lanes in groups; static sampler order; texture read-back |

**Ideas, measurements and code that was tried** (ported by hand, or tried and left out with the reason in
[CHANGES.md](CHANGES.md)):
[kylepelham/El1xr](https://github.com/kylepelham/El1xr),
TaynanGT,
[spaghetih/victory-sley-fork](https://github.com/spaghetih/victory-sley-fork),
zm0kiemedia,
Linox-IDK/LNX-victory, and another project (no longer public), where the retail
executable's boot was first worked through.

**Read only:** [XCL](https://github.com/xcl-dev/xcl) (GPL-2.0-only), for how titles behave under another
layer; none of its code is here.

This fork's changes were made with [Claude Code](https://claude.com/claude-code).

# License

GPL-3.0-or-later, same as VIctory. See [LICENSE](LICENSE); the one file it does not cover is named in
[docs/asset-policy.md](docs/asset-policy.md).

<p align="right">(<a href="#readme-top">back to top</a>)</p>
