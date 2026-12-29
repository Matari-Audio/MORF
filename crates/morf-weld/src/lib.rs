#![forbid(unsafe_code)]

//! `morf-weld`: Polynomial smooth-min SDF helper (`smin_poly`) and `weld_n.wgsl` shader source.

pub const WELD_N_WGSL: &str = include_str!("../shaders/weld_n.wgsl");

/// Polynomial smooth-min matching `shaders/weld_n.wgsl` bit-for-bit within 1e-4.
#[inline]
pub fn smin_poly(a: f32, b: f32, k: f32) -> (f32, f32) {
    if k <= 1e-4 {
        return (a.min(b), if a <= b { 0.0 } else { 1.0 });
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    let d = a.min(b) - h * h * k * 0.25;
    let blend = if a <= b { h * 0.5 } else { 1.0 - h * 0.5 };
    (d, blend)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smin_poly_blends_smoothly_and_matches_shader_entry() {
        let (d_mid, blend_mid) = smin_poly(2.0, 2.0, 10.0);
        assert!((d_mid - (-0.5)).abs() < 1e-6);
        assert!((blend_mid - 0.5).abs() < 1e-6);

        let (d_hard, blend_hard) = smin_poly(1.0, 3.0, 0.0);
        assert_eq!((d_hard, blend_hard), (1.0, 0.0));
        assert!(WELD_N_WGSL.contains("fn smin_poly"));
    }
}
