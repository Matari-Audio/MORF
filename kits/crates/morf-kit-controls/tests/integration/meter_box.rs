//! Integration tests for `glyph_toggle`, `stereo_mono_toggle`, and `MeterBox` across visual-only,
//! bare horizontal strip, vertical functional gain meter, and full FX meter + `[Polarity | Mono]`
//! dock configurations.

use std::time::Instant;

use morf::prelude::{Align, El, Input, Len, Vec2, col, row};
use morf_kit::testing::{Bench, Call, Host, Recorder, centre};
use morf_kit::{Tokens, Value};
use morf_kit_controls::{
    AudioGlyph, MeterBox, MeterChannels, MeterOrientation, MeterPalette, glyph_toggle, info_strip,
    meter_box, stereo_mono_toggle,
};
use morf_kit_data::Ballistics;

fn sample_stereo() -> [Ballistics; 2] {
    let mut l = Ballistics::new(-60.0);
    let mut r = Ballistics::new(-60.0);
    l.feed(0.5, Instant::now(), 0.0);
    r.feed(0.25, Instant::now(), 0.0);
    [l, r]
}

fn scene_text(b: &Bench) -> String {
    format!("{:?}", b.ui.scene().commands)
}

#[test]
fn glyph_toggle_and_stereo_mono_toggle_commit_atomically_and_report_hover_without_tips() {
    let t = Tokens::studio();
    let mut polarity = Recorder::new("pol", 0.0);
    let mut mono = Recorder::new("mono", 0.0);

    let mut build = |ui: &mut morf::Ui| {
        let p = glyph_toggle(ui, &t, &mut polarity, AudioGlyph::Polarity);
        let m = stereo_mono_toggle(ui, &t, &mut mono);
        assert!(p.tip.is_none(), "glyph_toggle must not hardcode .tip()");
        assert!(
            m.tip.is_none(),
            "stereo_mono_toggle must not hardcode .tip()"
        );
        col([
            row([p, m]).gap(t.space.xs).align(Align::Center),
            info_strip(ui, &t, "Idle"),
        ])
        .gap(t.space.s)
        .w(Len::Fill)
        .h(Len::Fill)
    };

    let mut h = Host::sized((360.0, 120.0), &mut build);

    // Hover polarity -> info_strip updates.
    let pol_c = h.centre("pol");
    h.go(pol_c, &mut build);
    assert!(scene_text(&h.bench).contains("\"pol\""));

    // Click polarity -> atomic Begin/Set(1.0)/End.
    h.click(pol_c, &mut build);

    // Hover mono while stereo -> reports "Stereo"; click -> flips to Mono and reports "Mono".
    let mono_c = h.centre("mono");
    h.go(mono_c, &mut build);
    assert!(
        scene_text(&h.bench).contains("\"Stereo\""),
        "stereo state must report Stereo in info_strip"
    );
    h.click(mono_c, &mut build);
    h.go(mono_c, &mut build);
    assert!(
        scene_text(&h.bench).contains("\"Mono\""),
        "mono state must report Mono in info_strip"
    );

    drop(build);
    assert_eq!(polarity.calls, [Call::Begin, Call::Set(1.0), Call::End]);
    assert_eq!(mono.calls, [Call::Begin, Call::Set(1.0), Call::End]);
    assert!(polarity.norm() >= 0.5);
    assert!(mono.norm() >= 0.5);
}

#[test]
fn meter_box_visual_only_clears_peaks_on_click() {
    let t = Tokens::studio();
    let lr = sample_stereo();
    let mut cleared = 0usize;

    let mut build = |ui: &mut morf::Ui| {
        let out = meter_box(MeterChannels::Stereo(lr))
            .id("vis_meter")
            .palette(MeterPalette::Studio)
            .clip([true, false])
            .show(ui, &t);
        if out.cleared_peaks {
            cleared += 1;
        }
        assert!(out.readout.is_none());
        row([out.el]).align(Align::Stretch).h(Len::Fill)
    };

    let mut h = Host::sized((120.0, 200.0), &mut build);
    let r = h.bench.rect("vis_meter");
    let expected_w = 2.0 * t.size.control + t.space.xs;
    assert!((r.w - expected_w).abs() < 0.5);
    h.click(centre(r), &mut build);
    drop(build);
    assert_eq!(cleared, 1);
}

#[test]
fn meter_box_horizontal_bare_strip_fills_container_without_box() {
    let t = Tokens::studio();
    let lr = sample_stereo();
    let mut b = Bench::new((240.0, 32.0));
    b.frame(Input::default(), &mut |ui| {
        let out = MeterBox::stereo(lr)
            .id("h_strip")
            .orientation(MeterOrientation::Horizontal)
            .palette(MeterPalette::Neutral)
            .show(ui, &t);
        assert!(out.readout.is_none());
        row([out.el])
            .align(Align::Stretch)
            .w(Len::Fill)
            .h(Len::Fill)
    });
    let r = b.rect("h_strip");
    assert!((r.w - 240.0).abs() < 0.5);
    assert!((r.h - 32.0).abs() < 0.5);
}

#[test]
fn meter_box_functional_gain_and_full_fx_dock() {
    let t = Tokens::studio();
    let lr = sample_stereo();
    let mut gain = Recorder::new("out_gain", 0.5);
    let mut polarity = Recorder::new("out_pol", 0.0);
    let mut mono = Recorder::new("out_mono", 0.0);
    let mut saw_readout = false;
    let mut cleared = 0usize;

    let mut build = |ui: &mut morf::Ui| -> El {
        let out = meter_box(MeterChannels::Stereo(lr))
            .palette(MeterPalette::Studio)
            .gain(&mut gain)
            .polarity(&mut polarity)
            .mono(&mut mono)
            .clip([true, true])
            .show(ui, &t);
        if out.readout.is_some() {
            saw_readout = true;
        }
        if out.cleared_peaks {
            cleared += 1;
        }
        col([
            row([out.el])
                .align(Align::Stretch)
                .grow(1.0)
                .basis(0.0)
                .min_h(0.0),
            info_strip(ui, &t, "Idle"),
        ])
        .align(Align::Stretch)
        .w(Len::Fill)
        .h(Len::Fill)
    };

    let mut h = Host::sized((260.0, 280.0), &mut build);
    let meter_rect = h.bench.rect("out_gain");
    let pol_rect = h.bench.rect("out_pol");
    let mono_rect = h.bench.rect("out_mono");
    let expected_w = 2.0 * t.size.control + t.space.xs;
    assert!((meter_rect.w - expected_w).abs() < 0.5);
    assert!(
        (mono_rect.x + mono_rect.w - (pol_rect.x + expected_w)).abs() < 1.0,
        "dock buttons must sit flush with meter width: pol={pol_rect:?}, mono={mono_rect:?}"
    );
    assert!(
        pol_rect.y >= meter_rect.y + meter_rect.h,
        "dock buttons must sit beneath the vertical meter"
    );

    // Drag up on the functional gain meter -> increases gain atomically and produces readout.
    let start = centre(meter_rect);
    let end = Vec2::new(start.x, start.y - 40.0);
    h.press(start, &mut build);
    h.go(end, &mut build);
    h.release(end, &mut build);

    // Click clip indicator zone at top of functional meter -> clears peaks.
    let clip_center = h.centre("out_gain::clip");
    h.click(clip_center, &mut build);

    // Click polarity and mono dock buttons -> toggle atomically.
    let pol_c = h.centre("out_pol");
    h.click(pol_c, &mut build);
    let mono_c = h.centre("out_mono");
    h.click(mono_c, &mut build);

    drop(build);
    assert!(
        saw_readout,
        "hovering/dragging gain meter must emit readout"
    );
    assert_eq!(cleared, 1, "clicking clip cap must emit cleared_peaks");
    assert!(gain.norm() > 0.5, "upward drag must increase gain");
    assert!(gain.bracketed(), "gain drag must bracket Begin/End cleanly");
    assert!(polarity.norm() >= 0.5);
    assert!(mono.norm() >= 0.5);
}

#[test]
fn meter_box_visual_only_isolates_clip_clear_and_supports_keyboard_activation() {
    let t = Tokens::studio();
    let lr = sample_stereo();

    // 1. Two visual-only meters without `.id(...)` never collide or clear on click.
    let mut anon_cleared = [0usize; 2];
    let mut build_anon = |ui: &mut morf::Ui| {
        let a = meter_box(MeterChannels::Stereo(lr))
            .clip([true, false])
            .show(ui, &t);
        let b = meter_box(MeterChannels::Stereo(lr))
            .clip([true, false])
            .show(ui, &t);
        if a.cleared_peaks {
            anon_cleared[0] += 1;
        }
        if b.cleared_peaks {
            anon_cleared[1] += 1;
        }
        row([a.el.id("wrap_a"), b.el.id("wrap_b")])
            .gap(t.space.m)
            .align(Align::Stretch)
            .h(Len::Fill)
    };
    let mut ha = Host::sized((200.0, 180.0), &mut build_anon);
    let a_pt = ha.centre("wrap_a");
    ha.click(a_pt, &mut build_anon);
    drop(build_anon);
    assert_eq!(
        anon_cleared,
        [0, 0],
        "visual-only meters without explicit .id() must not share an implicit clip-clear ID"
    );

    // 2. Two visual-only meters with distinct `.id(...)` clear independently via pointer AND keyboard.
    let mut named_cleared = [0usize; 2];
    let mut build_named = |ui: &mut morf::Ui| {
        let a = meter_box(MeterChannels::Stereo(lr))
            .id("m1")
            .clip([true, false])
            .show(ui, &t);
        let b = meter_box(MeterChannels::Stereo(lr))
            .id("m2")
            .clip([false, true])
            .show(ui, &t);
        if a.cleared_peaks {
            named_cleared[0] += 1;
        }
        if b.cleared_peaks {
            named_cleared[1] += 1;
        }
        row([a.el, b.el])
            .gap(t.space.m)
            .align(Align::Stretch)
            .h(Len::Fill)
    };
    let mut hn = Host::sized((200.0, 180.0), &mut build_named);
    let m1_pt = hn.centre("m1");
    hn.click(m1_pt, &mut build_named);
    // Focus m2 via keyboard Tab (blur -> m1 -> m2) and press Enter -> clears ONLY m2.
    hn.bench.ui.blur();
    hn.key(morf::prelude::Key::Tab, "", &mut build_named);
    assert_eq!(hn.bench.ui.focus_key(), Some("m1"));
    hn.key(morf::prelude::Key::Tab, "", &mut build_named);
    assert_eq!(hn.bench.ui.focus_key(), Some("m2"));
    hn.key(morf::prelude::Key::Enter, "", &mut build_named);
    drop(build_named);
    assert_eq!(
        named_cleared,
        [1, 1],
        "each named clipped visual-only meter clears independently via pointer or keyboard"
    );
}

#[test]
fn default_width_fits_two_dock_buttons_without_squeezing() {
    let mut compact = Tokens::studio();
    compact.size.control = 20.0;
    for t in [Tokens::studio(), compact] {
        let lr = [Ballistics::new(-60.0); 2];
        let mut pol = Recorder::new("pol", 0.0);
        let mut mono = Recorder::new("mono", 0.0);

        let mut build = |ui: &mut morf::Ui| {
            meter_box(MeterChannels::Stereo(lr))
                .id("rail")
                .polarity(&mut pol)
                .mono(&mut mono)
                .show(ui, &t)
                .el
                .id("box")
        };
        let h = Host::sized((120.0, 200.0), &mut build);
        let box_r = h.bench.rect("box");
        let pol_r = h.bench.rect("pol");
        let mono_r = h.bench.rect("mono");
        let expected_box_w = 2.0 * t.size.control + t.space.xs;
        assert!(
            (box_r.w - expected_box_w).abs() <= 0.5,
            "default MeterBox width must equal 2*control + xs ({expected_box_w}px); got {box_r:?}"
        );
        assert!(
            (pol_r.w - t.size.control).abs() <= 0.5 && (mono_r.w - t.size.control).abs() <= 0.5,
            "dock buttons must match control={}px at default width: pol={pol_r:?} mono={mono_r:?}",
            t.size.control
        );
        assert!(
            (pol_r.x - box_r.x).abs() <= 0.5
                && ((mono_r.x + mono_r.w) - (box_r.x + box_r.w)).abs() <= 0.5
                && ((mono_r.x - (pol_r.x + pol_r.w)) - t.space.xs).abs() <= 0.5,
            "dock buttons must span default MeterBox width edge-to-edge (control={}): box={box_r:?} pol={pol_r:?} mono={mono_r:?}",
            t.size.control
        );
    }
}

#[test]
fn meter_box_dock_spans_rail_cleanly_at_default_44px_and_explicit_52px_width() {
    let mut t = Tokens::studio();
    t.size.control = 20.0;

    for (explicit_w, expected_w) in [(None, 44.0_f32), (Some(52.0_f32), 52.0_f32)] {
        let lr = [Ballistics::new(-60.0); 2];
        let mut pol = Recorder::new("pol", 0.0);
        let mut mono = Recorder::new("mono", 0.0);

        let mut build = |ui: &mut morf::Ui| {
            let mut mb = meter_box(MeterChannels::Stereo(lr))
                .id("rail")
                .polarity(&mut pol)
                .mono(&mut mono);
            if let Some(w) = explicit_w {
                mb = mb.width(w);
            }
            mb.show(ui, &t).el.id("box")
        };
        let h = Host::sized((120.0, 200.0), &mut build);
        let box_r = h.bench.rect("box");
        let pol_r = h.bench.rect("pol");
        let mono_r = h.bench.rect("mono");

        assert!(
            (box_r.w - expected_w).abs() <= 0.5,
            "expected MeterBox width {expected_w}px, got {box_r:?}"
        );
        let expected_btn_w = (expected_w - t.space.xs) * 0.5;
        assert!(
            (pol_r.w - expected_btn_w).abs() <= 0.5 && (mono_r.w - expected_btn_w).abs() <= 0.5,
            "dock buttons must split width={expected_w}px evenly ({expected_btn_w}px each): pol={pol_r:?} mono={mono_r:?}"
        );
        assert!(
            (pol_r.x - box_r.x).abs() <= 0.5,
            "left dock button must align with rail left edge: box={box_r:?} pol={pol_r:?}"
        );
        assert!(
            ((mono_r.x + mono_r.w) - (box_r.x + box_r.w)).abs() <= 0.5,
            "right dock button must align with rail right edge: box={box_r:?} mono={mono_r:?}"
        );
        assert!(
            ((mono_r.x - (pol_r.x + pol_r.w)) - t.space.xs).abs() <= 0.5,
            "dock button gap must equal t.space.xs ({}px): pol={pol_r:?} mono={mono_r:?}",
            t.space.xs
        );
    }
}
