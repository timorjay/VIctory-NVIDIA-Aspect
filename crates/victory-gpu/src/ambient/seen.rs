//! `VICTORY_REFLECT_SEEN=1` (off unless set; in diagnostics builds, with
//! `VICTORY_AB` naming it, on and off while the title runs): the stand-in for
//! reflections whose rays found nothing ([`super::Role::Miss`]) keeps the
//! hue of the light around, and leans it by the reflected direction only as
//! far as that direction goes on into what the screen shows.
//!
//! What it changes. The pass after `CS_RayMiss` takes the light along the
//! reflected direction from the first moments of the light the screen's
//! points send out, each channel on its own, and holds each channel between
//! 0.1 and 3 times its mean around the texel. Two things follow:
//!
//! - the channels lean apart: where green leans one way and red and blue
//!   the other (foliage to one side), the light found is 3 times the green
//!   and a tenth of the red and blue, a pure green; with red and green
//!   together, a pure yellow. In the player's session of 1 Dec (frames
//!   32510 and 32525, a tiger behind the bars of a cage seen from the sunlit
//!   yard) its eyes were a saturated green highlight, white at the centre
//!   (tonemapped 0xe1f2cd ringed by 0x76a567); another tiger's (32857)
//!   yellow. The history's hold (`VICTORY_REFLECT_MOST`) pulls a colour to
//!   grey only when its brightest channel is over twice its luma: a blue, red
//!   or magenta one, never a green, yellow or cyan one (luma is 72 % green),
//!   so it leaves these as they are; the resolves' hold
//!   (`VICTORY_AMBIENT_REFLECT`) keeps the hue by design;
//! - a direction back towards the eye (glass, a mirror, a phone or an eye
//!   facing the camera) is what the screen never shows: the first moments,
//!   taken that far past what they were made of, give anything from a tenth
//!   to 3 times the light around, channel by channel, and which changes as
//!   the camera turns. Indoors that is likely part of the "normal from some
//!   angles only" the player noted (frames 37441, 41764, 41884: glass, a
//!   broken mirror, a door's window white; not confirmed). Looked at from
//!   the side, the same surface reflects ahead, into the room the screen
//!   shows, and the screen-space resolve that runs next finds many of those
//!   rays itself.
//!
//! With the switch the light found is the light around times one factor,
//! `1 + 2 * ahead * lean / grey` held to 0.1..3, where `lean` is the
//! direction's share on the grey (luma) of the moments and `ahead` is
//! `saturate(1 + 2 * ray.z)`, from the ray's part along the camera's view:
//! 1 for a ray that goes on away from the camera's side of the screen's
//! plane (a floor seen ahead, looked down at or along), 0 for one back
//! towards the camera 30 degrees or more past that plane (a surface facing
//! the camera). For grey light and a ray of the first kind it is the same
//! as without it.
//!
//! The pass with it is made only while it may run (the switch set, or named
//! by `VICTORY_AB`), beside the one without; neither touches anything but
//! the miss program's image. Not compiled or run where it was written.

/// Whether the variant of the miss's pass is to be made: the switch set, or
/// named by `VICTORY_AB`.
pub(super) fn made() -> bool {
    static MADE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MADE.get_or_init(|| {
        let made = crate::switch::on("VICTORY_REFLECT_SEEN") || super::hold::ab_bit("VICTORY_REFLECT_SEEN").is_some();
        if made {
            tracing::info!(
                "reflections whose rays found nothing keep the hue of the light around, leaned by the reflected \
                 direction only as far as it goes on into what the screen shows (VICTORY_REFLECT_SEEN)"
            );
        }
        made
    })
}

/// Whether the variant runs now (`VICTORY_REFLECT_SEEN`, or its phases in
/// `VICTORY_AB`).
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_REFLECT_SEEN")
}

#[cfg(test)]
mod tests {
    // The pass's arithmetic written again here, so that its rules are
    // tested; `the_pass_has_this_arithmetic` holds them to the source.

    const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    /// The light found without the switch: each channel on its own.
    fn apart(all: [f32; 3], lean: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|i| (all[i] + 2.0 * lean[i]).clamp(0.1 * all[i], 3.0 * all[i]))
    }

    /// With it: `lean` is each channel's moment along the ray, `z` the ray's
    /// part along the view.
    fn seen(all: [f32; 3], lean: [f32; 3], z: f32) -> [f32; 3] {
        let ahead = (1.0 + 2.0 * z).clamp(0.0, 1.0);
        let factor = (1.0 + 2.0 * ahead * dot(lean, LUMA) / dot(all, LUMA).max(1e-6)).clamp(0.1, 3.0);
        all.map(|v| v * factor)
    }

    fn close(a: f32, b: f32, share: f32) -> bool {
        (a - b).abs() <= share * a.abs().max(b.abs()).max(1e-6)
    }

    /// Green leaning one way and red and blue the other: a pure green
    /// without the switch, the hue of the light around with it.
    #[test]
    fn the_hue_is_the_light_arounds() {
        let all = [0.3, 0.4, 0.2];
        let lean = [-0.3, 0.6, -0.2];
        let before = apart(all, lean);
        assert!(close(before[1], 1.2, 1e-5) && close(before[0], 0.03, 1e-5) && close(before[2], 0.02, 1e-5));
        let after = seen(all, lean, 1.0);
        for (a, b) in after.iter().zip(all) {
            assert!(close(a / after[1], b / all[1], 1e-5), "{after:?}");
        }
    }

    /// A ray back towards the eye takes the light around as it is; one
    /// ahead or along the screen's plane with grey light is as without the
    /// switch.
    #[test]
    fn only_ahead_leans() {
        let all = [0.2, 0.2, 0.2];
        let lean = [0.5, 0.5, 0.5];
        assert_eq!(seen(all, lean, -0.9), all);
        assert_eq!(seen(all, lean, -0.5), all);
        let before = apart(all, lean);
        for z in [0.0, 1.0] {
            let ahead = seen(all, lean, z);
            for (a, b) in ahead.iter().zip(before) {
                assert!(close(*a, b, 1e-5), "{ahead:?} {before:?}");
            }
        }
        // Half way back (z -0.25): half the lean, 1 + 2 * 0.5 * 0.1 / 0.2.
        let half = seen(all, [0.1; 3], -0.25);
        assert!(close(half[0], 0.2 * 1.5, 1e-5), "{half:?}");
    }

    /// The rules tested here are the source's.
    #[test]
    fn the_pass_has_this_arithmetic() {
        let source = super::super::SOURCE;
        for line in [
            "float lean = dot(float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum, LUMA);",
            "float ahead = saturate(1.0 + 2.0 * ray.z);",
            "float3 found = all * clamp(1.0 + 2.0 * ahead * lean / max(dot(all, LUMA), 1e-6), 0.1, 3.0);",
        ] {
            assert!(source.contains(line), "{line}");
        }
    }

    /// The variant compiles (one that did not would leave the switch doing
    /// nothing, said once in the log).
    #[test]
    fn the_variant_compiles() {
        let code = crate::host::compile(
            &format!("#define REFLECT\n#define SEEN\n{}", super::super::SOURCE),
            windows::core::s!("reflect_light"),
            windows::core::s!("cs_5_1"),
        );
        assert!(code.is_ok(), "{:?}", code.err());
    }
}
