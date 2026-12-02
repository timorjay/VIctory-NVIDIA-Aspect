//! The mouse and keyboard layout (`VICTORY_MNK=1`): which key or mouse button
//! drives each gamepad control, from the bindings file (`VICTORY_MNK_BINDINGS`,
//! the launcher passes the repository's `bindings.ini`). Ported from
//! trustno1-coder/VIctory-NVIDIA.
//!
//! The file's lines before any section are the layout on foot. A `[Driving]`
//! section switches inputs while the player drives: a key or mouse button it
//! names does only what it binds there, and every other one keeps its on-foot
//! binding. Without a file, or with one that does not read, the copy of
//! `bindings.ini` built in is the layout.

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};
use std::sync::OnceLock;

const BUTTONS: &[(&str, u32)] = &[
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("LB", LEFT_SHOULDER),
    ("RB", RIGHT_SHOULDER),
    ("LS", LEFT_STICK),
    ("RS", RIGHT_STICK),
    ("Menu", MENU),
    ("View", VIEW),
    ("DpadUp", UP),
    ("DpadDown", DOWN),
    ("DpadLeft", LEFT),
    ("DpadRight", RIGHT),
];
/// The triggers and each stick's four directions, in [`Profile::axes`]' order.
/// The `Look` lines push the right stick: keys to turn the camera beside the mouse.
const AXES: [&str; 10] = [
    "LT", "RT", "MoveLeft", "MoveRight", "MoveDown", "MoveUp", "LookLeft", "LookRight", "LookDown", "LookUp",
];

/// The layout built in: the repository's `bindings.ini`.
const BUILT_IN: &str = include_str!("../../../../bindings.ini");

/// One layout: (key, button) pairs, and the keys of each of [`AXES`].
#[derive(Clone, Debug, Default, PartialEq)]
struct Profile {
    buttons: Vec<(u8, u32)>,
    axes: [Vec<u8>; AXES.len()],
}

impl Profile {
    fn binds(&self, vk: u8) -> bool {
        self.buttons.iter().any(|&(k, _)| k == vk) || self.axes.iter().any(|keys| keys.contains(&vk))
    }

    /// `self` with `over`'s keys taken from it, then `over` added.
    fn switched(&self, over: &Profile) -> Profile {
        let mut p = Profile {
            buttons: self.buttons.iter().copied().filter(|&(k, _)| !over.binds(k)).collect(),
            axes: self.axes.clone().map(|keys| keys.into_iter().filter(|&k| !over.binds(k)).collect()),
        };
        p.buttons.extend(&over.buttons);
        for (keys, more) in p.axes.iter_mut().zip(&over.axes) {
            keys.extend(more);
        }
        p
    }

    fn pad(&self, held: impl Fn(u8) -> bool) -> PadState {
        let axis = |i: usize| if self.axes[i].iter().any(|&k| held(k)) { 1.0 } else { 0.0 };
        PadState {
            buttons: self.buttons.iter().filter(|&&(k, _)| held(k)).fold(0, |all, &(_, bit)| all | bit),
            left_trigger: axis(0),
            right_trigger: axis(1),
            left_x: axis(3) - axis(2),
            left_y: axis(5) - axis(4),
            right_x: axis(7) - axis(6),
            right_y: axis(9) - axis(8),
        }
    }
}

/// The layout on foot, and while driving (on foot switched by `[Driving]`),
/// and the mouse look speed as a multiple of the default (`Sensitivity`).
#[derive(Debug, PartialEq)]
pub(super) struct Bindings {
    on_foot: Profile,
    driving: Profile,
    sensitivity: Option<f32>,
}

impl Bindings {
    /// The stand-in pad for the keys and mouse buttons `held` (virtual keys).
    pub(super) fn pad(&self, held: impl Fn(u8) -> bool, driving: bool) -> PadState {
        if driving { &self.driving } else { &self.on_foot }.pad(held)
    }

    /// The `Sensitivity` line: mouse look speed, 1 = the default.
    pub(super) fn sensitivity(&self) -> Option<f32> {
        self.sensitivity
    }
}

/// The virtual keys a name stands for. Shift, Ctrl and Alt are either side's:
/// the keyboard reports the left and right keys only.
fn keys(name: &str) -> Option<Vec<u8>> {
    let name = name.trim().to_ascii_uppercase();
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(vec![name.as_bytes()[0]]);
    }
    if let Some(hex) = name.strip_prefix("0X") {
        return u8::from_str_radix(hex, 16).ok().filter(|v| *v > 0 && *v < 255).map(|v| vec![v]);
    }
    Some(match name.as_str() {
        "SHIFT" => vec![0xA0, 0xA1],
        "CTRL" => vec![0xA2, 0xA3],
        "ALT" => vec![0xA4, 0xA5],
        _ => vec![match name.as_str() {
            "MOUSE1" => 1,
            "MOUSE2" => 2,
            "MOUSE3" => 4,
            "MOUSE4" => 5,
            "MOUSE5" => 6,
            "BACKSPACE" => 0x08,
            "TAB" => 0x09,
            "ENTER" => 0x0D,
            "ESC" => 0x1B,
            "SPACE" => 0x20,
            "LEFT" => 0x25,
            "UP" => 0x26,
            "RIGHT" => 0x27,
            "DOWN" => 0x28,
            "LSHIFT" => 0xA0,
            "RSHIFT" => 0xA1,
            "LCTRL" => 0xA2,
            "RCTRL" => 0xA3,
            "LALT" => 0xA4,
            "RALT" => 0xA5,
            _ => return None,
        }],
    })
}

fn parse(file: &str) -> Result<Bindings, String> {
    let (mut on_foot, mut driving) = (Profile::default(), Profile::default());
    let mut in_driving = false;
    let mut sensitivity = None;
    for (i, line) in file.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let err = || format!("Invalid binding on line {}: {}", i + 1, line);
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if !section.trim().eq_ignore_ascii_case("Driving") {
                return Err(err());
            }
            in_driving = true;
            continue;
        }
        let (out, input) = line.split_once('=').ok_or_else(err)?;
        let out = out.trim();
        if out.eq_ignore_ascii_case("Sensitivity") {
            let value = input.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
            sensitivity = Some(value.ok_or_else(err)?);
            continue;
        }
        let mut bound = Vec::new();
        for name in input.split(',') {
            bound.extend(keys(name).ok_or_else(err)?);
        }
        let profile = if in_driving { &mut driving } else { &mut on_foot };
        if let Some(&(_, bit)) = BUTTONS.iter().find(|(name, _)| name.eq_ignore_ascii_case(out)) {
            profile.buttons.extend(bound.into_iter().map(|k| (k, bit)));
        } else {
            let index = AXES.iter().position(|s| s.eq_ignore_ascii_case(out)).ok_or_else(err)?;
            profile.axes[index].extend(bound);
        }
    }
    let driving = on_foot.switched(&driving);
    Ok(Bindings { on_foot, driving, sensitivity })
}

fn load() -> Bindings {
    let built_in = || parse(BUILT_IN).expect("the built-in bindings.ini reads");
    let Some(file) = std::env::var_os("VICTORY_MNK_BINDINGS") else {
        tracing::info!("mouse and keyboard: the built-in bindings (no VICTORY_MNK_BINDINGS)");
        return built_in();
    };
    let shown = std::path::Path::new(&file).display().to_string();
    match std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|s| parse(&s)) {
        Ok(b) => {
            tracing::info!(file = %shown, "mouse and keyboard bindings read");
            b
        }
        Err(error) => {
            tracing::warn!(file = %shown, %error, "mouse and keyboard bindings not read: the built-in ones instead");
            built_in()
        }
    }
}

/// The layout, read once.
pub(super) fn bindings() -> &'static Bindings {
    static BINDINGS: OnceLock<Bindings> = OnceLock::new();
    BINDINGS.get_or_init(load)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_file_reads_and_switches_inputs_in_a_car() {
        let b = parse(BUILT_IN).unwrap();
        let held = |down: &'static [u8]| move |vk| down.contains(&vk);
        // On foot: left click fires (RT), right click aims (LT), W walks, F gets in.
        let foot = b.pad(held(&[1, 2, b'W', b'F']), false);
        assert_eq!((foot.right_trigger, foot.left_trigger, foot.left_y), (1.0, 1.0, 1.0));
        assert_eq!(foot.buttons, Y);
        // Driving: W and S are throttle and brake, the clicks RB and LB, F still Y.
        let car = b.pad(held(&[1, 2, b'W', b'F']), true);
        assert_eq!((car.right_trigger, car.left_trigger, car.left_y), (1.0, 0.0, 0.0));
        assert_eq!(car.buttons, Y | RIGHT_SHOULDER | LEFT_SHOULDER);
        let brake = b.pad(held(b"S"), true);
        assert_eq!((brake.left_trigger, brake.left_y), (1.0, 0.0));
        // A and D steer in both.
        assert_eq!(b.pad(held(b"D"), true).left_x, 1.0);
        // I/J/K/L push the right stick (the camera) on foot and in a car.
        let look = b.pad(held(b"IJ"), false);
        assert_eq!((look.right_x, look.right_y), (-1.0, 1.0));
        let look = b.pad(held(b"KL"), true);
        assert_eq!((look.right_x, look.right_y), (1.0, -1.0));
    }

    #[test]
    fn a_driving_line_takes_its_keys_from_the_on_foot_layout_only() {
        let b = parse("RT = Mouse1\nX = Space\nY = F\n[Driving]\nRB = Mouse1, Mouse4\n").unwrap();
        let only = |vk| move |k| k == vk;
        assert_eq!(b.pad(only(1), true), PadState { buttons: RIGHT_SHOULDER, ..Default::default() });
        assert_eq!(b.pad(only(1), false).right_trigger, 1.0);
        assert_eq!(b.pad(only(5), true).buttons, RIGHT_SHOULDER);
        assert_eq!(b.pad(only(5), false).buttons, 0);
        // Untouched keys keep their on-foot binding in the car.
        assert_eq!(b.pad(only(0x20), true).buttons, X);
    }

    #[test]
    fn names_and_mistakes() {
        assert_eq!(keys("shift"), Some(vec![0xA0, 0xA1]));
        assert_eq!(keys("Mouse5"), Some(vec![6]));
        assert_eq!(keys("0xA2"), Some(vec![0xA2]));
        assert!(parse("RT=NotAKey").is_err());
        assert!(parse("Jump = Space").is_err());
        assert!(parse("[Flying]\nRT = W").is_err());
        assert_eq!(parse("Sensitivity = 1.5\nA = Enter").unwrap().sensitivity(), Some(1.5));
        assert_eq!(parse("A = Enter").unwrap().sensitivity(), None);
        assert!(parse("Sensitivity = 0").is_err());
        assert!(parse("Sensitivity = fast").is_err());
    }
}
