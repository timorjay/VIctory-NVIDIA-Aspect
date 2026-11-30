//! Changes to the title's own code for one build, each behind its switch and off without it
//! (`VICTORY_TITLE_*`), made after its imports are bound and before any of it runs.
//!
//! LOCAL: ported from ReTerryDavis/ReVIctory (zeex64, GPL-3.0-or-later) at ed2a9f1, where these
//! helpers live in `constant_ring.rs` (ed7ebbe, 1126c68) and each patch in a module of its own.
//!
//! Every patch names the stretch of the title it relies on (image offsets of
//! the executable 1.0.2.1) and compares those bytes before it writes anything; where
//! they differ (another build) the title is left as it is and one warning says so. A patch that
//! needs code of its own gets it in memory within a `jmp rel32` of the place
//! ([`stub_near`]), and only whole instructions of the title, compared, are replaced.
//!
//! The patches: [`crate::submit_merge`], [`crate::stream_limits`], [`crate::stream_pump`].

/// What became of a patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// The title's bytes are not the ones expected: left alone.
    Differs,
    /// Outside the image, no room for code near it, or Windows refused.
    Failed(&'static str),
}

/// Whether the switch `name` is on: set, and not `0`.
pub(crate) fn on(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v != "0")
}

/// `rel32` from the end of an instruction at `end` to `to`, if it reaches.
pub(crate) fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// The image offset a `rel32`/`disp32` at `bytes[at..at + 4]` names, from the end of the
/// instruction that ends at `end` of a window at image offset `window_at`.
pub(crate) fn target(window_at: usize, bytes: &[u8], at: usize, end: usize) -> Option<usize> {
    let d = i32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
    usize::try_from((window_at + end) as i64 + i64::from(d)).ok()
}

/// The title's bytes at `offset` of the image, if they are `bytes`.
///
/// # Safety
/// The image of `size` bytes at `base` is mapped.
pub(crate) unsafe fn matches(base: usize, size: usize, offset: usize, bytes: &[u8]) -> Result<bool, &'static str> {
    if offset.checked_add(bytes.len()).is_none_or(|end| end > size) {
        return Err("outside the image");
    }
    // SAFETY: inside the mapped image (checked above).
    Ok(unsafe { std::slice::from_raw_parts((base + offset) as *const u8, bytes.len()) } == bytes)
}

/// Writes `code` at `at` (the title's code, made writable for it and put back).
///
/// # Safety
/// `at..at + code.len()` is mapped code no thread runs yet.
#[cfg(windows)]
pub(crate) unsafe fn write_code(at: usize, code: &[u8]) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut old = 0;
    // SAFETY: as the caller says.
    unsafe {
        if VirtualProtect(at as *const _, code.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err("Windows would not make it writable");
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
        VirtualProtect(at as *const _, code.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len());
    }
    Ok(())
}

/// The most bytes of code (and data) one stub has.
pub(crate) const STUB_LEN: usize = 256;

/// Room for stubs near the title's code: where it is and the bytes used.
#[cfg(windows)]
static STUBS: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());

/// [`STUB_LEN`] bytes of executable memory of ours within a `jmp rel32` of `at` (and of
/// anything up to a few megabytes around it), shared by the patches: a block of
/// [`crate::console_insn::STUBS_LEN`] is reserved near the image once, and another only if a
/// place is out of its reach.
#[cfg(windows)]
pub(crate) fn stub_near(at: usize) -> Option<usize> {
    let mut stubs = STUBS.lock().unwrap_or_else(|e| e.into_inner());
    let reach = |place: usize| place.abs_diff(at) < 0x7000_0000;
    let room = match stubs.iter_mut().find(|(place, used)| reach(*place) && used + STUB_LEN <= crate::console_insn::STUBS_LEN) {
        Some(room) => room,
        None => {
            stubs.push((crate::console_insn::near(at)?, 0));
            stubs.last_mut()?
        }
    };
    let stub = room.0 + room.1;
    room.1 += STUB_LEN;
    Some(stub)
}

/// Copies `code` into a stub from [`stub_near`].
///
/// # Safety
/// `stub` came from [`stub_near`] and nothing runs it yet.
#[cfg(windows)]
pub(crate) unsafe fn put_stub(stub: usize, code: &[u8]) -> Result<(), &'static str> {
    if code.len() > STUB_LEN {
        return Err("the stub is longer than its room");
    }
    // SAFETY: as the caller says: our own memory, `STUB_LEN` bytes of it.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len()) };
    Ok(())
}

/// Says what became of a patch: `what` it does, at image offset `site`, behind `switch`. A line
/// on the console and in the log when done; one warning otherwise.
pub(crate) fn log(switch: &str, what: &str, site: usize, done: Patched) {
    let site = format_args!("{site:#x}");
    match done {
        Patched::Done => {
            println!("title patch    {switch}: {what}");
            tracing::info!(%site, "{switch}: the title at title+site patched: {what}");
        }
        Patched::Differs => tracing::warn!(
            %site,
            "{switch}: the title not patched, its bytes at title+site are not the ones expected (another build?)"
        ),
        Patched::Failed(why) => tracing::warn!(%site, why, "{switch}: the title not patched"),
    }
}

/// What the title's patches may call of ours (victory-hle's), each `None` unless its switch
/// asks for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Callbacks {
    /// The texture level pump's (`title_pump` in victory-hle).
    pub pump: crate::stream_pump::Asked,
}

/// Reads every patch's switch and applies those asked for, saying what was done.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet; the
/// callbacks do not unwind.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize, callbacks: Callbacks) {
    // SAFETY (each): as the caller says.
    unsafe {
        crate::stream_pump::apply_asked(base, size, callbacks.pump);
        crate::submit_merge::apply_asked(base, size);
        crate::stream_limits::apply_asked(base, size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_reach_or_not() {
        assert_eq!(rel(0x1005, 0x1000), Some((-5i32).to_le_bytes()));
        assert_eq!(rel(0x1000, 0x1000 + 0x7fff_ffff), Some(i32::MAX.to_le_bytes()));
        assert_eq!(rel(0x1000, 0x1000 + 0x8000_0000), None);
        // call +0x10 at offset 0x20 of a window at 0x100.
        assert_eq!(target(0x100, &[0xe8, 0x10, 0, 0, 0], 1, 5), Some(0x100 + 5 + 0x10));
        assert_eq!(target(0, &[0xe8, 0xf0, 0xff, 0xff, 0xff], 1, 5), None);
        assert_eq!(target(0, &[0xe8], 1, 5), None);
    }

    #[test]
    fn bytes_outside_the_image_are_refused() {
        let image = [1u8, 2, 3, 4];
        let base = image.as_ptr() as usize;
        // SAFETY: the array's own bytes.
        unsafe {
            assert_eq!(matches(base, 4, 1, &[2, 3]), Ok(true));
            assert_eq!(matches(base, 4, 1, &[2, 4]), Ok(false));
            assert!(matches(base, 4, 3, &[4, 5]).is_err());
            assert!(matches(base, 4, usize::MAX, &[1]).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn stubs_lie_near_and_apart() {
        let here = stubs_lie_near_and_apart as *const () as usize;
        let (a, b) = (stub_near(here).unwrap(), stub_near(here).unwrap());
        assert!(a.abs_diff(here) < 0x7000_0000 && b.abs_diff(here) < 0x7000_0000);
        assert!(a.abs_diff(b) >= STUB_LEN);
        // SAFETY: our own fresh stub.
        unsafe {
            assert!(put_stub(a, &[0xc3; STUB_LEN]).is_ok());
            assert!(put_stub(b, &[0xc3; STUB_LEN + 1]).is_err());
        }
        assert!(on("PATH"));
        assert!(!on("VICTORY_TITLE_NO_SUCH_SWITCH"));
    }
}
