//! Alone in its process: turning system fonts on is for good.

use morf_font::FontFace;

/// Text in a script the plugin's font lacks uses the computer's font, and draws real shapes.
#[test]
fn a_missing_script_comes_from_the_computer() {
    let Ok(bytes) = std::fs::read("/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf") else {
        return;
    };
    let face = FontFace::parse(&bytes).expect("font");
    let missing = |text: &str| {
        face.shape_text_with_fallbacks(text, 20.0, &[])
            .iter()
            .any(|(_, g)| g.glyph_id == 0)
    };
    // Each language only counts on a computer that has a font for it.
    let texts = [
        "\u{5E9}\u{5DC}\u{5D5}\u{5DD}",
        "\u{633}\u{644}\u{627}\u{645}",
        "\u{E44}\u{E17}\u{E22}",
        "\u{4E2D}\u{6587}",
    ];
    let before = texts.map(missing);
    morf_font::system::enable();
    let mut found = 0;
    for (text, was_missing) in texts.iter().zip(before) {
        if !was_missing || missing(text) {
            continue;
        }
        found += 1;
        let shaped = face.shape_text_with_fallbacks(text, 20.0, &[]);
        assert!(
            (face.measure_text_width(text, 20.0, &[])
                - shaped.iter().map(|(_, g)| g.x_advance).sum::<f32>())
            .abs()
                < 0.01
        );
        for (idx, glyph) in shaped {
            let from = face.face_at(idx);
            assert!(from.is_system());
            let hinted = from
                .outline_glyph_hinted(glyph.glyph_id, 14.0, &[])
                .expect("hinted");
            let plain = from.outline_glyph(glyph.glyph_id).expect("plain");
            assert!(!hinted.contours.is_empty() && !plain.contours.is_empty());
        }
    }
    eprintln!("{found} of {} scripts found", texts.len());
}
