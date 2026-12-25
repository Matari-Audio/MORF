//! Empirical bottom-edge and viewport-edge placement tests for `morf_kit_overlay::select`.

use morf::Ui;
use morf::prelude::{Len, block, col, row, spacer};
use morf_kit::testing::{Bench, centre, pixel};
use morf_kit::{Family, Tokens, Tone};
use morf_kit_overlay::select;

/// Verifies `select` flips its popup above a bottom-edge trigger (staying fully inside the
/// viewport and clickable) on the very first open frame across all studio theme families.
#[test]
fn select_flips_above_near_bottom_edge_without_clipping() {
    let viewport = (480.0_f32, 320.0_f32);
    let options = [
        "Time Domain",
        "Spectrum",
        "Phase Scope",
        "Lissajous",
        "Spectrogram",
        "Transfer",
    ];
    for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
        let t = Tokens::for_family(family);
        let mut sel = 0usize;
        let mut changes = 0usize;
        let mut b = Bench::new(viewport);
        let mut build = |ui: &mut Ui| {
            let r = select(ui, &t, "mode", &mut sel, &options);
            changes += usize::from(r.changed);
            col([spacer(), row([r.el.w(160.0)])])
                .full()
                .pad(t.space.m)
                .fill(t.tone(Tone::Canvas))
        };

        b.frame(Default::default(), &mut build);
        let trig = b.rect("mode");
        assert!(
            trig.y + trig.h >= viewport.1 - t.space.m - 1.0,
            "{family:?}: trigger should sit near bottom edge: {trig:?}"
        );

        // Open by clicking trigger; popup must flip above on the first open frame.
        b.click(centre(trig), &mut build);
        let popup = b.rect("mode:menu");
        assert!(
            popup.h > t.size.control * options.len() as f32 * 0.8,
            "{family:?}: popup should have full height for all options: {popup:?}"
        );
        assert!(
            popup.y >= -0.5 && popup.y + popup.h <= viewport.1 + 0.5,
            "{family:?}: bottom-edge select popup clipped vertically against viewport {viewport:?}: trig={trig:?} popup={popup:?}"
        );
        assert!(
            popup.y + popup.h <= trig.y + 0.5,
            "{family:?}: bottom-edge select popup must flip above trigger: trig={trig:?} popup={popup:?}"
        );

        // Every option row must lie inside the viewport and inside the flipped popup.
        for i in 0..options.len() {
            let opt = b.rect(&format!("mode:{i}"));
            assert!(
                opt.y >= -0.5 && opt.y + opt.h <= viewport.1 + 0.5 && opt.h > 0.0,
                "{family:?}: option {i} clipped outside viewport: {opt:?}"
            );
            assert!(
                opt.y >= popup.y - 0.5 && opt.y + opt.h <= popup.y + popup.h + 0.5,
                "{family:?}: option {i} outside popup rect: opt={opt:?} popup={popup:?}"
            );
        }

        // Clicking the last option (the one closest to the trigger when flipped above) commits.
        let last_opt = b.rect(&format!("mode:{}", options.len() - 1));
        b.click(centre(last_opt), &mut build);
        b.frame(Default::default(), &mut build);
        assert!(
            b.ui.rect("mode:menu").is_none(),
            "{family:?}: picking an option from flipped popup closes menu"
        );
        drop(build);
        assert_eq!(
            (sel, changes),
            (options.len() - 1, 1),
            "{family:?}: picking last option from flipped popup must commit"
        );
    }
}

/// Verifies `select` at the bottom-right corner flips above AND stays horizontally inside the
/// viewport, and also verifies pixel visibility when hosted inside a `.clip()` / `.scroll_y()`
/// container near the bottom edge.
#[test]
fn select_bottom_right_and_inside_clipped_scroll_container_stays_visible() {
    let viewport = (420.0_f32, 280.0_f32);
    let options = [
        "Linear Phase High Resolution",
        "Minimum Phase Zero Latency",
        "Natural Phase Balanced",
        "Analog Matched",
        "Dynamic Oversampled",
    ];
    let t = Tokens::studio();

    // 1. Bottom-right corner with wide option labels wider than trigger.
    {
        let mut sel = 0usize;
        let mut b = Bench::new(viewport);
        let mut build = |ui: &mut Ui| {
            let r = select(ui, &t, "br", &mut sel, &options);
            col([spacer(), row([spacer(), r.el.w(110.0)])])
                .full()
                .pad(t.space.s)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let trig = b.rect("br");
        b.click(centre(trig), &mut build);
        let popup = b.rect("br:menu");
        assert!(
            popup.x >= -0.5 && popup.x + popup.w <= viewport.0 + 0.5,
            "bottom-right select popup clipped horizontally: trig={trig:?} popup={popup:?}"
        );
        assert!(
            popup.y >= -0.5 && popup.y + popup.h <= viewport.1 + 0.5,
            "bottom-right select popup clipped vertically: trig={trig:?} popup={popup:?}"
        );
        assert!(
            popup.y + popup.h <= trig.y + 0.5,
            "bottom-right select popup must flip above trigger: trig={trig:?} popup={popup:?}"
        );
    }

    // 2. Trigger inside a clipped vertical scroll pane positioned near the bottom of the viewport:
    //    the pinned popup overlay must escape the parent `.clip()` / `.scroll_y()` bounds, flip
    //    above the trigger, and actually paint visible (non-canvas) pixels at its flipped rect.
    {
        let mut sel = 0usize;
        let mut b = Bench::new(viewport);
        let canvas_bg = t.tone(Tone::Canvas).to_srgb_rgba8();
        let mut build = |ui: &mut Ui| {
            let r = select(ui, &t, "sc", &mut sel, &options);
            let scroll_pane = col([block(Len::Fill, 180.0).fixed(), row([r.el.w(160.0)])])
                .w(Len::Fill)
                .h(240.0)
                .scroll_y()
                .clip();
            col([spacer(), scroll_pane])
                .full()
                .pad(t.space.s)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let trig = b.rect("sc");
        b.click(centre(trig), &mut build);
        let popup = b.rect("sc:menu");
        assert!(
            popup.y >= -0.5 && popup.y + popup.h <= viewport.1 + 0.5,
            "select inside clipped scroll pane must stay inside viewport: trig={trig:?} popup={popup:?}"
        );
        assert!(
            popup.y + popup.h <= trig.y + 0.5,
            "select inside clipped scroll pane near bottom must flip above trigger: trig={trig:?} popup={popup:?}"
        );

        let rendered = b.render(1.0);
        let top_sample = pixel(&rendered, popup.x + popup.w * 0.5, popup.y + 8.0);
        assert_ne!(
            top_sample, canvas_bg,
            "flipped select popup inside clipped scroll container must render visible pixels (not clipped away): sample={top_sample:?} bg={canvas_bg:?}"
        );

        let opt0 = b.rect("sc:0");
        b.click(centre(opt0), &mut build);
        b.frame(Default::default(), &mut build);
        assert!(b.ui.rect("sc:menu").is_none());
    }
}
