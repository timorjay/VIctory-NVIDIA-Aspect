//! End-to-end tests of a table's constant buffer read as raw bytes
//! (`VICTORY_CBV_IN_PLACE`, `lower::cbv_raw`): each program is translated with
//! the switch off and on, validated by `dxil.dll` when present, and run on the
//! host GPU and WARP, off against a constant buffer view, on against a raw
//! buffer view of the same dwords (what the host then makes of the title's
//! constant buffer views). Both must read the same.

use super::HostShader;
use super::host::{Stride, View};
use super::size_tests::{STORE, TABLE, build_as};
use super::waterfall_tests::run;
use crate::native::ResourceType;

/// `s_load_dwordx4 s[8:11], s[2:3], 0`: the table's first descriptor, a
/// constant buffer's.
const CONSTANTS: &[u32] = &[0xF408_0201, 0xFA00_0000];

/// `read` translated with the switch off, then on.
fn both(read: &[u32]) -> [HostShader; 2] {
    let words = [TABLE, CONSTANTS, read, STORE].concat();
    [false, true].map(|on| {
        super::shader::CBV_IN_PLACE_HERE.set(Some(on));
        let shader = build_as(&words, ResourceType::Cbv, (4, 0));
        super::shader::CBV_IN_PLACE_HERE.set(None);
        shader.unwrap_or_else(|e| panic!("translates with the switch {}: {e}", if on { "on" } else { "off" }))
    })
}

/// What `read` leaves in s4 and s5 is `expected`, read through either view.
fn reads(read: &[u32], expected: [u32; 2]) {
    let [plain, raw] = both(read);
    assert_ne!(plain.dxil, raw.dxil, "the switch changes the translation");
    let data: Vec<u32> = (1..=64).collect();
    let texel = [[0.0; 4]; 1];
    for (shader, on) in [(&plain, false), (&raw, true)] {
        let first = if on {
            View::Buffer {
                data: &data,
                stride: Stride::Raw,
            }
        } else {
            View::Cbv(&data)
        };
        let views = [first, View::Texture(1, 1, &texel), View::RawUav(2)];
        for (label, got) in run(shader, &views) {
            assert_eq!(got[..2], expected, "{label}, switch on: {on}");
        }
    }
}

#[test]
fn a_scalar_load_of_a_tables_constants() {
    reads(
        &[
            0xF420_0144, // s_buffer_load_dword s5, s[8:11], 4
            0xFA00_0004,
            0xBE84_0380, // s_mov_b32 s4, 0
        ],
        [0, 2],
    );
}

#[test]
fn a_scalar_load_of_two_dwords() {
    reads(
        &[
            0xF424_0104, // s_buffer_load_dwordx2 s[4:5], s[8:11], 4
            0xFA00_0004,
        ],
        [2, 3],
    );
}

/// The console's scalar loads read whole dwords: byte 6 reads the dword at 4,
/// through a constant buffer's row and column as through raw bytes.
#[test]
fn a_scalar_load_off_its_dword_reads_the_dword() {
    reads(
        &[
            0xF420_0144, // s_buffer_load_dword s5, s[8:11], 6
            0xFA00_0006,
            0xBE84_0380, // s_mov_b32 s4, 0
        ],
        [0, 2],
    );
}

/// A constant read per lane (a vector load through the table's constant
/// buffer).
#[test]
fn a_vector_load_of_a_tables_constants() {
    reads(
        &[
            0xE030_0004, // buffer_load_dword v5, off, s[8:11], 0 offset:4
            0x8002_0500,
            0x7E0A_0505, // v_readfirstlane_b32 s5, v5
            0xBE84_0380, // s_mov_b32 s4, 0
        ],
        [0, 2],
    );
}
