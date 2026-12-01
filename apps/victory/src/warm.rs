//! `victory warm`: host pipelines made ahead of a run (`known_pipelines`), in
//! processes of their own: a compiler that crashes or hangs costs one pipeline.
//!
//! What was made is marked in `warm-done.txt` in two ways, a line each:
//! `<translator> <key>`, the title's pipeline under the translator with its
//! settings and the driver (`known::fingerprint`, as before), and
//! `<driver> <name>`, the host pipeline by its library name, the hash of its
//! translated code, root signature and graphics state (`known::made_for`,
//! `known::names`). A warm under the translator of the marks skips the
//! pipelines marked by key without translating anything, as before. After a
//! change of the translator or of its settings, the others are named first
//! (their shaders translated, in this process, into the shader cache the
//! workers read; nothing compiled), and only those whose name is not marked
//! are made: the pipelines whose translation the change left as it was are
//! not made again. Marking by name is from trustno1-coder/VIctory-NVIDIA
//! dc31a059b9 (PR #2731 by dyshay, merged as 633d62395c; GPL-3.0); the
//! marks by key beside it are this tree's. A file of before has only marks by
//! key, which keep counting under their translator.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use victory_hle::known_pipelines as known;

/// Pipelines a process makes before another takes its place: the compiler's
/// and the translations' memory goes with it.
const AT_ONCE: usize = 40;
/// A pipeline that takes longer is taken for one the compiler hangs on.
const LONGEST: Duration = Duration::from_secs(180);

/// As the runs count one that takes long.
const SLOW_MS: f64 = 1000.0;

fn folder() -> Result<PathBuf> {
    let cfg = victory_core::Config::load()?;
    Ok(cfg.cache_subdir("shaders")?.with_file_name("pipelines"))
}

pub fn run(jobs: Option<usize>, limit: Option<usize>, again: bool, used: bool, these: Option<String>) -> Result<()> {
    let dir = folder()?;
    if let Some(these) = these {
        return make(&dir, &these);
    }
    let began = Instant::now();
    victory_hle::known_pipelines::use_translations(dir.with_file_name("shaders"));
    // Marks by key: the translator with its settings, and the driver.
    let fingerprint = known::fingerprint();
    // Marks by name (what is in a host pipeline): the driver alone.
    let marks = known::made_for();
    let done_file = dir.join("warm-done.txt");
    let bad_file = dir.join("warm-bad.txt");
    let keys = known::keys(&dir);
    let listed = read_marks(&done_file, &[fingerprint.as_str(), marks.as_str()]);
    let done_keys = marked(&listed, &fingerprint);
    let done_names = marked(&listed, &marks);
    let bad = std::fs::read_to_string(&bad_file).unwrap_or_default();
    let bad: HashSet<&str> = bad.lines().filter_map(|l| l.split(' ').next()).collect();
    let early = std::fs::read_to_string(dir.join("early-pipelines.txt")).unwrap_or_default();
    let early: HashSet<&str> = early.lines().collect();
    // Those earlier runs drew with first, the others in no order (by key).
    let mut candidates: Vec<usize> = (0..keys.len())
        .filter(|&n| {
            let key = keys[n].as_str();
            (again || !done_keys.contains(key)) && !bad.contains(key) && (!used || early.contains(key))
        })
        .collect();
    candidates.sort_by_key(|&n| (!early.contains(keys[n].as_str()), &keys[n]));
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let jobs = jobs.unwrap_or(cores * 2 / 3).max(1);
    // Named on as many threads as there are processes: the shaders of those
    // not marked under this translator are translated here once each, and the
    // workers read the translations from the shader cache.
    let naming = Instant::now();
    let translated_before = known::translating_ms();
    let names = known::names(&dir, &candidates, jobs);
    let naming_translating = known::translating_ms() - translated_before;
    let naming_s = naming.elapsed().as_secs_f64();
    let unnamed = names.iter().filter(|n| n.is_none()).count();
    let plan = to_make(&candidates, &names, &done_names, again);
    // Those made before by name are marked by key under this translator too:
    // the next warm under it skips them without naming them.
    if !plan.reused.is_empty() {
        let text: String = plan.reused.iter().map(|&n| format!("{fingerprint} {}\n", keys[n])).collect();
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&done_file)
            .and_then(|mut f| f.write_all(text.as_bytes()));
    }
    let names: HashMap<usize, &str> =
        candidates.iter().copied().zip(&names).filter_map(|(n, name)| Some((n, name.as_deref()?))).collect();
    let mut all = plan.make;
    all.truncate(limit.unwrap_or(usize::MAX));
    println!(
        "{} pipelines known, {} made before under this translator ({fingerprint}), {} bad; {} named in {naming_s:.1} s \
         ({:.1} s translating, {unnamed} have no host pipeline here): {} made before by what is in them ({marks}), {} the same \
         as another; {} to make, {jobs} processes",
        keys.len(),
        done_keys.len(),
        bad.len(),
        candidates.len(),
        naming_translating / 1e3,
        plan.reused.len(),
        plan.twins.values().map(Vec::len).sum::<usize>(),
        all.len()
    );
    let chunks: Vec<&[usize]> = all.chunks(AT_ONCE).collect();
    let next = AtomicUsize::new(0);
    let state = Mutex::new((Vec::<f64>::new(), 0usize, 0usize));
    // Of the pipelines' time, the translations': all of it, and the slow ones (program, ms, forms).
    // (Those of the naming are this process's: the workers' then come from the cache.)
    let translating = Mutex::new(0.0f64);
    let slow_translations = Mutex::new(known::take_slow_translations());
    let done_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&done_file)?);
    // (Read back by the runs: these are made beside the others, not before.)
    let slow_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(dir.join("slow-pipelines.txt"))?);
    let bad_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&bad_file)?);
    std::thread::scope(|s| {
        for _ in 0..jobs.min(chunks.len()) {
            s.spawn(|| {
                while let Some(&chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let mut rest = chunk;
                    while !rest.is_empty() {
                        let (made, ended) = child(rest, &translating, &slow_translations, |n, ms, there| {
                            if ms >= SLOW_MS {
                                let _ = writeln!(lock(&slow_out), "\n{} {ms:.0}", keys[n]);
                            }
                            let mut state = lock(&state);
                            state.0.push(ms);
                            state.1 += usize::from(!there);
                            let count = state.0.len();
                            if count.is_multiple_of(1000) {
                                println!("{count} of {}, {:.0} s", all.len(), began.elapsed().as_secs_f64());
                            }
                            drop(state);
                            let twins = plan.twins.get(&n).map_or(&[][..], Vec::as_slice);
                            let text = done_lines(&fingerprint, &marks, &keys, n, twins, names.get(&n).copied(), there);
                            let _ = lock(&done_out).write_all(text.as_bytes());
                        });
                        rest = &rest[made.min(rest.len())..];
                        match (ended, rest.split_first()) {
                            (Some(why), Some((&n, after))) => {
                                // The one it was at.
                                println!("pipeline {n} {}: {why}", keys[n]);
                                let _ = writeln!(lock(&bad_out), "{} {why}", keys[n]);
                                lock(&state).2 += 1;
                                rest = after;
                            }
                            _ => break,
                        }
                    }
                }
            });
        }
    });
    let (mut times, refused, crashed) = state.into_inner().unwrap_or_else(|e| e.into_inner());
    let translating = translating.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut slow = slow_translations.into_inner().unwrap_or_else(|e| e.into_inner());
    slow.sort_by(|a, b| b.1.total_cmp(&a.1));
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times.get((times.len() as f64 * q) as usize).copied().unwrap_or(0.0);
    println!(
        "{} made in {:.0} s ({refused} have no host pipeline, {crashed} ended their process); ms each: median {:.1}, p90 {:.1}, p99 {:.1}, most {:.0}, sum {:.0} s",
        times.len(),
        began.elapsed().as_secs_f64(),
        at(0.5),
        at(0.9),
        at(0.99),
        times.last().copied().unwrap_or(0.0),
        times.iter().sum::<f64>() / 1e3
    );
    if !times.is_empty() {
        let slow_sum: f64 = slow.iter().map(|s| s.1).sum();
        println!(
            "translating: {:.0} s of the pipelines' {:.0} s; {} translations of 250 ms or more took {:.0} s (warm-translations.txt)",
            translating / 1e3,
            times.iter().sum::<f64>() / 1e3,
            slow.len(),
            slow_sum / 1e3
        );
        let mut text = format!("# {fingerprint}: program, ms, forms tried; slowest first\n");
        for (program, ms, forms) in &slow {
            text += &format!("{program} {ms:.0} {forms}\n");
        }
        let _ = std::fs::write(dir.join("warm-translations.txt"), text);
        for (program, ms, forms) in slow.iter().take(10) {
            println!("  {program} {:.1} s, {forms} forms", ms / 1e3);
        }
    }
    Ok(())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Past this, `warm-done.txt` is written again with only the marks that still
/// count ([`read_marks`]): each change of the translator adds a line by key
/// for every pipeline.
const MARKS_KEPT_BYTES: usize = 8 << 20;

/// The text of the marks file at `path`. Past [`MARKS_KEPT_BYTES`] it is
/// first written again (a new file renamed over it) with only the lines
/// under `current`: the marks of other translators and drivers go, and a
/// warm under one of those again names its pipelines (and makes only those
/// whose name is not marked).
fn read_marks(path: &Path, current: &[&str]) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    if text.len() <= MARKS_KEPT_BYTES {
        return text;
    }
    let kept = keep_marks(&text, current);
    let new = path.with_extension("txt.new");
    match std::fs::write(&new, &kept).and_then(|()| std::fs::rename(&new, path)) {
        Ok(()) => kept,
        Err(_) => {
            let _ = std::fs::remove_file(&new);
            text
        }
    }
}

/// The lines of `text` under one of `current`.
fn keep_marks(text: &str, current: &[&str]) -> String {
    text.lines()
        .filter(|line| line.split_once(' ').is_some_and(|(of, _)| current.contains(&of)))
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// What `text` (`warm-done.txt`) marks done under `of`: lines `<of> <what>`,
/// `what` a title pipeline's key under the translator's fingerprint, or a
/// host pipeline's library name under the driver's (`known::made_for`).
fn marked<'a>(text: &'a str, of: &str) -> HashSet<&'a str> {
    text.lines().filter_map(|line| line.split_once(' ').filter(|(f, _)| *f == of).map(|(_, what)| what)).collect()
}

/// What a warm makes of the pipelines it named.
#[derive(Debug, Default, PartialEq)]
struct Plan {
    /// To make, in the order given: each name once, and those with none.
    make: Vec<usize>,
    /// Made before by name (what is in them): not made again.
    reused: Vec<usize>,
    /// Of a pipeline to make, those with the same name after it: made with it.
    twins: HashMap<usize, Vec<usize>>,
}

/// The pipelines of `candidates` (numbers in the file) to make: those whose
/// name (`names`, beside `candidates`) is not in `done` (unless `again`),
/// each name once, and those with no name, made as before (one that has no
/// host pipeline here is never marked by name). From
/// trustno1-coder/VIctory-NVIDIA PR #2731 (dyshay), with the twins kept so
/// that they are marked by key when the one with their name is made.
fn to_make(candidates: &[usize], names: &[Option<String>], done: &HashSet<&str>, again: bool) -> Plan {
    let mut plan = Plan::default();
    let mut first: HashMap<&str, usize> = HashMap::new();
    for (&n, name) in candidates.iter().zip(names) {
        match name.as_deref() {
            Some(name) if !again && done.contains(name) => plan.reused.push(n),
            Some(name) => match first.get(name) {
                Some(&made) => plan.twins.entry(made).or_default().push(n),
                None => {
                    first.insert(name, n);
                    plan.make.push(n);
                }
            },
            None => plan.make.push(n),
        }
    }
    plan
}

/// The lines that mark pipeline `n` made, with `twins` (its name's): each by
/// key under `fingerprint` (also when no host pipeline came, as before), and
/// its name under `marks` when one came.
fn done_lines(
    fingerprint: &str,
    marks: &str,
    keys: &[String],
    n: usize,
    twins: &[usize],
    name: Option<&str>,
    there: bool,
) -> String {
    let mut text = String::new();
    for &k in std::iter::once(&n).chain(twins) {
        text += &format!("{fingerprint} {}\n", keys[k]);
    }
    if there && let Some(name) = name {
        text += &format!("{marks} {name}\n");
    }
    text
}

/// Has a process make `these`; how many it made, and how it ended if not well.
/// Its translations' time is added to `translating`, its slow ones to `slow`.
fn child(
    these: &[usize],
    translating: &Mutex<f64>,
    slow: &Mutex<Vec<(String, f64, u32)>>,
    mut each: impl FnMut(usize, f64, bool),
) -> (usize, Option<String>) {
    let list: Vec<String> = these.iter().map(usize::to_string).collect();
    let spawned = std::env::current_exe().and_then(|exe| {
        use std::os::windows::process::CommandExt;
        const IDLE_PRIORITY_CLASS: u32 = 0x40;
        Command::new(exe)
            .args(["warm", "--these", &list.join(",")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(IDLE_PRIORITY_CLASS)
            .spawn()
    });
    let Ok(mut process) = spawned else { return (these.len(), None) };
    let Some(out) = process.stdout.take() else { return (these.len(), None) };
    let process = Mutex::new(process);
    let (heard, over) = (Mutex::new(Instant::now()), AtomicBool::new(false));
    let hung = AtomicBool::new(false);
    let mut made = 0;
    std::thread::scope(|s| {
        s.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                if lock(&heard).elapsed() > LONGEST {
                    hung.store(true, Ordering::Relaxed);
                    let _ = lock(&process).kill();
                    return;
                }
            }
        });
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            *lock(&heard) = Instant::now();
            let mut words = line.split(' ');
            match words.next() {
                Some("made") => {
                    if let (Some(n), Some(ms), Some(there)) = (words.next(), words.next(), words.next())
                        && let (Ok(n), Ok(ms)) = (n.parse(), ms.parse())
                    {
                        made += 1;
                        if let Some(Ok(t)) = words.next().map(str::parse::<f64>) {
                            *lock(translating) += t;
                        }
                        each(n, ms, there == "1");
                    }
                }
                Some("slow") => {
                    if let (Some(program), Some(Ok(ms)), Some(Ok(forms))) =
                        (words.next(), words.next().map(str::parse::<f64>), words.next().map(str::parse::<u32>))
                    {
                        lock(slow).push((program.to_owned(), ms, forms));
                    }
                }
                _ => {}
            }
        }
        over.store(true, Ordering::Relaxed);
    });
    let status = lock(&process).wait();
    let well = status.as_ref().is_ok_and(|s| s.success());
    if well {
        return (these.len(), None);
    }
    let why = if hung.load(Ordering::Relaxed) {
        format!("hung for {} s", LONGEST.as_secs())
    } else {
        status.map_or_else(|e| e.to_string(), |s| format!("{s}"))
    };
    (made, Some(why))
}

/// What such a process does.
fn make(dir: &Path, these: &str) -> Result<()> {
    let these: Vec<usize> = these.split(',').map(|n| n.parse().context("--these")).collect::<Result<_>>()?;
    let cfg = victory_core::Config::load()?;
    victory_hle::known_pipelines::use_translations(cfg.cache_subdir("shaders")?);
    // (the samplers numbered as in a run: else what the driver keeps of the
    // pipelines made here names them by other numbers)
    victory_hle::known_pipelines::use_sampler_order(dir.to_path_buf());
    // (What the runs' library holds is loaded, not compiled again; it is
    // only read here, by many processes at once.)
    if std::env::var_os("VICTORY_WARM_LIBRARY").is_none_or(|v| v != "0") {
        victory_hle::known_pipelines::use_library_read_only(dir.to_path_buf());
    }
    let mut out = std::io::stdout();
    known::make(dir, &these, |n, came| {
        let told = match came {
            None => writeln!(out, "at {n}"),
            Some((ms, there, translating)) => {
                // (The slow translations first: the parent counts a pipeline when its "made" comes.)
                let slow = known::take_slow_translations()
                    .into_iter()
                    .try_for_each(|(program, ms, forms)| writeln!(out, "slow {program} {ms:.0} {forms}"));
                slow.and_then(|()| writeln!(out, "made {n} {ms:.2} {} {translating:.2}", u8::from(there)))
            }
        };
        if told.and_then(|()| out.flush()).is_err() {
            // Whoever asked is gone.
            std::process::exit(1);
        }
    });
    // Without what a run's end does (nothing to save, the host's threads).
    let _ = out.flush();
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(c: char) -> Option<String> {
        Some(c.to_string().repeat(32))
    }

    fn key(n: usize) -> String {
        format!("{n:032x}")
    }

    /// Marks are read under their own fingerprint only: a file of before (marks
    /// by key under the translator's) still counts under that translator, and
    /// marks by key and by name never count for each other.
    #[test]
    fn marks_are_read_under_their_fingerprint() {
        let (a, b) = (name('a').unwrap(), name('b').unwrap());
        let text = format!("1111111111111111 {a}\n2222222222222222 {b}\n\nfffffffffffffff {b}\nno-space\n");
        assert_eq!(marked(&text, "1111111111111111"), HashSet::from([a.as_str()]));
        assert_eq!(marked(&text, "2222222222222222"), HashSet::from([b.as_str()]));
        assert!(marked(&text, "3333333333333333").is_empty());
    }

    /// The same content is not made again; content that changed (a new name)
    /// is; the same name twice is made once and its twin kept with it; one
    /// with no name is made, as before; `--again` makes every name once.
    #[test]
    fn same_content_is_skipped_and_changed_content_is_made() {
        let made_before = name('a').unwrap();
        let done = HashSet::from([made_before.as_str()]);
        // 10: unchanged; 11: its code changed (a new name); 12: the same as 11;
        // 13: no host pipeline here; 14: unchanged, as 10.
        let candidates = [10, 11, 12, 13, 14];
        let names = [name('a'), name('c'), name('c'), None, name('a')];
        let plan = to_make(&candidates, &names, &done, false);
        assert_eq!(plan.make, vec![11, 13]);
        assert_eq!(plan.reused, vec![10, 14]);
        assert_eq!(plan.twins, HashMap::from([(11, vec![12])]));
        let plan = to_make(&candidates, &names, &done, true);
        assert_eq!(plan.make, vec![10, 11, 13]);
        assert!(plan.reused.is_empty());
        assert_eq!(plan.twins, HashMap::from([(10, vec![14]), (11, vec![12])]));
        // Nothing marked (another driver): all made, each name once.
        assert_eq!(to_make(&candidates, &names, &HashSet::new(), false).make, vec![10, 11, 13]);
    }

    /// Warms in a row across a change of the translator that changes one
    /// program: the second makes only the pipeline whose translation changed
    /// (and the one with no name), and a third under the same translator names
    /// nothing.
    #[test]
    fn a_translator_change_makes_only_what_it_changed() {
        let keys: Vec<String> = (0..4).map(key).collect();
        let (driver, before, after) = ("dddddddddddddddd", "1111111111111111", "2222222222222222");
        // The first warm (translator `before`): all four made, 3 with no host pipeline.
        let names = [name('a'), name('b'), name('c'), None];
        let plan = to_make(&[0, 1, 2, 3], &names, &HashSet::new(), false);
        assert_eq!(plan.make, vec![0, 1, 2, 3]);
        let mut file = String::new();
        for &n in &plan.make {
            file += &done_lines(before, driver, &keys, n, &[], names[n].as_deref(), names[n].is_some());
        }
        // The second (translator `after`): nothing is marked by key under it,
        // so all are named; pipeline 1's code changed.
        let done_keys = marked(&file, after);
        let candidates: Vec<usize> = (0..4).filter(|&n| !done_keys.contains(keys[n].as_str())).collect();
        assert_eq!(candidates, vec![0, 1, 2, 3]);
        let names = [name('a'), name('x'), name('c'), None];
        let plan = to_make(&candidates, &names, &marked(&file, driver), false);
        assert_eq!(plan.make, vec![1, 3], "the changed one and the one with no name");
        assert_eq!(plan.reused, vec![0, 2]);
        for &n in &plan.reused {
            file += &format!("{after} {}\n", keys[n]);
        }
        for &n in &plan.make {
            file += &done_lines(after, driver, &keys, n, &[], names[n].as_deref(), names[n].is_some());
        }
        // The third, under `after` again: every pipeline is marked by key, none is named.
        let done_keys = marked(&file, after);
        assert!((0..4).all(|n| done_keys.contains(keys[n].as_str())));
        // Back to `before`: its marks by key still count.
        assert_eq!(marked(&file, before).len(), 4);
    }

    /// A pipeline made with its twins marks each of them by key, and its name
    /// only when a host pipeline came.
    #[test]
    fn a_made_pipeline_marks_its_twins_and_its_name() {
        let keys: Vec<String> = (0..3).map(key).collect();
        let n = name('n').unwrap();
        let text = done_lines("ffffffffffffffff", "dddddddddddddddd", &keys, 0, &[2], Some(n.as_str()), true);
        assert_eq!(text, format!("ffffffffffffffff {}\nffffffffffffffff {}\ndddddddddddddddd {n}\n", keys[0], keys[2]));
        let text = done_lines("ffffffffffffffff", "dddddddddddddddd", &keys, 1, &[], Some(n.as_str()), false);
        assert_eq!(text, format!("ffffffffffffffff {}\n", keys[1]), "no host pipeline: no mark by name");
    }

    /// A long marks file keeps only the marks under the current fingerprints.
    #[test]
    fn only_current_marks_are_kept() {
        let text = "aaaa k1\nbbbb n1\ncccc k2\nbroken\naaaa k3\n";
        assert_eq!(keep_marks(text, &["aaaa", "bbbb"]), "aaaa k1\nbbbb n1\naaaa k3\n");
        let dir = std::env::temp_dir().join(format!("victory-warm-marks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("warm-done.txt");
        let long: String = (0..MARKS_KEPT_BYTES / 10 + 1).map(|n| format!("old {n:06}\n")).collect::<String>() + "aaaa k1\n";
        std::fs::write(&path, &long).unwrap();
        assert_eq!(read_marks(&path, &["aaaa"]), "aaaa k1\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "aaaa k1\n");
        assert_eq!(read_marks(&path, &["bbbb"]), "aaaa k1\n", "a short file is read as it is");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
