//! Which processors our own threads run on, where a processor has two kinds
//! of cores. `cpu_sets` and `keep_on_fast_cores` are fxceless/victory-fork's
//! (`framelog.rs`, commit 0b0074e0, GPL-3.0-or-later, as this).

/// The system's processor sets of group 0: each one's id and its efficiency
/// class (higher is faster).
fn cpu_sets() -> Vec<(u32, u8)> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut bytes = 0u32;
    // SAFETY: a size query, then the call into a buffer of that size.
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0) };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: as above; the buffer holds `bytes` bytes, aligned for the records.
    let ok = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) };
    let mut sets = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: a record inside the buffer; each says its own size.
        let info = unsafe { &*(buffer.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>()) };
        if info.Size == 0 {
            break;
        }
        // SAFETY: the record's type is CpuSet (the only one there is).
        let set = unsafe { &info.Anonymous.CpuSet };
        if set.Group == 0 {
            sets.push((set.Id, set.EfficiencyClass));
        }
        at += info.Size as usize;
    }
    sets
}

/// The sets of the fastest class, if there are slower ones too.
fn fast_of(sets: &[(u32, u8)]) -> Vec<u32> {
    let best = sets.iter().map(|c| c.1).max().unwrap_or(0);
    let fast: Vec<u32> = sets.iter().filter(|c| c.1 == best).map(|c| c.0).collect();
    if fast.len() == sets.len() { Vec::new() } else { fast }
}

/// `VICTORY_FAST_CORES`: 0: no thread asks; 1: the threads a frame waits for
/// one by one; 2 (the default): the threads they share their work with too;
/// 3: those that work beside the rest as well (lists translated, descriptors
/// made): more threads by then than the fast cores run at a time, while the
/// slow ones stood idle.
fn stage() -> u32 {
    static STAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *STAGE.get_or_init(|| std::env::var("VICTORY_FAST_CORES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2))
}

/// Asks the system to run the calling thread, which a frame waits for, on
/// the fast cores only, where the processor has two kinds. That fork's submit
/// thread was found on a slow one in 1,529 looks of 24,021. (A selection of
/// processors is a preference the scheduler keeps unless nothing of it is
/// free.) The title's threads are not asked for.
pub(crate) fn keep_on_fast_cores(what: &str) {
    ask(what, 1);
}

/// [`keep_on_fast_cores`] for one of the threads a submission's preparing or
/// a landing shares its work with.
pub(crate) fn keep_helper_on_fast_cores(what: &str) {
    ask(what, 2);
    raise_helper();
}

/// Raises the calling thread, one of the helpers a submission's preparing
/// joins (the refreshes' `victory-wide`, the landings' and records' pools,
/// the heap sync), when `VICTORY_HELPER_PRIORITY` asks: 1 above normal, 2
/// highest, 3 time-critical (unset or 0: as made, normal). The thread that
/// prepares is the title's at time-critical, and the title runs 13 threads at
/// "highest" on processors 0-12 (in a process of above-normal class: 12, as
/// a helper at 2; a helper at normal is 10): a helper taken off its processor
/// in the middle of its part holds up the join, and the frame with it. The
/// helpers only run when a submission hands them work (list review L-3).
///
/// Upstream turned it on (trustno1-coder/VIctory-NVIDIA 80c70b7: on an
/// i5-12400F refreshes 23.1 -> 17.6 ms a frame, the card idle behind the
/// submitting thread 24.7 -> 13.2 ms, 8.6 -> 9.6 fps). Here unmeasured: with
/// `VICTORY_AB` naming it, the helpers of the refreshes and the landings go
/// to the level asked (2 when it is unset or 0) and back to normal while the
/// title runs, seen before each of their jobs ([`helper_priority_now`]).
pub(crate) fn raise_helper() {
    helper_priority_now();
}

/// The level [`raise_helper`] gives a helper now, for the frame line.
#[cfg(feature = "diagnostics")]
pub(crate) fn helper_level_now() -> u32 {
    helper_level()
}

/// The level [`raise_helper`] gives a helper now.
fn helper_level() -> u32 {
    static LEVEL: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let level = *LEVEL
        .get_or_init(|| std::env::var("VICTORY_HELPER_PRIORITY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0).min(3));
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_HELPER_PRIORITY") {
        return match (on, level) {
            (false, _) => 0,
            (true, 0) => 2,
            (true, level) => level,
        };
    }
    level
}

/// Gives the calling helper the priority [`helper_level`] asks for, if it
/// has another (else nothing but a thread-local compare).
pub(crate) fn helper_priority_now() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
        THREAD_PRIORITY_TIME_CRITICAL,
    };
    thread_local! {
        // The level given; none yet: as made.
        static GIVEN: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    }
    let want = helper_level();
    let given = GIVEN.with(std::cell::Cell::get);
    if given == Some(want) || (given.is_none() && want == 0) {
        return;
    }
    let priority = match want {
        1 => THREAD_PRIORITY_ABOVE_NORMAL,
        2 => THREAD_PRIORITY_HIGHEST,
        3 => THREAD_PRIORITY_TIME_CRITICAL,
        _ => THREAD_PRIORITY_NORMAL,
    };
    // SAFETY: the calling thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
    GIVEN.with(|g| g.set(Some(want)));
}

/// [`keep_on_fast_cores`] for one of many threads whose work is ahead of what
/// a frame waits for.
pub(crate) fn keep_many_on_fast_cores(what: &str) {
    ask(what, 3);
}

fn ask(what: &str, from: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    if stage() < from {
        return;
    }
    static FAST: std::sync::OnceLock<(Vec<u32>, usize)> = std::sync::OnceLock::new();
    let (fast, of) = FAST.get_or_init(|| {
        let sets = cpu_sets();
        (fast_of(&sets), sets.len())
    });
    // All alike (or nothing known): nothing to ask for.
    if fast.is_empty() {
        return;
    }
    // SAFETY: our own thread and a list of the system's own set ids.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), fast.as_ptr(), fast.len() as u32) };
    if ok == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), "the thread could not be kept on the fast cores");
    } else {
        tracing::info!(what, fast = fast.len(), of, "the thread is kept on the fast cores (VICTORY_FAST_CORES=0: not)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fast_cores_are_those_of_the_best_class_if_there_is_a_worse_one() {
        assert_eq!(fast_of(&[(256, 1), (257, 1), (258, 0)]), [256, 257]);
        assert!(fast_of(&[(256, 0), (257, 0)]).is_empty());
        assert!(fast_of(&[]).is_empty());
        assert!(!cpu_sets().is_empty());
        std::thread::spawn(|| keep_on_fast_cores("test")).join().unwrap();
    }
}
