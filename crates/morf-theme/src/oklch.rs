//! Exact OKLCH / OKLab / linear sRGB perceptual color space math (Björn Ottosson).

#[inline]
const fn sanitize_chroma(c: f32) -> f32 {
    if c > 0.0 && c < f32::INFINITY { c } else { 0.0 }
}

#[inline]
const fn sanitize_alpha(a: f32) -> f32 {
    if a.is_nan() || a < 0.0 {
        0.0
    } else if a >= 1.0 {
        1.0
    } else {
        a
    }
}

#[inline]
const fn sanitize_hdr(gain: f32) -> f32 {
    if gain > 0.0 && gain < f32::INFINITY {
        gain
    } else {
        0.0
    }
}

/// Premultiplied or straight linear-light RGBA in `[0.0, 1.0]` for GPU linear blending.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinearRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl LinearRgba {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    #[inline]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[inline]
    pub fn premultiplied(self) -> Self {
        Self {
            r: self.r * self.a,
            g: self.g * self.a,
            b: self.b * self.a,
            a: self.a,
        }
    }

    /// Scales linear RGB channels by an HDR emissive `gain` multiplier (`>= 0`), leaving alpha unchanged.
    #[inline]
    #[must_use]
    pub const fn with_hdr(self, gain: f32) -> Self {
        let g = sanitize_hdr(gain);
        Self {
            r: self.r * g,
            g: self.g * g,
            b: self.b * g,
            a: self.a,
        }
    }

    #[inline]
    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// Perceptually uniform OKLCH color (`l` in 0..=1, `c` >= 0, `h` in degrees, `a` in 0..=1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklch {
    pub l: f32,
    pub c: f32,
    pub h: f32,
    pub a: f32,
}

impl Oklch {
    #[inline]
    pub const fn new(l: f32, c: f32, h: f32) -> Self {
        Self {
            l,
            c: sanitize_chroma(c),
            h,
            a: 1.0,
        }
    }

    #[inline]
    pub const fn with_alpha(mut self, a: f32) -> Self {
        self.a = sanitize_alpha(a);
        self
    }

    #[inline]
    pub fn shift_l(self, delta: f32) -> Self {
        let l = if self.l.is_finite() { self.l } else { 0.0 };
        let d = if delta.is_finite() { delta } else { 0.0 };
        Self {
            l: (l + d).clamp(0.0, 1.0),
            ..self
        }
    }

    #[inline]
    pub fn scale_c(self, factor: f32) -> Self {
        Self {
            c: sanitize_chroma(self.c * factor),
            ..self
        }
    }

    /// Convert OKLCH to linear sRGB with gamut-preserving chroma binary search.
    #[inline]
    pub fn to_linear_srgb(self) -> LinearRgba {
        let l = if self.l.is_finite() {
            self.l.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let c = sanitize_chroma(self.c);
        let h = if self.h.is_finite() { self.h } else { 0.0 };
        let a = sanitize_alpha(self.a);

        let (sin_h, cos_h) = h.to_radians().sin_cos();
        let dl = 0.396_337_78 * cos_h + 0.215_803_76 * sin_h;
        let dm = -0.105_561_35 * cos_h - 0.063_854_17 * sin_h;
        let ds = -0.089_484_18 * cos_h - 1.291_485_5 * sin_h;

        let raw = oklab_ray_to_linear_srgb(l, c, dl, dm, ds);
        if in_gamut(raw) {
            return LinearRgba::new(raw[0], raw[1], raw[2], a);
        }
        let (mut lo, mut hi) = (0.0f32, c.min(0.5));
        for _ in 0..14 {
            let mid = 0.5 * (lo + hi);
            if in_gamut(oklab_ray_to_linear_srgb(l, mid, dl, dm, ds)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let rgb = oklab_ray_to_linear_srgb(l, lo, dl, dm, ds);
        LinearRgba::new(
            rgb[0].clamp(0.0, 1.0),
            rgb[1].clamp(0.0, 1.0),
            rgb[2].clamp(0.0, 1.0),
            a,
        )
    }
}

/// Strictly OKLCH-backed perceptual color type (`l`, `c`, `h`, `a`) with an optional Visage-style
/// linear HDR emissive gain (`1.0` for SDR, `> 1.0` for emissive glow/bloom).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color(pub Oklch, f32);

impl Color {
    pub const TRANSPARENT: Self = Self::oklcha(0.0, 0.0, 0.0, 0.0);

    #[inline]
    pub const fn oklch(l: f32, c: f32, h: f32) -> Self {
        Self(Oklch::new(l, c, h), 1.0)
    }

    #[inline]
    pub const fn oklcha(l: f32, c: f32, h: f32, a: f32) -> Self {
        Self(
            Oklch {
                l,
                c: sanitize_chroma(c),
                h,
                a: sanitize_alpha(a),
            },
            1.0,
        )
    }

    #[inline]
    pub const fn with_alpha(self, a: f32) -> Self {
        Self(self.0.with_alpha(a), self.1)
    }

    /// Visage-style HDR emissive multiplier (`1.0` = standard SDR, `> 1.0` = emissive linear radiance
    /// that triggers RGBA16F bloom and C1 highlight roll-off on both GPU and CPU renderers).
    #[inline]
    #[must_use]
    pub const fn emissive(self, gain: f32) -> Self {
        Self(self.0, sanitize_hdr(gain))
    }

    /// Current linear HDR emissive gain multiplier (`1.0` for standard SDR colors).
    #[inline]
    #[must_use]
    pub const fn hdr_gain(self) -> f32 {
        self.1
    }

    /// Perceptually uniform interpolation in OKLab `(L, a, b, alpha)` space,
    /// interpolating HDR emissive gain linearly and returning the resulting OKLCH color.
    #[inline]
    pub fn mix(self, other: Self, t: f32) -> Self {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let l0 = if self.0.l.is_finite() { self.0.l } else { 0.0 };
        let l1 = if other.0.l.is_finite() {
            other.0.l
        } else {
            0.0
        };
        let c0_mag = sanitize_chroma(self.0.c);
        let c1_mag = sanitize_chroma(other.0.c);
        let h0 = if self.0.h.is_finite() { self.0.h } else { 0.0 };
        let h1 = if other.0.h.is_finite() {
            other.0.h
        } else {
            0.0
        };
        let alpha0 = sanitize_alpha(self.0.a);
        let alpha1 = sanitize_alpha(other.0.a);

        let (s0, c0) = h0.to_radians().sin_cos();
        let (s1, c1) = h1.to_radians().sin_cos();
        let a0 = c0_mag * c0;
        let b0 = c0_mag * s0;
        let a1 = c1_mag * c1;
        let b1 = c1_mag * s1;

        let l = l0 + (l1 - l0) * t;
        let lab_a = a0 + (a1 - a0) * t;
        let lab_b = b0 + (b1 - b0) * t;
        let alpha = alpha0 + (alpha1 - alpha0) * t;
        let hdr = self.1 + (other.1 - self.1) * t;
        oklab_to_color(l, lab_a, lab_b, alpha).emissive(hdr)
    }

    /// Exact Björn Ottosson linear-sRGB -> LMS -> cube-root -> OKLab -> OKLCH conversion.
    /// Preserves emissive linear HDR values (`max(r, g, b) > 1.0`) as `hdr_gain`.
    #[inline]
    pub fn from_linear_rgba(rgba: LinearRgba) -> Self {
        let r = if rgba.r.is_finite() {
            rgba.r.max(0.0)
        } else {
            0.0
        };
        let g = if rgba.g.is_finite() {
            rgba.g.max(0.0)
        } else {
            0.0
        };
        let b = if rgba.b.is_finite() {
            rgba.b.max(0.0)
        } else {
            0.0
        };
        let peak = r.max(g).max(b);
        let (nr, ng, nb, hdr) = if peak > 1.0 {
            (r / peak, g / peak, b / peak, peak)
        } else {
            (r, g, b, 1.0)
        };
        let l = 0.412_221_46 * nr + 0.536_332_55 * ng + 0.051_445_995 * nb;
        let m = 0.211_903_5 * nr + 0.680_699_5 * ng + 0.107_396_96 * nb;
        let s = 0.088_302_46 * nr + 0.281_718_85 * ng + 0.629_978_7 * nb;

        let l_ = l.cbrt();
        let m_ = m.cbrt();
        let s_ = s.cbrt();

        let lab_l = 0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_;
        let lab_a = 1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_;
        let lab_b = 0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_;
        oklab_to_color(lab_l, lab_a, lab_b, rgba.a).emissive(hdr)
    }

    #[inline]
    pub fn from_rgb8(r: u8, g: u8, b: u8) -> Self {
        Self::from_rgba8(r, g, b, 255)
    }

    #[inline]
    pub fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::from_linear_rgba(LinearRgba::new(
            srgb_u8_to_linear(r),
            srgb_u8_to_linear(g),
            srgb_u8_to_linear(b),
            f32::from(a) * (1.0 / 255.0),
        ))
    }

    /// Construct an opaque color from a `0xRRGGBB` sRGB hex literal.
    #[inline]
    pub fn from_hex(hex: u32) -> Self {
        let r = ((hex >> 16) & 0xFF) as u8;
        let g = ((hex >> 8) & 0xFF) as u8;
        let b = (hex & 0xFF) as u8;
        Self::from_rgb8(r, g, b)
    }

    #[inline]
    pub fn to_linear_rgba(self) -> LinearRgba {
        let base = self.0.to_linear_srgb();
        if self.1 == 1.0 {
            base
        } else {
            base.with_hdr(self.1)
        }
    }

    #[inline]
    pub fn to_srgb_rgba8(self) -> [u8; 4] {
        let lin = self.to_linear_rgba();
        [
            linear_to_srgb_u8(lin.r),
            linear_to_srgb_u8(lin.g),
            linear_to_srgb_u8(lin.b),
            (lin.a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        ]
    }
}

#[inline]
fn oklab_to_color(l: f32, lab_a: f32, lab_b: f32, alpha: f32) -> Color {
    let l = if l.is_finite() { l } else { 0.0 };
    let lab_a = if lab_a.is_finite() { lab_a } else { 0.0 };
    let lab_b = if lab_b.is_finite() { lab_b } else { 0.0 };
    let c = lab_a.hypot(lab_b);
    let h = if c > 1e-7 {
        let deg = lab_b.atan2(lab_a).to_degrees();
        let h = if deg < 0.0 { deg + 360.0 } else { deg };
        if h >= 360.0 || h < 0.0 || !h.is_finite() {
            0.0
        } else {
            h
        }
    } else {
        0.0
    };
    Color::oklcha(l, c, h, alpha)
}

#[inline]
fn in_gamut(rgb: [f32; 3]) -> bool {
    rgb[0] >= 0.0
        && rgb[0] <= 1.0
        && rgb[1] >= 0.0
        && rgb[1] <= 1.0
        && rgb[2] >= 0.0
        && rgb[2] <= 1.0
}

#[inline]
fn oklab_ray_to_linear_srgb(l: f32, c: f32, dl: f32, dm: f32, ds: f32) -> [f32; 3] {
    let (l_, m_, s_) = (l + c * dl, l + c * dm, l + c * ds);
    let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    [
        4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3,
        -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3,
    ]
}

#[inline]
pub fn srgb_to_linear_f32(x: f32) -> f32 {
    let c = x.clamp(0.0, 1.0);
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
pub fn srgb_u8_to_linear(v: u8) -> f32 {
    srgb_to_linear_f32(f32::from(v) * (1.0 / 255.0))
}

#[inline]
pub fn linear_to_srgb_f32(x: f32) -> f32 {
    let c = x.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
pub fn linear_to_srgb_u8(x: f32) -> u8 {
    (linear_to_srgb_f32(x) * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_through_oklch_within_one_lsb() {
        let samples = [
            (0x3B82F6u32, [0x3Bu8, 0x82, 0xF6, 0xFF]),
            (0x000000u32, [0x00, 0x00, 0x00, 0xFF]),
            (0xFFFFFFu32, [0xFF, 0xFF, 0xFF, 0xFF]),
            (0xEF4444u32, [0xEF, 0x44, 0x44, 0xFF]),
            (0x10B981u32, [0x10, 0xB9, 0x81, 0xFF]),
        ];
        for (hex, expected) in samples {
            let color = Color::from_hex(hex);
            let out = color.to_srgb_rgba8();
            for ch in 0..4 {
                let diff = out[ch].abs_diff(expected[ch]);
                assert!(
                    diff <= 1,
                    "hex 0x{hex:06X} channel {ch} differed by {diff}: expected {}, got {}",
                    expected[ch],
                    out[ch]
                );
            }
        }
        assert_eq!(Color::TRANSPARENT.to_srgb_rgba8(), [0, 0, 0, 0]);
        let semi = Color::from_rgba8(0x3B, 0x82, 0xF6, 0x80).to_srgb_rgba8();
        assert!(semi[3].abs_diff(0x80) <= 1);
    }

    #[test]
    fn oklab_mix_midpoint_and_with_alpha_preserve_lch() {
        let a = Color::oklch(0.7, 0.16, 250.0);
        let b = Color::oklch(0.7, 0.16, 30.0);
        let mid = a.mix(b, 0.5);

        // Equal lightness inputs must preserve lightness at midpoint.
        assert!(
            (mid.0.l - 0.7).abs() < 1e-5,
            "expected L=0.7, got {}",
            mid.0.l
        );
        // OKLab chord between 250° and 30° (140° apart): expected C = 0.16 * cos(70°), H = 320°.
        let expected_c = 0.16 * 70.0_f32.to_radians().cos();
        assert!(
            (mid.0.c - expected_c).abs() < 1e-4,
            "expected C={expected_c}, got {}",
            mid.0.c
        );
        assert!(
            (mid.0.h - 320.0).abs() < 1e-3,
            "expected H=320°, got {}",
            mid.0.h
        );
        assert!((mid.0.a - 1.0).abs() < 1e-6);

        // Endpoint clamping.
        let at_zero = a.mix(b, -0.5);
        assert!((at_zero.0.l - a.0.l).abs() < 1e-5 && (at_zero.0.h - a.0.h).abs() < 1e-3);
        let at_one = a.mix(b, 1.5);
        assert!((at_one.0.l - b.0.l).abs() < 1e-5 && (at_one.0.h - b.0.h).abs() < 1e-3);

        // with_alpha preserves L, C, H verbatim.
        let translucent = mid.with_alpha(0.4);
        assert_eq!(translucent.0.l, mid.0.l);
        assert_eq!(translucent.0.c, mid.0.c);
        assert_eq!(translucent.0.h, mid.0.h);
        assert_eq!(translucent.0.a, 0.4);
    }

    #[test]
    fn regression_negative_chroma_huge_chroma_nan_mix_and_alpha_clamping() {
        // Negative chroma must clamp to 0 (neutral gray, never flipped 180° hue).
        let neg = Color::oklch(0.7, -0.2, 120.0);
        assert_eq!(neg.0.c, 0.0);
        let neg_rgb = neg.to_linear_rgba();
        assert!((neg_rgb.r - neg_rgb.g).abs() < 1e-5 && (neg_rgb.g - neg_rgb.b).abs() < 1e-5);
        // Also guard direct struct mutation into to_linear_srgb.
        let raw_neg = Oklch {
            l: 0.7,
            c: -0.2,
            h: 120.0,
            a: 2.5,
        }
        .to_linear_srgb();
        assert!((raw_neg.r - raw_neg.g).abs() < 1e-5 && (raw_neg.g - raw_neg.b).abs() < 1e-5);
        assert_eq!(raw_neg.a, 1.0);

        // Huge chroma must converge cleanly inside sRGB gamut.
        let huge = Color::oklch(0.7, 1000.0, 120.0).to_linear_rgba();
        assert!(huge.r.is_finite() && (0.0..=1.0).contains(&huge.r));
        assert!(huge.g.is_finite() && (0.0..=1.0).contains(&huge.g));
        assert!(huge.b.is_finite() && (0.0..=1.0).contains(&huge.b));
        assert!(
            huge.g > huge.r && huge.g > huge.b,
            "hue 120° should stay saturated green, got {huge:?}"
        );

        // NaN mix & shift_l must produce finite RGB.
        let a = Color::oklch(0.7, 0.16, 250.0);
        let b = Color::oklch(0.5, 0.12, 30.0);
        let mixed = a.mix(b, f32::NAN).to_linear_rgba();
        assert!(
            mixed.r.is_finite()
                && mixed.g.is_finite()
                && mixed.b.is_finite()
                && mixed.a.is_finite()
        );

        let shifted = Oklch::new(0.5, 0.1, 180.0).shift_l(f32::NAN);
        assert!(shifted.l.is_finite());

        // Alpha clamping.
        assert_eq!(a.with_alpha(2.5).0.a, 1.0);
        assert_eq!(a.with_alpha(-0.5).0.a, 0.0);
        assert_eq!(a.with_alpha(f32::NAN).0.a, 0.0);
        assert_eq!(Color::oklcha(0.5, 0.1, 100.0, 2.5).0.a, 1.0);

        // Tiny negative angle wraps cleanly to 0.0 instead of 360.0.
        let wrapped = oklab_to_color(0.5, 0.1, -1e-10, 1.0);
        assert_eq!(wrapped.0.h, 0.0);
    }
}
