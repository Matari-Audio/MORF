//! K2 `heatmap`: a value grid fed one line at a time, drawn through a ramp of design tokens.
//! Oracles: the documented ring contract of `morf::Image` (display cell `(i, j)` is stored cell
//! `((i + ox) % w, (j + oy) % h)`), a sequential model of the pushed lines, and the tokens.

use morf::Input;
use morf::dsl::{IntoEl, Len};
use morf::geometry::vector::Gradient;
use morf::prelude::{Look, col, stack};
use morf_kit::testing::Bench;
use morf_kit::{Tokens, Tone};
use morf_kit_data::{Heat, Scroll, heat_ramp, heat_ramp_magma, heat_ramp_viridis, heatmap};

/// The grid as displayed, row-major, each cell as its 16-bit value.
fn displayed(heat: &Heat) -> Vec<u16> {
    let t = heat.image().texels();
    let ([w, h], [ox, oy]) = (t.size(), t.origin());
    let d = t.data();
    (0..h)
        .flat_map(|j| (0..w).map(move |i| (i, j)))
        .map(|(i, j)| {
            let at = (((j + oy) % h * w + (i + ox) % w) * 2) as usize;
            u16::from_le_bytes([d[at], d[at + 1]])
        })
        .collect()
}

fn line(len: usize, k: usize) -> Vec<f32> {
    (0..len)
        .map(|n| ((n * 7 + k * 13) % 23) as f32 / 22.0)
        .collect()
}

/// Axiom: whichever axis time runs along, the newest line shows at the trailing edge, older
/// lines move one cell toward the leading edge, and each value keeps its place along the line.
#[test]
fn pushed_lines_scroll_in_at_the_trailing_edge_on_either_axis() {
    let (w, h) = (6usize, 4usize);
    for scroll in [Scroll::Columns, Scroll::Rows] {
        let heat = Heat::new(w as u32, h as u32, scroll);
        assert_eq!(
            heat.line_len(),
            if scroll == Scroll::Columns { h } else { w }
        );
        // Sequential model: the displayed grid as f32 cells, shifted by hand.
        let mut model = vec![0.0f32; w * h];
        for k in 0..9 {
            let l = line(heat.line_len(), k);
            heat.push(&l);
            match scroll {
                Scroll::Columns => (0..h).for_each(|y| {
                    model[y * w..(y + 1) * w].rotate_left(1);
                    model[y * w + w - 1] = l[y];
                }),
                Scroll::Rows => {
                    model.rotate_left(w);
                    model[(h - 1) * w..].copy_from_slice(&l);
                }
            }
            let got = displayed(&heat);
            for (n, (&g, &m)) in got.iter().zip(&model).enumerate() {
                assert!(
                    (f32::from(g) / 65535.0 - m).abs() <= 0.5 / 65535.0,
                    "{scroll:?} push {k}: cell {n} shows {g}, model {m}"
                );
            }
        }
    }
}

/// A pushed line changes only its own cells (the GPU uploads one line), and the grid keeps its
/// image: no new `Image` per frame.
#[test]
fn a_push_writes_one_line_of_the_same_image() {
    let heat = Heat::new(32, 12, Scroll::Columns);
    let before = heat.image().clone();
    let v0 = heat.image().texels().version();
    heat.push(&line(12, 1));
    let t = heat.image().texels();
    let rects: Vec<[u32; 4]> = t.changes_since(v0).expect("in the log").collect();
    assert_eq!(rects.len(), 1, "one write");
    assert_eq!(rects[0][2..], [1, 12], "one column of every row");
    drop(t);
    assert_eq!(&before, heat.image(), "the same shared image");
}

/// Out-of-range values clamp to the ramp's ends; the grid stores exact 16-bit steps.
#[test]
fn values_clamp_and_quantize_to_16_bits() {
    let heat = Heat::new(1, 5, Scroll::Columns);
    heat.push(&[-3.0, 0.0, 0.25, 1.0, 9.0]);
    assert_eq!(displayed(&heat), [0, 0, 16384, 65535, 65535]);
}

/// The ramp is the tones, evenly spread from 0 to 1, in each look's colours.
#[test]
fn the_ramp_is_tokens_spread_evenly() {
    let tones = [Tone::Well, Tone::Accent, Tone::Warning, Tone::Danger];
    let mut ramps = Vec::new();
    for look in [Look::StudioDark, Look::PaperLight] {
        let t = Tokens::from_look(look);
        let ramp = heat_ramp(&t, &tones);
        assert_eq!(ramp.len(), tones.len());
        for (k, (stop, &tone)) in ramp.iter().zip(&tones).enumerate() {
            assert!((stop.offset - k as f32 / (tones.len() - 1) as f32).abs() < 1e-6);
            assert_eq!(
                stop.rgba,
                t.tone(tone).to_linear_rgba().to_array(),
                "{look:?} stop {k}"
            );
            let at = Gradient::sample_stops(&ramp, stop.offset);
            // The ramp blends in Oklab, so the round trip back to linear RGB costs a few ulps.
            assert!(
                at.iter().zip(stop.rgba).all(|(a, b)| (a - b).abs() < 1e-5),
                "the ramp passes through its tones: {at:?} vs {:?}",
                stop.rgba
            );
        }
        ramps.push(ramp);
    }
    assert_ne!(ramps[0], ramps[1], "a new look recolours the heatmap");
}

/// The heatmap fills its parent at any size: a resize reflows it, it never scales a fixed box.
#[test]
fn the_heatmap_fills_its_parent_and_reflows() {
    let t = Tokens::default();
    let heat = Heat::new(64, 16, Scroll::Rows);
    for size in [(240.0, 120.0), (500.0, 90.0)] {
        let mut b = Bench::new(size);
        b.frame(Input::default(), &mut |_| {
            col([stack([heatmap(&t, &heat).el().id("heat")])
                .w(Len::Pct(100.0))
                .grow(1.0)
                .id("area")])
            .w(Len::Pct(100.0))
            .h(Len::Pct(100.0))
            .into_el()
        });
        let (area, map) = (b.rect("area"), b.rect("heat"));
        assert!(
            area.w > 0.0 && area.h > 0.0,
            "{size:?}: the parent has area"
        );
        assert!(
            (map.x - area.x).abs() < 0.5
                && (map.y - area.y).abs() < 0.5
                && (map.w - area.w).abs() < 0.5
                && (map.h - area.h).abs() < 0.5,
            "{size:?}: the heatmap fills its parent: {map:?} vs {area:?}"
        );
    }
}

/// Oracle: `Heatmap` defaults to `ImageFilter::Linear` so a 2-column step interpolates smoothly
/// across intermediate pixels (many distinct luminance levels) instead of a blocky 2-level step,
/// and built-in perceptual spectral ramps (`magma`, `viridis`) are ordered monotonically in `[0, 1]`.
#[test]
fn heatmap_defaults_to_bilinear_and_perceptual_ramps_are_valid() {
    use morf_kit::testing::pixel;
    for ramp in [heat_ramp_magma(), heat_ramp_viridis()] {
        assert!(ramp.len() >= 6);
        assert!((ramp.first().expect("first").offset - 0.0).abs() < 1e-6);
        assert!((ramp.last().expect("last").offset - 1.0).abs() < 1e-6);
        assert!(ramp.windows(2).all(|w| w[0].offset < w[1].offset));
    }

    let t = Tokens::obsidian();
    let heat = Heat::new(2, 1, Scroll::Columns);
    heat.fill(&[0.0, 1.0]);
    let mut b = Bench::new((120.0, 24.0));
    b.frame(Input::default(), &mut |_| {
        heatmap(&t, &heat)
            .ramp(heat_ramp_magma())
            .el()
            .id("smooth_heat")
    });
    let px = b.render(1.0);
    // Sample horizontally across the middle: bilinear produces intermediate luminance values!
    let lums: Vec<u16> = (20..100)
        .map(|x| {
            let [r, g, b, _] = pixel(&px, x as f32 + 0.5, 12.0);
            u16::from(r) + u16::from(g) + u16::from(b)
        })
        .collect();
    let unique: std::collections::BTreeSet<u16> = lums.iter().copied().collect();
    assert!(
        unique.len() >= 10,
        "expected smooth bilinear gradient (>10 unique luminances), got only {}: {unique:?}",
        unique.len()
    );
    assert!(
        lums.windows(2).all(|w| w[0] <= w[1] + 2),
        "bilinear ramp must be monotonically non-decreasing left-to-right"
    );
}

#[test]
fn push_into_reuses_scratch_buffer_without_reallocation_and_matches_push() {
    let (w, h) = (8u32, 6u32);
    for scroll in [Scroll::Columns, Scroll::Rows] {
        let a = Heat::new(w, h, scroll);
        let b = Heat::new(w, h, scroll);
        let mut scratch = Vec::with_capacity(a.line_len() * 2);
        let ptr_before = scratch.as_ptr();
        let cap_before = scratch.capacity();
        for k in 0..50 {
            let l = line(a.line_len(), k);
            a.push(&l);
            b.push_into(&l, &mut scratch);
            assert_eq!(
                scratch.as_ptr(),
                ptr_before,
                "push_into must not reallocate pre-sized scratch buffer on push {k}"
            );
            assert_eq!(scratch.capacity(), cap_before);
        }
        assert_eq!(
            displayed(&a),
            displayed(&b),
            "push and push_into must produce identical ring state for {scroll:?}"
        );
    }
}
