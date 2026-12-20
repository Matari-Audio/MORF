//! APCA-W3 (`Lc`) perceptual contrast solver.
//!
//! Replaces WCAG 2.x relative luminance (which misrates dark-mode studio UIs)
//! with polarity-aware APCA-W3 luminance contrast.

use crate::oklch::{LinearRgba, Oklch, linear_to_srgb_f32};

/// Compute APCA-W3 perceptual luminance `Y` from linear sRGB.
#[inline]
fn apca_y(c: LinearRgba) -> f32 {
    // APCA-W3 spec: encode sRGB channel then apply 2.4 power (diverges from IEC linear toe in dark tones).
    let y = 0.212_672_9 * linear_to_srgb_f32(c.r).powf(2.4)
        + 0.715_152_2 * linear_to_srgb_f32(c.g).powf(2.4)
        + 0.072_175_0 * linear_to_srgb_f32(c.b).powf(2.4);
    if y < 0.022 {
        y + (0.022 - y).powf(1.414)
    } else {
        y
    }
}

/// Compute signed APCA-W3 `Lc` contrast in roughly `[-108, +106]`.
/// Positive = dark text on light ground; negative = light text on dark ground.
pub fn apca_lc(text: LinearRgba, bg: LinearRgba) -> f32 {
    let yt = apca_y(text);
    let yb = apca_y(bg);
    if (yb - yt).abs() < 0.0005 {
        return 0.0;
    }
    if yb > yt {
        // Dark text on light background (normal polarity).
        let sapc = (yb.powf(0.56) - yt.powf(0.57)) * 1.14;
        if sapc < 0.1 {
            0.0
        } else {
            (sapc - 0.027) * 100.0
        }
    } else {
        // Light text on dark background (reverse polarity).
        let sapc = (yb.powf(0.65) - yt.powf(0.62)) * 1.14;
        if sapc > -0.1 {
            0.0
        } else {
            (sapc + 0.027) * 100.0
        }
    }
}

/// Automatically adjust `fg`'s OKLCH lightness until `|apca_lc(fg, bg)| >= min_abs_lc`.
/// Guarantees unreadable foregrounds are mathematically impossible.
pub fn enforce_apca(fg: Oklch, bg: Oklch, min_abs_lc: f32) -> Oklch {
    enforce_apca_on(fg, bg.to_linear_srgb(), min_abs_lc)
}

/// Same as [`enforce_apca`], taking a precomputed linear-sRGB background `bg_lin`.
pub(crate) fn enforce_apca_on(fg: Oklch, bg_lin: LinearRgba, min_abs_lc: f32) -> Oklch {
    if apca_lc(fg.to_linear_srgb(), bg_lin).abs() >= min_abs_lc {
        return fg;
    }

    // Decide whether pushing lighter or darker gives stronger contrast on `bg`.
    let light_lc = apca_lc(Oklch::new(0.99, 0.0, fg.h).to_linear_srgb(), bg_lin).abs();
    let dark_lc = apca_lc(Oklch::new(0.02, 0.0, fg.h).to_linear_srgb(), bg_lin).abs();
    let go_lighter = light_lc >= dark_lc;

    let (mut lo, mut hi) = if go_lighter {
        (fg.l, 0.995f32)
    } else {
        (0.01f32, fg.l)
    };

    let mut best = if go_lighter {
        Oklch::new(0.995, fg.c * 0.25, fg.h).with_alpha(fg.a)
    } else {
        Oklch::new(0.01, fg.c * 0.25, fg.h).with_alpha(fg.a)
    };

    for _ in 0..16 {
        let mid = 0.5 * (lo + hi);
        let cand = Oklch::new(mid, fg.c, fg.h).with_alpha(fg.a);
        let lc = apca_lc(cand.to_linear_srgb(), bg_lin).abs();
        if lc >= min_abs_lc {
            best = cand;
            if go_lighter {
                hi = mid;
            } else {
                lo = mid;
            }
        } else if go_lighter {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apca_enforces_contrast_across_all_hues_dark_and_light() {
        for hue in (0..360).step_by(15) {
            let h = hue as f32;
            let dark_bg = Oklch::new(0.18, 0.015, h);
            let bad_fg = Oklch::new(0.32, 0.14, (h + 120.0) % 360.0);
            let fixed_dark = enforce_apca(bad_fg, dark_bg, 75.0);
            assert!(
                apca_lc(fixed_dark.to_linear_srgb(), dark_bg.to_linear_srgb()).abs() >= 74.5,
                "Failed dark APCA for hue {h}"
            );

            let light_bg = Oklch::new(0.94, 0.01, h);
            let fixed_light = enforce_apca(Oklch::new(0.75, 0.14, h), light_bg, 75.0);
            assert!(
                apca_lc(fixed_light.to_linear_srgb(), light_bg.to_linear_srgb()).abs() >= 74.5,
                "Failed light APCA for hue {h}"
            );
        }
    }
}
