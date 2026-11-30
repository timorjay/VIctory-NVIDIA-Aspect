//! Limits of the title's texture streaming that were sized for the console, raised at load
//! (each off without its switch): the batch ring's 16 batches (`VICTORY_TITLE_STREAM_RING=<n>`)
//! and the per-frame caps of a texture level job list (`VICTORY_TITLE_TEX_JOB_CAPS=<x>`).
//!
//! LOCAL: ported from ReTerryDavis/ReVIctory (zeex64, GPL-3.0-or-later) at ed2a9f1,
//! `crates/victory-loader/src/stream_limits.rs` (287fecd; its `VICTORY_TITLE_TEX_POOL_MB` of
//! e1ce7a3 is not ported).
//!
//! What the title does (the executable 1.0.2.1, image offsets):
//!
//! - **The batch ring.** +0x28cb7d0 makes the ring every streaming read and page operation of
//!   the title goes through: an array of 16 pointers (`mov ecx, 80h ; call alloc`), then one
//!   DirectStorage batch per slot (`call [device + 210h]`) while the count (+0x9c3e0bf, a byte)
//!   is below 16 (`cmp cl, 10h ; jb`). A batch that cannot be made ends the loop. Every user of
//!   the ring wraps its indexes at that count (+0x4f8eca0, +0x28c8c90, +0x65c0, and the budget's
//!   free-slot count +0x4f2a4d0 reads +0x9c3e0c1); the ring's two other arrays (+0x9c3e098,
//!   +0x9c3e070) are allocated from it, and the pages' busy marks are per page, not per slot.
//!   With all slots in flight the next batch waits for the oldest one (+0x28c8c90, a `Sleep(1)`
//!   poll through +0xe8960) under the ring's lock. In the upstream's runs, while moving, "at most
//!   16 in flight" in most 5 s windows and the 64 job lists used up, while the reads were done
//!   6-22 ms after their enqueue with 2-3.5 of 32 workers busy: the ring, not the reads, is full.
//!
//!   `VICTORY_TITLE_STREAM_RING=<n>` (16 to 64): the array is made for `n` pointers and the loop
//!   runs to `n`. If the title cannot make that many batches, the ring keeps those it made (its
//!   own path).
//!
//! - **Job list caps.** +0x3bdd9b0 sets the caps the main thread's texture level job list
//!   builder checks: 1,024 pages of 64 KiB, 512 changes and 128 new textures a list outside
//!   loading screens (0x100000 each in them). One list a frame at most: at 20-25 frames a second
//!   64 MB of texture pages a frame, and the lists waiting to be issued pile up.
//!
//!   `VICTORY_TITLE_TEX_JOB_CAPS=<x>` (1 to 4): the three caps outside loading screens are
//!   multiplied by `x`. At most 4, so a list (at most `x` x 64 MB of pages) stays well inside the
//!   ring's in-flight budget of 512 MB (+0x4f2a440), which a list must fit in to be issued at all.
//!
//! Each window (the ring's 154-byte prefix, the caps' whole 57-byte function) is compared before
//! anything is written, and only the immediates of whole instructions in it change.

use crate::title_patch::Patched;

/// The switches.
pub const RING_SWITCH: &str = "VICTORY_TITLE_STREAM_RING";
pub const CAPS_SWITCH: &str = "VICTORY_TITLE_TEX_JOB_CAPS";

/// An immediate in a window: its offset in the window, its width (1 or 4 bytes) and the value
/// the title has there.
pub struct Field {
    pub at: usize,
    pub width: usize,
    pub original: u32,
}

/// A stretch of the title's code compared whole, and the immediates in it that are changed.
pub struct Window {
    pub at: usize,
    pub bytes: &'static [u8],
    pub fields: &'static [Field],
}

/// +0x28cb7d0 up to the loop's `jb`: `push r14 .. ; cmp qword [ring], 0 ; jnz ; mov ecx, 80h ;
/// call alloc ; ... ; call [rax + 210h] ; ... ; inc ecx ; mov [count], cl ; cmp cl, 10h ; jb`.
pub const RING: Window = Window {
    at: 0x28c_b7d0,
    bytes: &[
        0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x83, 0x3d, 0xa7, 0x28, 0x37, 0x07, 0x00, 0x0f, 0x85, 0x14,
        0x01, 0x00, 0x00, 0xb9, 0x80, 0x00, 0x00, 0x00, 0xe8, 0x3f, 0xb9, 0x6c, 0x02, 0x48, 0x8d, 0x35, 0x88, 0xa6, 0x02, 0x05,
        0x48, 0x89, 0x05, 0x89, 0x28, 0x37, 0x07, 0xc6, 0x05, 0xb9, 0x28, 0x37, 0x07, 0x00, 0xc7, 0x05, 0xa8, 0x28, 0x37, 0x07,
        0xff, 0x0f, 0x00, 0x00, 0x48, 0x8b, 0x05, 0x69, 0xa6, 0x02, 0x05, 0x48, 0x89, 0xf1, 0xba, 0x00, 0x10, 0x00, 0x00, 0x41,
        0xb0, 0x01, 0x41, 0xb9, 0x02, 0x00, 0x00, 0x00, 0xc7, 0x44, 0x24, 0x20, 0x00, 0x00, 0x00, 0x00, 0xff, 0x90, 0x10, 0x02,
        0x00, 0x00, 0x0f, 0xb6, 0x0d, 0x82, 0x28, 0x37, 0x07, 0x48, 0x8b, 0x15, 0x44, 0x28, 0x37, 0x07, 0x41, 0x89, 0xc8, 0x41,
        0xc1, 0xe0, 0x03, 0x4a, 0x89, 0x04, 0x02, 0x48, 0x8b, 0x05, 0x32, 0x28, 0x37, 0x07, 0x4a, 0x83, 0x3c, 0x00, 0x00, 0x74,
        0x0f, 0xff, 0xc1, 0x88, 0x0d, 0x5a, 0x28, 0x37, 0x07, 0x80, 0xf9, 0x10, 0x72, 0xa6,
    ],
    fields: &[
        // mov ecx, 80h: the pointer array's bytes.
        Field { at: 0x18, width: 4, original: 0x80 },
        // cmp cl, 10h: the batches made.
        Field { at: 0x97, width: 1, original: 0x10 },
    ],
};

/// The ring's globals the window names (image offsets): the pointer array and the count.
pub const RING_ARRAY: usize = 0x9c3_e088;
pub const RING_COUNT: usize = 0x9c3_e0bf;

/// +0x3bdd9b0, the whole function: `cmp ecx, 1 ; mov eax, 100000h ; mov r9d, 400h ; mov edx,
/// 200h ; mov r8d, 80h ; cmovz r9d, eax ; cmovz edx, eax ; cmovz r8d, eax ; mov [pages], r9d ;
/// mov [changes], edx ; mov [new], r8d ; ret`.
pub const CAPS: Window = Window {
    at: 0x3bd_d9b0,
    bytes: &[
        0x83, 0xf9, 0x01, 0xb8, 0x00, 0x00, 0x10, 0x00, 0x41, 0xb9, 0x00, 0x04, 0x00, 0x00, 0xba, 0x00, 0x02, 0x00, 0x00, 0x41,
        0xb8, 0x80, 0x00, 0x00, 0x00, 0x44, 0x0f, 0x44, 0xc8, 0x0f, 0x44, 0xd0, 0x44, 0x0f, 0x44, 0xc0, 0x44, 0x89, 0x0d, 0xed,
        0x07, 0x06, 0x06, 0x89, 0x15, 0xe3, 0x07, 0x06, 0x06, 0x44, 0x89, 0x05, 0xd8, 0x07, 0x06, 0x06, 0xc3,
    ],
    fields: &[
        // mov r9d, 400h: pages of 64 KiB.
        Field { at: 10, width: 4, original: 0x400 },
        // mov edx, 200h: level changes.
        Field { at: 15, width: 4, original: 0x200 },
        // mov r8d, 80h: new textures.
        Field { at: 21, width: 4, original: 0x80 },
    ],
};

/// The three caps' globals (image offsets): pages, changes, new textures.
pub const CAPS_GLOBALS: [usize; 3] = [0x9c3_e1c8, 0x9c3_e1c4, 0x9c3_e1c0];

/// `VICTORY_TITLE_STREAM_RING=<n>`, 16 to 64 batches. `None` otherwise.
pub fn parse_ring(spec: &str) -> Option<u32> {
    spec.trim().parse::<u32>().ok().filter(|n| (16..=64).contains(n))
}

/// `VICTORY_TITLE_TEX_JOB_CAPS=<x>`, 1 to 4 times the title's caps. `None` otherwise.
pub fn parse_caps(spec: &str) -> Option<u32> {
    spec.trim().parse::<u32>().ok().filter(|x| (1..=4).contains(x))
}

/// The ring's fields for `n` batches: the pointer array's bytes, the count.
pub fn ring_values(n: u32) -> [u32; 2] {
    [n * 8, n]
}

/// The caps' fields times `x`.
pub fn caps_values(x: u32) -> [u32; 3] {
    let f = CAPS.fields;
    [f[0].original * x, f[1].original * x, f[2].original * x]
}

/// The window's bytes with its fields set to `values`; `None` if a value does not fit its field
/// or the counts differ.
pub fn with_values(window: &Window, values: &[u32]) -> Option<Vec<u8>> {
    if values.len() != window.fields.len() {
        return None;
    }
    let mut out = window.bytes.to_vec();
    for (field, &value) in window.fields.iter().zip(values) {
        if (field.width == 1 && value > 0xff) || (field.width != 1 && field.width != 4) {
            return None;
        }
        out.get_mut(field.at..field.at + field.width)?.copy_from_slice(&value.to_le_bytes()[..field.width]);
    }
    Some(out)
}

/// The value the title has in each field, as its bytes say.
pub fn originals(window: &Window) -> Vec<u32> {
    window
        .fields
        .iter()
        .map(|f| {
            let mut v = [0; 4];
            v[..f.width].copy_from_slice(&window.bytes[f.at..f.at + f.width]);
            u32::from_le_bytes(v)
        })
        .collect()
}

/// Sets the fields of `window` in the image of `size` bytes at `base`.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, window: &Window, values: &[u32]) -> Patched {
    use crate::title_patch::{matches, write_code};
    let Some(code) = with_values(window, values) else {
        return Patched::Failed("a value does not fit the title's field");
    };
    // SAFETY: as the caller says.
    match unsafe { matches(base, size, window.at, window.bytes) } {
        Err(why) => return Patched::Failed(why),
        Ok(false) => return Patched::Differs,
        Ok(true) => {}
    }
    // Only the fields' bytes change; each is the immediate of one whole instruction compared.
    for field in window.fields {
        let at = field.at..field.at + field.width;
        // SAFETY: inside the window just compared; no thread runs it yet.
        if let Err(why) = unsafe { write_code(base + window.at + field.at, &code[at]) } {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Reads the switches and applies what they ask for, saying what was done.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    use crate::title_patch::log;
    if let Ok(spec) = std::env::var(RING_SWITCH) {
        match parse_ring(&spec) {
            None => tracing::warn!("{RING_SWITCH}={spec}: expected 16 to 64 batches; the title left alone"),
            Some(16) => {}
            Some(n) => {
                // SAFETY: as the caller says.
                let done = unsafe { apply(base, size, &RING, &ring_values(n)) };
                log(RING_SWITCH, &format!("the streaming batch ring holds {n} batches (the title's 16)"), RING.at, done);
            }
        }
    }
    if let Ok(spec) = std::env::var(CAPS_SWITCH) {
        match parse_caps(&spec) {
            None => tracing::warn!("{CAPS_SWITCH}={spec}: expected 1 to 4 (times the title's caps); the title left alone"),
            Some(1) => {}
            Some(x) => {
                let [pages, changes, new] = caps_values(x);
                // SAFETY: as the caller says.
                let done = unsafe { apply(base, size, &CAPS, &[pages, changes, new]) };
                let what = format!(
                    "a texture job list takes up to {pages} pages, {changes} changes and {new} new textures a frame (the title's 1024, 512, 128)"
                );
                log(CAPS_SWITCH, &what, CAPS.at, done);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The image offset a `rel32`/`disp32` at `bytes[at..at + 4]` names.
    fn target(window: &Window, at: usize, end: usize) -> Option<usize> {
        crate::title_patch::target(window.at, window.bytes, at, end)
    }

    #[test]
    fn switches() {
        assert_eq!(parse_ring("32"), Some(32));
        assert_eq!(parse_ring(" 64 "), Some(64));
        assert_eq!(parse_ring("16"), Some(16));
        assert_eq!(parse_ring("15"), None);
        assert_eq!(parse_ring("65"), None);
        assert_eq!(parse_ring("lots"), None);
        assert_eq!(parse_caps("2"), Some(2));
        assert_eq!(parse_caps("4"), Some(4));
        assert_eq!(parse_caps("0"), None);
        assert_eq!(parse_caps("5"), None);
        assert_eq!(parse_caps("1.5"), None);
    }

    /// The fields are where the instructions' immediates are, with the title's values, and the
    /// windows name the globals they should.
    #[test]
    fn the_title_layouts_are_consistent() {
        assert_eq!(originals(&RING), [0x80, 0x10]);
        // mov ecx, imm32 ; cmp cl, imm8 ; jb back into the loop.
        assert_eq!(RING.bytes[0x17], 0xb9);
        assert_eq!(&RING.bytes[0x95..0x97], &[0x80, 0xf9]);
        assert_eq!(RING.bytes[0x98], 0x72);
        // cmp qword [ring], 0 ; mov [ring], rax ; mov byte [count], 0 ; mov [count], cl.
        assert_eq!(target(&RING, 0x0c, 0x11), Some(RING_ARRAY));
        assert_eq!(target(&RING, 0x2b, 0x2f), Some(RING_ARRAY));
        assert_eq!(target(&RING, 0x31, 0x36), Some(RING_COUNT));
        assert_eq!(target(&RING, 0x91, 0x95), Some(RING_COUNT));
        // The batch is made through the device's +0x210.
        assert_eq!(&RING.bytes[0x60..0x66], &[0xff, 0x90, 0x10, 0x02, 0x00, 0x00]);

        assert_eq!(originals(&CAPS), [0x400, 0x200, 0x80]);
        assert_eq!(&CAPS.bytes[8..10], &[0x41, 0xb9]);
        assert_eq!(CAPS.bytes[14], 0xba);
        assert_eq!(&CAPS.bytes[19..21], &[0x41, 0xb8]);
        // The stores go to pages, changes, new textures in that order.
        assert_eq!(target(&CAPS, 39, 43), Some(CAPS_GLOBALS[0]));
        assert_eq!(target(&CAPS, 45, 49), Some(CAPS_GLOBALS[1]));
        assert_eq!(target(&CAPS, 52, 56), Some(CAPS_GLOBALS[2]));
        assert_eq!(*CAPS.bytes.last().unwrap(), 0xc3);
    }

    #[test]
    fn values_land_in_their_fields_only() {
        let ring = with_values(&RING, &ring_values(32)).unwrap();
        assert_eq!(&ring[0x18..0x1c], &[0x00, 0x01, 0x00, 0x00]);
        assert_eq!(ring[0x97], 32);
        let changed: Vec<usize> = (0..ring.len()).filter(|&i| ring[i] != RING.bytes[i]).collect();
        assert_eq!(changed, [0x18, 0x19, 0x97]);
        assert!(with_values(&RING, &[0x800, 0x100]).is_none(), "a count past a byte");
        assert!(with_values(&RING, &[0x100]).is_none());
        // 64, the most asked for, fits its byte.
        assert!(with_values(&RING, &ring_values(64)).is_some());

        assert_eq!(caps_values(2), [0x800, 0x400, 0x100]);
        let caps = with_values(&CAPS, &caps_values(4)).unwrap();
        assert_eq!(&caps[10..14], &0x1000u32.to_le_bytes());
        assert_eq!(&caps[15..19], &0x800u32.to_le_bytes());
        assert_eq!(&caps[21..25], &0x200u32.to_le_bytes());
        assert_eq!(&caps[25..], &CAPS.bytes[25..]);
        // At 4 times a list's pages stay well inside the 512 MB budget.
        assert!(u64::from(caps_values(4)[0]) * 0x10000 <= 0x2000_0000 / 2);
    }

    #[cfg(windows)]
    #[test]
    fn applied_to_a_fake_image() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // A fake function: mov r9d, 400h ; mov edx, 200h ; mov r8d, 80h ; lea eax, [r9 + rdx] ;
        // add eax, r8d ; ret.
        static CODE: [u8; 25] = [
            0x41, 0xb9, 0x00, 0x04, 0x00, 0x00, 0xba, 0x00, 0x02, 0x00, 0x00, 0x41, 0xb8, 0x80, 0x00, 0x00, 0x00, 0x41, 0x8d, 0x04,
            0x11, 0x44, 0x01, 0xc0, 0xc3,
        ];
        static FIELDS: [Field; 3] =
            [Field { at: 2, width: 4, original: 0x400 }, Field { at: 7, width: 4, original: 0x200 }, Field { at: 13, width: 4, original: 0x80 }];
        let window = Window { at: 0x100, bytes: &CODE, fields: &FIELDS };
        let elsewhere = Window { at: 0x200, bytes: &CODE, fields: &FIELDS };
        let outside = Window { at: 0xfff0, bytes: &CODE, fields: &FIELDS };
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            std::ptr::copy_nonoverlapping(CODE.as_ptr(), image.add(0x100), CODE.len());
            let mut other = CODE.to_vec();
            other[3] = 0x08; // mov r9d, 800h: another build
            std::ptr::copy_nonoverlapping(other.as_ptr(), image.add(0x200), other.len());
            let f: extern "system" fn() -> u32 = std::mem::transmute(image.add(0x100));
            assert_eq!(f(), 0x680);
            assert_eq!(apply(image as usize, 0x10000, &window, &[0x800, 0x400, 0x100]), Patched::Done);
            assert_eq!(f(), 0xd00);
            assert_eq!(apply(image as usize, 0x10000, &window, &[1, 2, 3]), Patched::Differs, "already patched");
            assert_eq!(apply(image as usize, 0x10000, &elsewhere, &[1, 2, 3]), Patched::Differs);
            assert_eq!(std::slice::from_raw_parts(image.add(0x200), other.len()), &other[..], "left alone");
            assert!(matches!(apply(image as usize, 0x10000, &outside, &[1, 2, 3]), Patched::Failed(_)));
            assert!(matches!(apply(image as usize, 0x10000, &window, &[1, 2]), Patched::Failed(_)));
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }

    /// The ring's loop itself, run in a fake image with the asked count: as many batches as
    /// asked, in the array the title allocates.
    #[cfg(windows)]
    #[test]
    fn the_ring_loop_makes_as_many_batches_as_asked() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // The window's globals lie up to 0x7372900 past it: an image of that span, committed
        // where it is touched.
        const SPAN: usize = 0xa00_0000;
        const OURS: usize = 0x10_0000;
        let named = |at: usize, end: usize| crate::title_patch::target(RING.at, RING.bytes, at, end).unwrap();
        // call alloc ; the batch maker, a static object (`lea rsi, [it]`, `mov rax, [it]`: its
        // first word its method table).
        let alloc = named(0x1d, 0x21);
        let maker = named(0x24, 0x28);
        assert_eq!(named(0x43, 0x47), maker);
        for n in [16u32, 32, 64] {
            // SAFETY: fresh memory of our own, written and run inside it.
            unsafe {
                let image = VirtualAlloc(std::ptr::null(), SPAN, MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
                assert!(!image.is_null());
                for at in [alloc, RING.at, maker, RING_ARRAY, OURS] {
                    let page = image.add(at & !0xfff);
                    assert!(!VirtualAlloc(page.cast(), 0x2000, MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
                }
                let base = image as usize;
                let put = |at: usize, code: &[u8]| std::ptr::copy_nonoverlapping(code.as_ptr(), image.add(at), code.len());
                // alloc: mov rax, our array (room for 64 pointers) ; ret.
                let mut code = vec![0x48, 0xb8];
                code.extend(((base + OURS) as u64).to_le_bytes());
                code.push(0xc3);
                put(alloc, &code);
                // The maker's table at OURS + 0x800, its slot 210h a function that returns a
                // batch (non-zero): lea rax, [rip] ; ret.
                let make = base + OURS + 0x600;
                image.add(maker).cast::<u64>().write((base + OURS + 0x800) as u64);
                image.add(OURS + 0x800 + 0x210).cast::<u64>().write(make as u64);
                put(OURS + 0x600, &[0x48, 0x8d, 0x05, 0, 0, 0, 0, 0xc3]);
                put(RING.at, RING.bytes);
                // After the loop: add rsp, 28h ; pop rbx, rdi, rsi, r14 ; ret.
                put(RING.at + RING.bytes.len(), &[0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5f, 0x5e, 0x41, 0x5e, 0xc3]);
                if n != 16 {
                    assert_eq!(apply(base, SPAN, &RING, &ring_values(n)), Patched::Done);
                }
                let f: extern "system" fn() = std::mem::transmute(image.add(RING.at));
                f();
                assert_eq!(u32::from(image.add(RING_COUNT).read()), n);
                let array = image.add(RING_ARRAY).cast::<u64>().read() as *const u64;
                assert_eq!(array as usize, base + OURS);
                assert!((0..n as usize).all(|i| array.add(i).read() == make as u64 + 7), "{n}");
                assert_eq!(array.add(n as usize).read(), 0, "no batch past the count");
                VirtualFree(image.cast(), 0, MEM_RELEASE);
            }
        }
    }
}
