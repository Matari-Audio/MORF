//! Tests for Vital-style [`KnobValuePill`], upgraded [`SignalGlyph`] micro-instruments, and
//! procedural [`AudioGlyph`] studio vector icons, plus an opt-in contact sheet renderer.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::PathBuf;

use morf::Rect;
use morf::prelude::{Align, Color, El, ElKind, IntoEl, Vec2, block, col, row};
use morf::raw::CanvasContent;
use morf_kit::testing::{Bench, Host, Recorder, centre};
use morf_kit::{Face, Tokens, Tone, Type, Value, ink_text};
use morf_kit_controls::{
    AudioGlyph, KnobStyle, KnobValuePill, SignalGlyph, audio_glyph, knob, signal_glyph,
};

struct LabelledValue {
    inner: Recorder,
    unit: &'static str,
    scale: f64,
    offset: f64,
    decimals: usize,
}

impl LabelledValue {
    fn new(id: &str, norm: f64, unit: &'static str, scale: f64, offset: f64, dec: usize) -> Self {
        Self {
            inner: Recorder::new(id, norm),
            unit,
            scale,
            offset,
            decimals: dec,
        }
    }
}

impl Value for LabelledValue {
    fn id(&self) -> String {
        self.inner.id()
    }
    fn name(&self) -> String {
        self.inner.name()
    }
    fn hit_id(&self) -> morf::Id {
        self.inner.hit_id()
    }
    fn label(&self) -> Cow<'static, str> {
        self.inner.label()
    }
    fn norm(&self) -> f64 {
        self.inner.norm()
    }
    fn default_norm(&self) -> f64 {
        self.inner.default_norm()
    }
    fn steps(&self) -> usize {
        self.inner.steps()
    }
    fn text(&self) -> String {
        let v = self.offset + self.inner.norm() * self.scale;
        format!("{v:.prec$} {}", self.unit, prec = self.decimals)
    }
    fn begin(&mut self) {
        self.inner.begin();
    }
    fn set(&mut self, norm: f64) {
        self.inner.set(norm);
    }
    fn end(&mut self) {
        self.inner.end();
    }
}

fn find_by_id(el: &El, target: morf::Id) -> Option<&El> {
    if el.id == Some(target) {
        return Some(el);
    }
    for ch in &el.children {
        if let Some(found) = find_by_id(ch, target) {
            return Some(found);
        }
    }
    None
}

fn collect_text(el: &El, out: &mut Vec<String>) {
    if let ElKind::Text(t) = &el.kind {
        out.push(t.as_str().to_owned());
    }
    for ch in &el.children {
        collect_text(ch, out);
    }
}

fn canvas_key_and_draws(el: &El, rect: Rect) -> (u64, usize) {
    match &el.kind {
        ElKind::Canvas(CanvasContent::Keyed(key, build)) => (*key, (build.0)(rect).len()),
        other => panic!("expected keyed canvas, got {other:?}"),
    }
}

fn bare_style() -> KnobStyle {
    KnobStyle {
        captions: false,
        ..KnobStyle::hollow_ring()
    }
}

#[test]
fn value_pill_off_vs_above_have_identical_resting_bounds() {
    let t = Tokens::studio();
    let style = bare_style();
    let mut v_off = LabelledValue::new("k_off", 0.45, "s", 1.0, 0.0, 3);
    let mut v_above = LabelledValue::new("k_above", 0.45, "s", 1.0, 0.0, 3);
    let mut v_below = LabelledValue::new("k_below", 0.45, "s", 1.0, 0.0, 3);

    let mut b = Bench::new((320.0, 180.0));
    let mut build = |ui: &mut morf::Ui| {
        row([
            knob(ui, &t, &mut v_off).style(style).into_el(),
            knob(ui, &t, &mut v_above)
                .style(style)
                .value_pill(KnobValuePill::Above)
                .into_el(),
            knob(ui, &t, &mut v_below)
                .style(style)
                .value_pill(KnobValuePill::Below)
                .into_el(),
        ])
        .align(Align::Start)
        .pad(t.space.xl)
        .gap(t.space.xl)
    };
    b.frame(Default::default(), &mut build);

    let r_off = b.rect("k_off");
    let r_above = b.rect("k_above");
    let r_below = b.rect("k_below");
    assert_eq!((r_off.w, r_off.h), (r_above.w, r_above.h));
    assert_eq!((r_off.w, r_off.h), (r_below.w, r_below.h));
    assert_eq!(r_above.w, t.size.knob);
    assert_eq!(r_above.h, t.size.knob);
    assert!(b.ui.rect("k_off::value_pill").is_none());
    assert!(b.ui.rect("k_above::value_pill").is_none());
    assert!(b.ui.rect("k_below::value_pill").is_none());
}

#[test]
fn value_pill_mounts_above_and_below_updates_live_and_unmounts_on_leave() {
    let t = Tokens::studio();
    let style = bare_style();

    for (placement, expected_above) in [(KnobValuePill::Above, true), (KnobValuePill::Below, false)]
    {
        let mut v = LabelledValue::new("pill_knob", 0.45, "s", 1.0, 0.0, 3);
        let seen_texts = RefCell::new(Vec::<String>::new());
        let pill_id = morf::Id::of("pill_knob::value_pill");
        let mut build = |ui: &mut morf::Ui| {
            let k = knob(ui, &t, &mut v)
                .style(style)
                .value_pill(placement)
                .into_el();
            let mut texts = seen_texts.borrow_mut();
            texts.clear();
            if let Some(pill) = find_by_id(&k, pill_id) {
                collect_text(pill, &mut texts);
            }
            col([k]).pad(64.0).align(Align::Center)
        };

        let mut h = Host::sized((260.0, 220.0), &mut build);
        let kr = h.bench.rect("pill_knob");
        assert!(h.bench.ui.rect("pill_knob::value_pill").is_none());

        // Hover mounts the floating pill on the requested side without moving or resizing the knob.
        let kc = centre(kr);
        h.go(kc, &mut build);
        let kr_hov = h.bench.rect("pill_knob");
        assert_eq!(kr, kr_hov, "pill must not shift or inflate knob bounds");
        let pr = h
            .bench
            .ui
            .rect("pill_knob::value_pill")
            .expect("pill should mount on hover");
        if expected_above {
            assert!(
                pr.y + pr.h <= kr.y + 0.5,
                "expected pill above knob: pill={pr:?}, knob={kr:?}"
            );
        } else {
            assert!(
                pr.y >= kr.y + kr.h - 0.5,
                "expected pill below knob: pill={pr:?}, knob={kr:?}"
            );
        }
        assert_eq!(&*seen_texts.borrow(), &["0.450 s".to_owned()]);

        // Dragging updates the pill text live on the same frame.
        h.press(kc, &mut build);
        h.go(Vec2::new(kc.x, kc.y - 40.0), &mut build);
        let dragged_text = seen_texts.borrow().first().cloned().unwrap_or_default();
        assert_ne!(
            dragged_text, "0.450 s",
            "dragging must update pill text live"
        );
        assert!(
            dragged_text.ends_with(" s"),
            "unexpected text: {dragged_text}"
        );
        h.release(Vec2::new(kc.x, kc.y - 40.0), &mut build);

        // Moving cursor away and letting hover decay unmounts the pill cleanly.
        h.go(Vec2::new(4.0, 4.0), &mut build);
        h.wait(f64::from(t.motion.hover_s) + 0.25, &mut build);
        assert!(
            h.bench.ui.rect("pill_knob::value_pill").is_none(),
            "pill must unmount after cursor leaves and hover settles"
        );
        assert!(seen_texts.borrow().is_empty());
    }
}

#[test]
fn hover_value_pill_helper_pins_above() {
    let t = Tokens::studio();
    let mut v = LabelledValue::new("convenience", 0.5, "dB", 24.0, -12.0, 1);
    let mut build = |ui: &mut morf::Ui| {
        col([knob(ui, &t, &mut v)
            .style(bare_style())
            .hover_value_pill()
            .into_el()])
        .pad(64.0)
        .align(Align::Center)
    };
    let mut h = Host::sized((240.0, 220.0), &mut build);
    let kr = h.bench.rect("convenience");
    h.go(centre(kr), &mut build);
    let pr = h
        .bench
        .ui
        .rect("convenience::value_pill")
        .expect("hover_value_pill mounts on hover");
    assert!(
        pr.y + pr.h <= kr.y + 0.5,
        "expected above: {pr:?} vs {kr:?}"
    );
}

#[test]
fn signal_glyph_all_variants_render_and_key_on_inputs() {
    let t = Tokens::studio();
    let r = Rect::new(0.0, 0.0, 16.0, 16.0);
    let variants = [
        SignalGlyph::Pitch,
        SignalGlyph::Amp,
        SignalGlyph::Wave,
        SignalGlyph::Drive,
        SignalGlyph::Sat,
        SignalGlyph::Spectrum,
        SignalGlyph::NoiseAmp,
        SignalGlyph::Stereo,
        SignalGlyph::Grit,
    ];
    let mut keys_v1 = Vec::new();
    for kind in variants {
        let (k0, d0) = canvas_key_and_draws(&signal_glyph(&t, kind, 0.0, true), r);
        let (k5, d5) = canvas_key_and_draws(&signal_glyph(&t, kind, 0.5, true), r);
        let (k1, d1) = canvas_key_and_draws(&signal_glyph(&t, kind, 1.0, true), r);
        let (k_idle, d_idle) = canvas_key_and_draws(&signal_glyph(&t, kind, 0.5, false), r);
        assert!(d0 > 0 && d5 > 0 && d1 > 0 && d_idle > 0, "{kind:?} empty");
        assert_ne!(k0, k5, "{kind:?} key must vary with level");
        assert_ne!(k5, k1, "{kind:?} key must vary with level");
        assert_ne!(k5, k_idle, "{kind:?} key must vary with active");
        keys_v1.push(k1);
    }
    let unique: std::collections::HashSet<u64> = keys_v1.iter().copied().collect();
    assert_eq!(
        unique.len(),
        variants.len(),
        "each variant needs its own key"
    );
}

#[test]
fn audio_glyph_all_variants_render_and_key_differentiates_variant_active_color() {
    let t = Tokens::studio();
    let mut t_alt = Tokens::obsidian();
    t_alt.color.accent = Color::from_hex(0xFF5533);
    t_alt.color.dim = Color::from_hex(0x9988AA);

    let r = Rect::new(0.0, 0.0, 16.0, 16.0);
    let variants = [
        AudioGlyph::HardClip,
        AudioGlyph::SoftClip,
        AudioGlyph::Normalize,
        AudioGlyph::VelLength,
        AudioGlyph::AmpEnv,
        AudioGlyph::DriveDist,
    ];
    let mut active_keys = Vec::new();
    for kind in variants {
        let (k_idle, d_idle) = canvas_key_and_draws(&audio_glyph(&t, kind, false), r);
        let (k_act, d_act) = canvas_key_and_draws(&audio_glyph(&t, kind, true), r);
        let (k_col_idle, _) = canvas_key_and_draws(&audio_glyph(&t_alt, kind, false), r);
        let (k_col_act, _) = canvas_key_and_draws(&audio_glyph(&t_alt, kind, true), r);

        assert!(d_idle > 0, "{kind:?} idle draw commands must be non-empty");
        assert!(d_act > 0, "{kind:?} active draw commands must be non-empty");
        assert_ne!(k_idle, k_act, "{kind:?} active state must change key");
        assert_ne!(k_idle, k_col_idle, "{kind:?} idle color must change key");
        assert_ne!(k_act, k_col_act, "{kind:?} active color must change key");
        active_keys.push(k_act);
    }
    let unique: std::collections::HashSet<u64> = active_keys.iter().copied().collect();
    assert_eq!(
        unique.len(),
        variants.len(),
        "each AudioGlyph needs its own key"
    );
}

#[test]
#[ignore = "opt-in visual contact sheet dump via MORF_CONTACT_SHEET_DIR"]
fn render_contact_sheet_ppm() {
    let dir = PathBuf::from(
        std::env::var_os("MORF_CONTACT_SHEET_DIR")
            .expect("set MORF_CONTACT_SHEET_DIR to run contact sheet"),
    );
    std::fs::create_dir_all(&dir).expect("create contact sheet dir");

    let mut t = Tokens::studio();
    t.color.accent = Color::from_hex(0x38C6F4);
    let panel_bg = t.tone(Tone::Surface);
    let cell_bg = t.tone(Tone::Well);
    let dim = t.tone(Tone::Dim);
    let ink = t.tone(Tone::Ink);

    let sigs = [
        ("Pitch", SignalGlyph::Pitch),
        ("Amp", SignalGlyph::Amp),
        ("Wave", SignalGlyph::Wave),
        ("Drive", SignalGlyph::Drive),
        ("Sat", SignalGlyph::Sat),
        ("Spec", SignalGlyph::Spectrum),
        ("Noise", SignalGlyph::NoiseAmp),
        ("Stereo", SignalGlyph::Stereo),
        ("Grit", SignalGlyph::Grit),
    ];
    let auds = [
        ("HardClip", AudioGlyph::HardClip),
        ("SoftClip", AudioGlyph::SoftClip),
        ("Normalize", AudioGlyph::Normalize),
        ("VelLength", AudioGlyph::VelLength),
        ("AmpEnv", AudioGlyph::AmpEnv),
        ("DriveDist", AudioGlyph::DriveDist),
    ];

    let mut k_hr_rest = LabelledValue::new("k_hr_rest", 0.45, "s", 1.0, 0.0, 3);
    let mut k_hr_above = LabelledValue::new("k_hr_above", 0.45, "s", 1.0, 0.0, 3);
    let mut k_st_rest = LabelledValue::new("k_st_rest", 0.366667, "dB", 24.0, -12.0, 1);
    let mut k_st_below = LabelledValue::new("k_st_below", 0.366667, "dB", 24.0, -12.0, 1);

    let mut build = |ui: &mut morf::Ui| {
        let sig_cols: Vec<El> = sigs
            .iter()
            .map(|&(name, kind)| {
                let levels = [0.0_f32, 0.5, 1.0]
                    .into_iter()
                    .map(|lv| {
                        row([signal_glyph(&t, kind, lv, true).size(24.0, 24.0).fixed()])
                            .center()
                            .pad(6.0)
                            .radius(t.radius.control)
                            .fill(cell_bg)
                    })
                    .collect::<Vec<_>>();
                col([
                    ink_text(&t, name, Type::Caption, Face::Mono, ink).lines(1),
                    col(levels).gap(6.0).align(Align::Center),
                ])
                .gap(6.0)
                .align(Align::Center)
            })
            .collect();

        let aud_cols: Vec<El> = auds
            .iter()
            .map(|&(name, kind)| {
                let pair = [false, true]
                    .into_iter()
                    .map(|act| {
                        row([audio_glyph(&t, kind, act).size(24.0, 24.0).fixed()])
                            .center()
                            .pad(8.0)
                            .radius(t.radius.control)
                            .fill(cell_bg)
                    })
                    .collect::<Vec<_>>();
                col([
                    ink_text(&t, name, Type::Caption, Face::Mono, ink).lines(1),
                    row(pair).gap(6.0).align(Align::Center),
                ])
                .gap(6.0)
                .align(Align::Center)
            })
            .collect();

        let hr_rest = knob(ui, &t, &mut k_hr_rest)
            .style(bare_style())
            .value_pill(KnobValuePill::Above)
            .into_el();
        let hr_above = knob(ui, &t, &mut k_hr_above)
            .style(bare_style())
            .value_pill(KnobValuePill::Above)
            .into_el();
        let st_rest = knob(ui, &t, &mut k_st_rest)
            .style(KnobStyle {
                captions: false,
                ..KnobStyle::studio()
            })
            .value_pill(KnobValuePill::Below)
            .into_el();
        let st_below = knob(ui, &t, &mut k_st_below)
            .style(KnobStyle {
                captions: false,
                ..KnobStyle::studio()
            })
            .value_pill(KnobValuePill::Below)
            .into_el();

        let knob_row = row([
            col([
                ink_text(&t, "hollow rest", Type::Micro, Face::Mono, dim),
                hr_rest,
            ])
            .gap(28.0)
            .align(Align::Center),
            col([
                ink_text(&t, "hollow above", Type::Micro, Face::Mono, dim),
                hr_above,
            ])
            .gap(28.0)
            .align(Align::Center),
            col([
                ink_text(&t, "studio rest", Type::Micro, Face::Mono, dim),
                st_rest,
            ])
            .gap(28.0)
            .align(Align::Center),
            col([
                ink_text(&t, "studio below", Type::Micro, Face::Mono, dim),
                st_below,
            ])
            .gap(28.0)
            .align(Align::Center),
        ])
        .gap(56.0)
        .align(Align::Center)
        .pad((24.0, 20.0, 48.0, 24.0));

        col([
            ink_text(
                &t,
                "MORF-Kits Studio Controls Contact Sheet (2x)",
                Type::Title,
                Face::Head,
                ink,
            ),
            col([
                ink_text(
                    &t,
                    "Row 1: SignalGlyph (v = 0.0 / 0.5 / 1.0, 24px)",
                    Type::Caption,
                    Face::Body,
                    dim,
                ),
                row(sig_cols).gap(14.0).align(Align::Start),
            ])
            .gap(8.0),
            block(1.0, 1.0).fill(t.tone(Tone::Hairline)).w(620.0),
            col([
                ink_text(
                    &t,
                    "Row 2: AudioGlyph (idle | active, 24px)",
                    Type::Caption,
                    Face::Body,
                    dim,
                ),
                row(aud_cols).gap(16.0).align(Align::Start),
            ])
            .gap(8.0),
            block(1.0, 1.0).fill(t.tone(Tone::Hairline)).w(620.0),
            col([
                ink_text(
                    &t,
                    "Row 3: KnobValuePill (rest vs active hover pills)",
                    Type::Caption,
                    Face::Body,
                    dim,
                ),
                knob_row,
            ])
            .gap(8.0),
        ])
        .gap(16.0)
        .pad(24.0)
        .fill(panel_bg)
    };

    let mut h = Host::sized((720.0, 580.0), &mut build);
    // Hover one hollow_ring knob (Above) so its pill renders; capture screenshot.
    let hr_c = centre(h.bench.rect("k_hr_above"));
    h.go(hr_c, &mut build);
    h.wait(0.25, &mut build);
    let px_above = h.bench.render(2.0);
    write_ppm(&dir.join("sheet-above.ppm"), &px_above);

    // Move to studio knob (Below) so its pill renders; capture screenshot.
    let st_c = centre(h.bench.rect("k_st_below"));
    h.go(st_c, &mut build);
    h.wait(0.25, &mut build);
    let px_below = h.bench.render(2.0);
    write_ppm(&dir.join("sheet-below.ppm"), &px_below);
}

fn write_ppm(path: &std::path::Path, px: &morf::raw::Pixmap) {
    let w = px.width();
    let h = px.height();
    let mut bytes = Vec::with_capacity((w * h * 3) as usize + 32);
    bytes.extend_from_slice(format!("P6\n{w} {h}\n255\n").as_bytes());
    for y in 0..h {
        for x in 0..w {
            let [r, g, b, _a] = px.pixel(x, y);
            bytes.extend_from_slice(&[r, g, b]);
        }
    }
    std::fs::write(path, bytes).expect("write ppm");
}
