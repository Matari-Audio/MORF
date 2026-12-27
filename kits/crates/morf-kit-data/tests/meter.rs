//! Tests for the unified `Meter` / `LevelMeter` core: vertical vs horizontal, mono vs stereo,
//! `MeterPalette::{Studio, Accent, Neutral, Custom}`, visual vs functional handle, dB scale, and
//! clip indicator caps across themes and viewport sizes.

use std::time::Instant;

use morf::prelude::{Align, Len, row};
use morf_kit::testing::{Bench, pixel};
use morf_kit::{Tokens, Tone};
use morf_kit_data::{
    Ballistics, LevelMeter, METER_FLOOR_DB, Meter, MeterChannels, MeterOrientation, MeterPalette,
    level_meter, on_meter,
};

fn lit_ballistics(db_level: f32) -> Ballistics {
    let mut b = Ballistics::new(-60.0);
    b.feed(10_f32.powf(db_level / 20.0), Instant::now(), 0.0);
    b
}

fn close_rgb(got: [u8; 4], want: morf::Color) -> bool {
    let w = want.to_srgb_rgba8();
    got[0].abs_diff(w[0]) <= 8 && got[1].abs_diff(w[1]) <= 8 && got[2].abs_diff(w[2]) <= 8
}

#[test]
fn meter_palettes_derive_strictly_from_tokens_across_themes() {
    assert_eq!(MeterPalette::default(), MeterPalette::Accent);
    for t in [Tokens::studio(), Tokens::graphite()] {
        let bal = lit_ballistics(-24.0);
        for (palette, low_tone) in [
            (MeterPalette::Studio, Tone::Success),
            (MeterPalette::Accent, Tone::Accent),
            (MeterPalette::Neutral, Tone::Dim),
            (
                MeterPalette::Custom {
                    low: Tone::Secondary,
                    mid: Tone::Secondary,
                    hot: Tone::Warning,
                    clip: Tone::Danger,
                },
                Tone::Secondary,
            ),
        ] {
            let mut b = Bench::new((80.0, 200.0));
            let mut build = |_: &mut morf::Ui| {
                row([Meter::mono(&t, bal)
                    .palette(palette)
                    .width(24.0)
                    .el()
                    .id("m")])
                .align(Align::Stretch)
                .h(Len::Fill)
                .pad(t.space.m)
            };
            b.frame(Default::default(), &mut build);
            let r = b.rect("m");
            assert!((r.w - 24.0).abs() < 0.5, "explicit width honored");
            let px = b.render(1.0);
            let above = pixel(&px, r.x + r.w * 0.5, r.y + r.h * 0.15);
            let below = pixel(&px, r.x + r.w * 0.5, r.y + r.h * 0.90);
            assert!(
                close_rgb(above, t.tone(Tone::Well)),
                "{palette:?} above level should be well: {above:?}"
            );
            assert!(
                close_rgb(below, t.tone(low_tone)),
                "{palette:?} below level should match {low_tone:?}: {below:?}"
            );
        }
    }
}

#[test]
fn meter_vertical_and_horizontal_mono_and_stereo_layouts() {
    let t = Tokens::studio();
    let l = lit_ballistics(-18.0);
    let r = lit_ballistics(-30.0);

    // Stereo vertical with explicit width, dB scale, and functional handle.
    let mut b = Bench::new((160.0, 240.0));
    let mut build = |_: &mut morf::Ui| {
        row([LevelMeter::new(&t, MeterChannels::stereo(l, r))
            .palette(MeterPalette::Studio)
            .width(52.0)
            .db_scale(true)
            .handle(0.75, t.stroke.bold)
            .clip([true, false])
            .el()
            .id("sv")])
        .align(Align::Stretch)
        .h(Len::Fill)
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let rect = b.rect("sv");
    assert!((rect.w - 52.0).abs() < 0.5);
    assert!(rect.h > 100.0);
    let scene = format!("{:?}", b.ui.scene().commands);
    for tick in ["\"0\"", "\"-12\"", "\"-24\"", "\"-36\"", "\"-48\""] {
        assert!(scene.contains(tick), "expected dB scale tick {tick}");
    }
    let px = b.render(1.0);
    // Top of left channel has a danger clip cap; top of right channel is unclipped well.
    let left_top = pixel(&px, rect.x + rect.w * 0.25, rect.y + 1.5);
    let right_top = pixel(&px, rect.x + rect.w * 0.75, rect.y + 1.5);
    assert!(
        close_rgb(left_top, t.tone(Tone::Danger)),
        "clipped left cap should be danger: {left_top:?}"
    );
    assert!(
        close_rgb(right_top, t.tone(Tone::Well)),
        "unclipped right top should be well: {right_top:?}"
    );

    // Horizontal bare stereo strip fills parent width/height with left-to-right fill and vertical handle.
    let mut hb = Bench::new((220.0, 48.0));
    let mut hbuild = |_: &mut morf::Ui| {
        row([Meter::stereo(&t, [l, r])
            .orientation(MeterOrientation::Horizontal)
            .palette(MeterPalette::Studio)
            .handle(0.5, t.stroke.bold)
            .el()
            .id("sh")])
        .align(Align::Stretch)
        .w(Len::Fill)
        .h(Len::Fill)
    };
    hb.frame(Default::default(), &mut hbuild);
    let hrect = hb.rect("sh");
    assert!((hrect.w - 220.0).abs() < 0.5);
    assert!((hrect.h - 48.0).abs() < 0.5);
    let hpx = hb.render(1.0);
    // Left side of top (left) channel is lit green; far right is well.
    let h_lit = pixel(&hpx, hrect.x + 12.0, hrect.y + hrect.h * 0.25);
    let h_dark = pixel(&hpx, hrect.x + hrect.w - 12.0, hrect.y + hrect.h * 0.25);
    assert!(
        close_rgb(h_lit, t.tone(Tone::Success)),
        "horizontal lit side should be success: {h_lit:?}"
    );
    assert!(
        close_rgb(h_dark, t.tone(Tone::Well)),
        "horizontal unlit side should be well: {h_dark:?}"
    );
}

#[test]
fn legacy_level_meter_remains_backwards_compatible() {
    let t = Tokens::studio();
    let mut bal = Ballistics::new(on_meter(METER_FLOOR_DB));
    bal.shown = on_meter(-12.0);
    let mut b = Bench::new((120.0, 220.0));
    let mut build = |_: &mut morf::Ui| {
        row([level_meter(&t, [bal, bal], 0.8, 44.0, 2.0).id("lm")])
            .align(Align::Stretch)
            .h(Len::Fill)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("lm");
    assert!((r.w - 44.0).abs() < 0.5);
    assert!(r.h > 100.0);
}
