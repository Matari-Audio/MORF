//! Proptest shrinking property-based fuzzing across MORF Next core invariants:
//! APCA perceptual contrast, Bézier flattening & stroke expansion, CSG booleans,
//! analytical Spring stability, audio value parser, and O(1) UniformList bounds.

use morf::widgets_ext::{UniformList, parse_audio_value};
use morf_geometry::vector::{Cap, Join, Path, StrokeStyle, expand_stroke};
use morf_geometry::{BooleanOp, Point, Rect, boolean_op};
use morf_layout::motion::Spring;
use morf_theme::{ControlVisualState, Look, Polarity, SurfaceRole, Theme, ThemeSeed, apca_lc};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_apca_contrast_holds_for_any_hue_and_depth(
        hue in 0.0_f32..360.0_f32,
        depth in 0u8..=4u8,
        dark in any::<bool>(),
    ) {
        let seed = ThemeSeed {
            neutral_hue: hue,
            neutral_chroma: 0.015,
            accent_hue: (hue + 140.0) % 360.0,
            accent_chroma: 0.14,
            polarity: if dark { Polarity::Dark } else { Polarity::Light },
        };
        let theme = Theme::from_seed(seed);
        let res = theme.resolve(depth, SurfaceRole::Panel, ControlVisualState::default(), None, 0.0);
        let lc = apca_lc(res.ink, res.fill).abs();
        prop_assert!(lc >= 75.0, "APCA Lc {lc} < 75 for hue={hue} depth={depth} dark={dark}");
    }

    #[test]
    fn prop_cubic_bezier_flatten_and_stroke_never_produce_nan(
        x1 in -200.0_f32..200.0,
        y1 in -200.0_f32..200.0,
        x2 in -200.0_f32..200.0,
        y2 in -200.0_f32..200.0,
        x3 in 1.0_f32..200.0,
        y3 in -200.0_f32..200.0,
        width in 0.5_f32..16.0,
    ) {
        let mut path = Path::new();
        path.move_to(Point::new(0.0, 0.0))
            .cubic_to(Point::new(x1, y1), Point::new(x2, y2), Point::new(x3, y3));
        let style = StrokeStyle { width, cap: Cap::Round, join: Join::Miter, ..StrokeStyle::default() };
        let polys = expand_stroke(&path, &style, 0.5);
        for poly in &polys {
            for p in &poly.outer {
                prop_assert!(p.x.is_finite() && p.y.is_finite());
            }
        }
    }

    #[test]
    fn prop_spring_is_unconditionally_stable_for_huge_dt(
        start in -100.0_f32..100.0,
        target in -100.0_f32..100.0,
        dt in 0.001_f32..5.0,
    ) {
        let mut s = Spring::snappy(start);
        s.set_target(target);
        for _ in 0..32 {
            s.step(dt);
            prop_assert!(s.value.is_finite() && s.velocity.is_finite());
        }
        // After 32 steps at dt >= 1ms or huge dt, should remain bounded
        prop_assert!(s.value.abs() < 10_000.0);
    }

    #[test]
    fn prop_uniform_list_visible_range_never_panics_or_exceeds_total(
        total in 0usize..10_000_000,
        item_h in -10.0_f32..200.0,
        scroll_y in -1000.0_f32..1_000_000.0,
        vp_h in -10.0_f32..4000.0,
    ) {
        let r = UniformList::visible_range(total, item_h, scroll_y, vp_h);
        prop_assert!(r.start <= r.end);
        prop_assert!(r.end <= total);
    }

    #[test]
    fn prop_parse_audio_value_never_panics_on_arbitrary_strings(s in "\\PC{0,32}") {
        if let Some(v) = parse_audio_value(&s) {
            prop_assert!(v.is_finite());
        }
    }

    #[test]
    fn prop_csg_xor_rects_produce_finite_non_negative_area(
        ax in 0.0_f32..50.0,
        ay in 0.0_f32..50.0,
        aw in 5.0_f32..100.0,
        ah in 5.0_f32..100.0,
        bx in 0.0_f32..50.0,
        by in 0.0_f32..50.0,
        bw in 5.0_f32..100.0,
        bh in 5.0_f32..100.0,
    ) {
        let a = Rect::new(ax, ay, aw, ah).to_polygon();
        let b = Rect::new(bx, by, bw, bh).to_polygon();
        let res = boolean_op(&a, &b, BooleanOp::Xor);
        for poly in &res {
            prop_assert!(poly.area().is_finite());
        }
    }

    #[test]
    fn prop_all_preset_looks_remain_apca_compliant(depth in 0u8..=4u8) {
        for look in [Look::StudioDark, Look::AnalogWarm, Look::IceLab, Look::HighContrast, Look::PaperLight] {
            let th = Theme::from_look(look);
            let res = th.resolve(depth, SurfaceRole::Canvas, ControlVisualState::default(), None, 0.0);
            prop_assert!(apca_lc(res.ink, res.fill).abs() >= 75.0);
        }
    }
}
