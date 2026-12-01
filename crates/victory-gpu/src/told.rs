//! What tells the title the card is done, counted (plan item M4,
//! diagnostics only): its fence signals on a queue and its lists'
//! bottom-of-pipe value writes, by what the calls carry, and how long they
//! wait behind the landing.
//!
//! With submissions sent ahead (`crate::host::late`) a signal goes behind
//! the flights in the air (`Late::Signal`) and a bottom-of-pipe value
//! behind its flight (`Late::Write`); the title is told only once what the
//! flights' shaders wrote is in title memory (`Host::relay_land`: copies in
//! the card's memory fetched and merged, the others compared and merged,
//! read-backs, then in order the values and the signals). Some 23 signals a
//! frame wait so. If the title's call asked for no cache writeback, it does
//! not count on the card's writes being in memory the CPU reads when the
//! value is set, and the value could be set when the card passes it.
//!
//! What the calls carry (from the code, not decoded yet):
//! - the queue's `Signal(fence, value)` (slot 0x80 in newer queues): nothing;
//! - the queue's `Signal` with sync settings for the top and bottom of the
//!   pipe (`crate::queue`'s `signal2_x`, slot 0x100 in older queues): two
//!   more arguments, taken there as pointers. What they hold is not known:
//!   each new shape is logged with the raw arguments and, where an argument
//!   points at readable memory, its first 32 bytes;
//! - the lists' bottom-of-pipe writes `(address, value, flush, flags)`
//!   (`crate::list`'s `write32`, `write64`): `flags` 1 and 2 write the GPU
//!   and system timestamps; `flush` was never looked at. Counted by
//!   `(flush, flags)`.
//!
//! At the landings: the signals and values set, how many of them came
//! behind a landing that wrote anything into title memory (an early set
//! would have told the title before those bytes were there), how many had
//! flights after them in the same landing (`VICTORY_RELAY_EACH` lands up to
//! the first signal and tells it sooner, safely), and the time from the
//! landing's start to each.
// (Built for its tests without diagnostics.)
#![cfg_attr(not(all(windows, feature = "diagnostics")), allow(dead_code))]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::striped::Striped;

/// Calls counted by shape: the first `N` shapes (`u64` keys) each with a
/// counter, the rest together. A shape is looked for without a lock; the
/// first call of a new one takes the lock to claim its place.
pub(crate) struct Shapes<const N: usize> {
    used: AtomicUsize,
    keys: [AtomicU64; N],
    counts: [Striped; N],
    /// Calls of shapes past the first `N`.
    more: Striped,
    claim: Mutex<()>,
}

impl<const N: usize> Shapes<N> {
    pub(crate) const fn new() -> Self {
        Shapes {
            used: AtomicUsize::new(0),
            keys: [const { AtomicU64::new(0) }; N],
            counts: [const { Striped::new() }; N],
            more: Striped::new(),
            claim: Mutex::new(()),
        }
    }

    fn find(&self, key: u64, used: usize) -> Option<usize> {
        (0..used.min(N)).find(|&i| self.keys[i].load(Ordering::Relaxed) == key)
    }

    /// One call of shape `key`; whether it is the first of a shape given a
    /// place of its own (to be described once).
    pub(crate) fn note(&self, key: u64) -> bool {
        let used = self.used.load(Ordering::Acquire);
        if let Some(i) = self.find(key, used) {
            self.counts[i].add(1);
            return false;
        }
        if used >= N {
            self.more.add(1);
            return false;
        }
        let _claim = self.claim.lock().unwrap_or_else(|e| e.into_inner());
        // (Another thread may have claimed it, or the last place, meanwhile.)
        let used = self.used.load(Ordering::Acquire);
        if let Some(i) = self.find(key, used) {
            self.counts[i].add(1);
            return false;
        }
        if used >= N {
            self.more.add(1);
            return false;
        }
        self.keys[used].store(key, Ordering::Relaxed);
        // (The key before the place is counted as used.)
        self.used.store(used + 1, Ordering::Release);
        self.counts[used].add(1);
        true
    }

    /// The shapes with their calls since the last take (those with none
    /// left out), and the calls of shapes past the first `N`; the counts
    /// back to 0.
    pub(crate) fn take(&self) -> (Vec<(u64, u64)>, u64) {
        let used = self.used.load(Ordering::Acquire).min(N);
        let shapes = (0..used)
            .map(|i| (self.keys[i].load(Ordering::Relaxed), self.counts[i].take()))
            .filter(|&(_, n)| n > 0)
            .collect();
        (shapes, self.more.take())
    }
}

/// FNV-1a over `bytes`, as the key of a shape too wide for a `u64`.
fn key_of(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// The key of a bottom-of-pipe write's `(flush, flags)`.
const fn write_key(flush: u32, flags: u32) -> u64 {
    (flush as u64) << 32 | flags as u64
}

/// Signals with sync settings, by the shape of their two settings.
static SIGNAL2: Shapes<16> = Shapes::new();
/// Plain signals.
static SIGNALS: Striped = Striped::new();
/// Bottom-of-pipe writes, 32 and 64 bits, by `(flush, flags)`.
static WRITES32: Shapes<16> = Shapes::new();
static WRITES64: Shapes<16> = Shapes::new();

/// The first bytes at `at`, if all of them lie in committed memory that can
/// be read (a pointer the title passed; a small value is not looked at).
#[cfg(windows)]
fn peek(at: usize) -> Option<[u8; 32]> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
    const LEN: usize = 32;
    if at < 0x1_0000 {
        return None;
    }
    let end = at.checked_add(LEN)?;
    let mut p = at;
    while p < end {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(p as *const _, &mut info, size_of_val(&info)) };
        if n == 0 || info.State != MEM_COMMIT || info.Protect == 0 || info.Protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 {
            return None;
        }
        p = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    let mut out = [0u8; LEN];
    // SAFETY: committed, readable memory, looked at just now.
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), LEN) };
    Some(out)
}

#[cfg(not(windows))]
fn peek(_: usize) -> Option<[u8; 32]> {
    None
}

/// An argument of a signal as the shape knows it: the first 8 bytes it
/// points at, or itself; and as the log shows it.
fn setting(arg: usize) -> ([u8; 9], String) {
    match peek(arg) {
        Some(bytes) => {
            let mut key = [1u8; 9];
            key[1..].copy_from_slice(&bytes[..8]);
            let hex: Vec<String> = bytes.chunks(4).map(|w| format!("{:08x}", u32::from_le_bytes([w[0], w[1], w[2], w[3]]))).collect();
            (key, format!("{arg:#x} -> [{}]", hex.join(" ")))
        }
        None => {
            let mut key = [0u8; 9];
            key[1..].copy_from_slice(&(arg as u64).to_le_bytes());
            (key, format!("{arg:#x} (a value, or nothing readable there)"))
        }
    }
}

/// The title called a queue's `Signal`; `settings`: the one with sync
/// settings for the top and bottom of the pipe, which are `bottom` and
/// `top` (as passed).
pub(crate) fn signal_called(settings: Option<(usize, usize)>) {
    let Some((bottom, top)) = settings else {
        SIGNALS.add(1);
        return;
    };
    let ((b, bottom_shown), (t, top_shown)) = (setting(bottom), setting(top));
    let mut key = [0u8; 18];
    key[..9].copy_from_slice(&b);
    key[9..].copy_from_slice(&t);
    let key = key_of(&key);
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let first_calls = CALLS.fetch_add(1, Ordering::Relaxed) < 4;
    if SIGNAL2.note(key) || first_calls {
        tracing::info!(
            shape = format_args!("{key:#018x}"),
            bottom = %bottom_shown,
            top = %top_shown,
            "a queue Signal with sync settings for the bottom and top of the pipe (plan M4: whether it asks for a cache writeback)"
        );
    }
}

/// The title recorded a bottom-of-pipe write of `bits` (32 or 64) with
/// `flush` and `flags`.
pub(crate) fn write_called(bits: u32, flush: u32, flags: u32) {
    let shapes = if bits == 32 { &WRITES32 } else { &WRITES64 };
    if shapes.note(write_key(flush, flags)) {
        tracing::info!(
            bits,
            flush = format_args!("{flush:#x}"),
            flags = format_args!("{flags:#x}"),
            "a bottom-of-pipe write of a new shape (plan M4: whether it asks for a cache writeback)"
        );
    }
}

/// [`LANDED`]'s places.
mod at {
    /// Fence signals set at a landing.
    pub(super) const SIGNALS: usize = 0;
    /// Of them, behind a landing that wrote bytes into title memory.
    pub(super) const SIGNALS_BACK: usize = 1;
    /// Of them, with flights after them in the same landing.
    pub(super) const SIGNALS_AHEAD: usize = 2;
    /// Microseconds from the landing's start to each signal.
    pub(super) const SIGNALS_US: usize = 3;
    /// Bottom-of-pipe values (and timestamps) written at a landing.
    pub(super) const WRITES: usize = 4;
    pub(super) const WRITES_BACK: usize = 5;
    pub(super) const WRITES_US: usize = 6;
    /// Landings that told the title anything.
    pub(super) const LANDINGS: usize = 7;
    /// Of them, those that wrote nothing into title memory.
    pub(super) const LANDINGS_DRY: usize = 8;
}

/// Since the last frame line, the landings' part ([`at`]'s places). Added
/// to by the thread that lands flights (or a settle), not per draw.
static LANDED: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// `VICTORY_PAD_TELL_US=<us>` (0, the default; with `VICTORY_AB` naming it,
/// its value or 200, and 0, phase by phase): a probe, not a change. Every
/// landing spins so long on the thread that lands before it tells the title
/// anything (after the copy-back, before the read-backs, the bottom-of-pipe
/// values and the fence signals), as the critical-path research proposed for
/// the relay (`docs/cpu-research/12-critical-path.md` 2.3). Against the pad
/// the frame grows by the pad times the landings a frame the title's chain
/// waits for: flat, telling the title sooner buys nothing (as
/// `VICTORY_RELAY_EACH` measured: noise); a slope, it does, and the
/// `crate::cardwait` line says by what the title waits.
#[cfg(all(windows, feature = "diagnostics"))]
fn pad_us() -> u64 {
    static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let us = *US.get_or_init(|| std::env::var("VICTORY_PAD_TELL_US").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    match crate::ab::pick("VICTORY_PAD_TELL_US") {
        Some(true) if us == 0 => 200,
        Some(true) => us,
        Some(false) => 0,
        None => us,
    }
}

/// Since the last line: landings padded, microseconds spun.
#[cfg(all(windows, feature = "diagnostics"))]
static PADDED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// One landing's telling of the title, counted as it goes.
pub(crate) struct Landing {
    /// Whether it wrote anything into title memory before telling.
    back: bool,
    any: bool,
}

impl Landing {
    /// A landing that began at `began` (`crate::cardwait`: the events its
    /// signals set were set by it).
    pub(crate) fn new(back: bool, began: std::time::Instant) -> Landing {
        #[cfg(windows)]
        crate::cardwait::landing(Some(began));
        #[cfg(not(windows))]
        let _ = began;
        #[cfg(all(windows, feature = "diagnostics"))]
        {
            let us = pad_us();
            if us > 0 {
                let _pad = crate::timeline::span("landing: a delay before telling the title (VICTORY_PAD_TELL_US)");
                let spun = std::time::Instant::now();
                while spun.elapsed().as_micros() < u128::from(us) {
                    std::hint::spin_loop();
                }
                PADDED[0].fetch_add(1, Ordering::Relaxed);
                PADDED[1].fetch_add(spun.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
        Landing { back, any: false }
    }

    /// A fence signal set `waited` after the landing began; `ahead`: flights
    /// come after it in the same landing.
    pub(crate) fn signal(&mut self, waited: std::time::Duration, ahead: bool) {
        self.any = true;
        LANDED[at::SIGNALS].fetch_add(1, Ordering::Relaxed);
        LANDED[at::SIGNALS_BACK].fetch_add(u64::from(self.back), Ordering::Relaxed);
        LANDED[at::SIGNALS_AHEAD].fetch_add(u64::from(ahead), Ordering::Relaxed);
        LANDED[at::SIGNALS_US].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    }

    /// A bottom-of-pipe value written `waited` after the landing began.
    pub(crate) fn write(&mut self, waited: std::time::Duration) {
        self.any = true;
        LANDED[at::WRITES].fetch_add(1, Ordering::Relaxed);
        LANDED[at::WRITES_BACK].fetch_add(u64::from(self.back), Ordering::Relaxed);
        LANDED[at::WRITES_US].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    }

    pub(crate) fn done(self) {
        if self.any {
            LANDED[at::LANDINGS].fetch_add(1, Ordering::Relaxed);
            LANDED[at::LANDINGS_DRY].fetch_add(u64::from(!self.back), Ordering::Relaxed);
        }
    }
}

impl Drop for Landing {
    fn drop(&mut self) {
        #[cfg(windows)]
        crate::cardwait::landing(None);
    }
}

/// `shapes` as the frame line shows them, per frame.
fn shown(shapes: &[(u64, u64)], more: u64, frames: f64, name: impl Fn(u64) -> String) -> String {
    let mut parts: Vec<String> = shapes.iter().map(|&(key, n)| format!("{} {:.1}", name(key), n as f64 / frames)).collect();
    if more > 0 {
        parts.push(format!("other shapes {:.1}", more as f64 / frames));
    }
    if parts.is_empty() { "none".into() } else { parts.join(", ") }
}

/// The frame line's part: per frame, the calls by shape and the landings'
/// telling.
pub(crate) fn line(frames: f64) {
    // (The title's threads waiting for the card: told when they are.)
    #[cfg(all(windows, feature = "diagnostics"))]
    {
        crate::cardwait::line(frames);
        let [n, us] = PADDED.each_ref().map(|p| p.swap(0, Ordering::Relaxed) as f64);
        if n > 0.0 {
            tracing::info!(
                "landings delayed before telling the title, per frame (VICTORY_PAD_TELL_US {} us now): {:.1} landings, {:.2} ms",
                pad_us(),
                n / frames,
                us / 1000.0 / frames
            );
        }
    }
    let plain = SIGNALS.take();
    let (signal2, signal2_more) = SIGNAL2.take();
    let (w32, w32_more) = WRITES32.take();
    let (w64, w64_more) = WRITES64.take();
    let l = LANDED.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64);
    if plain == 0 && signal2.is_empty() && signal2_more == 0 && w32.is_empty() && w64.is_empty() && l[at::LANDINGS] == 0.0 {
        return;
    }
    let write = |key: u64| format!("flush {:#x} flags {:#x}", key >> 32, key & 0xffff_ffff);
    let mean = |us: usize, n: usize| if l[n] > 0.0 { l[us] / l[n] / 1000.0 } else { 0.0 };
    tracing::info!(
        "what tells the title the card is done, per frame (plan M4): fence signals called {:.1} plain, with sync settings {} \
         (by shape, logged once each); bottom-of-pipe writes recorded, 32-bit {}, 64-bit {}; at landings {:.1} signals set, \
         {:.1} of them behind bytes written into title memory, {:.1} with flights after them in the same landing \
         (VICTORY_RELAY_EACH tells those sooner), {:.2} ms from the landing's start to the sets ({:.3} ms each); \
         {:.1} bottom-of-pipe values written, {:.1} behind bytes written back, {:.3} ms each; {:.1} landings told the title \
         anything, {:.1} of them wrote nothing into title memory",
        plain as f64 / frames,
        shown(&signal2, signal2_more, frames, |key| format!("{key:#018x}")),
        shown(&w32, w32_more, frames, write),
        shown(&w64, w64_more, frames, write),
        l[at::SIGNALS] / frames,
        l[at::SIGNALS_BACK] / frames,
        l[at::SIGNALS_AHEAD] / frames,
        l[at::SIGNALS_US] / 1000.0 / frames,
        mean(at::SIGNALS_US, at::SIGNALS),
        l[at::WRITES] / frames,
        l[at::WRITES_BACK] / frames,
        mean(at::WRITES_US, at::WRITES),
        l[at::LANDINGS] / frames,
        l[at::LANDINGS_DRY] / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_are_counted_each_in_its_place() {
        let shapes: Shapes<2> = Shapes::new();
        assert!(shapes.note(7), "the first of a shape");
        assert!(!shapes.note(7));
        assert!(shapes.note(0), "0 is a key like any other");
        // No place left: counted together, never described.
        assert!(!shapes.note(9));
        assert!(!shapes.note(10));
        assert!(!shapes.note(7));
        let (counted, more) = shapes.take();
        assert_eq!(counted, [(7, 3), (0, 1)]);
        assert_eq!(more, 2);
        // Taken: the shapes keep their places, with nothing counted.
        assert_eq!(shapes.take(), (vec![], 0));
        assert!(!shapes.note(0));
        assert_eq!(shapes.take(), (vec![(0, 1)], 0));
    }

    #[test]
    fn shapes_claimed_from_many_threads_are_each_once() {
        static SHAPES: Shapes<8> = Shapes::new();
        let firsts = AtomicU64::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for i in 0..1000u64 {
                        if SHAPES.note(i % 4) {
                            firsts.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert_eq!(firsts.load(Ordering::Relaxed), 4);
        let (mut counted, more) = SHAPES.take();
        counted.sort_unstable();
        assert_eq!(counted, [(0, 2000), (1, 2000), (2, 2000), (3, 2000)]);
        assert_eq!(more, 0);
    }

    #[test]
    fn write_keys_keep_flush_and_flags_apart() {
        assert_eq!(write_key(1, 0), 1 << 32);
        assert_eq!(write_key(0, 1), 1);
        assert_eq!(write_key(u32::MAX, u32::MAX), u64::MAX);
        let key = write_key(0x8000_0001, 2);
        assert_eq!((key >> 32, key & 0xffff_ffff), (0x8000_0001, 2));
    }

    #[test]
    fn settings_are_values_or_what_they_point_at() {
        // A small value is never read as a pointer.
        let (key, shown) = setting(3);
        assert_eq!(key[0], 0);
        assert_eq!(&key[1..], &3u64.to_le_bytes());
        assert!(shown.contains("a value"));
        #[cfg(windows)]
        {
            let data: [u32; 8] = [0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0];
            let (key, shown) = setting(data.as_ptr() as usize);
            assert_eq!(key[0], 1);
            assert_eq!(&key[1..5], &0x11u32.to_le_bytes());
            assert_eq!(&key[5..9], &0x22u32.to_le_bytes());
            assert!(shown.contains("00000011 00000022 00000033"), "{shown}");
        }
        assert_ne!(key_of(&[0, 1]), key_of(&[1, 0]));
    }
}
