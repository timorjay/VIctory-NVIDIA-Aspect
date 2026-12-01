//! Which button prompts the title shows: its own Xbox ones, or PlayStation
//! ones (cross, circle, square, triangle, L1, L2, R1, R2 and the touchpad).
//! `VICTORY_PROMPTS`: `auto` (the default; also unset, empty or not
//! understood), `xbox` or `playstation`.
//!
//! The family is settled once and kept for the session: with `xbox` or
//! `playstation` when the switch is first read, with `auto` the first time
//! the title reads its prompt movie (about 3-4 s after start; it reads it
//! once, so prompts cannot follow a pad switched during play). Then every
//! HID device present is asked its ids on the spot (the PlayStation pads'
//! scan thread may not have found the pad yet): any DualShock 4, DualSense
//! or DualSense Edge means PlayStation, even beside an Xbox pad, since Steam
//! Input and DS4Windows present a virtual Xbox pad beside the real Sony one.
//! None means Xbox. Keyboard players get the Xbox prompts.
// The movie hook (dstorage) is the next step; until then nothing calls this.
#![allow(dead_code)]

use std::sync::OnceLock;
use std::time::Instant;

use super::gameinput::{self, HidDevice};

/// What `VICTORY_PROMPTS` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// PlayStation prompts if a Sony pad is connected, else Xbox.
    Auto,
    /// The title's own prompts, untouched.
    Xbox,
    /// PlayStation prompts, with or without a pad.
    PlayStation,
}

/// The prompts shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    Xbox,
    PlayStation,
}

impl Family {
    fn name(self) -> &'static str {
        match self {
            Family::Xbox => "Xbox",
            Family::PlayStation => "PlayStation",
        }
    }
}

/// A value of `VICTORY_PROMPTS`, regardless of case and surrounding spaces;
/// empty is `auto`, and `None` is a value not understood.
fn parse(value: &str) -> Option<Choice> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Some(Choice::Auto),
        "xbox" => Some(Choice::Xbox),
        "playstation" => Some(Choice::PlayStation),
        _ => None,
    }
}

/// The family once settled ([`family_in`]).
static FAMILY: OnceLock<Family> = OnceLock::new();

/// `VICTORY_PROMPTS`, read once. A value not understood is logged once and
/// taken as `auto`. `xbox` and `playstation` settle the family at once (its
/// log line), as they need no pad.
pub(crate) fn choice() -> Choice {
    static CHOICE: OnceLock<Choice> = OnceLock::new();
    *CHOICE.get_or_init(|| {
        let value = std::env::var_os("VICTORY_PROMPTS")
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default();
        let choice = parse(&value).unwrap_or_else(|| {
            tracing::warn!("prompts: VICTORY_PROMPTS=\"{value}\" not understood: auto");
            Choice::Auto
        });
        if choice != Choice::Auto {
            family_in(&FAMILY, choice, Vec::new);
        }
        choice
    })
}

/// With `auto`: PlayStation if a PlayStation pad is among `devices`, else
/// Xbox, and why. An Xbox pad beside it changes nothing (a remapper's
/// virtual one would always win otherwise). A pad's model and transport for
/// the log are the first PlayStation pad's.
fn rule(devices: &[HidDevice]) -> (Family, String) {
    let sony = devices.iter().find_map(|device| {
        let model = gameinput::playstation_model(device.vendor, device.product)?;
        Some((model, if device.bluetooth { "Bluetooth" } else { "USB" }))
    });
    match sony {
        Some((model, over)) => (Family::PlayStation, format!("auto: {model} over {over}")),
        None => (Family::Xbox, "auto: no Sony pad".into()),
    }
}

/// The family `choice` gives and why; `detect` lists the HID devices
/// present, and is called (and timed) only with `auto`.
fn settle(choice: Choice, detect: impl FnOnce() -> Vec<HidDevice>) -> (Family, String) {
    match choice {
        Choice::Xbox => (Family::Xbox, "VICTORY_PROMPTS=xbox".into()),
        Choice::PlayStation => (Family::PlayStation, "VICTORY_PROMPTS=playstation".into()),
        Choice::Auto => {
            let began = Instant::now();
            let devices = detect();
            let (family, why) = rule(&devices);
            let ms = began.elapsed().as_millis();
            (family, format!("{why}; enumeration {ms} ms"))
        }
    }
}

/// The family in `cell`, settled by the first call (with [`settle`]) and
/// logged once: `prompts: PlayStation (auto: DualSense over USB;
/// enumeration 18 ms)`. Later calls, from any thread, get the same answer
/// without a lock.
fn family_in(
    cell: &OnceLock<Family>,
    choice: Choice,
    detect: impl FnOnce() -> Vec<HidDevice>,
) -> Family {
    *cell.get_or_init(|| {
        let (family, why) = settle(choice, detect);
        tracing::info!("prompts: {} ({why})", family.name());
        family
    })
}

/// This session's family: settled the first time it is asked for and kept
/// (the movie hook, the next step, asks at the title's first read of its
/// prompt movie).
pub(crate) fn family() -> Family {
    family_in(&FAMILY, choice(), gameinput::hid_devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(vendor: u16, product: u16, bluetooth: bool) -> HidDevice {
        HidDevice {
            vendor,
            product,
            bluetooth,
        }
    }

    #[test]
    fn the_switch_reads_regardless_of_case_and_spaces() {
        assert_eq!(parse(""), Some(Choice::Auto));
        assert_eq!(parse("  "), Some(Choice::Auto));
        assert_eq!(parse("auto"), Some(Choice::Auto));
        assert_eq!(parse(" AUTO "), Some(Choice::Auto));
        assert_eq!(parse("xbox"), Some(Choice::Xbox));
        assert_eq!(parse("Xbox\t"), Some(Choice::Xbox));
        assert_eq!(parse("playstation"), Some(Choice::PlayStation));
        assert_eq!(parse(" PlayStation "), Some(Choice::PlayStation));
        // Not understood: taken as auto by `choice`, with a warning.
        assert_eq!(parse("ps5"), None);
        assert_eq!(parse("play station"), None);
        assert_eq!(parse("1"), None);
    }

    #[test]
    fn a_sony_pad_picks_playstation_even_beside_an_xbox_pad() {
        let xbox = device(0x045E, 0x0B12, false);
        let keyboard = device(0x046D, 0xC31C, false);
        let dualsense = device(0x054C, 0x0CE6, true);
        let dualshock = device(0x054C, 0x09CC, false);
        // Sony only.
        assert_eq!(
            rule(&[keyboard, dualsense]),
            (Family::PlayStation, "auto: DualSense over Bluetooth".to_string())
        );
        assert_eq!(
            rule(&[dualshock]),
            (Family::PlayStation, "auto: DualShock 4 over USB".to_string())
        );
        // Xbox only.
        assert_eq!(
            rule(&[xbox, keyboard]),
            (Family::Xbox, "auto: no Sony pad".to_string())
        );
        // Both: a remapper's virtual Xbox pad beside the real Sony one.
        assert_eq!(rule(&[xbox, dualsense]).0, Family::PlayStation);
        assert_eq!(rule(&[dualsense, xbox]).0, Family::PlayStation);
        // None.
        assert_eq!(rule(&[]).0, Family::Xbox);
        assert_eq!(rule(&[keyboard]).0, Family::Xbox);
    }

    #[test]
    fn only_auto_looks_for_pads() {
        let sony = || vec![device(0x054C, 0x0DF2, false)];
        let none = || -> Vec<HidDevice> { panic!("no pad is looked for") };
        assert_eq!(settle(Choice::Xbox, none).0, Family::Xbox);
        assert_eq!(settle(Choice::PlayStation, none).0, Family::PlayStation);
        let (family, why) = settle(Choice::Auto, sony);
        assert_eq!(family, Family::PlayStation);
        assert!(why.starts_with("auto: DualSense Edge over USB; enumeration "), "{why}");
        assert_eq!(settle(Choice::Auto, Vec::new).0, Family::Xbox);
    }

    #[test]
    fn the_family_is_settled_once() {
        let cell = OnceLock::new();
        assert_eq!(
            family_in(&cell, Choice::Auto, || vec![device(0x054C, 0x0CE6, false)]),
            Family::PlayStation
        );
        // A pad gone later, or another answer, changes nothing.
        assert_eq!(family_in(&cell, Choice::Auto, Vec::new), Family::PlayStation);
        assert_eq!(family_in(&cell, Choice::Xbox, || panic!("settled")), Family::PlayStation);
    }
}
