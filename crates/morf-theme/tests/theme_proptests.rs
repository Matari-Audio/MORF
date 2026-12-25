#![forbid(unsafe_code)]
//! Property-based APCA contrast invariants for `morf-theme`.

use morf_theme::{ControlVisualState, Look, Polarity, SurfaceRole, Theme, ThemeSeed, apca_lc};
use proptest::prelude::*;

#[test]
fn all_preset_looks_canvas_remain_apca_compliant() {
    for look in [
        Look::StudioDark,
        Look::AnalogWarm,
        Look::IceLab,
        Look::HighContrast,
        Look::PaperLight,
    ] {
        let th = Theme::from_look(look);
        for depth in 0u8..=4u8 {
            let res = th.resolve(
                depth,
                SurfaceRole::Canvas,
                ControlVisualState::default(),
                None,
                0.0,
            );
            let lc = apca_lc(res.ink, res.fill).abs();
            assert!(
                lc >= 75.0,
                "APCA Lc {lc} < 75 for look={look:?} depth={depth}"
            );
        }
    }
}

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
}
