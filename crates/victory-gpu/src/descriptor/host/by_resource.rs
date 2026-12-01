//! Buffer views kept by what they show (`VICTORY_VIEWS_BY_RESOURCE=1`; off
//! by default; with `VICTORY_AB` naming it, on and off while the title
//! runs).
//!
//! The title's recording threads make some 23,000 views of lists' tables a
//! frame through the driver, each once a recording (`ListViews`), and most
//! are the same views every frame. [`super::view_stamps`] and
//! [`super::views_shared`] kept them by the title's record, which names
//! title memory: every use had to find again that the record still meant
//! the same host copy (a stamp), and that cost more than the driver's
//! make. This keeps them by what the view is made of instead, once that is
//! known: the host copy the view is made on ([`crate::shadow::Shadow::id`])
//! and the exact description the driver is given ([`Key`]). The lookup of
//! the copy happens before either way ([`super::buffer_srv`],
//! [`super::buffer_uav`]); here only the driver's make is spared: on a hit
//! the descriptor is copied from this thread's heap.
//!
//! Why a copied view is the one the driver would make now: a view of a
//! given resource with a given description is the same descriptor bytes
//! whenever it is made while the resource lives. A copy's buffer is fixed
//! for its life (made with it, never replaced), and its id is a number no
//! other copy has had or will have, so an entry names one buffer for good:
//! - Hit: the caller holds the copy (an `Arc` from its lookup), so the
//!   buffer the entry was made of is alive while the descriptor is copied,
//!   and the slot it is copied into keeps it as before (`Kept`).
//! - Release: when a copy goes, its entries are left as they are, never to
//!   be found again (no key carries that id again), until room is made over
//!   them. Nothing is held, so nothing outlives its copy, and nothing needs
//!   telling: no lock, no reference, no check on a hit. A buffer let go and
//!   another made at its address is another copy, with another id.
//! - Only buffer views (the description's dimension) made without a
//!   counter resource are kept, whose descriptions [`Key`] holds whole.
//!
//! What it holds: per thread that makes such views, a heap the card does not
//! see of [`Views::SETS`] times [`WAYS`] descriptors (8,192: 256 KiB at 32
//! bytes each) and a table of 44 bytes a place. Room is made in a set by
//! the entry looked up least recently. Pure apart from [`Views`] and
//! [`made_at`]: [`Key`] and [`Table`]'s tests run anywhere.

use std::cell::RefCell;

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::host;

/// Whether buffer views are kept by what they show (the module's note).
fn on() -> bool {
    crate::asked!("VICTORY_VIEWS_BY_RESOURCE")
}

/// What a buffer view shows, whole: the host copy it is made on and the
/// description the driver is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    /// [`crate::shadow::Shadow::id`]; 0 (no copy has it): a free place.
    copy: u64,
    first: u64,
    count: u32,
    stride: u32,
    format: u32,
    /// The view's flags, with [`UNORDERED`] for an unordered access view.
    flags: u32,
    /// A shader view's component mapping (0 for an unordered one).
    mapping: u32,
}

/// [`Key::flags`] of an unordered access view (above either kind's flags).
const UNORDERED: u32 = 1 << 31;

impl Key {
    /// A free place's.
    const FREE: Key = Key { copy: 0, first: 0, count: 0, stride: 0, format: 0, flags: 0, mapping: 0 };

    /// The key of a shader view `desc` of copy `copy`'s buffer; `None` if it
    /// is not kept (not a buffer view).
    pub(super) fn srv(copy: u64, desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> Option<Key> {
        if copy == 0 || desc.ViewDimension != D3D12_SRV_DIMENSION_BUFFER {
            return None;
        }
        // SAFETY: the member the dimension names.
        let b = unsafe { desc.Anonymous.Buffer };
        Some(Key {
            copy,
            first: b.FirstElement,
            count: b.NumElements,
            stride: b.StructureByteStride,
            format: desc.Format.0 as u32,
            flags: b.Flags.0 as u32 & !UNORDERED,
            mapping: desc.Shader4ComponentMapping,
        })
    }

    /// The key of an unordered access view `desc` of copy `copy`'s buffer,
    /// made without a counter resource; `None` if it is not kept (not a
    /// buffer view, or one with a counter).
    pub(super) fn uav(copy: u64, desc: &D3D12_UNORDERED_ACCESS_VIEW_DESC) -> Option<Key> {
        if copy == 0 || desc.ViewDimension != D3D12_UAV_DIMENSION_BUFFER {
            return None;
        }
        // SAFETY: the member the dimension names.
        let b = unsafe { desc.Anonymous.Buffer };
        if b.CounterOffsetInBytes != 0 {
            return None;
        }
        Some(Key {
            copy,
            first: b.FirstElement,
            count: b.NumElements,
            stride: b.StructureByteStride,
            format: desc.Format.0 as u32,
            flags: b.Flags.0 as u32 | UNORDERED,
            mapping: 0,
        })
    }

    /// The set of `sets` (a power of two) the key is kept in.
    fn set(&self, sets: usize) -> usize {
        const K: u64 = 0x9E37_79B9_7F4A_7C15;
        let words = [
            self.first,
            u64::from(self.count) | (u64::from(self.stride) << 32),
            u64::from(self.format) | (u64::from(self.flags) << 32),
            u64::from(self.mapping),
        ];
        let h = words.iter().fold(self.copy.wrapping_mul(K), |h, &w| (h.rotate_left(26) ^ w).wrapping_mul(K));
        (h >> 32) as usize & (sets - 1)
    }
}

/// Places a set has.
pub(super) const WAYS: usize = 4;

/// What [`Table::find`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// The key's view is at this place.
    Hit(u32),
    /// The key now has this place, whose view is to be made; `evicted`: the
    /// place held another view, let go for room.
    Miss { place: u32, evicted: bool },
}

/// Keys by place, in sets of [`WAYS`] places: a key is looked for in its
/// set only, and room is made in it by the one looked up least recently.
pub(super) struct Table {
    keys: Vec<Key>,
    /// The `tick` each place was last looked up at.
    used: Vec<u32>,
    /// A power of two.
    sets: usize,
    /// Counted up at each look (wrapping: an age is how far behind it a
    /// place's is).
    tick: u32,
}

impl Table {
    pub(super) fn new(sets: usize) -> Table {
        debug_assert!(sets.is_power_of_two());
        Table { keys: vec![Key::FREE; sets * WAYS], used: vec![0; sets * WAYS], sets, tick: 0 }
    }

    /// The place of `key`'s view; if it has none, it is given one (a free
    /// place of its set, else the one looked up least recently), whose view
    /// the caller makes before it looks again.
    pub(super) fn find(&mut self, key: &Key) -> Found {
        debug_assert!(key.copy != 0);
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let base = key.set(self.sets) * WAYS;
        let keys = &self.keys[base..base + WAYS];
        if let Some(way) = keys.iter().position(|k| k == key) {
            self.used[base + way] = tick;
            return Found::Hit((base + way) as u32);
        }
        let used = &self.used[base..base + WAYS];
        let age = |w: usize| if keys[w].copy == 0 { u64::MAX } else { u64::from(tick.wrapping_sub(used[w])) };
        let way = (0..WAYS).max_by_key(|&w| age(w)).unwrap_or(0);
        let evicted = keys[way].copy != 0;
        self.keys[base + way] = *key;
        self.used[base + way] = tick;
        Found::Miss { place: (base + way) as u32, evicted }
    }
}

/// A thread's views kept by what they show: place `i` at slot `i` of a heap
/// the card does not see.
struct Views {
    table: Table,
    _heap: ID3D12DescriptorHeap,
    start: usize,
    step: usize,
}

impl Views {
    /// Sets a thread keeps (8,192 views with [`WAYS`]: some 4,600 are made
    /// on each recording thread a frame).
    const SETS: usize = 2048;

    fn new() -> Option<Views> {
        let host = host()?;
        // SAFETY: plain object creation and queries.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: (Self::SETS * WAYS) as u32,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(Views { table: Table::new(Self::SETS), _heap: heap, start, step })
        }
    }

    fn slot(&self, place: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!((place as usize) < Self::SETS * WAYS);
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + place as usize * self.step }
    }
}

thread_local! {
    /// This thread's views, once asked for (`Some(None)`: no heap could be
    /// made; views are then made as before).
    static VIEWS: RefCell<Option<Option<Views>>> = const { RefCell::new(None) };
}

/// Makes at `at` the view `make` makes at the slot it is given, whose
/// [`Key`] is `key` (`None`: not kept): switched on, copied from this
/// thread's view of the same key if it has one, else made in a place of
/// this thread's heap and copied from there (and kept).
pub(super) fn made_at(
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    key: impl FnOnce() -> Option<Key>,
    make: impl FnOnce(D3D12_CPU_DESCRIPTOR_HANDLE),
) {
    if !on() {
        return make(at);
    }
    let Some(key) = key() else {
        #[cfg(feature = "diagnostics")]
        BY_RESOURCE[3].add(1);
        return make(at);
    };
    VIEWS.with(|cell| {
        let Ok(mut cell) = cell.try_borrow_mut() else {
            return make(at);
        };
        let Some(views) = cell.get_or_insert_with(Views::new) else {
            #[cfg(feature = "diagnostics")]
            BY_RESOURCE[3].add(1);
            return make(at);
        };
        match views.table.find(&key) {
            Found::Hit(place) => {
                #[cfg(feature = "diagnostics")]
                BY_RESOURCE[0].add(1);
                super::copy_one(at, views.slot(place));
            }
            Found::Miss { place, evicted } => {
                #[cfg(feature = "diagnostics")]
                BY_RESOURCE[if evicted { 2 } else { 1 }].add(1);
                #[cfg(not(feature = "diagnostics"))]
                let _ = evicted;
                let slot = views.slot(place);
                make(slot);
                super::copy_one(at, slot);
            }
        }
    })
}

/// Since the last frame line ([`made_at`]): views copied; made into a free
/// place, made over one let go for room; made and not kept (not a buffer
/// view without a counter, or no heap).
#[cfg(feature = "diagnostics")]
static BY_RESOURCE: [crate::striped::Striped; 4] = [const { crate::striped::Striped::new() }; 4];

/// For the frame-rate line.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [copied, made, evicted, unkept] = std::array::from_fn(|i| BY_RESOURCE[i].take() as f64 / frames);
    if copied + made + evicted + unkept == 0.0 {
        return;
    }
    tracing::info!(
        "buffer views kept by what they show per frame (VICTORY_VIEWS_BY_RESOURCE {}): {copied:.0} copied; made: {made:.0} \
         into a free place, {evicted:.0} over one let go for room, {unkept:.0} not kept; none let go for a copy released \
         (its id is not seen again)",
        if on() { "on" } else { "off" }
    );
}

#[cfg(test)]
mod tests {
    use super::{Found, Key, Table, UNORDERED, WAYS};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    fn key(copy: u64, first: u64) -> Key {
        Key { copy, first, count: 64, stride: 16, format: 0, flags: 0, mapping: 5768 }
    }

    /// `n` keys of copy `copy` that fall in set `set` of `sets`.
    fn in_set(copy: u64, set: usize, sets: usize, n: usize) -> Vec<Key> {
        (0..).map(|first| key(copy, first)).filter(|k| k.set(sets) == set).take(n).collect()
    }

    fn srv(first: u64, count: u32, stride: u32, format: i32, flags: i32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT(format),
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: first,
                    NumElements: count,
                    StructureByteStride: stride,
                    Flags: D3D12_BUFFER_SRV_FLAGS(flags),
                },
            },
        }
    }

    fn uav(first: u64, count: u32, stride: u32, format: i32, flags: i32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT(format),
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: first,
                    NumElements: count,
                    StructureByteStride: stride,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAGS(flags),
                },
            },
        }
    }

    #[test]
    fn a_key_holds_the_whole_description() {
        let base = Key::srv(7, &srv(16, 256, 0, 42, 1)).unwrap();
        assert_eq!(Key::srv(7, &srv(16, 256, 0, 42, 1)), Some(base));
        // Each part of the description, and the copy, is another view.
        for other in [
            Key::srv(8, &srv(16, 256, 0, 42, 1)),
            Key::srv(7, &srv(17, 256, 0, 42, 1)),
            Key::srv(7, &srv(16, 255, 0, 42, 1)),
            Key::srv(7, &srv(16, 256, 4, 42, 1)),
            Key::srv(7, &srv(16, 256, 0, 41, 1)),
            Key::srv(7, &srv(16, 256, 0, 42, 0)),
        ] {
            assert_ne!(other, Some(base));
        }
        let mut mapped = srv(16, 256, 0, 42, 1);
        mapped.Shader4ComponentMapping = 0;
        assert_ne!(Key::srv(7, &mapped), Some(base));
    }

    #[test]
    fn a_shader_view_and_an_unordered_one_of_the_same_bytes_differ() {
        let shader = Key::srv(7, &srv(0, 64, 16, 0, 0)).unwrap();
        let unordered = Key::uav(7, &uav(0, 64, 16, 0, 0)).unwrap();
        assert_ne!(shader, unordered);
        assert_eq!(unordered.flags & UNORDERED, UNORDERED);
        assert_eq!(shader.flags & UNORDERED, 0);
        // A raw view: each kind's flag 1.
        let raw_shader = Key::srv(7, &srv(0, 64, 0, 3, 1)).unwrap();
        let raw_unordered = Key::uav(7, &uav(0, 64, 0, 3, 1)).unwrap();
        assert_ne!(raw_shader, raw_unordered);
    }

    #[test]
    fn only_buffer_views_without_a_counter_of_a_copy_are_kept() {
        let mut texture = srv(0, 64, 16, 0, 0);
        texture.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        assert_eq!(Key::srv(7, &texture), None);
        let mut texture = uav(0, 64, 16, 0, 0);
        texture.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
        assert_eq!(Key::uav(7, &texture), None);
        let mut counted = uav(0, 64, 16, 0, 0);
        // SAFETY: the member `uav` set.
        let mut buffer = unsafe { counted.Anonymous.Buffer };
        buffer.CounterOffsetInBytes = 4096;
        counted.Anonymous.Buffer = buffer;
        assert_eq!(Key::uav(7, &counted), None);
        // No copy has id 0: it marks a free place.
        assert_eq!(Key::srv(0, &srv(0, 64, 16, 0, 0)), None);
        assert_eq!(Key::uav(0, &uav(0, 64, 16, 0, 0)), None);
    }

    #[test]
    fn a_view_is_found_where_it_was_made() {
        let mut table = Table::new(16);
        let k = key(3, 100);
        let Found::Miss { place, evicted: false } = table.find(&k) else { panic!("made first") };
        assert_eq!(table.find(&k), Found::Hit(place));
        assert_eq!(table.find(&k), Found::Hit(place));
    }

    #[test]
    fn a_released_copys_views_are_not_found_for_another_copy() {
        // The same description on a new copy (a buffer let go, another made
        // at its address): another id, so another view.
        let mut table = Table::new(16);
        let old = key(3, 100);
        let new = Key { copy: 4, ..old };
        assert!(matches!(table.find(&old), Found::Miss { .. }));
        assert!(matches!(table.find(&new), Found::Miss { .. }));
        let Found::Hit(old_place) = table.find(&old) else { panic!("kept") };
        let Found::Hit(new_place) = table.find(&new) else { panic!("kept") };
        assert_ne!(old_place, new_place);
    }

    #[test]
    fn free_places_are_taken_before_any_is_let_go() {
        let sets = 4;
        let mut table = Table::new(sets);
        let keys = in_set(1, 2, sets, WAYS);
        let mut places = Vec::new();
        for k in &keys {
            let Found::Miss { place, evicted } = table.find(k) else { panic!("new") };
            assert!(!evicted);
            assert_eq!(place as usize / WAYS, 2);
            places.push(place);
        }
        places.sort_unstable();
        places.dedup();
        assert_eq!(places.len(), WAYS);
        // Every one still there.
        for k in &keys {
            assert!(matches!(table.find(k), Found::Hit(_)));
        }
    }

    #[test]
    fn room_is_made_by_the_one_looked_up_least_recently() {
        let sets = 4;
        let mut table = Table::new(sets);
        let keys = in_set(1, 1, sets, WAYS + 1);
        let mut places = Vec::new();
        for k in &keys[..WAYS] {
            let Found::Miss { place, evicted: false } = table.find(k) else { panic!("new") };
            places.push(place);
        }
        // The first is looked up again: the second is now the oldest.
        assert_eq!(table.find(&keys[0]), Found::Hit(places[0]));
        assert_eq!(table.find(&keys[WAYS]), Found::Miss { place: places[1], evicted: true });
        assert_eq!(table.find(&keys[0]), Found::Hit(places[0]));
        assert_eq!(table.find(&keys[WAYS]), Found::Hit(places[1]));
        // The one let go is made again, over the oldest now (the third).
        assert_eq!(table.find(&keys[1]), Found::Miss { place: places[2], evicted: true });
    }

    #[test]
    fn ages_hold_across_the_tick_wrapping() {
        let sets = 4;
        let mut table = Table::new(sets);
        table.tick = u32::MAX - 2;
        let keys = in_set(1, 3, sets, WAYS + 1);
        let mut places = Vec::new();
        for k in &keys[..WAYS] {
            let Found::Miss { place, .. } = table.find(k) else { panic!("new") };
            places.push(place);
        }
        // The tick wrapped while they were made: the first is still oldest.
        assert!(table.tick < 4);
        let Found::Miss { place, evicted: true } = table.find(&keys[WAYS]) else { panic!("room made") };
        assert_eq!(place, places[0]);
    }

    #[test]
    fn sets_are_spread() {
        // Views of one copy that differ by their first element fill the
        // sets about evenly.
        let sets = 64;
        let mut counts = vec![0u32; sets];
        for first in 0..sets as u64 * 64 {
            counts[key(9, first * 16).set(sets)] += 1;
        }
        assert!(counts.iter().all(|&n| (16..=128).contains(&n)), "{counts:?}");
    }
}
