//! The card's 3D engine load and its memory in use by all processes, as
//! Windows' performance counters have them (the "GPU Engine" and "GPU
//! Adapter Memory" sets, which Task Manager shows), for the overlay's
//! "GPU load" line and the card's use on its "VRAM" line.
//!
//! Read on the overlay's thread only (`sample.rs`), once each time a
//! present hands it new numbers: at most once a second, never on the
//! presenting thread. A collection walks every process's engines on the
//! PC, which can take some milliseconds of that low-priority thread;
//! `VICTORY_OVERLAY_COUNTERS=0` (read once) leaves both out. Without the
//! counters (an older Windows, a driver without them, a query refused) the
//! lines are left out, or the card's size shown alone.
//!
//! Instances are named `pid_<process>_luid_0x<high>_0x<low>_phys_<n>_eng_<n>_engtype_<type>`
//! (engines) and `luid_0x<high>_0x<low>_phys_<n>` (memory). This process's
//! load is the sum over its 3D engines of the card (at most 100 %); all
//! processes' is the busiest 3D engine of the card, summed over the
//! processes on it, as Task Manager shows an engine.

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER,
    PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};

/// Whether the overlay reads the counters (`VICTORY_OVERLAY_COUNTERS`: on
/// unless `0`; read once).
pub(super) fn on() -> bool {
    std::env::var_os("VICTORY_OVERLAY_COUNTERS").is_none_or(|v| v != "0")
}

/// A query of the two counter sets, made on the overlay's thread and used
/// there only.
pub(super) struct Counters {
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    memory: PDH_HCOUNTER,
    /// `pid_<this process>_`.
    pid: String,
    /// `luid_0x<high>_0x<low>` of the host device's card, small letters.
    luid: String,
}

impl Counters {
    /// The query for the card of `luid` (its high and low parts), with a
    /// first collection (a load is the change between two). `None`: the
    /// counters cannot be had.
    pub(super) fn new((high, low): (i32, u32)) -> Option<Counters> {
        let mut query: PDH_HQUERY = std::ptr::null_mut();
        // SAFETY: no data source (live counters), into a handle of ours.
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path: &str| {
            let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
            // SAFETY: an open query; a NUL-terminated path that lives
            // through the call; into a handle of ours.
            let status = unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut counter) };
            (status == 0).then_some(counter)
        };
        let engines = add("\\GPU Engine(*)\\Utilization Percentage");
        let memory = add("\\GPU Adapter Memory(*)\\Dedicated Usage");
        let (Some(engines), Some(memory)) = (engines, memory) else {
            // SAFETY: our open query, closed once.
            unsafe { PdhCloseQuery(query) };
            return None;
        };
        // SAFETY: our open query.
        unsafe { PdhCollectQueryData(query) };
        Some(Counters {
            query,
            engines,
            memory,
            pid: format!("pid_{}_", std::process::id()),
            luid: format!("luid_0x{:08x}_0x{low:08x}", high as u32),
        })
    }

    /// Collects the counters: this process's and all processes' 3D load of
    /// the card (0 to 1), and the card's own memory in use by all
    /// processes, in bytes.
    pub(super) fn read(&mut self) -> (Option<(f64, f64)>, Option<u64>) {
        // SAFETY: our open query.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return (None, None);
        }
        let engines = items(self.engines);
        let memory = items(self.memory);
        (loads(&engines, &self.pid, &self.luid), used(&memory, &self.luid))
    }
}

impl Drop for Counters {
    fn drop(&mut self) {
        // SAFETY: our open query (its counters go with it), closed once.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// The instances of `counter` at the last collection, by name in small
/// letters, with their values (those without valid data left out).
fn items(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let (mut bytes, mut count) = (0u32, 0u32);
    // SAFETY: a counter of an open query; asks for the buffer's size.
    let status = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, std::ptr::null_mut())
    };
    if status != PDH_MORE_DATA || bytes == 0 {
        return Vec::new();
    }
    // Items, then their names: whole words of 8 bytes, as the items' are.
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
    // SAFETY: a buffer of at least `bytes`, aligned for the items.
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut bytes,
            &mut count,
            buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
        )
    };
    if status != 0 {
        return Vec::new();
    }
    // SAFETY: the call wrote `count` items at the buffer's start, their
    // names NUL-terminated strings within the buffer.
    let all = unsafe {
        std::slice::from_raw_parts(buffer.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(), count as usize)
    };
    all.iter()
        .filter(|item| matches!(item.FmtValue.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA))
        .filter(|item| !item.szName.is_null())
        .map(|item| {
            // SAFETY: as above; a double, as asked for.
            let (name, value) = unsafe {
                let len = (0..).take_while(|&i| *item.szName.add(i) != 0).count();
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, len));
                (name, item.FmtValue.Anonymous.doubleValue)
            };
            (name.to_ascii_lowercase(), value)
        })
        .collect()
}

/// This process's (`pid`, as `pid_<n>_`) and all processes' 3D load of the
/// card of `luid`, 0 to 1, from the engines' utilisation (per cent). `None`
/// when no 3D engine of that card is listed.
fn loads(engines: &[(String, f64)], pid: &str, luid: &str) -> Option<(f64, f64)> {
    let mut ours = 0.0;
    // Per engine (the name after the process), its load over all processes.
    let mut all: Vec<(&str, f64)> = Vec::new();
    for (name, value) in engines {
        let Some(at) = name.find(luid) else { continue };
        if !name.ends_with("_engtype_3d") || !value.is_finite() {
            continue;
        }
        if name.starts_with(pid) {
            ours += value;
        }
        let engine = &name[at..];
        match all.iter_mut().find(|(e, _)| *e == engine) {
            Some((_, load)) => *load += value,
            None => all.push((engine, *value)),
        }
    }
    let busiest = all.iter().map(|&(_, load)| load).reduce(f64::max)?;
    Some(((ours / 100.0).clamp(0.0, 1.0), (busiest / 100.0).clamp(0.0, 1.0)))
}

/// The card of `luid`'s own memory in use by all processes, in bytes, from
/// the adapters' memory instances.
fn used(memory: &[(String, f64)], luid: &str) -> Option<u64> {
    let mine: Vec<f64> = memory
        .iter()
        .filter(|(name, value)| name.starts_with(luid) && value.is_finite())
        .map(|&(_, value)| value.max(0.0))
        .collect();
    (!mine.is_empty()).then_some(mine.iter().sum::<f64>() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LUID: &str = "luid_0x00000000_0x0000d1f2";

    fn named(list: &[(&str, f64)]) -> Vec<(String, f64)> {
        list.iter().map(|&(n, v)| (n.to_ascii_lowercase(), v)).collect()
    }

    #[test]
    fn the_loads_are_this_process_and_the_busiest_engine() {
        let engines = named(&[
            ("pid_42_luid_0x00000000_0x0000D1F2_phys_0_eng_0_engtype_3D", 61.0),
            ("pid_7_luid_0x00000000_0x0000D1F2_phys_0_eng_0_engtype_3D", 20.0),
            ("pid_42_luid_0x00000000_0x0000D1F2_phys_0_eng_1_engtype_Compute", 50.0),
            ("pid_420_luid_0x00000000_0x0000D1F2_phys_0_eng_0_engtype_3D", 5.0),
            // Another card's.
            ("pid_42_luid_0x00000000_0x0000AAAA_phys_0_eng_0_engtype_3D", 90.0),
        ]);
        let (ours, all) = loads(&engines, "pid_42_", LUID).unwrap();
        assert!((ours - 0.61).abs() < 1e-9, "{ours}");
        assert!((all - 0.86).abs() < 1e-9, "{all}");
        assert_eq!(loads(&engines, "pid_42_", "luid_0x00000000_0x00000001"), None);
        assert_eq!(loads(&[], "pid_42_", LUID), None);
        // Never past all of it.
        let busy = named(&[
            ("pid_42_luid_0x00000000_0x0000D1F2_phys_0_eng_0_engtype_3D", 80.0),
            ("pid_7_luid_0x00000000_0x0000D1F2_phys_0_eng_0_engtype_3D", 40.0),
        ]);
        assert_eq!(loads(&busy, "pid_42_", LUID), Some((0.8, 1.0)));
    }

    #[test]
    fn the_card_memory_is_its_own_instances() {
        let memory = named(&[
            ("luid_0x00000000_0x0000D1F2_phys_0", 10.5 * f64::from(1u32 << 30)),
            ("luid_0x00000000_0x0000AAAA_phys_0", 1e9),
        ]);
        assert_eq!(used(&memory, LUID), Some(10 * (1 << 30) + (1 << 29)));
        assert_eq!(used(&memory, "luid_0x00000000_0x00000001"), None);
    }

    /// The luid as the instances spell it, from the adapter's parts.
    #[test]
    fn a_luid_is_spelled_as_the_instances_have_it() {
        let (high, low) = (0i32, 0xD1F2u32);
        assert_eq!(format!("luid_0x{:08x}_0x{low:08x}", high as u32), LUID);
    }
}
