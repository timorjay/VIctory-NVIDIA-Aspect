//! Pieces of the host pipeline library: what a run makes, kept in small
//! libraries of their own beside the library and saved in the background
//! while the title plays (`VICTORY_LIBRARY_PIECES=1`, read once; off by
//! default).
//!
//! The library is written whole: the host's library has no way to write
//! only what was added (`ID3D12PipelineLibrary::Serialize` writes all of it).
//! Past `VICTORY_LIBRARY_SAVE_PLAY_MB` (256) it is saved at a clean end only,
//! and a run ended by force loses every pipeline it made: the player's three
//! runs of 1 Dec (423 MB library, each ended by force, exit -1) made 1,086,
//! 14 and 684 pipelines, none kept, and the early and slow lists were not
//! written either (`early-pipelines.txt` is of 17:42, before the session).
//! The ray-tracing part waited 205 s for pipelines in 22 minutes, 190 s of it
//! in 19 frames of 10 s while some 200 new compute pipelines were made (p90
//! 8.4 s of the driver's each); the next such run makes them all again.
//!
//! So each pipeline made is also stored in this run's piece, a library of
//! its own that starts empty; a thread of its own (`victory-library-pieces`,
//! below normal) saves the piece every `VICTORY_LIBRARY_PIECE_S` seconds (15)
//! if pipelines were added, and writes the early and slow lists if they
//! changed. A piece past `VICTORY_LIBRARY_PIECE_MB` (64) is saved a last time
//! and another is started: a save writes one piece, never the library.
//! Pipelines made while a save has the piece are stored after it, as the
//! library's are ([`super::LATER`]): no worker waits for a save.
//!
//! The next run maps the pieces as it maps the library ([`super::Blob`]) and
//! loads from them what the library does not hold; such a pipeline is stored
//! in the library too, so that its save at a clean end holds it. At a clean
//! end whose save left the library whole, the pieces whose every pipeline
//! the run met are let go: this run's own at once, earlier runs' (mapped
//! now) at the next start ([`DONE_FILE`]). Pieces past
//! `VICTORY_LIBRARY_PIECES_MB` (1024; 0: no limit) are let go oldest first at
//! the start. They go with the library on a change of adapter or driver, or
//! of the static samplers' order (`super::library_files`).
//!
//! Each piece has the names it holds beside it (`.names`, written before the
//! piece, so it never names fewer than the piece holds): a load asks only
//! the pieces that name the pipeline, and a piece is let go only once every
//! name in it was met.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{HSTRING, Interface, PCWSTR};

use super::{Blob, Mapped};

/// The start of each piece's file names: `<PREFIX><ms>-<process>-<n>.bin`,
/// with `.names` beside it (and `.tmp` while it is written).
const PREFIX: &str = "host-pipelines.piece-";
/// The pieces a clean end found in the library it saved, to be let go at the
/// next start (one file name a line).
const DONE_FILE: &str = "host-pipelines.pieces-done.txt";

/// `VICTORY_LIBRARY_PIECES=1`: pieces are kept, read and let go. Read once.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_PIECES").is_some_and(|v| v == "1"))
}

/// A number from the environment variable `name`, or `default`.
fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// How often the piece is saved (`VICTORY_LIBRARY_PIECE_S`, 15 s; at least 1).
fn every() -> std::time::Duration {
    static S: OnceLock<u64> = OnceLock::new();
    std::time::Duration::from_secs(*S.get_or_init(|| number("VICTORY_LIBRARY_PIECE_S", 15).max(1)))
}

/// A piece this large is saved a last time and another started
/// (`VICTORY_LIBRARY_PIECE_MB`, 64; at least 1).
fn piece_bytes() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| number("VICTORY_LIBRARY_PIECE_MB", 64).max(1)) << 20
}

/// The pieces kept at most, all together (`VICTORY_LIBRARY_PIECES_MB`, 1024;
/// 0: no limit).
fn all_bytes() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| number("VICTORY_LIBRARY_PIECES_MB", 1024)) << 20
}

/// Since the start: pipelines loaded from pieces, stored in this run's
/// pieces, piece saves, the bytes and microseconds they took.
static LOADED: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static SAVES: AtomicU64 = AtomicU64::new(0);
static SAVED_BYTES: AtomicU64 = AtomicU64::new(0);
static SAVE_US: AtomicU64 = AtomicU64::new(0);
/// The run has ended cleanly ([`finish`]): nothing is stored or saved after.
static FINISHED: AtomicBool = AtomicBool::new(false);

/// A piece an earlier run left: its library, the bytes it is made from (they
/// must outlive it), its file's name, and the names it holds (`None`: not
/// known, its `.names` file is missing).
struct Read {
    library: ID3D12PipelineLibrary1,
    _blob: Blob,
    file: String,
    names: Option<HashSet<String>>,
}

/// This run's piece being filled.
struct Writing {
    library: ID3D12PipelineLibrary1,
    file: String,
    names: Vec<String>,
    /// Stored since its last save.
    added: usize,
}

struct Pieces {
    dir: PathBuf,
    device: ID3D12Device1,
    read: Vec<Read>,
    writing: Mutex<Option<Writing>>,
    /// Pipelines made while a save had [`Pieces::writing`]: stored after.
    later: Mutex<Vec<(String, ID3D12PipelineState)>>,
    /// This run's pieces saved so far, by file name.
    written: Mutex<Vec<String>>,
    /// The pipelines this run loaded or made, by name.
    met: Mutex<HashSet<String>>,
    /// For the file names: the start, in ms since 1970, and the pieces so far.
    stamp: u64,
    numbered: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; a library's calls are made under
// `writing` (this run's piece) or are loads, which the host's library
// synchronises itself (see the parent module's notes; loads of one name are
// serialised there by `same_name`).
unsafe impl Send for Pieces {}
// SAFETY: as above.
unsafe impl Sync for Pieces {}

static PIECES: OnceLock<Pieces> = OnceLock::new();

fn pieces() -> Option<&'static Pieces> {
    PIECES.get()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The names of the pieces' files in `dir` (pieces, their names, torn saves),
/// in order of name: oldest first.
pub(super) fn files(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut all: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(PREFIX))
        .collect();
    all.sort();
    all
}

/// Whether `file` is the name of a piece (not a path elsewhere).
fn a_piece(file: &str) -> bool {
    file.starts_with(PREFIX) && file.ends_with(".bin") && !file.contains(['/', '\\'])
}

/// Removes the piece `file` (`.bin`) and its names; whether the piece is gone.
fn remove_piece(dir: &Path, file: &str) -> bool {
    let path = dir.join(file);
    let _ = std::fs::remove_file(path.with_extension("names"));
    match std::fs::remove_file(&path) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// At the start, with the library loaded: lets go the pieces the last clean
/// end found in the library, and the oldest past the limit; maps the others
/// and starts the thread that saves this run's.
pub(super) fn start(device: &ID3D12Device1, dir: &Path) {
    if !on() {
        return;
    }
    let read_only = super::read_only();
    if !read_only {
        let_go_done(dir);
        for file in files(dir).iter().filter(|f| f.ends_with(".tmp")) {
            let _ = std::fs::remove_file(dir.join(file));
        }
        keep_within(dir, all_bytes());
    }
    let mut read = Vec::new();
    let (mut bytes, mut refused) = (0u64, 0usize);
    for file in files(dir).into_iter().filter(|f| a_piece(f)) {
        let path = dir.join(&file);
        match open(device, &path) {
            Some((library, blob)) => {
                bytes += blob.bytes().len() as u64;
                let names = std::fs::read_to_string(path.with_extension("names"))
                    .ok()
                    .map(|text| text.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect());
                read.push(Read { library, _blob: blob, file, names });
            }
            None => {
                refused += 1;
                if !read_only {
                    remove_piece(dir, &file);
                }
            }
        }
    }
    if !read.is_empty() || refused > 0 {
        tracing::info!(
            pieces = read.len(),
            mb = bytes >> 20,
            refused,
            "host pipeline library: pieces of runs that ended without saving it loaded (VICTORY_LIBRARY_PIECES)"
        );
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let made = Pieces {
        dir: dir.to_path_buf(),
        device: device.clone(),
        read,
        writing: Mutex::new(None),
        later: Mutex::new(Vec::new()),
        written: Mutex::new(Vec::new()),
        met: Mutex::new(HashSet::new()),
        stamp,
        numbered: AtomicU64::new(0),
    };
    if PIECES.set(made).is_err() || read_only {
        return;
    }
    let spawned = std::thread::Builder::new().name("victory-library-pieces".into()).spawn(|| {
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            };
            // SAFETY: this thread's own priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        }
        loop {
            std::thread::sleep(every());
            let Some(p) = pieces() else { return };
            if FINISHED.load(Ordering::Relaxed) {
                return;
            }
            save(p);
            super::write_lists_if_changed(&p.dir);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "host pipeline library pieces: no thread to save them; saved at a clean end only");
    }
}

/// The library in the piece at `path`, and the bytes it is made from; `None`
/// if the file is not there or the host refuses it.
fn open(device: &ID3D12Device1, path: &Path) -> Option<(ID3D12PipelineLibrary1, Blob)> {
    let mapped = if super::mapped() { Mapped::open(path).map(Blob::Mapped) } else { None };
    let blob = match mapped {
        Some(blob) => blob,
        None => Blob::Held(std::fs::read(path).ok().filter(|b| !b.is_empty())?),
    };
    // SAFETY: the bytes outlive the library (kept beside it).
    let made = unsafe { device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(blob.bytes()) };
    match made.and_then(|l| l.cast::<ID3D12PipelineLibrary1>()) {
        Ok(library) => Some((library, blob)),
        Err(e) => {
            tracing::info!(error = %e, piece = %path.display(), "a host pipeline library piece refused; let go");
            None
        }
    }
}

/// Lets go the pieces [`DONE_FILE`] names, unless a library a save left beside
/// the library still waits there (it holds them, and could not take the
/// library's place).
fn let_go_done(dir: &Path) {
    let path = dir.join(DONE_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    if dir.join(super::NEXT_FILE).exists() {
        return;
    }
    let gone = text.lines().filter(|f| a_piece(f)).filter(|f| remove_piece(dir, f)).count();
    let _ = std::fs::remove_file(&path);
    tracing::info!(gone, "host pipeline library pieces let go: the library saved at the last clean end holds them");
}

/// Lets go the oldest pieces until all of them together are within `limit`
/// bytes (0: no limit).
fn keep_within(dir: &Path, limit: u64) {
    if limit == 0 {
        return;
    }
    let sized: Vec<(String, u64)> = files(dir)
        .into_iter()
        .filter(|f| a_piece(f))
        .filter_map(|f| {
            let len = std::fs::metadata(dir.join(&f)).ok()?.len();
            Some((f, len))
        })
        .collect();
    let mut all: u64 = sized.iter().map(|(_, len)| len).sum();
    let (mut gone, mut gone_bytes) = (0usize, 0u64);
    for (file, len) in &sized {
        if all <= limit {
            break;
        }
        if remove_piece(dir, file) {
            all -= len;
            gone += 1;
            gone_bytes += len;
        }
    }
    if gone > 0 {
        tracing::info!(
            gone,
            mb = gone_bytes >> 20,
            kept_mb = all >> 20,
            "host pipeline library: the oldest pieces let go, past VICTORY_LIBRARY_PIECES_MB"
        );
    }
}

/// The pipeline named `name` (`wide`) from a piece that names it, loaded by
/// `load`; `None` if none holds it (or there are none).
pub(super) fn load(
    name: &str,
    wide: PCWSTR,
    load: &impl Fn(&ID3D12PipelineLibrary1, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
) -> Option<ID3D12PipelineState> {
    let p = pieces()?;
    for read in &p.read {
        if read.names.as_ref().is_some_and(|names| !names.contains(name)) {
            continue;
        }
        if let Ok(pso) = load(&read.library, wide) {
            LOADED.fetch_add(1, Ordering::Relaxed);
            crate::host::trail(|| format!("pipeline library: loaded {name} from the piece {}", read.file));
            return Some(pso);
        }
    }
    None
}

/// The pipeline `name` was loaded or made this run.
pub(super) fn met(name: &str) {
    if let Some(p) = pieces() {
        lock(&p.met).insert(name.to_owned());
    }
}

/// Stores the pipeline `name`, made now, in this run's piece; after the save
/// that has the piece now, if one has.
pub(super) fn add(name: &str, pso: &ID3D12PipelineState) {
    let Some(p) = pieces() else { return };
    if super::read_only() || FINISHED.load(Ordering::Relaxed) {
        return;
    }
    let mut writing = match p.writing.try_lock() {
        Ok(writing) => writing,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            lock(&p.later).push((name.to_owned(), pso.clone()));
            return;
        }
    };
    p.store(&mut writing, name, pso);
}

impl Pieces {
    /// Stores `pso` as `name` in the piece being filled, starting one if none
    /// is. Called with [`Pieces::writing`] held.
    fn store(&self, writing: &mut Option<Writing>, name: &str, pso: &ID3D12PipelineState) {
        if writing.is_none() {
            // SAFETY: an empty library reads no bytes.
            let made = unsafe { self.device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(&[]) };
            match made.and_then(|l| l.cast::<ID3D12PipelineLibrary1>()) {
                Ok(library) => {
                    let n = self.numbered.fetch_add(1, Ordering::Relaxed);
                    let file = format!("{PREFIX}{:013}-{}-{n:03}.bin", self.stamp, std::process::id());
                    *writing = Some(Writing { library, file, names: Vec::new(), added: 0 });
                }
                Err(e) => {
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| tracing::warn!(error = %e, "host pipeline library pieces: no piece could be made"));
                    return;
                }
            }
        }
        let Some(w) = writing.as_mut() else { return };
        let wide = HSTRING::from(name);
        // SAFETY: a live pipeline; a name stored already is refused, which
        // leaves the piece as it was.
        if unsafe { w.library.StorePipeline(PCWSTR(wide.as_ptr()), pso) }.is_ok() {
            w.names.push(name.to_owned());
            w.added += 1;
            STORED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Saves this run's piece if pipelines were added to it: its names, then the
/// piece (written to a temporary file and renamed over the last save). A
/// piece past [`piece_bytes`] is left as saved, and the next pipeline starts
/// another.
fn save(p: &Pieces) {
    if FINISHED.load(Ordering::Relaxed) {
        return;
    }
    let mut writing = lock(&p.writing);
    let later = std::mem::take(&mut *lock(&p.later));
    for (name, pso) in later {
        p.store(&mut writing, &name, &pso);
    }
    let Some(w) = writing.as_mut() else { return };
    if w.added == 0 {
        return;
    }
    let began = std::time::Instant::now();
    // SAFETY: a plain query.
    let size = unsafe { w.library.GetSerializedSize() };
    let path = p.dir.join(&w.file);
    let tmp = path.with_extension("tmp");
    // The names first: a piece never holds a name its names do not.
    let written = super::write_atomically(&path.with_extension("names"), w.names.join("\n").as_bytes())
        .and_then(|()| super::serialise(&w.library, &tmp, size))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        tracing::warn!(error = %e, piece = %w.file, "host pipeline library piece not saved");
        return;
    }
    let new = std::mem::take(&mut w.added);
    let us = began.elapsed().as_micros() as u64;
    let saves = SAVES.fetch_add(1, Ordering::Relaxed) + 1;
    let all = SAVED_BYTES.fetch_add(size as u64, Ordering::Relaxed) + size as u64;
    let all_us = SAVE_US.fetch_add(us, Ordering::Relaxed) + us;
    {
        let mut written = lock(&p.written);
        if !written.contains(&w.file) {
            written.push(w.file.clone());
        }
    }
    tracing::info!(
        piece = %w.file,
        bytes = size,
        pipelines = w.names.len(),
        new,
        ms = us as f64 / 1e3,
        saves,
        all_mb = all >> 20,
        all_ms = all_us / 1000,
        "host pipeline library piece saved (VICTORY_LIBRARY_PIECES)"
    );
    if size as u64 >= piece_bytes() {
        *writing = None;
    }
}

/// At a clean end, after the library's save: `whole` when the library on disk
/// (or the one waiting beside it) holds every pipeline this run stored in it.
/// Then the pieces whose every pipeline this run met are let go (this run's
/// own at once, unless a library waits beside the library; earlier runs',
/// mapped now, at the next start). Otherwise this run's piece is saved a last
/// time.
pub(super) fn finish(whole: bool) {
    let Some(p) = pieces() else { return };
    if super::read_only() {
        return;
    }
    if !whole {
        save(p);
        super::write_lists_if_changed(&p.dir);
        tracing::info!(
            loaded = LOADED.load(Ordering::Relaxed),
            stored = STORED.load(Ordering::Relaxed),
            "host pipeline library not saved whole: this run's pieces are kept"
        );
        return;
    }
    super::write_lists_if_changed(&p.dir);
    FINISHED.store(true, Ordering::Relaxed);
    // (Held while the pieces go: no save starts meanwhile.)
    let mut writing = lock(&p.writing);
    *writing = None;
    let met = std::mem::take(&mut *lock(&p.met));
    let next_waits = p.dir.join(super::NEXT_FILE).exists();
    let mut later = Vec::new();
    let mut gone = 0usize;
    for file in std::mem::take(&mut *lock(&p.written)) {
        if !next_waits && remove_piece(&p.dir, &file) {
            gone += 1;
        } else {
            later.push(file);
        }
    }
    let met_whole: Vec<String> = p
        .read
        .iter()
        .filter(|r| r.names.as_ref().is_some_and(|names| !names.is_empty() && names.is_subset(&met)))
        .map(|r| r.file.clone())
        .collect();
    let earlier = met_whole.len();
    later.extend(met_whole);
    if !later.is_empty() {
        let listed = std::fs::read_to_string(p.dir.join(DONE_FILE)).unwrap_or_default();
        let mut all: Vec<&str> = listed.lines().filter(|f| a_piece(f)).collect();
        for file in &later {
            if !all.contains(&file.as_str()) {
                all.push(file);
            }
        }
        if let Err(e) = super::write_atomically(&p.dir.join(DONE_FILE), all.join("\n").as_bytes()) {
            tracing::warn!(error = %e, "host pipeline library pieces to let go at the next start not written");
        }
    }
    tracing::info!(
        loaded = LOADED.load(Ordering::Relaxed),
        stored = STORED.load(Ordering::Relaxed),
        own_gone = gone,
        earlier_met = earlier,
        kept = p.read.len() - earlier,
        "host pipeline library saved whole: the pieces it holds now are let go"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a piece's own name is a piece: no other file, no path elsewhere.
    #[test]
    fn only_pieces_are_pieces() {
        assert!(a_piece("host-pipelines.piece-1764612345678-1234-000.bin"));
        assert!(!a_piece("host-pipelines.piece-1764612345678-1234-000.names"));
        assert!(!a_piece("host-pipelines.bin"));
        assert!(!a_piece("host-pipelines.pieces-done.txt"));
        assert!(!a_piece("host-pipelines.piece-..\\..\\x.bin"));
        assert!(!a_piece("host-pipelines.piece-../x.bin"));
    }

    /// The oldest pieces go first, until the rest fit; their names go with
    /// them; other files stay.
    #[test]
    fn the_oldest_pieces_go_past_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let piece = |n: u32| format!("{PREFIX}{n:013}-1-000.bin");
        for n in 1..=4 {
            std::fs::write(dir.path().join(piece(n)), vec![0u8; 1000]).unwrap();
            std::fs::write(dir.path().join(piece(n)).with_extension("names"), b"a").unwrap();
        }
        std::fs::write(dir.path().join("host-pipelines.bin"), vec![0u8; 5000]).unwrap();
        keep_within(dir.path(), 2500);
        let left = files(dir.path());
        assert_eq!(
            left,
            [
                piece(3),
                piece(3).replace(".bin", ".names"),
                piece(4),
                piece(4).replace(".bin", ".names")
            ]
        );
        assert!(dir.path().join("host-pipelines.bin").exists());
        keep_within(dir.path(), 0);
        assert_eq!(files(dir.path()).len(), 4, "no limit");
    }

    /// The pieces a clean end listed go at the next start, unless a library
    /// a save left beside the library waits there.
    #[test]
    fn listed_pieces_go_unless_a_library_waits() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (format!("{PREFIX}0000000000001-1-000.bin"), format!("{PREFIX}0000000000002-1-000.bin"));
        for f in [&a, &b] {
            std::fs::write(dir.path().join(f), b"x").unwrap();
        }
        std::fs::write(dir.path().join(DONE_FILE), format!("{a}\n..\\elsewhere.bin\n")).unwrap();
        std::fs::write(dir.path().join(super::super::NEXT_FILE), b"waiting").unwrap();
        let_go_done(dir.path());
        assert!(dir.path().join(&a).exists(), "a library waits: kept");
        assert!(dir.path().join(DONE_FILE).exists());
        std::fs::remove_file(dir.path().join(super::super::NEXT_FILE)).unwrap();
        let_go_done(dir.path());
        assert!(!dir.path().join(&a).exists());
        assert!(dir.path().join(&b).exists());
        assert!(!dir.path().join(DONE_FILE).exists());
    }
}
