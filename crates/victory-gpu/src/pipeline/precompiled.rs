//! Device method 0x218: a compute pipeline from the console's precompiled
//! code, made from the title's own shader container of that code.
//!
//! The method hands over console machine code, not a container: words 5
//! and 6 of its description are the code's address and size. The code's
//! first [`HEAD`] bytes name the program (the console compiler starts every
//! program with its hash), and every such program is also in a container of
//! the title's shader pack. `victory shaders` (the shader cache's
//! `precompile`) writes, under the cache folder `precompiled` beside
//! `shaders`, an index from those bytes to the container's hash
//! (`index-warm.txt`, one `<head hex> <stage> <container hash>` line each;
//! an `index.txt` of the same form is read too) and each container once
//! (`<container hash>.cdxil`). A run looks the code up there and makes the
//! pipeline from the container as `CreateComputePipelineState` would.
//!
//! Ported from ImTaneax/VIctory-RTX3050-4gb (`precompiled.rs`,
//! `create_precompiled_compute`; there from Whiplash-NVIDIA, gear-cgbj
//! cdb5a1e, itself from LukeFarch 5611a2f, 93d2aa3, 34fffb3). GPL-3.0.
//!
//! `VICTORY_PRECOMPILED=0` leaves the method as it was: every call fails and
//! the title goes without the pipeline. On, a call whose code is not in the
//! index (or with no index at all) fails the same way.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::object::{HRESULT, Iid, This};

/// The bytes of a program's code that name it.
pub(crate) const HEAD: usize = 24;

/// The folder of the index and its containers ([`use_precompiled`]).
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Whether device method 0x218 makes pipelines from the index
/// (`VICTORY_PRECOMPILED`; on unless `0`; read once).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRECOMPILED").is_none_or(|v| v != "0"))
}

/// Looks programs up in (or, when translating ahead, writes them to) `dir`.
pub(crate) fn use_precompiled(dir: PathBuf) {
    let _ = DIR.set(dir);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<[u8; HEAD]> {
    if text.len() != 2 * HEAD {
        return None;
    }
    let mut out = [0u8; HEAD];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The console programs of `container`, each by its stage (as the index
/// names it: `Cs`, `Vs`, ...) and its code's first [`HEAD`] bytes.
fn heads(container: &[u8]) -> Vec<(String, [u8; HEAD])> {
    use victory_shader::{Container, FourCC};
    let Ok(c) = Container::parse(container) else {
        return Vec::new();
    };
    let Some(part) = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) else {
        return Vec::new();
    };
    let Ok(programs) = victory_shader::native_programs(part.data) else {
        return Vec::new();
    };
    programs
        .iter()
        .filter_map(|p| Some((format!("{:?}", p.stage), *p.code.first_chunk::<HEAD>()?)))
        .collect()
}

/// Writes container `bytes` as `<hash>.cdxil` in `dir`, unless it is there
/// already with those bytes (one that differs is written again): to a file
/// of its own first, then renamed, so a reader never sees half of it.
fn store_container(dir: &Path, hash: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let file = dir.join(format!("{hash}.cdxil"));
    match std::fs::read(&file) {
        Ok(old) if old == bytes => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let pending = dir.join(format!("{hash}.{}.{}.part", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&pending, bytes)?;
    std::fs::rename(&pending, &file).inspect_err(|_| {
        let _ = std::fs::remove_file(&pending);
    })
}

/// When translating ahead: records the programs of `container` (each by the
/// first [`HEAD`] bytes of its code), so that a run finds the container from
/// the code device method 0x218 hands over. Nothing without a folder
/// ([`use_precompiled`]) or programs. Compute programs only: 0x218 makes
/// nothing else, and the fork's index held some 2,800 compute heads of
/// 25,417, so the containers kept are a tenth or so of the pack's.
pub(crate) fn record(container: &[u8]) {
    let Some(dir) = DIR.get() else { return };
    let mut heads = heads(container);
    heads.retain(|(stage, _)| stage == "Cs");
    if heads.is_empty() {
        return;
    }
    static INDEX: OnceLock<Option<Mutex<WarmIndex>>> = OnceLock::new();
    let Some(index) = INDEX.get_or_init(|| match WarmIndex::open(dir) {
        Ok(f) => Some(Mutex::new(f)),
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "the index of precompiled programs is not written");
            None
        }
    }) else {
        return;
    };
    let hash = blake3::hash(container).to_hex();
    if let Err(error) = store_container(dir, hash.as_str(), container) {
        tracing::warn!(%error, %hash, "a container of precompiled programs is not kept");
        return;
    }
    let mut index = index.lock().unwrap_or_else(|e| e.into_inner());
    for (stage, head) in heads {
        if let Err(error) = index.insert(format!("{} {stage} {hash}", hex(&head))) {
            tracing::warn!(%error, "an entry of the index of precompiled programs is not written");
        }
    }
}

/// `index-warm.txt`, appended to: a line once.
struct WarmIndex {
    file: std::fs::File,
    rows: HashSet<String>,
}

impl WarmIndex {
    fn open(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("index-warm.txt");
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
        let rows = std::fs::read_to_string(&path)?.lines().map(str::to_owned).collect();
        Ok(Self { file, rows })
    }

    fn insert(&mut self, line: String) -> std::io::Result<()> {
        if !self.rows.contains(&line) {
            // An interrupted writer can leave an unterminated tail; a
            // leading newline also parts appends of two processes.
            self.file.write_all(format!("\n{line}\n").as_bytes())?;
            self.rows.insert(line);
        }
        Ok(())
    }
}

/// The index: code head to (stage, container hash), in the order read.
type ProgramIndex = HashMap<[u8; HEAD], Vec<(String, blake3::Hash)>>;

/// Adds the lines of `text`; a line that does not read is passed over, and
/// a stage a head has already keeps its first container.
fn add_entries(map: &mut ProgramIndex, text: &str) {
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let (Some(head), Some(stage), Some(hash)) = (words.next(), words.next(), words.next()) else {
            continue;
        };
        let Some(key) = unhex(head) else { continue };
        let Ok(hash) = blake3::Hash::from_hex(hash) else { continue };
        let entries = map.entry(key).or_default();
        if !entries.iter().any(|(seen, _)| seen == stage) {
            entries.push((stage.to_owned(), hash));
        }
    }
}

/// The index, read on first use (`index.txt` first, then `index-warm.txt`).
fn index() -> &'static ProgramIndex {
    static INDEX: OnceLock<ProgramIndex> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::new();
        if let Some(dir) = DIR.get() {
            for file in ["index.txt", "index-warm.txt"] {
                if let Ok(text) = std::fs::read_to_string(dir.join(file)) {
                    add_entries(&mut map, &text);
                }
            }
        }
        if map.is_empty() {
            tracing::warn!(
                "no index of precompiled programs: device method 0x218 makes no pipeline \
                 (`victory shaders <the title's shader pack>` writes it, once)"
            );
        } else {
            tracing::info!(programs = map.len(), "index of precompiled programs read (device method 0x218)");
        }
        map
    })
}

/// Of `head`'s entries, the first of one of `stages`, else the first.
fn select<'a>(map: &'a ProgramIndex, head: &[u8; HEAD], stages: &[&str]) -> Option<(&'a str, blake3::Hash)> {
    let entries = map.get(head)?;
    let (stage, hash) = entries.iter().find(|(stage, _)| stages.contains(&stage.as_str())).or_else(|| entries.first())?;
    Some((stage, *hash))
}

/// The container kept for hash `full`, if it reads back with that hash.
#[cfg(windows)]
fn read_container(full: blake3::Hash) -> Option<Vec<u8>> {
    let bytes = std::fs::read(DIR.get()?.join(format!("{full}.cdxil"))).ok()?;
    (blake3::hash(&bytes) == full).then_some(bytes)
}

/// The first `N` words of the title's description, read through the kernel:
/// its pointer is not known to be mapped.
#[cfg(windows)]
fn words<const N: usize>(desc: *const u8) -> Option<[u64; N]> {
    let mut bytes = vec![0u8; N * 8];
    (!desc.is_null() && crate::host::read_into(desc, &mut bytes)).then_some(())?;
    Some(std::array::from_fn(|i| u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap_or_default())))
}

/// The compute shader of the code at description words 5 (address) and 6
/// (size), from the index; else why not.
#[cfg(windows)]
fn compute_shader(desc: *const u8) -> Result<std::sync::Arc<super::Shader>, &'static str> {
    let w = words::<7>(desc).ok_or("description unreadable")?;
    let (address, size) = (w[5], w[6]);
    if address < 0x10000 || size < HEAD as u64 {
        return Err("no code in the description");
    }
    let mut head = [0u8; HEAD];
    if !crate::host::read_into(address as *const u8, &mut head) {
        return Err("code unreadable");
    }
    let (stage, full) = select(index(), &head, &["Cs"]).ok_or("code not in the index")?;
    if stage != "Cs" {
        return Err("code found in a container of another stage");
    }
    // A container seen already (a pipeline of the title's own) is shared.
    let known = super::SHADERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|s| s.get(full.as_bytes()))
        .cloned();
    match known {
        Some(shader) => Ok(shader),
        None => Ok(super::shader("compute", &read_container(full).ok_or("indexed container missing or corrupt")?)),
    }
}

/// Since the start: pipelines made, calls that made none.
static CALLS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Device method 0x218, `(this, desc, iid, out)`: the compute pipeline of
/// the precompiled code the description names ([`compute_shader`]); when
/// there is none, or with `VICTORY_PRECOMPILED=0`, the call fails as it
/// always did (`crate::device::unknown_pipeline`, which logs the
/// description): the title goes without that pipeline.
pub(crate) extern "system" fn create_precompiled_compute(this: This, desc: *const u8, iid: *const Iid, out: *mut This) -> HRESULT {
    #[cfg(windows)]
    if on() {
        use std::sync::atomic::Ordering::Relaxed;
        match compute_shader(desc) {
            Ok(shader) => {
                let made = CALLS[0].fetch_add(1, Relaxed) + 1;
                if made <= 4 || made.is_power_of_two() {
                    tracing::info!(made, hash = %shader.hash, "a precompiled compute pipeline made from its container (device method 0x218)");
                }
                return super::hand_out(vec![shader], None, iid, out);
            }
            Err(why) => {
                let missed = CALLS[1].fetch_add(1, Relaxed) + 1;
                if missed <= 4 || missed.is_power_of_two() {
                    tracing::warn!(missed, why, "a precompiled compute pipeline is not made (device method 0x218)");
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = on;
    crate::device::unknown_pipeline::<0x218>(this, desc, iid, out)
}

#[cfg(test)]
mod tests {
    use super::{HEAD, ProgramIndex, WarmIndex, add_entries, hex, select, store_container, unhex};

    #[test]
    fn heads_round_trip_through_hex() {
        let head: [u8; HEAD] = std::array::from_fn(|i| (i * 11) as u8);
        assert_eq!(unhex(&hex(&head)), Some(head));
        assert_eq!(unhex("00"), None);
        assert_eq!(unhex(&"zz".repeat(HEAD)), None);
    }

    /// Lines that do not read are passed over; a head's stage keeps its
    /// first container; the stage asked for wins, else the first entry.
    #[test]
    fn entries_are_read_in_order_and_the_stage_asked_for_wins() {
        let mut map = ProgramIndex::new();
        let (a, b) = ([1u8; HEAD], [2u8; HEAD]);
        let (ka, kb) = (hex(&a), hex(&b));
        let (x, y) = (blake3::hash(b"a"), blake3::hash(b"b"));
        add_entries(&mut map, &format!("{ka} Vs {x}\n{kb} Ps invalid\n\nshort line"));
        add_entries(&mut map, &format!("{ka} Cs {y}\n{ka} Vs {y}\n{kb} Ps {y}"));
        assert_eq!(select(&map, &a, &["Cs"]), Some(("Cs", y)));
        assert_eq!(select(&map, &a, &["Vs", "Ps"]), Some(("Vs", x)));
        assert_eq!(select(&map, &a, &["Ms"]), Some(("Vs", x)));
        assert_eq!(select(&map, &b, &["Ps"]), Some(("Ps", y)));
        assert_eq!(select(&map, &[3u8; HEAD], &["Cs"]), None);
    }

    /// A line is appended once across reopenings, after an unterminated
    /// tail; `index.txt` is left alone.
    #[test]
    fn the_index_is_appended_to_once_a_line() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::write(dir.join("index.txt"), "primary").unwrap();
        std::fs::write(dir.join("index-warm.txt"), "incomplete record").unwrap();
        for entry in ["first", "first", "second"] {
            WarmIndex::open(dir).unwrap().insert(entry.into()).unwrap();
        }
        let added = std::fs::read_to_string(dir.join("index-warm.txt")).unwrap();
        assert_eq!(added.lines().filter(|s| !s.is_empty()).collect::<Vec<_>>(), ["incomplete record", "first", "second"]);
        assert_eq!(std::fs::read_to_string(dir.join("index.txt")).unwrap(), "primary");
    }

    /// A container is written whole, and written again if what is there
    /// differs; nothing else is left in the folder.
    #[test]
    fn containers_are_kept_whole_and_repaired() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let hash = blake3::hash(b"container").to_hex().to_string();
        store_container(dir, &hash, b"container").unwrap();
        let blob = dir.join(format!("{hash}.cdxil"));
        assert_eq!(std::fs::read(&blob).unwrap(), b"container");
        std::fs::write(&blob, b"corrupted").unwrap();
        store_container(dir, &hash, b"container").unwrap();
        assert_eq!(std::fs::read(&blob).unwrap(), b"container");
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    }
}
