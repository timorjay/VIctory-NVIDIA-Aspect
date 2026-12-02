# Testing without anyone at the keyboard

`scripts\autotest.ps1` starts the title, gets it to the world and measures it, with
no one pressing anything:

```powershell
.\scripts\autotest.ps1 -Exe 'D:\Games\Example\game.exe' -Quality -Captures
```

It copies your saves to a new folder outside the clone and runs on the copy, so your
own saves are never written (the title autosaves). Enter, the A button, is pressed
every 3 seconds until the world is shown (`-WorldSeconds`, 10 by default), then no
more keys. It then waits until no host pipeline is left to make: a build that is
still filling its pipeline library runs its compiler threads beside the game, which
made a new build look slower and use more CPU than it does. A run that has not got
there after `-ReadyTimeout` seconds (300) is measured anyway and reported as
"warming". It measures for `-Seconds` (60), ends the title and writes to the output
folder:
- `summary.txt`: how long the host device took, the time to the world and to ready;
  median and lowest-5% fps, median and p95 ms per frame; preparing and GPU time; CPU
  time a frame on all threads and the cores that keeps busy; private memory at the
  start and end and its growth per minute; pipelines still queued; errors, crashes,
  panics, device losses and DirectStorage failures;
- `summary.json`: the same numbers for scripts;
- `warnings.txt`: each kind of warning and error the log has, with its count.

The exit code is 0 for a run that reached the world and lasted, and 1 otherwise.
`-Captures` saves the frames shown as PNG files, interface included (powers of two
and every 150th). The intro video is skipped (`VICTORY_SKIP_BINK=1`, about 15 s;
`-WatchIntro` plays it). The title's pipelines are written down (`VICTORY_PIPELINE_BOOK=1`; `-NoBook` turns that off), so
that `play-nvidia.ps1 -Warm` (`victory warm --used` with the launcher's settings) can
make them ahead of the first run of a new build.

`-Build release` runs `targeteleaseictory.exe` instead of the diagnostics build,
to see what the diagnostics build itself costs. Build it with
`cargo build --release -p victory --features harness`: `harness` brings the scripted
keys, the world mark and `VICTORY_SKIP_PIPELINES` without the rest of diagnostics.
Its summary has no CPU, memory or capture lines. Measured here (RTX 5070, Ryzen 7
7700), release was about 3-4% faster than diagnostics (19.3 → 20.1 fps over three
alternated pairs), so measurements stay on the diagnostics build.

To compare two builds, `scripts\ab.ps1` runs both through `autotest.ps1`:

```powershell
.\scripts\ab.ps1 -Exe 'D:\Games\Example\game.exe' -Old origin/main -New .
```

`-Old` and `-New` are commits, or `.` for this clone as it is built now.
`-OldMore` and `-NewMore` add settings to one side, so one build can be compared
under two settings (`-Old . -New . -NewMore @{VICTORY_ALLOCATOR='mimalloc'}`). A commit gets
a worktree and a diagnostics build under `%LOCALAPPDATA%\victory\ab`, made once and
kept, and each build gets its own copy of your cache, so a build that changes the
shaders does not overwrite yours. Each build is warmed up first, then the runs
alternate (old new, new old, ...) for `-MinPairs` to `-MaxPairs` pairs (2 to 5): it
stops as soon as the 95% interval of the paired fps difference leaves 0 out. The
report (`report.md` in the run folder) has the verdict, each measure's paired
difference, every run, the kinds of warnings only one build logs, and the captured
frames of both builds at the same time after the first world frame, with how far
apart they are.

It needs a save that has been through the first start. A new save stops at the
title's legal terms, which you accept yourself; the script never clicks through
them. The player stands where the save left them: it does not walk a route.

`scripts\watch-run.ps1` watches such runs and prints a line only when one looks
stuck: the title runs but its log stops growing (STALL), the same while it keeps a
core busy (SPIN), nothing has run or changed for 15 minutes (QUIET, a step of
`ab.ps1` that does not end), or the title ended before its summary was written
(GONE); plus a heartbeat every 10 minutes. It only reads.

The parts can be used on their own in a diagnostics build:
- `VICTORY_KEYS` presses keys at set times.
- `VICTORY_KEYS_UNTIL_WORLD=<seconds>` stops those keys once every frame has run 500
  draws or more for that long, and logs "the world is shown".
- `VICTORY_CAPTURE` saves the frames as shown.

`-Overlay` (on `play-nvidia.ps1`, `autotest.ps1` and `ab.ps1`; `VICTORY_OVERLAY=1`
in any build) writes the run's numbers at the top left of the picture, made again
once a second, a line each with a dim label and its value: VINA with the build and
time since the start (light blue), the card, the output and window sizes, the
render scale and upscaler asked for, fps (red below 30) with the 1 % low, ms a
frame with the longest frame, draws a frame with the host pipelines still being
made (the "being made" count of the frame line, which autotest waits on), under
them the draws dropped without a host pipeline (red while any are), the process's
and the system's CPU use, the submitting thread's preparing and waiting times, the
card's 3D load (this process and all), the card's memory in use of the system's
budget (`VRAM used / budget GB`), the process's memory of the PC's (`RAM used /
total GB`: the private working set, as Task Manager's "Memory" column, where
Windows gives it, else the working set) and the A/B keys. The letters are Consolas
in bold, anti-aliased, drawn once by Windows (GDI) at a size that follows the
picture's height (19 pixels at 1080p) and laid over the scene without a box or
outline; light inks read on dark and busy scenes, less well on a bright sky. It is
off by default and then makes and records nothing; on, a thread of its own (lowest
priority) reads and lays out the numbers once a second, and each present draws one
blended rectangle of about 470 x 330 pixels (1080p) over the swap chain's buffer,
in which only the letters' pixels change. `VICTORY_OVERLAY_COUNTERS=0` leaves out
Windows' GPU counters (the 3D load), whose collection walks every process's
engines. The saved frames are read before the text is laid on, so captures and the
A/B frame comparison never show it. While the numbers panel (`VICTORY_PANEL`, F3)
is shown, the overlay leaves it the corner.

For what to record in a report, see the [NVIDIA testing guide](../NVIDIA-TESTING.md).
