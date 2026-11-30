//! Which processors our own threads run on, where a processor has two kinds
//! of cores. `cpu_sets` and `keep_on_fast_cores` are fxceless/victory-fork's
//! (`framelog.rs`, commit 0b0074e0, GPL-3.0-or-later, as this).

/// The system's processor sets of group 0: each one's id and its efficiency
/// class (higher is faster).
fn cpu_sets() -> Vec<(u32, u8)> {
    cpu_set_records().into_iter().map(|(id, class, _, _)| (id, class)).collect()
}

/// The system's processor sets of group 0: each one's id, its efficiency
/// class, its logical processor's number and its core's.
fn cpu_set_records() -> Vec<(u32, u8, u8, u8)> {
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
            sets.push((set.Id, set.EfficiencyClass, set.LogicalProcessorIndex, set.CoreIndex));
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
/// joins (the refreshes' `victory-wide`, the pools of `crate::land`: the
/// landings', the bytes under flights' writes, the records' and the views',
/// the heap sync, the heap pass beside the lists `victory-aside`, the last
/// flush beside the preludes `victory-flush-beside`, and the relay's
/// landings), when `VICTORY_HELPER_PRIORITY` asks: 1 above normal, 2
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
///
/// 80c70b7 raised the wide pool, the landing pools, the heap sync and the
/// heap pass beside the lists; here the last flush beside the preludes and
/// the relay are raised as well, which the submitting thread waits for too.
/// Not raised: `victory-send` (made at "highest", which levels 1 and 2 would
/// lower), the turn hashes behind (`victory-hash-behind`, which nothing
/// waits for), the list translators and the title's threads.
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
    let (fast, of) = fast_sets();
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

/// The sets of the fastest class ([`fast_of`]), and how many sets there are.
fn fast_sets() -> &'static (Vec<u32>, usize) {
    static FAST: std::sync::OnceLock<(Vec<u32>, usize)> = std::sync::OnceLock::new();
    FAST.get_or_init(|| {
        let sets = cpu_sets();
        (fast_of(&sets), sets.len())
    })
}

/// [`cpu_set_records`], once.
fn records() -> &'static [(u32, u8, u8, u8)] {
    static RECORDS: std::sync::OnceLock<Vec<(u32, u8, u8, u8)>> = std::sync::OnceLock::new();
    RECORDS.get_or_init(cpu_set_records)
}

/// Group 0's logical processors (the first 64), a bit each.
fn all_processors() -> u64 {
    records().iter().filter(|r| r.2 < 64).fold(0, |all, r| all | 1 << r.2)
}

/// The logical processors of group 0 the title asked its threads to run on,
/// all of its asks together ([`title_affinity`]).
static TITLE_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The title asked the system to run one of its threads on the logical
/// processors `mask` of group `group` (`victory-hle`'s `SetThreadGroupAffinity`,
/// where the mask is kept). On the Ryzen 7 7700 it pins 13 threads to
/// processors 0-12 and one more to 13, and leaves 14 and 15 to the system
/// (CHANGES.md, "Found"). A mask of every processor pins nothing. After
/// Biskwit/VIctory-reloaded's `title_affinity` (cores.rs, GPL-3.0), which
/// places its threads by what the title leaves ([`helper_place_now`]).
pub fn title_affinity(mask: usize, group: u16) {
    let all = all_processors();
    if group != 0 || (all != 0 && mask as u64 & all == all) {
        return;
    }
    let was = TITLE_ASKED.fetch_or(mask as u64, std::sync::atomic::Ordering::Relaxed);
    if was | mask as u64 != was {
        tracing::info!(
            asked = format_args!("{:#x}", was | mask as u64),
            "the processors the title pins its threads to, so far (VICTORY_HELPER_CPUS=auto: helpers on the others)"
        );
    }
}

/// The title's processor mask `mask` (of group 0) as `VICTORY_TITLE_AFFINITY=spread`
/// gives it to the system: each processor the title names goes to one of
/// this PC's, the first ones to the first logical processor of every core in
/// turn and the rest to the second ones ([`spread_order`]).
///
/// The title's masks follow the console's layout of its processors (two
/// threads on each core, in two clusters of four cores; processors 0-7 and
/// 8-13). Kept as they are on the Ryzen 7 7700, its five list-recording
/// threads and five job workers at "highest" share processors 8-12, two and a
/// half cores, while 0-7 carry about 1.6 processors' load (profile of
/// 2026-11-30). Spread, processors 8-12 are the second threads of cores 0-4:
/// five cores, each beside one of the lightly loaded 0-7. The processors no
/// mask names then (the second threads of cores 6 and 7 here) are the ones
/// `VICTORY_HELPER_CPUS=auto` gives the helpers, since [`title_affinity`]
/// is told the mask as spread. A mask of every processor stays as it is.
pub fn title_mask_spread(mask: usize) -> usize {
    static ORDER: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let order = ORDER.get_or_init(|| spread_order(records()));
    let all = all_processors();
    if order.is_empty() || (all != 0 && mask as u64 & all == all) {
        return mask;
    }
    spread_mask(mask as u64, order) as usize
}

/// The logical processors of group 0 (of [`cpu_set_records`]' records: id,
/// class, logical processor, core) in the order [`title_mask_spread`] gives
/// them out: the first of every core by core, then the second of each, and
/// so on.
fn spread_order(records: &[(u32, u8, u8, u8)]) -> Vec<u8> {
    let mut by: Vec<(usize, u8, u8)> = records
        .iter()
        .filter(|r| r.2 < 64)
        .map(|r| {
            // Its place among its core's logical processors.
            let rank = records.iter().filter(|o| o.3 == r.3 && o.2 < r.2).count();
            (rank, r.3, r.2)
        })
        .collect();
    by.sort_unstable();
    by.into_iter().map(|(_, _, logical)| logical).collect()
}

/// `mask` with each processor `i` it names turned into `order[i]` (one past
/// the end: left out).
fn spread_mask(mask: u64, order: &[u8]) -> u64 {
    (0..64).filter(|i| mask >> i & 1 != 0).filter_map(|i| order.get(i)).fold(0, |m, &p| m | 1 << p)
}

/// What `VICTORY_HELPER_CPUS` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelperCpus {
    /// Unset or `0`: the helpers run where the system puts them.
    Off,
    /// `auto`: on the processors the title pins none of its threads to.
    Auto,
    /// A list of logical processors of group 0 (`14,15`, `8-11`), a bit each.
    List(u64),
}

/// [`HelperCpus`] from the variable's text; `None`: not one.
fn helper_cpus_of(text: &str) -> Option<HelperCpus> {
    let text = text.trim();
    match text {
        "" | "0" => return Some(HelperCpus::Off),
        "auto" => return Some(HelperCpus::Auto),
        _ => {}
    }
    let mut mask = 0u64;
    for part in text.split(',').map(str::trim) {
        let (from, to) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<u32>().ok()?, b.trim().parse::<u32>().ok()?),
            None => {
                let n = part.parse::<u32>().ok()?;
                (n, n)
            }
        };
        if from > to || to >= 64 {
            return None;
        }
        (from..=to).for_each(|n| mask |= 1 << n);
    }
    (mask != 0).then_some(HelperCpus::List(mask))
}

/// What `VICTORY_HELPER_CPUS` asks for now: as its variable says (read once;
/// `auto` when unset, `0` for off: on an RTX 5070 and Ryzen 7 7700 the
/// frame was 0.26 +- 0.17 ms shorter with `auto`),
/// or with `VICTORY_AB` naming it, that (`auto` if it is unset) and off.
fn helper_cpus() -> HelperCpus {
    static ASKED: std::sync::OnceLock<HelperCpus> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        // (Unset: `auto`, as measured; `0`: off.)
        let Ok(text) = std::env::var("VICTORY_HELPER_CPUS") else {
            return HelperCpus::Auto;
        };
        helper_cpus_of(&text).unwrap_or_else(|| {
            tracing::warn!(text, "VICTORY_HELPER_CPUS is not `auto` or a list of processors (`14,15`, `8-11`): not used");
            HelperCpus::Off
        })
    });
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_HELPER_CPUS") {
        return match (on, asked) {
            (false, _) => HelperCpus::Off,
            (true, HelperCpus::Off) => HelperCpus::Auto,
            (true, asked) => asked,
        };
    }
    asked
}

/// The processors (a bit each) that `cpus` names, of `all` there are, when the
/// title has pinned its threads to `title`: none (0) for [`HelperCpus::Off`],
/// and for [`HelperCpus::Auto`] while the title has pinned nothing.
fn helper_processors(cpus: HelperCpus, title: u64, all: u64) -> u64 {
    match cpus {
        HelperCpus::Off => 0,
        HelperCpus::Auto if title == 0 => 0,
        HelperCpus::Auto => all & !title,
        HelperCpus::List(mask) if all == 0 => mask,
        HelperCpus::List(mask) => mask & all,
    }
}

/// Of the helpers numbered from 0, whether helper `i` keeps to `processors`:
/// as many of them as there are processors, the others where the system puts
/// them (two of four on the 7700's 14 and 15).
fn helper_keeps(i: usize, processors: u64) -> bool {
    i < processors.count_ones() as usize
}

/// What [`helper_place_now`] does now, for the frame line: off, `auto`, or
/// the processors listed (a bit each).
#[cfg(feature = "diagnostics")]
pub(crate) fn helper_cpus_now() -> String {
    match helper_cpus() {
        HelperCpus::Off => "off".into(),
        HelperCpus::Auto => format!("auto ({:#x})", helper_processors(HelperCpus::Auto, TITLE_ASKED.load(std::sync::atomic::Ordering::Relaxed), all_processors())),
        HelperCpus::List(mask) => format!("{mask:#x}"),
    }
}

/// Keeps helper `i` of the refreshes' `victory-wide` threads on the
/// processors `VICTORY_HELPER_CPUS` names, seen to before each of its jobs
/// (else nothing but a thread-local compare): `auto` the ones the title pins
/// none of its threads to (14 and 15 on the 7700), or a list (`14,15`,
/// `8-11`). As many helpers as there are such processors keep to them; the
/// others run where the system puts them. Unset or `0` (the default): as
/// before.
///
/// The title runs 13 threads at "highest" on processors 0-12: a helper that
/// one of them takes off its processor in the middle of a part holds up the
/// join, and the submitting thread with it. On a processor the title leaves
/// no thread of the title's does. A selection of processors is a preference
/// (`SetThreadSelectedCpuSets`), not a mask: the scheduler runs the helper
/// elsewhere when those are busy. Research `docs/cpu-research/11-thread-pools.md`
/// section 5 (not measured anywhere); Biskwit/VIctory-reloaded
/// `VICTORY_PLACE_APART` keeps its list threads on the processors the title
/// leaves: 42.3 -> 40.0 ms a frame with `VICTORY_PLACE_LANE` (i9-12900K,
/// 2x2 in-run over 3 launches). With `VICTORY_AB` naming it, placed and not
/// while the title runs.
pub(crate) fn helper_place_now(i: usize) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    thread_local! {
        // The processors given (0: what it had before); none yet: as made.
        static GIVEN: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }
    let cpus = helper_cpus();
    let given = GIVEN.with(std::cell::Cell::get);
    if cpus == HelperCpus::Off && given.is_none_or(|g| g == 0) {
        return;
    }
    let processors = helper_processors(cpus, TITLE_ASKED.load(std::sync::atomic::Ordering::Relaxed), all_processors());
    let want = if helper_keeps(i, processors) { processors } else { 0 };
    if given == Some(want) || (given.is_none() && want == 0) {
        return;
    }
    let ids: Vec<u32> = if want != 0 {
        records().iter().filter(|r| r.2 < 64 && want >> r.2 & 1 != 0).map(|r| r.0).collect()
    } else if stage() >= 2 {
        // Back to what `keep_helper_on_fast_cores` gave it (none: all alike).
        fast_sets().0.clone()
    } else {
        Vec::new()
    };
    let (at, n) = if ids.is_empty() { (std::ptr::null(), 0) } else { (ids.as_ptr(), ids.len() as u32) };
    // SAFETY: our own thread and a list of the system's own set ids, or none.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), at, n) };
    if ok == 0 {
        tracing::warn!(i, error = %std::io::Error::last_os_error(), "a helper could not be kept on its processors (VICTORY_HELPER_CPUS)");
    } else {
        tracing::info!(i, processors = format_args!("{want:#x}"), "a refreshes' helper is placed (VICTORY_HELPER_CPUS; 0x0: where the system puts it)");
    }
    GIVEN.with(|g| g.set(Some(want)));
}

/// The core of the logical processor the calling thread runs on now (of
/// group 0; `u32::MAX`: not known), for keeping helpers off the other half
/// of the core their caller runs on (`shadow.rs` `off_sibling`).
pub(crate) fn core_now() -> u32 {
    static CORES: std::sync::OnceLock<[u8; 64]> = std::sync::OnceLock::new();
    let cores = CORES.get_or_init(|| {
        let mut cores = [u8::MAX; 64];
        for r in records().iter().filter(|r| r.2 < 64) {
            cores[r.2 as usize] = r.3;
        }
        cores
    });
    // SAFETY: a plain query of the calling thread.
    let lp = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() } as usize;
    match cores.get(lp) {
        Some(&core) if core != u8::MAX => u32::from(core),
        _ => u32::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spread: the title's processors 0-7 go to the first logical processor
    /// of every core, 8 on to the second ones, whatever the system numbers
    /// them ([`title_mask_spread`]).
    #[test]
    fn the_titles_processors_are_spread_over_the_cores() {
        // Eight cores of two threads, numbered 2c and 2c + 1 (id, class,
        // logical processor, core).
        let records: Vec<(u32, u8, u8, u8)> = (0..16u8).map(|p| (256 + u32::from(p), 0, p, p / 2)).collect();
        let order = spread_order(&records);
        assert_eq!(order, [0, 2, 4, 6, 8, 10, 12, 14, 1, 3, 5, 7, 9, 11, 13, 15]);
        // The workers' 0-7: one thread of each core.
        assert_eq!(spread_mask(0xff, &order), 0x5555);
        // The recorders' 8-12: the second threads of cores 0-4.
        assert_eq!(spread_mask(0x1f00, &order), 0x2aa);
        // 13 alone, and all fourteen: cores 6 and 7 keep a thread free.
        assert_eq!(spread_mask(0x2000, &order), 1 << 11);
        assert_eq!(spread_mask(0x3fff, &order), 0xffff & !(1 << 13) & !(1 << 15));
        // A processor past the PC's is left out.
        assert_eq!(spread_mask(1 << 20, &order), 0);
        // Numbered core by core in halves instead (0-7 first threads).
        let halves: Vec<(u32, u8, u8, u8)> = (0..16u8).map(|p| (u32::from(p), 0, p, p % 8)).collect();
        assert_eq!(spread_mask(0x1f00, &spread_order(&halves)), 0x1f00);
    }

    #[test]
    fn the_fast_cores_are_those_of_the_best_class_if_there_is_a_worse_one() {
        assert_eq!(fast_of(&[(256, 1), (257, 1), (258, 0)]), [256, 257]);
        assert!(fast_of(&[(256, 0), (257, 0)]).is_empty());
        assert!(fast_of(&[]).is_empty());
        assert!(!cpu_sets().is_empty());
        std::thread::spawn(|| keep_on_fast_cores("test")).join().unwrap();
    }

    #[test]
    fn helpers_keep_to_the_processors_asked_for_or_those_the_title_leaves() {
        assert_eq!(helper_cpus_of("auto"), Some(HelperCpus::Auto));
        assert_eq!(helper_cpus_of(" 0 "), Some(HelperCpus::Off));
        assert_eq!(helper_cpus_of("14,15"), Some(HelperCpus::List(0xc000)));
        assert_eq!(helper_cpus_of("8-11, 14"), Some(HelperCpus::List(0x4f00)));
        for bad in ["x", "15-14", "64", "1,,y", ","] {
            assert_eq!(helper_cpus_of(bad), None, "{bad:?}");
        }
        let all = 0xffff;
        // The 7700: the title pins 0-13.
        assert_eq!(helper_processors(HelperCpus::Auto, 0x3fff, all), 0xc000);
        assert_eq!(helper_processors(HelperCpus::Auto, 0, all), 0);
        assert_eq!(helper_processors(HelperCpus::Off, 0x3fff, all), 0);
        assert_eq!(helper_processors(HelperCpus::List(0x3_0000), 0, all), 0);
        assert_eq!(helper_processors(HelperCpus::List(0xc000), 0x3fff, all), 0xc000);
        assert!(helper_keeps(0, 0xc000) && helper_keeps(1, 0xc000) && !helper_keeps(2, 0xc000));
        assert!(!helper_keeps(0, 0));
        assert!(core_now() != u32::MAX || all_processors() == 0);
    }
}
