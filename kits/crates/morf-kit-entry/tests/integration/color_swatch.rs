//! Tests for bidirectional Hex/OKLCH parsing & formatting, the clean `color_swatch_row`,
//! and the floating `Tone::Overlay` `color_picker_popup`.

use morf::Ui;
use morf::prelude::{Color, El, ElKind, Input, Key, KeyPress, Mods, Vec2, col};
use morf_kit::testing::{Bench, centre};
use morf_kit::{Tokens, Tone};
use morf_kit_entry::{
    ColorFormat, color_swatch_row, format_color, format_hex, format_oklch, parse_color, parse_hex,
    parse_oklch,
};

fn collect_texts(el: &El, out: &mut Vec<String>) {
    if let ElKind::Text(s) = &el.kind {
        out.push(s.as_str().to_owned());
    }
    for child in &el.children {
        collect_texts(child, out);
    }
}

fn click_at(
    b: &mut Bench,
    pos: Vec2,
    t: &Tokens,
    id: &str,
    label: &str,
    color: &mut Color,
) -> (bool, Vec<String>) {
    let mut changed = false;
    let mut texts = Vec::new();
    let mut build = |ui: &mut Ui| {
        let (row_el, ch) = color_swatch_row(ui, t, id, label, color);
        changed |= ch;
        texts.clear();
        collect_texts(&row_el, &mut texts);
        col([row_el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    b.click(pos, &mut build);
    (changed, texts)
}

fn step_input(
    b: &mut Bench,
    input: Input,
    t: &Tokens,
    id: &str,
    label: &str,
    color: &mut Color,
) -> (bool, Vec<String>) {
    let mut changed = false;
    let mut texts = Vec::new();
    let mut build = |ui: &mut Ui| {
        let (row_el, ch) = color_swatch_row(ui, t, id, label, color);
        changed |= ch;
        texts.clear();
        collect_texts(&row_el, &mut texts);
        col([row_el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    b.frame(input, &mut build);
    (changed, texts)
}

#[test]
fn hex_parse_and_format_cases() {
    let c = parse_hex("#43C5EF").expect("valid #RRGGBB");
    assert_eq!(c.to_srgb_rgba8(), [0x43, 0xC5, 0xEF, 255]);
    assert_eq!(format_hex(c), "#43C5EF");
    assert_eq!(format_color(c, ColorFormat::Hex), "#43C5EF");

    // Without '#', lowercase, and surrounding whitespace.
    assert_eq!(
        parse_hex("  43c5ef \t")
            .expect("bare lowercase")
            .to_srgb_rgba8(),
        [0x43, 0xC5, 0xEF, 255]
    );

    // Short #RGB and RGB.
    assert_eq!(
        parse_hex("#fff").expect("short #fff").to_srgb_rgba8(),
        [255, 255, 255, 255]
    );
    assert_eq!(
        parse_hex("4aF").expect("short 4aF").to_srgb_rgba8(),
        [0x44, 0xAA, 0xFF, 255]
    );

    // Bidirectional auto-parse.
    assert_eq!(
        parse_color("#0f8").expect("auto short hex").to_srgb_rgba8(),
        [0x00, 0xFF, 0x88, 255]
    );

    // Invalid rejections.
    for bad in [
        "",
        "   ",
        "#",
        "##fff",
        "#12",
        "#1234",
        "#12345",
        "#1234567",
        "#12345678",
        "#gggggg",
        "not-a-color",
    ] {
        assert!(parse_hex(bad).is_none(), "expected {bad:?} to be rejected");
        assert!(
            parse_color(bad).is_none(),
            "expected parse_color({bad:?}) to be rejected"
        );
    }
}

#[test]
fn oklch_parse_format_and_srgb_round_trip() {
    let a = parse_oklch("oklch(0.77 0.14 220)").expect("standard oklch()");
    assert!((a.0.l - 0.77).abs() < 1e-4);
    assert!((a.0.c - 0.14).abs() < 1e-4);
    assert!((a.0.h - 220.0).abs() < 1e-3);

    // Percentage lightness, uppercase wrapper, deg suffix, commas, bare triple, negative hue wrap.
    let b = parse_oklch("  OKLCH(77% 0.14 220deg) ").expect("percentage + deg");
    assert!((b.0.l - 0.77).abs() < 1e-4);
    assert!((b.0.c - 0.14).abs() < 1e-4);
    assert!((b.0.h - 220.0).abs() < 1e-3);

    let c = parse_oklch("oklch(0.77, 0.14, -40)").expect("commas + negative hue");
    assert!((c.0.h - 320.0).abs() < 1e-3);

    let d = parse_oklch("0.77 0.14 220").expect("bare triple");
    assert!((d.0.l - 0.77).abs() < 1e-4);
    assert!((d.0.c - 0.14).abs() < 1e-4);
    assert!((d.0.h - 220.0).abs() < 1e-3);

    let e = parse_color("77% 0.14 220").expect("auto bare percentage oklch");
    assert!((e.0.l - 0.77).abs() < 1e-4);

    // Invalid rejections.
    for bad in [
        "",
        "oklch()",
        "oklch(0.5 0.1)",
        "oklch(0.5 0.1 200 1)",
        "oklch(0.5 0.1 200",
        "0.5 0.1 200)",
        "oklch(-0.1 0.1 200)",
        "oklch(1.1 0.1 200)",
        "oklch(101% 0.1 200)",
        "oklch(0.5 -0.02 200)",
        "oklch(0.5 0.8 200)",
        "oklch(NaN 0.1 200)",
        "oklch(inf 0.1 200)",
        "oklch(abc 0.1 200)",
    ] {
        assert!(
            parse_oklch(bad).is_none(),
            "expected parse_oklch({bad:?}) to be rejected"
        );
    }

    // Format -> parse round-trip accuracy within 1 sRGB step across interior gamut colors
    // and common studio/UI hex values (pure sRGB cube corners like (0,0,255) hit a known
    // chroma-search sensitivity in upstream `morf_theme::Oklch::to_linear_srgb` when hue is
    // quantized to decimal text).
    let mut samples: Vec<[u8; 3]> = vec![
        [0x00, 0x00, 0x00],
        [0x1F, 0x1F, 0x1F],
        [0x24, 0x24, 0x24],
        [0x43, 0xC5, 0xEF],
        [0x3B, 0x82, 0xF6],
        [0x10, 0xB9, 0x81],
        [0xEF, 0x44, 0x44],
        [0xF5, 0x9E, 0x0B],
        [0x8B, 0x5C, 0xF6],
        [0x80, 0x80, 0x80],
        [0xFF, 0xFF, 0xFF],
    ];
    for r in [32u8, 96, 160, 224] {
        for g in [32u8, 96, 160, 224] {
            for b in [32u8, 96, 160, 224] {
                samples.push([r, g, b]);
            }
        }
    }
    let mut max_err = 0u8;
    for [r, g, b] in samples {
        let src = Color::from_rgba8(r, g, b, 255);
        let formatted = format_oklch(src);
        assert_eq!(format_color(src, ColorFormat::Oklch), formatted);
        let rt = parse_oklch(&formatted).expect("formatted oklch must parse");
        let rt_rgba = rt.to_srgb_rgba8();
        for (x, y) in [r, g, b].into_iter().zip(rt_rgba[..3].iter().copied()) {
            let err = x.abs_diff(y);
            max_err = max_err.max(err);
            assert!(
                err <= 1,
                "OKLCH round-trip for ({r},{g},{b}) via {formatted:?} gave {rt_rgba:?} (err={err})"
            );
        }
    }
    assert!(max_err <= 1);
}

#[test]
fn color_swatch_row_has_no_inline_hex_and_toggles_popup_on_click() {
    let t = Tokens::studio();
    let mut color = Color::from_rgba8(0x24, 0x24, 0x24, 255);
    let mut b = Bench::new((360.0, 320.0));

    // Initial closed frame: row displays "Accent" with zero '#' hex text and no popup.
    let (_, texts) = step_input(&mut b, Input::default(), &t, "accent", "Accent", &mut color);
    assert!(
        texts.iter().all(|s| !s.contains('#')),
        "swatch row must not display raw hex clutter: {texts:?}"
    );
    assert!(
        texts.iter().any(|s| s == "Accent"),
        "swatch row must display its label: {texts:?}"
    );
    assert!(
        b.ui.rect("accent::popup").is_none(),
        "popup must start closed"
    );

    // Click swatch -> popup opens.
    let swatch_pt = centre(b.rect("accent::swatch"));
    click_at(&mut b, swatch_pt, &t, "accent", "Accent", &mut color);
    assert!(
        b.ui.rect("accent::popup").is_some(),
        "clicking swatch must open popup"
    );
    assert!(
        b.ui.rect("accent::picker::lc").is_some(),
        "popup must include OKLCH pad"
    );
    assert!(
        b.ui.rect("accent::input").is_some(),
        "popup must include live text input"
    );

    // Click swatch again -> popup closes.
    click_at(&mut b, swatch_pt, &t, "accent", "Accent", &mut color);
    assert!(
        b.ui.rect("accent::popup").is_none(),
        "clicking swatch while open must close popup"
    );

    // Open again, then click outside -> popup closes.
    click_at(&mut b, swatch_pt, &t, "accent", "Accent", &mut color);
    assert!(b.ui.rect("accent::popup").is_some());
    click_at(
        &mut b,
        Vec2::new(340.0, 300.0),
        &t,
        "accent",
        "Accent",
        &mut color,
    );
    assert!(
        b.ui.rect("accent::popup").is_none(),
        "clicking outside must dismiss popup"
    );
}

#[test]
fn color_picker_popup_live_hex_and_oklch_entry_and_escape_dismiss() {
    let t = Tokens::studio();
    let mut color = Color::from_rgba8(0x20, 0x40, 0x60, 255);
    let mut b = Bench::new((360.0, 320.0));
    let accel = Mods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        ..Mods::default()
    };
    let select_all = || Input {
        keys: vec![KeyPress {
            key: Key::Char('a'),
            mods: accel,
        }],
        ..Input::default()
    };
    let typed = |s: &str| Input {
        text: s.to_owned(),
        ..Input::default()
    };

    // Open popup.
    step_input(&mut b, Input::default(), &t, "bg", "Background", &mut color);
    let swatch_pt = centre(b.rect("bg::swatch"));
    click_at(&mut b, swatch_pt, &t, "bg", "Background", &mut color);
    assert!(b.ui.rect("bg::popup").is_some());

    // Focus input, select all, type Hex live.
    let input_pt = centre(b.rect("bg::input"));
    click_at(&mut b, input_pt, &t, "bg", "Background", &mut color);
    step_input(&mut b, select_all(), &t, "bg", "Background", &mut color);
    let (ch, _) = step_input(&mut b, typed("#43C5EF"), &t, "bg", "Background", &mut color);
    assert!(ch, "typing valid Hex must mutate color live");
    assert_eq!(color.to_srgb_rgba8(), [0x43, 0xC5, 0xEF, 255]);

    // Invalid input does not corrupt color and shows error caption.
    step_input(&mut b, select_all(), &t, "bg", "Background", &mut color);
    let (_, bad_texts) = step_input(
        &mut b,
        typed("not-valid"),
        &t,
        "bg",
        "Background",
        &mut color,
    );
    assert_eq!(
        color.to_srgb_rgba8(),
        [0x43, 0xC5, 0xEF, 255],
        "invalid entry must preserve last valid color"
    );
    assert!(
        bad_texts.iter().any(|s| s.contains("Invalid")),
        "invalid entry should surface feedback: {bad_texts:?}"
    );

    // Type OKLCH directly (bidirectional parsing even while Hex tab is active).
    step_input(&mut b, select_all(), &t, "bg", "Background", &mut color);
    let (ch_ok, _) = step_input(
        &mut b,
        typed("oklch(77% 0.14 220)"),
        &t,
        "bg",
        "Background",
        &mut color,
    );
    assert!(ch_ok, "typing valid OKLCH must mutate color live");
    assert!((color.0.l - 0.77).abs() < 1e-3);
    assert!((color.0.c - 0.14).abs() < 1e-3);
    assert!((color.0.h - 220.0).abs() < 0.2);

    // Toggle format tabs cleanly.
    let oklch_pt = centre(b.rect("bg::fmt::oklch"));
    click_at(&mut b, oklch_pt, &t, "bg", "Background", &mut color);
    let hex_pt = centre(b.rect("bg::fmt::hex"));
    click_at(&mut b, hex_pt, &t, "bg", "Background", &mut color);
    assert!(
        b.ui.rect("bg::popup").is_some(),
        "clicking format tabs must keep popup open"
    );

    // Escape dismisses popup cleanly.
    step_input(
        &mut b,
        Input {
            keys: vec![KeyPress {
                key: Key::Escape,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        &t,
        "bg",
        "Background",
        &mut color,
    );
    assert!(
        b.ui.rect("bg::popup").is_none(),
        "Escape must dismiss color picker popup"
    );
}
