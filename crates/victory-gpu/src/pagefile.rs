//! What the system's commit can still grow by: the commit left now, and
//! what page files the system manages, or that are set with a larger most,
//! may still grow by. `GlobalMemoryStatusEx`'s commit left counts only the
//! page file as it is now, so with a page file the system manages (Windows'
//! default) it reads low while the system would simply grow the file: the
//! research report on trustno1-coder/VIctory-NVIDIA (its pull request 339)
//! saw "host memory pressure" with 22,979 MB of RAM free and 928 MB of
//! commit left, and the rules it set off throttled and dropped what they
//! should not have.

/// The most a page file the system manages grows to: three times the PC's
/// memory or 4 GiB, whichever is more (Windows' rule; it also stops at an
/// eighth of the volume, which the free space below stands in for).
fn system_most(ram: u64) -> u64 {
    (3 * ram).max(4 << 30)
}

/// The bytes the page files of `entries` (the registry's `PagingFiles`:
/// each "path", or "path least most" in MB) can grow to in all, the PC
/// having `ram` bytes of memory. "?:\pagefile.sys" (on every drive, the
/// system choosing) and "least most" of "0 0" are managed by the system.
pub(crate) fn most_of(entries: &[String], ram: u64) -> u64 {
    const MB: u64 = 1 << 20;
    entries
        .iter()
        .filter_map(|entry| {
            let mut words = entry.split_whitespace();
            let path = words.next()?;
            let sizes: Vec<u64> = words.filter_map(|w| w.parse().ok()).collect();
            Some(match sizes.as_slice() {
                _ if path.starts_with('?') => system_most(ram),
                [] | [0, 0] => system_most(ram),
                [_, most, ..] => most * MB,
                [least] => least * MB,
            })
        })
        .sum()
}

/// What page files can still grow by: from `now` (their size now, in bytes)
/// to [`most_of`], and no more than `disk` (free space, less a GiB for the
/// system) where that is known.
pub(crate) fn growth(entries: &[String], ram: u64, now: u64, disk: Option<u64>) -> u64 {
    let room = most_of(entries, ram).saturating_sub(now);
    disk.map_or(room, |free| room.min(free.saturating_sub(1 << 30)))
}

#[cfg(windows)]
mod query {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ, RegGetValueW};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The registry's `PagingFiles`, as a list of strings (it is a
    /// `REG_MULTI_SZ`, but some PCs have it as a `REG_SZ`); read once.
    pub(super) fn paging_files() -> &'static [String] {
        static FILES: OnceLock<Vec<String>> = OnceLock::new();
        FILES.get_or_init(|| {
            let key = wide(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management");
            let name = wide("PagingFiles");
            let read = |buffer: *mut u16, size: &mut u32| {
                // SAFETY: NUL-terminated key and value names that outlive the
                // call; `buffer` is null or has room for `size` bytes.
                unsafe {
                    RegGetValueW(
                        HKEY_LOCAL_MACHINE,
                        key.as_ptr(),
                        name.as_ptr(),
                        RRF_RT_REG_MULTI_SZ | RRF_RT_REG_SZ,
                        std::ptr::null_mut(),
                        buffer.cast(),
                        size,
                    )
                }
            };
            let mut size = 0u32;
            if read(std::ptr::null_mut(), &mut size) != ERROR_SUCCESS || size == 0 {
                return Vec::new();
            }
            let mut buffer = vec![0u16; (size as usize).div_ceil(2) + 1];
            let mut size = (buffer.len() * 2) as u32;
            if read(buffer.as_mut_ptr(), &mut size) != ERROR_SUCCESS {
                return Vec::new();
            }
            buffer.truncate(size as usize / 2);
            String::from_utf16_lossy(&buffer)
                .split('\0')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
    }

    /// Free space on the system's drive, for the page files' growth.
    pub(super) fn system_disk_free() -> Option<u64> {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let root = wide(&format!("{drive}\\"));
        let mut free = 0u64;
        // SAFETY: a NUL-terminated path; the other outputs may be null.
        let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } != 0;
        ok.then_some(free)
    }
}

/// The system's commit left, in bytes, with what its page files can still
/// grow by (`VICTORY_PAGEFILE_GROWTH=0`: the commit left alone, as before);
/// and the commit left alone. `None` if Windows does not say.
#[cfg(windows)]
pub(crate) fn commit_left() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return None;
    }
    let left = m.ullAvailPageFile;
    if std::env::var_os("VICTORY_PAGEFILE_GROWTH").is_some_and(|v| v == "0") {
        return Some((left, left));
    }
    // The commit limit is the memory plus the page files as they are now.
    let now = m.ullTotalPageFile.saturating_sub(m.ullTotalPhys);
    let more = growth(query::paging_files(), m.ullTotalPhys, now, query::system_disk_free());
    Some((left.saturating_add(more), left))
}

/// Says at the start when the system has no page file, or one that can
/// grow to less than [`SMALL`]: the commit limit is then about the PC's
/// memory, and the layer and the title commit 18-25 GB in the world, more
/// while it loads. With no page file a 32 GB PC's commit limit was 32,686
/// MiB and loading died; with a 2 GB file the system manages, the same load
/// passed, peaking at 30.7 GB of commit (the research report on
/// trustno1-coder/VIctory-NVIDIA, its windows-memory.md).
#[cfg(windows)]
pub(crate) fn warn_if_small() {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    const SMALL: u64 = 8 << 30;
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return;
    }
    let files = query::paging_files();
    let most = most_of(files, m.ullTotalPhys);
    let limit_mb = m.ullTotalPageFile >> 20;
    if files.is_empty() {
        tracing::warn!(
            limit_mb,
            "Windows has no page file: the commit limit is about the PC's memory, and loading can stop there (System \
             properties, Advanced, Performance settings, Virtual memory: a size the system manages)"
        );
    } else if most < SMALL {
        tracing::warn!(
            limit_mb,
            page_files_most_mb = most >> 20,
            "Windows' page files can grow to less than 8 GB: loading can stop at the commit limit"
        );
    } else {
        tracing::info!(limit_mb, page_files_most_mb = most >> 20, ?files, "page files");
    }
}

#[cfg(test)]
mod tests {
    use super::{growth, most_of};

    const GIB: u64 = 1 << 30;

    fn entries(all: &[&str]) -> Vec<String> {
        all.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn page_files_the_system_manages_grow_to_three_times_the_memory() {
        let ram = 16 * GIB;
        assert_eq!(most_of(&entries(&[r"?:\pagefile.sys"]), ram), 48 * GIB);
        assert_eq!(most_of(&entries(&[r"C:\pagefile.sys 0 0"]), ram), 48 * GIB);
        assert_eq!(most_of(&entries(&[r"C:\pagefile.sys"]), ram), 48 * GIB);
        // At least 4 GiB.
        assert_eq!(most_of(&entries(&[r"?:\pagefile.sys"]), GIB), 4 * GIB);
    }

    #[test]
    fn page_files_with_sizes_grow_to_their_most() {
        let ram = 32 * GIB;
        assert_eq!(most_of(&entries(&[r"C:\pagefile.sys 2048 8192"]), ram), 8 * GIB);
        assert_eq!(most_of(&entries(&[r"C:\pagefile.sys 2048 8192", r"D:\pagefile.sys 0 0"]), ram), 104 * GIB);
        assert_eq!(most_of(&entries(&[]), ram), 0);
    }

    #[test]
    fn growth_is_what_is_left_within_the_free_disk() {
        let ram = 32 * GIB;
        let managed = entries(&[r"?:\pagefile.sys"]);
        // A 2 GB file now, 96 GiB possible.
        assert_eq!(growth(&managed, ram, 2 * GIB, None), 94 * GIB);
        // 20 GiB free on the disk, a GiB kept for the system.
        assert_eq!(growth(&managed, ram, 2 * GIB, Some(20 * GIB)), 19 * GIB);
        assert_eq!(growth(&managed, ram, 2 * GIB, Some(GIB / 2)), 0);
        // A set file at its most, or no page file: nothing to grow.
        assert_eq!(growth(&entries(&[r"C:\pagefile.sys 8192 8192"]), ram, 8 * GIB, None), 0);
        assert_eq!(growth(&entries(&[]), ram, 0, None), 0);
    }
}
