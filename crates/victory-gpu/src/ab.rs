//! Diagnostics: switches that change while the title runs, so that one run
//! measures both sides in the same scene. `VICTORY_AB=<seconds>,<switch>[,<switch>..]`:
//! every so many seconds, at a present, the next phase begins; switch number
//! n is on in the phases whose number has bit n, so that all combinations
//! come one after another, again and again. Each phase's frame times are
//! logged at its end (the frames of its first second left out). A switch
//! named here does not go by its own variable any more.
//!
//! `VICTORY_AB=keys,<switch>[,<switch>[,<switch>]]`: for a played session's
//! picture checks, the player flips them instead of the clock: F5 the first,
//! F6 the second, F7 the third, with the title's window in front. All start
//! off; the overlay's last line (`VICTORY_OVERLAY`) says which are on
//! (`AB F5:1 F6:0`), and each state's frame times are logged as a phase when
//! a key ends it, with a line naming the switch flipped.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Switches the keys can flip (F5, F6, F7).
pub(crate) const KEYS: usize = 3;

struct Asked {
    seconds: f64,
    /// Flipped by F5-F7, not by the clock.
    keys: bool,
    switches: Vec<String>,
}

fn parse(text: &str) -> Option<Asked> {
    let mut parts = text.split(',').map(str::trim);
    let first = parts.next()?;
    let keys = first.eq_ignore_ascii_case("keys");
    let seconds = if keys { f64::INFINITY } else { first.parse::<f64>().ok().filter(|s| *s > 1.0)? };
    let switches: Vec<String> = parts.filter(|s| !s.is_empty()).map(str::to_string).collect();
    let most = if keys { KEYS } else { 8 };
    (!switches.is_empty() && switches.len() <= most).then_some(Asked { seconds, keys, switches })
}

/// Of the first `n` keys from F5, those pressed since the last look, a bit
/// each, when one of this process's windows is in front.
fn pressed(n: usize) -> u32 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F5};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    static DOWN: AtomicU32 = AtomicU32::new(0);
    let mut down = 0u32;
    for i in 0..n.min(KEYS) {
        // SAFETY: a plain query.
        if unsafe { GetAsyncKeyState(i32::from(VK_F5) + i as i32) } < 0 {
            down |= 1 << i;
        }
    }
    let new = down & !DOWN.swap(down, Relaxed);
    if new == 0 {
        return 0;
    }
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    if process == std::process::id() { new } else { 0 }
}

/// With `VICTORY_AB=keys,...`: for F5, F6 and F7, whether the switch it
/// flips is on now (`None`: no switch, or not that mode). For the overlay.
pub(crate) fn keyed() -> [Option<bool>; KEYS] {
    let Some(asked) = asked().filter(|a| a.keys) else {
        return [None; KEYS];
    };
    std::array::from_fn(|i| (i < asked.switches.len()).then(|| on(i as u32)))
}

fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED.get_or_init(|| parse(&std::env::var("VICTORY_AB").ok()?)).as_ref()
}

/// The switches that are on now, a bit each.
static BITS: AtomicU32 = AtomicU32::new(0);

/// Whether `switch` is on now, if it is one of those that change.
pub(crate) fn pick(switch: &str) -> Option<bool> {
    bit(switch).map(on)
}

/// The number of `switch` among those that change.
pub(crate) fn bit(switch: &str) -> Option<u32> {
    Some(asked()?.switches.iter().position(|s| s == switch)? as u32)
}

/// Whether the switch of that number is on now.
pub(crate) fn on(bit: u32) -> bool {
    BITS.load(Relaxed) >> bit & 1 != 0
}

/// What the run has seen of the phase under way.
struct Phase {
    started: std::time::Instant,
    number: u64,
    began: std::time::Instant,
    last: std::time::Instant,
    drawn: u64,
    frames: Vec<f32>,
    draws: u64,
}

/// The frames' mean, median and nine tenths.
fn summary(frames: &mut [f32]) -> (f32, f32, f32) {
    if frames.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mean = frames.iter().sum::<f32>() / frames.len() as f32;
    frames.sort_by(f32::total_cmp);
    (mean, frames[frames.len() / 2], frames[frames.len() * 9 / 10])
}

/// The title's present ends on this thread. `change`: called when another
/// phase begins, before any switch changes, with what `switch` is and what it
/// will be.
pub(crate) fn presented(change: impl Fn(&str, bool, bool)) {
    let Some(asked) = asked() else {
        return;
    };
    static PHASE: Mutex<Option<Phase>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let drawn = crate::draw::drawn();
    let mut phase = PHASE.lock().unwrap_or_else(|e| e.into_inner());
    let p = phase.get_or_insert_with(|| Phase {
        started: now,
        number: 0,
        began: now,
        last: now,
        drawn,
        frames: Vec::new(),
        draws: 0,
    });
    if (now - p.began).as_secs_f64() > 1.0 {
        p.frames.push((now - p.last).as_secs_f32() * 1000.0);
        p.draws += drawn.saturating_sub(p.drawn);
    }
    (p.last, p.drawn) = (now, drawn);
    let (number, was, will) = if asked.keys {
        let was = BITS.load(Relaxed);
        let flip = pressed(asked.switches.len());
        if flip == 0 {
            return;
        }
        for (n, switch) in asked.switches.iter().enumerate().filter(|(n, _)| flip >> n & 1 != 0) {
            tracing::info!("A/B key F{}: {switch} {}", 5 + n, if (was ^ flip) >> n & 1 != 0 { "on" } else { "off" });
        }
        (p.number + 1, was, was ^ flip)
    } else {
        let number = ((now - p.started).as_secs_f64() / asked.seconds) as u64;
        if number == p.number {
            return;
        }
        let bits = |number: u64| (number % (1 << asked.switches.len())) as u32;
        (number, bits(p.number), bits(number))
    };
    let (mean, median, most) = summary(&mut p.frames);
    let on: Vec<&str> = asked.switches.iter().enumerate().filter(|(n, _)| was >> n & 1 != 0).map(|(_, s)| s.as_str()).collect();
    tracing::info!(
        "A/B phase {} bits {was} on [{}]: {} frames, mean {mean:.1} ms, median {median:.1}, p90 {most:.1}, {:.0} draws a frame",
        p.number,
        on.join(" "),
        p.frames.len(),
        p.draws as f64 / p.frames.len().max(1) as f64
    );
    for (n, switch) in asked.switches.iter().enumerate() {
        change(switch, was >> n & 1 != 0, will >> n & 1 != 0);
    }
    BITS.store(will, Relaxed);
    (p.number, p.began, p.draws) = (number, now, 0);
    p.frames.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_and_seconds_are_read_and_frames_summed_up() {
        let a = parse("10, VICTORY_A,VICTORY_B").unwrap();
        assert!(!a.keys);
        assert_eq!((a.seconds, a.switches), (10.0, vec!["VICTORY_A".to_string(), "VICTORY_B".to_string()]));
        let k = parse("keys,VICTORY_A,VICTORY_B,VICTORY_C").unwrap();
        assert!(k.keys && k.seconds.is_infinite() && k.switches.len() == 3);
        assert!(parse("KEYS,VICTORY_A").is_some_and(|a| a.keys));
        assert!(parse("keys,VICTORY_A,VICTORY_B,VICTORY_C,VICTORY_D").is_none());
        assert!(parse("keys").is_none());
        assert!(parse("10").is_none());
        assert!(parse("x,VICTORY_A").is_none());
        assert!(parse("0,VICTORY_A").is_none());
        assert_eq!(summary(&mut [30.0, 10.0, 20.0]), (20.0, 20.0, 30.0));
        assert_eq!(summary(&mut []), (0.0, 0.0, 0.0));
        assert_eq!(pick("VICTORY_NONE_SUCH"), None);
    }
}
