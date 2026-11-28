//! What the card's merge pass (`super::MERGE`) does to each word, and how a
//! copy's runs are cut for it: plain Rust that calls nothing of the host's,
//! so that it is checked anywhere, against what the CPU's refresh does
//! today (`reference`).

/// What a run asks of the card: what the CPU's refresh would have done with
/// it. Stronger kinds copy at least what weaker ones copy, so where runs of
/// two kinds overlap the stronger one is done (the CPU did both).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Mode {
    /// The words title memory holds otherwise than the CPU's side, and only
    /// those (`Shadow::take` with only changes sent: `dword_runs`).
    Changed = 1,
    /// Each 4 KiB page of title memory in the run whole, if title memory
    /// and the CPU's side differ anywhere in it (`Shadow::take_landed`).
    Echo = 2,
    /// All of it (`Shadow::copy`).
    Whole = 3,
}

/// The shader's numbers for the kinds (`MERGE`'s `mode`).
#[cfg(test)]
pub(crate) const WHOLE: u32 = Mode::Whole as u32;

/// Title memory's pages that the echo check takes whole.
pub(crate) const PAGE: usize = 4096;

/// The words one group of the shader holds: a chunk is at most [`PAGE`]
/// bytes at any byte offset, 1,025 words, and a group has 64 threads.
#[cfg(test)]
pub(crate) const WORDS_PER_THREAD: usize = 17;

/// `runs` (copy offsets, from, to, kind) as pieces that do not overlap, in
/// order, each byte with the strongest kind of the runs that hold it;
/// pieces of one kind that touch are one.
pub(crate) fn segments(runs: &[(usize, usize, Mode)]) -> Vec<(usize, usize, Mode)> {
    let mut edges: Vec<(usize, i32, Mode)> = Vec::with_capacity(runs.len() * 2);
    for &(a, b, mode) in runs.iter().filter(|r| r.0 < r.1) {
        edges.push((a, 1, mode));
        edges.push((b, -1, mode));
    }
    edges.sort_unstable_by_key(|e| e.0);
    let mut open = [0i32; 4];
    let mut out: Vec<(usize, usize, Mode)> = Vec::new();
    let mut at = 0usize;
    let mut i = 0;
    while i < edges.len() {
        let here = edges[i].0;
        // The piece [at, here) has the kind open before `here`.
        let strongest = [Mode::Whole, Mode::Echo, Mode::Changed].into_iter().find(|&m| open[m as usize] > 0);
        if let Some(mode) = strongest
            && at < here
        {
            match out.last_mut() {
                Some(last) if last.1 == at && last.2 == mode => last.1 = here,
                _ => out.push((at, here, mode)),
            }
        }
        while i < edges.len() && edges[i].0 == here {
            open[edges[i].2 as usize] += edges[i].1;
            i += 1;
        }
        at = here;
    }
    out
}

/// What of `runs` lies in `[from, to)`, taken out of them (the rest of each
/// run stays, with its kind).
pub(crate) fn carve(runs: &mut Vec<(usize, usize, Mode)>, from: usize, to: usize) -> Vec<(usize, usize, Mode)> {
    if from >= to || !runs.iter().any(|r| r.0 < to && from < r.1) {
        return Vec::new();
    }
    let mut inside = Vec::new();
    let mut kept = Vec::with_capacity(runs.len() + 2);
    for &(a, b, mode) in runs.iter() {
        if b <= from || to <= a {
            kept.push((a, b, mode));
            continue;
        }
        inside.push((a.max(from), b.min(to), mode));
        if a < from {
            kept.push((a, from, mode));
        }
        if to < b {
            kept.push((to, b, mode));
        }
    }
    *runs = kept;
    inside
}

/// The shader's work for `segments` of a copy of title memory from `start`
/// on: per chunk its offset, bytes and kind, each chunk inside one
/// [`PAGE`] of title memory (where the echo check decides). Offsets fit
/// 32 bits: a copy in the card's memory is under 1 GiB.
pub(crate) fn chunks(start: usize, segments: &[(usize, usize, Mode)]) -> Vec<[u32; 4]> {
    let mut out = Vec::new();
    for &(a, b, mode) in segments {
        let mut at = a;
        while at < b {
            let next = (((start + at) / PAGE + 1) * PAGE - start).min(b);
            out.push([at as u32, (next - at) as u32, mode as u32, 0]);
            at = next;
        }
    }
    out
}

/// The bytes of the word at `w` (a multiple of 4) that lie in `[lo, hi)`,
/// as a mask of the word (byte 0 lowest).
#[cfg(test)]
pub(crate) fn inside(w: usize, lo: usize, hi: usize) -> u32 {
    let mut m = 0u32;
    for b in 0..4 {
        if (lo..hi).contains(&(w + b)) {
            m |= 0xff << (8 * b);
        }
    }
    m
}

#[cfg(test)]
fn word(bytes: &[u8], w: usize) -> u32 {
    u32::from_le_bytes([bytes[w], bytes[w + 1], bytes[w + 2], bytes[w + 3]])
}

#[cfg(test)]
fn put(bytes: &mut [u8], w: usize, mask: u32, value: u32) {
    let now = (word(bytes, w) & !mask) | (value & mask);
    bytes[w..w + 4].copy_from_slice(&now.to_le_bytes());
}

/// How many bytes of `x` are not zero.
#[cfg(test)]
fn bytes_in(x: u32) -> usize {
    x.to_le_bytes().iter().filter(|&&b| b != 0).count()
}

/// One chunk as the shader does it, word by word: `title` is title memory
/// and `sent` the CPU's side (what the card's side was last sent), `card`
/// the card's side, all at copy offsets and as long as the copy rounded up
/// to a word. `keep`: `VICTORY_CARD_MERGE_KEEP`'s rule for [`Mode::Changed`]
/// (a word a shader changed since it was sent stays the shader's; where the
/// title holds the same, that is the new baseline). Returns the bytes of the
/// card's side changed.
#[cfg(test)]
pub(crate) fn merge_chunk(chunk: [u32; 4], keep: bool, title: &[u8], sent: &mut [u8], card: &mut [u8]) -> usize {
    let (lo, hi, mode) = (chunk[0] as usize, (chunk[0] + chunk[1]) as usize, chunk[2]);
    let base = lo & !3;
    // The first pass of the group: the words, and whether any differs.
    let words: Vec<(usize, u32, u32, u32)> = (0..64 * WORDS_PER_THREAD)
        .map(|k| base + k * 4)
        .take_while(|&w| w < hi)
        .map(|w| {
            let m = inside(w, lo, hi);
            (w, m, word(title, w), word(sent, w))
        })
        .collect();
    assert!(words.last().is_none_or(|w| w.0 + 4 >= hi), "a chunk longer than a group holds");
    let differs = words.iter().any(|&(_, m, t, s)| (t ^ s) & m != 0);
    let whole = mode == WHOLE || (mode == Mode::Echo as u32 && differs);
    let mut changed = 0;
    for &(w, m, t, s) in &words {
        let d = (t ^ s) & m;
        if m == 0 || !(whole || (mode == Mode::Changed as u32 && d != 0)) {
            continue;
        }
        let now = word(card, w);
        let shader = keep && mode == Mode::Changed as u32 && (now ^ s) & m != 0;
        let to_card = !shader && (now ^ t) & m != 0;
        let to_sent = d != 0 && (!shader || (now ^ t) & m == 0);
        if to_card {
            changed += bytes_in((now ^ t) & m);
            put(card, w, m, t);
        }
        if to_sent {
            put(sent, w, m, t);
        }
    }
    changed
}

/// What the CPU's refresh does today with a run of each kind, byte by byte
/// (for the tests): the CPU's side takes title memory where it copies, and
/// the card's side gets what was sent. `start` is where the copy begins in
/// title memory.
#[cfg(test)]
pub(crate) fn reference(start: usize, run: (usize, usize, Mode), title: &[u8], sent: &mut [u8], card: &mut [u8]) {
    let (a, b, mode) = run;
    let copy = |from: usize, to: usize, sent: &mut [u8], card: &mut [u8]| {
        sent[from..to].copy_from_slice(&title[from..to]);
        card[from..to].copy_from_slice(&title[from..to]);
    };
    match mode {
        Mode::Whole => copy(a, b, sent, card),
        Mode::Echo => {
            let mut at = a;
            while at < b {
                let next = (((start + at) / PAGE + 1) * PAGE - start).min(b);
                if title[at..next] != sent[at..next] {
                    copy(at, next, sent, card);
                }
                at = next;
            }
        }
        Mode::Changed => {
            // `dword_runs`: every dword of title memory with a byte that
            // changed, cut to the run.
            for i in a..b {
                if title[i] != sent[i] {
                    let lo = ((start + i) & !3).max(start + a) - start;
                    let hi = ((start + i) | 3).min(start + b - 1) + 1 - start;
                    copy(lo, hi, sent, card);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(seed: &mut u64) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 8) as usize
    }

    const MODES: [Mode; 3] = [Mode::Changed, Mode::Echo, Mode::Whole];

    /// The pieces hold every byte of the runs once, with the strongest kind
    /// that holds it, and nothing else.
    #[test]
    fn segments_hold_each_byte_once_with_its_strongest_kind() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..500 {
            let runs: Vec<(usize, usize, Mode)> = (0..random(&mut seed) % 12)
                .map(|_| {
                    let a = random(&mut seed) % 300;
                    (a, a + random(&mut seed) % 60, MODES[random(&mut seed) % 3])
                })
                .collect();
            let segs = segments(&runs);
            for w in segs.windows(2) {
                assert!(w[0].1 <= w[1].0, "{segs:?}");
                assert!(w[0].1 < w[1].0 || w[0].2 != w[1].2, "touching pieces of one kind are one: {segs:?}");
            }
            for i in 0..400 {
                let want = runs.iter().filter(|r| (r.0..r.1).contains(&i)).map(|r| r.2).max();
                let got = segs.iter().find(|s| (s.0..s.1).contains(&i)).map(|s| s.2);
                assert_eq!(got, want, "byte {i} of {runs:?}: {segs:?}");
            }
        }
        assert!(segments(&[]).is_empty());
        assert!(segments(&[(5, 5, Mode::Whole)]).is_empty());
    }

    /// What a copy at its place takes out of the runs, and what it leaves,
    /// hold every byte of them once, each with its kind.
    #[test]
    fn carving_loses_and_adds_nothing() {
        let mut seed = 0x5151_2020_7777u64;
        for _ in 0..300 {
            let mut runs: Vec<(usize, usize, Mode)> = (0..random(&mut seed) % 8)
                .map(|_| {
                    let a = random(&mut seed) % 200;
                    (a, a + 1 + random(&mut seed) % 50, MODES[random(&mut seed) % 3])
                })
                .collect();
            let before = runs.clone();
            let from = random(&mut seed) % 220;
            let to = from + 1 + random(&mut seed) % 60;
            assert!(carve(&mut runs, to, to).is_empty() && runs == before, "an empty range takes nothing");
            let inside = carve(&mut runs, from, to);
            assert!(inside.iter().all(|r| from <= r.0 && r.1 <= to && r.0 < r.1));
            assert!(runs.iter().all(|r| (r.1 <= from || to <= r.0) && r.0 < r.1));
            for i in 0..300 {
                let count = |v: &[(usize, usize, Mode)]| -> Vec<Mode> {
                    let mut m: Vec<Mode> = v.iter().filter(|r| (r.0..r.1).contains(&i)).map(|r| r.2).collect();
                    m.sort();
                    m
                };
                assert_eq!(count(&[runs.clone(), inside.clone()].concat()), count(&before), "byte {i}");
            }
        }
    }

    /// Chunks cover the pieces exactly, none crosses a page of title memory,
    /// and a group of the shader holds each.
    #[test]
    fn chunks_cover_the_pieces_and_stay_in_a_page() {
        for start in [0usize, 4, 0x1000, 0x34e1_0000, 0xfff4, 0x12_3456_7008] {
            let segs = vec![(0, 3, Mode::Whole), (5, 9000, Mode::Echo), (9000, 9001, Mode::Changed), (20000, 40000, Mode::Whole)];
            let chunks = chunks(start, &segs);
            let mut covered: Vec<(usize, usize, u32)> = Vec::new();
            for c in &chunks {
                let (a, b) = (c[0] as usize, (c[0] + c[1]) as usize);
                assert!(c[1] > 0 && c[1] as usize <= PAGE);
                assert_eq!((start + a) / PAGE, (start + b - 1) / PAGE, "{start:#x} {c:?}");
                assert!((b.div_ceil(4) - a / 4) <= 64 * WORDS_PER_THREAD);
                match covered.last_mut() {
                    Some(last) if last.1 == a && last.2 == c[2] => last.1 = b,
                    _ => covered.push((a, b, c[2])),
                }
            }
            let want: Vec<(usize, usize, u32)> = segs.iter().map(|s| (s.0, s.1, s.2 as u32)).collect();
            assert_eq!(covered, want, "{start:#x}");
        }
    }

    /// The shader's word-by-word rule leaves the CPU's side and the card's
    /// side as today's refresh and send do, for every kind, at any offset,
    /// with shaders' stores in the card's side the CPU's side does not hold.
    #[test]
    fn the_card_merges_as_the_refresh_and_the_send_did() {
        let mut seed = 0x0123_4567_89ab_cdefu64;
        const LEN: usize = 3 * PAGE + 64;
        for round in 0..400 {
            let start = [0usize, 0x1000, 0x34e1_0000, 0x7ff0, 0xd_b790_df00][round % 5];
            let base: Vec<u8> = (0..LEN).map(|_| random(&mut seed) as u8).collect();
            let (mut title, mut sent, mut card) = (base.clone(), base.clone(), base);
            // The title writes some bytes; shaders some others (on the card).
            for _ in 0..random(&mut seed) % 40 {
                let at = random(&mut seed) % (LEN - 8);
                let n = 1 + random(&mut seed) % 8;
                let which = random(&mut seed) % 3;
                for b in &mut [&mut title, &mut card, &mut sent][which][at..at + n] {
                    *b = b.wrapping_add(1 + random(&mut seed) as u8 % 255);
                }
            }
            let a = random(&mut seed) % (LEN - 1);
            let b = (a + 1 + random(&mut seed) % (2 * PAGE + 100)).min(LEN - 4);
            if a >= b {
                continue;
            }
            for mode in MODES {
                let (mut want_sent, mut want_card) = (sent.clone(), card.clone());
                reference(start, (a, b, mode), &title, &mut want_sent, &mut want_card);
                let (mut got_sent, mut got_card) = (sent.clone(), card.clone());
                let mut changed = 0;
                for c in chunks(start, &[(a, b, mode)]) {
                    changed += merge_chunk(c, false, &title, &mut got_sent, &mut got_card);
                }
                assert!(got_sent == want_sent, "round {round} {mode:?} {a}..{b}: the CPU's side");
                assert!(got_card == want_card, "round {round} {mode:?} {a}..{b}: the card's side");
                let differ = card.iter().zip(&want_card).filter(|(x, y)| x != y).count();
                assert_eq!(changed, differ, "round {round} {mode:?}: bytes counted");
                // Done again it changes nothing (a pass run twice, or a run
                // given twice in one submission).
                for c in chunks(start, &[(a, b, mode)]) {
                    assert_eq!(merge_chunk(c, false, &title, &mut got_sent, &mut got_card), 0);
                }
            }
        }
    }

    /// Runs that share a word but no byte leave the other's bytes alone,
    /// whichever goes first (the shader's partial words are atomic).
    #[test]
    fn neighbours_in_one_word_do_not_touch_each_other() {
        let title: Vec<u8> = (0..64u8).collect();
        for order in [false, true] {
            let (mut sent, mut card) = (vec![0xaau8; 64], vec![0x55u8; 64]);
            let mut runs = [(3usize, 6usize, Mode::Whole), (6, 7, Mode::Changed)];
            if order {
                runs.reverse();
            }
            for r in runs {
                for c in chunks(0, &[r]) {
                    merge_chunk(c, false, &title, &mut sent, &mut card);
                }
            }
            assert_eq!(&card[..8], &[0x55, 0x55, 0x55, 3, 4, 5, 6, 0x55]);
            assert_eq!(&sent[..8], &[0xaa, 0xaa, 0xaa, 3, 4, 5, 6, 0xaa]);
        }
    }

    /// `VICTORY_CARD_MERGE_KEEP`: a word a shader changed since it was sent
    /// stays the shader's (today's refresh puts the title's over it); a word
    /// the card holds as the title does becomes the baseline; the rest is as
    /// without it.
    #[test]
    fn keep_leaves_a_word_a_shader_changed() {
        let mut title = vec![0u8; 16];
        let mut sent = vec![0u8; 16];
        let mut card = vec![0u8; 16];
        // Word 0: the title wrote it, no shader: goes to the card.
        title[0] = 1;
        // Word 1: the title and a shader wrote it: the shader's stays.
        title[4] = 2;
        card[4] = 9;
        // Word 2: a landing put the shader's value into title memory: the
        // card holds it, and it becomes the baseline.
        title[8] = 7;
        card[8] = 7;
        // Word 3: only a shader wrote it: nothing.
        card[12] = 5;
        let chunk = [0, 16, Mode::Changed as u32, 0];
        let (mut s, mut c) = (sent.clone(), card.clone());
        assert_eq!(merge_chunk(chunk, true, &title, &mut s, &mut c), 1);
        assert_eq!((c[0], c[4], c[8], c[12]), (1, 9, 7, 5));
        assert_eq!((s[0], s[4], s[8], s[12]), (1, 0, 7, 0));
        // Without it the title's word goes over the shader's, as today.
        merge_chunk(chunk, false, &title, &mut sent, &mut card);
        assert_eq!((card[0], card[4], card[8], card[12]), (1, 2, 7, 5));
        assert_eq!((sent[0], sent[4], sent[8], sent[12]), (1, 2, 7, 0));
    }
}
