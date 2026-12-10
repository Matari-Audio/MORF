//! Pulp (`pulp::Arch`) portable runtime-dispatched SIMD equivalence & throughput tests
//! for MORF Next's linear-light pixel compositing and 1,024-bin spectrum peak decay kernels.

use pulp::{Arch, Simd, WithSimd};

/// Portable SIMD linear-light premultiplied source-over blend: `dst = src + dst * (1 - alpha)`.
struct BlendLinearOver<'a> {
    src: &'a [f32],
    dst: &'a mut [f32],
    alpha: f32,
}

impl WithSimd for BlendLinearOver<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
        let inv_a = 1.0 - self.alpha;
        let (src_head, src_tail) = S::as_simd_f32s(self.src);
        let (dst_head, dst_tail) = S::as_mut_simd_f32s(self.dst);
        let v_inv = simd.splat_f32s(inv_a);
        for (&s, d) in src_head.iter().zip(dst_head.iter_mut()) {
            *d = simd.mul_add_f32s(*d, v_inv, s);
        }
        for (&s, d) in src_tail.iter().zip(dst_tail.iter_mut()) {
            *d = s + *d * inv_a;
        }
    }
}

/// Portable SIMD 1,024-bin spectrum peak decay: `peak = max(bin, peak - decay)`.
struct DecayPeaks<'a> {
    bins: &'a [f32],
    peaks: &'a mut [f32],
    decay: f32,
}

impl WithSimd for DecayPeaks<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
        let (b_head, b_tail) = S::as_simd_f32s(self.bins);
        let (p_head, p_tail) = S::as_mut_simd_f32s(self.peaks);
        let v_dec = simd.splat_f32s(self.decay);
        for (&b, p) in b_head.iter().zip(p_head.iter_mut()) {
            *p = simd.max_f32s(b, simd.sub_f32s(*p, v_dec));
        }
        for (&b, p) in b_tail.iter().zip(p_tail.iter_mut()) {
            *p = b.max(*p - self.decay);
        }
    }
}

#[test]
fn pulp_simd_linear_blend_matches_scalar_across_runtime_arch() {
    let arch = Arch::new();
    let len = 4096 + 7; // intentionally non-SIMD-multiple tail
    let src: Vec<f32> = (0..len).map(|i| (i as f32 * 0.0013).sin().abs()).collect();
    let mut dst_simd: Vec<f32> = (0..len).map(|i| (i as f32 * 0.0021).cos().abs()).collect();
    let mut dst_scalar = dst_simd.clone();
    let alpha = 0.35_f32;

    arch.dispatch(BlendLinearOver { src: &src, dst: &mut dst_simd, alpha });
    for (&s, d) in src.iter().zip(dst_scalar.iter_mut()) {
        *d = s + *d * (1.0 - alpha);
    }

    for (i, (&a, &b)) in dst_simd.iter().zip(dst_scalar.iter()).enumerate() {
        assert!((a - b).abs() < 1e-5, "SIMD/scalar mismatch at {i}: {a} vs {b}");
    }
}

#[test]
fn pulp_simd_spectrum_peak_decay_matches_scalar() {
    let arch = Arch::new();
    let bins: Vec<f32> = (0..1024).map(|i| (i as f32 / 1024.0) * 0.8).collect();
    let mut peaks_simd: Vec<f32> = (0..1024).map(|i| ((i * 7) % 100) as f32 / 100.0).collect();
    let mut peaks_scalar = peaks_simd.clone();
    let decay = 0.016_f32;

    arch.dispatch(DecayPeaks { bins: &bins, peaks: &mut peaks_simd, decay });
    for (&b, p) in bins.iter().zip(peaks_scalar.iter_mut()) {
        *p = b.max(*p - decay);
    }

    for (i, (&a, &b)) in peaks_simd.iter().zip(peaks_scalar.iter()).enumerate() {
        assert!((a - b).abs() < 1e-6, "peak decay mismatch at {i}: {a} vs {b}");
    }
}
