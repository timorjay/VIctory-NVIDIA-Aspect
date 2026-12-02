//! The overlay's own thread ("victory-overlay", at the lowest priority):
//! what the box shows beside the frame meter's numbers, read each time a
//! present hands it new numbers (once a second), and the box painted from
//! them (see `overlay.rs`). Nothing here runs on the presenting thread.
//!
//! Each hand costs a few cheap system calls (the process's and the system's
//! processor times and memory, the card's memory as `Host::video_memory`
//! asks it, the window's size) and one look at the process's threads
//! (`crate::threadmeter::look`: a snapshot of the system's threads, and a
//! handle with three queries for each of ours), unless
//! `VICTORY_OVERLAY_COUNTERS=0` one collection of Windows' counters of the
//! card's engines and memory (`counters.rs`), then the painting of some
//! 57,000 dots.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::core::Interface;
use windows_sys::Win32::Foundation::FILETIME;

use super::counters::{self, Counters};
use super::{Hand, Painted, Sampled, dots, rows};

/// Frames' times kept for the 1 % low, in ms: the last 10 s.
const RECENT_MS: f64 = 10_000.0;

/// Starts the overlay's thread, which paints a box into `painted` for each
/// hand it is sent; `None` if it could not be made (then there is no box).
pub(super) fn start(painted: Arc<Mutex<Option<Painted>>>) -> Option<Sender<Hand>> {
    let (to, from) = std::sync::mpsc::channel();
    match std::thread::Builder::new()
        .name("victory-overlay".into())
        .spawn(move || run(&from, &painted))
    {
        Ok(_) => Some(to),
        Err(e) => {
            tracing::warn!(error = %e, "the overlay (VICTORY_OVERLAY) has no thread of its own: no box");
            None
        }
    }
}

/// The thread: a box for each hand, until the presenter goes.
fn run(from: &Receiver<Hand>, painted: &Mutex<Option<Painted>>) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
    // SAFETY: our own thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
    let mut reader = Reader::new();
    while let Ok(mut hand) = from.recv() {
        // Behind (the thread did not run for a while): the newest numbers,
        // with every present's time.
        while let Ok(mut newer) = from.try_recv() {
            hand.times.append(&mut newer.times);
            newer.times = std::mem::take(&mut hand.times);
            hand = newer;
        }
        let frames = reader.frames(&hand.times);
        let sampled = reader.read(hand.window);
        let rows = rows(&hand.numbers, hand.output, frames, &sampled);
        let fresh = Painted {
            dots: dots(&rows),
            rows: rows.len() as u32,
        };
        *painted.lock().unwrap_or_else(|e| e.into_inner()) = Some(fresh);
    }
}

/// What the thread keeps between looks.
struct Reader {
    /// The card's name, its own memory's size and its luid, read once.
    card: Option<(String, u64, (i32, u32))>,
    /// Windows' counters of the card's load and memory (`None`: off, or
    /// not to be had).
    counters: Option<Counters>,
    /// The logical processors of all groups.
    logical: u32,
    /// `VICTORY_RENDER_SCALE` (0.2 to 1, as the loader takes it) and
    /// `VICTORY_OWN_UPSCALER`, read once.
    scale: Option<f64>,
    own_upscaler: bool,
    /// At the last look: the process's processor time, the system's idle
    /// time and its idle and busy time (100 ns units), and when.
    cpu: Option<([u64; 3], Instant)>,
    /// At the last look: each thread's cycles, and the time stamp counter.
    threads: Option<(HashMap<u32, u64>, u64)>,
    /// The frames' times of the last [`RECENT_MS`], ms.
    recent: VecDeque<f32>,
}

impl Reader {
    fn new() -> Reader {
        use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};
        // SAFETY: a plain query.
        let logical = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
        let card = card();
        let counters = card
            .as_ref()
            .filter(|_| counters::on())
            .and_then(|&(_, _, luid)| Counters::new(luid));
        Reader {
            card,
            counters,
            logical,
            scale: std::env::var("VICTORY_RENDER_SCALE")
                .ok()
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| (0.2..=1.0).contains(v)),
            own_upscaler: std::env::var_os("VICTORY_OWN_UPSCALER").is_some_and(|v| v != "0"),
            cpu: None,
            threads: None,
            recent: VecDeque::new(),
        }
    }

    /// The 1 % low as a rate and the longest of `times` (ms), with `times`
    /// added to the recent frames.
    fn frames(&mut self, times: &[f32]) -> (f64, f64) {
        keep_recent(&mut self.recent, times);
        let longest = times.iter().copied().fold(0.0f32, f32::max);
        (low(self.recent.iter().copied()), f64::from(longest))
    }

    /// What the box shows beside the frame meter's numbers, now; `window`
    /// the presenter's.
    fn read(&mut self, window: isize) -> Sampled {
        let host = crate::host::host();
        let process = process_times();
        let (gpu, card_used) = self.counters.as_mut().map_or((None, None), Counters::read);
        Sampled {
            up: process.map_or(0, |(created, _)| now().saturating_sub(created) / 10_000_000),
            card: self.card.as_ref().map(|c| c.0.clone()).unwrap_or_default(),
            window: client(window),
            scale: self.scale,
            own_upscaler: self.own_upscaler,
            cpu: self.cpu(process.map(|p| p.1)),
            busiest: self.busiest(),
            gpu,
            video: host.and_then(|h| h.video_memory()),
            card_memory: (card_used, self.card.as_ref().map(|c| c.1)),
            ram: ram(),
        }
    }

    /// The process's processor time since the last look as cores' worth,
    /// the logical processors, and the share of the system's that was busy;
    /// `busy` the process's time so far. `None` at the first look.
    fn cpu(&mut self, busy: Option<u64>) -> Option<(f64, u32, f64)> {
        let (idle, all) = system_times()?;
        let now = [busy?, idle, all];
        let at = Instant::now();
        let (then, when) = self.cpu.replace((now, at))?;
        let wall = (at - when).as_secs_f64() * 1e7;
        let all = now[2].saturating_sub(then[2]);
        if wall <= 0.0 || all == 0 {
            return None;
        }
        let ours = now[0].saturating_sub(then[0]) as f64 / wall;
        let busy = 1.0 - now[1].saturating_sub(then[1]) as f64 / all as f64;
        Some((ours, self.logical, busy))
    }

    /// The three threads that used the most processor time since the last
    /// look, by name or start, with their cores' worth (as the thread
    /// meter's line counts it: cycles over the time stamp counter's ticks).
    fn busiest(&mut self) -> Vec<(String, f64)> {
        let Some((now, about)) = crate::threadmeter::look() else {
            return Vec::new();
        };
        // SAFETY: reads the time stamp counter.
        let tsc = unsafe { std::arch::x86_64::_rdtsc() };
        let mut busy: Vec<(f64, u32)> = match &self.threads {
            Some((before, then)) => {
                let span = tsc.saturating_sub(*then).max(1) as f64;
                now.iter()
                    .map(|(id, &cycles)| (cycles.saturating_sub(before.get(id).copied().unwrap_or(0)) as f64 / span, *id))
                    .collect()
            }
            None => Vec::new(),
        };
        self.threads = Some((now, tsc));
        busy.sort_by(|a, b| b.0.total_cmp(&a.0));
        busy.into_iter()
            .take(3)
            .map(|(cores, id)| {
                let name = about.get(&id).map_or_else(|| format!("thread {id}"), |a| a.0.clone());
                (name, cores)
            })
            .collect()
    }
}

/// `times` (ms) added to `recent`, and the oldest dropped while the rest
/// still spans [`RECENT_MS`] (one is always kept).
fn keep_recent(recent: &mut VecDeque<f32>, times: &[f32]) {
    recent.extend(times.iter().copied());
    let mut sum: f64 = recent.iter().map(|&t| f64::from(t)).sum();
    while recent.len() > 1 {
        let Some(&oldest) = recent.front() else { break };
        if sum - f64::from(oldest) < RECENT_MS {
            break;
        }
        sum -= f64::from(oldest);
        recent.pop_front();
    }
}

/// The 1 % low of frames' `times` (ms) as a rate: the mean of the slowest
/// 1 % of them (at least one), as frames a second; 0 without frames.
fn low(times: impl Iterator<Item = f32>) -> f64 {
    let mut times: Vec<f32> = times.collect();
    if times.is_empty() {
        return 0.0;
    }
    times.sort_by(|a, b| b.total_cmp(a));
    let n = (times.len() / 100).max(1);
    let mean = times[..n].iter().map(|&t| f64::from(t)).sum::<f64>() / n as f64;
    if mean > 0.0 { 1000.0 / mean } else { 0.0 }
}

/// A file time as 100 ns units.
fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// The system's time now, as 100 ns units since 1601.
fn now() -> u64 {
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    let mut now = FILETIME::default();
    // SAFETY: into a structure of ours.
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    ticks(now)
}

/// When the process was made (as [`now`] counts) and its processor time so
/// far, kernel and user (100 ns units).
fn process_times() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: our own process, into structures of ours.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) } != 0;
    ok.then_some((ticks(created), ticks(kernel) + ticks(user)))
}

/// The system's idle time so far over all processors, and its idle and
/// busy time (the kernel's time counts the idle time too), 100 ns units.
fn system_times() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
    // SAFETY: into structures of ours.
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } != 0;
    ok.then_some((ticks(idle), ticks(kernel) + ticks(user)))
}

/// The process's working set and private bytes, the PC's memory in use and
/// its size.
fn ram() -> Option<[u64; 4]> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut process = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let mut system = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process, into structures of the sizes given.
    let ok = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut process).cast(), process.cb) != 0
            && GlobalMemoryStatusEx(&mut system) != 0
    };
    ok.then_some([
        process.WorkingSetSize as u64,
        process.PrivateUsage as u64,
        system.ullTotalPhys.saturating_sub(system.ullAvailPhys),
        system.ullTotalPhys,
    ])
}

/// The inside of `window` in pixels (`None`: no such window).
fn client(window: isize) -> Option<(u32, u32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    let mut rect = RECT::default();
    // SAFETY: a window handle (one that is gone fails the call; asking does
    // not wait for the window's thread), into a structure of ours.
    let ok = unsafe { GetClientRect(window as *mut core::ffi::c_void, &mut rect) } != 0;
    ok.then_some(((rect.right - rect.left).max(0) as u32, (rect.bottom - rect.top).max(0) as u32))
}

/// The host device's card: its name, the size of its own memory and its
/// luid (high and low parts).
fn card() -> Option<(String, u64, (i32, u32))> {
    let adapter = crate::host::host()?.adapter.as_ref()?;
    // SAFETY: a plain query.
    let desc = unsafe { adapter.cast::<IDXGIAdapter1>().ok()?.GetDesc1() }.ok()?;
    let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..len]).trim().to_owned();
    let luid = (desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
    Some((name, desc.DedicatedVideoMemory as u64, luid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_one_percent_low_is_the_slowest_frames_as_a_rate() {
        assert_eq!(low(std::iter::empty()), 0.0);
        assert_eq!(low([0.0f32].into_iter()), 0.0);
        // Under 200 frames: the slowest one.
        assert_eq!(low([20.0f32, 50.0, 25.0].into_iter()), 20.0);
        // 300 frames of 20 ms and three of 100: the mean of the slowest three.
        let times = std::iter::repeat_n(20.0f32, 300).chain([100.0, 100.0, 100.0]);
        assert_eq!(low(times), 10.0);
    }

    #[test]
    fn the_last_ten_seconds_are_kept() {
        let mut recent = VecDeque::new();
        keep_recent(&mut recent, &[1000.0; 8]);
        assert_eq!(recent.len(), 8);
        keep_recent(&mut recent, &[1000.0; 4]);
        assert_eq!(recent.len(), 10, "ten seconds' worth");
        keep_recent(&mut recent, &[20_000.0]);
        assert_eq!(recent.len(), 1, "one frame longer than all: kept alone");
        keep_recent(&mut recent, &[]);
        assert_eq!(recent.len(), 1);
    }

    #[test]
    fn file_times_are_counted_whole() {
        let t = FILETIME {
            dwLowDateTime: 5,
            dwHighDateTime: 1,
        };
        assert_eq!(ticks(t), (1 << 32) + 5);
        assert!(now() > 116_444_736_000_000_000, "after 1970");
        let (created, busy) = process_times().unwrap();
        assert!(created <= now());
        assert!(busy > 0 || created > 0);
    }
}
