//! Looks again at textures picked by index by the write journal, not by
//! fingerprint, where the journal sees every write
//! (`VICTORY_HEAP_RECHECK_JOURNAL=1`; off by default; `crate::asked!`, so
//! `VICTORY_AB` can flip it while the title runs).
//!
//! A slot uploaded whole is looked at again after 4, 12, 40, 120 and 400
//! frames (`RECHECK_FRAMES`; every frame while it is hot): its title memory
//! is fingerprinted (up to 48 KiB read and hashed, `texture::fingerprint`)
//! and compared with the print taken at its upload. The write journal
//! (`crate::watch`) already knows, for write-watched memory (the kernel's
//! write watch) and for view memory the guards hold read-only, which pages
//! the title wrote since a given asking. With the switch, when the print is
//! taken after an upload the journal is asked about the texture's memory
//! too, and its answer's number kept as the texture's mark ([`noted`]); a
//! look again asks the journal ([`look`]) and, if no page of the memory was
//! found written after the mark, the texture is as it was, with no
//! fingerprint. A page found written after it (the title wrote it, or the
//! write was found only now) is looked at by fingerprint as before; the
//! same print then moves the mark to the new answer.
//!
//! Where the journal is not asked (the fingerprint as before): memory whose
//! pages the title shows at other addresses too (a write through another
//! view is noted there, not here; `inplace::other_views`), memory partly
//! guarded (asking would guard the rest: more faults for the title), memory
//! neither write-watched nor guarded, and textures whose mark was not taken
//! (uploaded before the switch came on, or past [`MOST`] kept).
//!
//! Why the mark holds: it is the number of a journal answer made when the
//! print is taken, before the upload reads the texture's memory (the staging
//! buffer is brought up to date at the submission, `Step::Texture`). A write
//! after that answer is found by a later asking, whose number is higher; a
//! write the answer itself found was there before the read. An answer from
//! the submission's ahead asking carries that asking's older number: writes
//! after it are found later, with a higher number, and are fingerprinted
//! (a needless fingerprint, never a missed write). Mapping changes over the
//! memory are not in the journal: they make the slot due as written
//! (`HostHeap::texture_slots_remapped`), which drops its look again.
//! What a slot found the same bytes as its host copy (`texture::unchanged`)
//! is marked after that look read the memory: a write between the two is
//! missed by the mark as it is by the print taken there today.

use std::collections::HashMap;
use std::sync::Mutex;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering};

/// `VICTORY_HEAP_RECHECK_JOURNAL=1`.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_HEAP_RECHECK_JOURNAL")
}

/// Marks kept at most; past it they are all let go (the looks again then
/// fingerprint until new marks are taken).
const MOST: usize = 1 << 17;

/// How the journal is asked about a texture's memory.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Write-watched memory: the kernel's write watch.
    Watched,
    /// View memory all of whose blocks the guards hold read-only.
    Guarded,
}

/// A texture's mark: its bytes and print at its upload (the look again's
/// record), how its memory is asked about, and the journal's number then.
struct Mark {
    len: u64,
    print: u64,
    way: Way,
    asked: u64,
}

/// By the texture memory's address.
static MARKS: Mutex<Option<HashMap<u64, Mark>>> = Mutex::new(None);

/// Since the last frame line: looks again the journal answered (nothing
/// written), those it found written (then fingerprinted), those it was not
/// asked for (aliased, partly guarded, neither watched nor guarded, no
/// mark); marks taken, and those refused for the same reasons.
#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
#[cfg(feature = "diagnostics")]
const ANSWERED: usize = 0;
#[cfg(feature = "diagnostics")]
const WRITTEN: usize = 1;
#[cfg(feature = "diagnostics")]
const NOT_ASKED: usize = 2;
#[cfg(feature = "diagnostics")]
const MARKED: usize = 3;
#[cfg(feature = "diagnostics")]
const UNMARKED: usize = 4;

#[cfg(feature = "diagnostics")]
fn counted(what: usize) {
    COUNTS[what].fetch_add(1, Ordering::Relaxed);
}

/// How `[start, end)` can be asked about, if it can.
fn way(start: usize, end: usize) -> Option<Way> {
    // (`None`: shown in very many views.)
    if !crate::inplace::other_views(start, end)?.is_empty() {
        return None;
    }
    if !crate::watch::guarded(start, end) {
        Some(Way::Watched)
    } else if crate::watch::guarded_all(start, end) {
        Some(Way::Guarded)
    } else {
        None
    }
}

/// The journal's answer for `[start, end)` asked `way`: its number, and
/// whether no page was found written after `mark`.
fn ask(way: Way, start: usize, end: usize, mark: u64) -> Option<(u64, bool)> {
    crate::watch::with_writes(start, end, way == Way::Guarded, |now, written| {
        (now, written.iter().all(|&(_, w)| w <= mark))
    })
}

/// The print `print` of the texture memory `[at, at + len)` was just taken
/// for its look again: its mark is taken with it (with the switch on).
pub(super) fn noted(at: u64, len: u64, print: u64) {
    if !on() {
        return;
    }
    let (start, end) = (at as usize, at.saturating_add(len) as usize);
    let mark = way(start, end).and_then(|by| ask(by, start, end, 0).map(|(asked, _)| Mark { len, print, way: by, asked }));
    #[cfg(feature = "diagnostics")]
    counted(if mark.is_some() { MARKED } else { UNMARKED });
    let mut marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
    let marks = marks.get_or_insert_with(HashMap::new);
    match mark {
        Some(mark) => {
            if marks.len() >= MOST {
                marks.clear();
            }
            marks.insert(at, mark);
        }
        None => {
            marks.remove(&at);
        }
    }
}

/// What a look again found by the journal ([`look`]).
pub(super) enum Look {
    /// Nothing written since the mark: as it was uploaded.
    Unchanged,
    /// A page found written since: the fingerprint decides; the journal's
    /// number of this answer, for [`Look::confirmed`].
    Written(u64),
    /// Not asked (or the switch is off): the fingerprint decides.
    NotAsked,
}

/// A look again at texture memory `[at, at + len)` uploaded with the print
/// `print`.
pub(super) fn look(at: u64, len: u64, print: u64) -> Look {
    if !on() {
        return Look::NotAsked;
    }
    let (start, end) = (at as usize, at.saturating_add(len) as usize);
    let known = {
        let marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
        marks.as_ref().and_then(|m| m.get(&at)).filter(|m| m.len == len && m.print == print).map(|m| (m.way, m.asked))
    };
    // (Its way asked again: a view of its pages elsewhere, or a block let
    // go by the guards since, is fingerprinted.)
    let answer = known.filter(|&(by, _)| way(start, end) == Some(by)).and_then(|(by, mark)| ask(by, start, end, mark));
    match answer {
        Some((_, true)) => {
            #[cfg(feature = "diagnostics")]
            counted(ANSWERED);
            Look::Unchanged
        }
        Some((now, false)) => {
            #[cfg(feature = "diagnostics")]
            counted(WRITTEN);
            Look::Written(now)
        }
        None => {
            #[cfg(feature = "diagnostics")]
            counted(NOT_ASKED);
            Look::NotAsked
        }
    }
}

impl Look {
    /// The fingerprint found the texture as it was uploaded after this
    /// look: its mark moves to this look's answer (the print was read after
    /// it, so a write after the answer is found later, numbered higher).
    pub(super) fn confirmed(&self, at: u64, len: u64, print: u64) {
        let Look::Written(now) = *self else { return };
        let mut marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mark) = marks.as_mut().and_then(|m| m.get_mut(&at)).filter(|m| m.len == len && m.print == print) {
            mark.asked = now;
        }
    }
}

/// For the frame line, with the switch on or anything counted.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [answered, written, not_asked, marked, unmarked] =
        std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames.max(1e-9));
    if !on() && answered + written + not_asked + marked + unmarked == 0.0 {
        return;
    }
    tracing::info!(
        "looks again at textures picked by index by the write journal per frame (VICTORY_HEAP_RECHECK_JOURNAL {}): \
         {answered:.1} answered with nothing written (no fingerprint), {written:.1} found written since the upload \
         (fingerprinted), {not_asked:.1} not asked (another view of the pages, partly guarded, neither watched nor \
         guarded, or no mark: fingerprinted); marks taken at uploads {marked:.1}, refused {unmarked:.1}",
        if on() { "on" } else { "off" },
    );
}
