//! Studio faces for labels, headings and brand marks. An optional build-time
//! `MORF_STUDIO_FONT_DIR` supplies Body.ttf, Head.ttf and Brand.ttf. The bundled
//! Google Sans Flex faces remain available for missing glyphs and standalone
//! builds. Geist Mono and Pixel keep their dedicated technical roles.
//! See the individual licenses in `assets/` for the bundled open fonts.

use std::sync::LazyLock;

use morf::prelude::Color;
use morf::{Font, Ui};
use morf_kit::{Faces, Radii, Style, ThemeSpec, Tokens, tokens_from_style};

const BODY_FALLBACK: &[u8] = include_bytes!("../assets/GoogleSansFlex-Body.ttf");
const HEAD_FALLBACK: &[u8] = include_bytes!("../assets/GoogleSansFlex-Head.ttf");
const BRAND_FALLBACK: &[u8] = include_bytes!("../assets/GoogleSansFlex-Brand.ttf");

#[cfg(studio_font_override)]
mod primary {
    pub const SANS_BODY: &[u8] = include_bytes!(concat!(env!("MORF_STUDIO_FONT_DIR"), "/Body.ttf"));
    pub const SANS_HEAD: &[u8] = include_bytes!(concat!(env!("MORF_STUDIO_FONT_DIR"), "/Head.ttf"));
    pub const SANS_BRAND: &[u8] =
        include_bytes!(concat!(env!("MORF_STUDIO_FONT_DIR"), "/Brand.ttf"));
}

#[cfg(not(studio_font_override))]
mod primary {
    pub const SANS_BODY: &[u8] = super::BODY_FALLBACK;
    pub const SANS_HEAD: &[u8] = super::HEAD_FALLBACK;
    pub const SANS_BRAND: &[u8] = super::BRAND_FALLBACK;
}

pub use primary::{SANS_BODY, SANS_BRAND, SANS_HEAD};

fn studio_face(role: &str, bytes: &[u8], fallback: &[u8]) -> Font {
    let base = Font::from_bytes(format!("Google Sans Flex {role}"), fallback)
        .expect("bundled fallback face parses");
    if cfg!(studio_font_override) {
        Font::from_bytes(format!("Studio {role}"), bytes)
            .expect("configured studio face parses")
            .with_fallback(&base)
    } else {
        base
    }
}

/// Geist Mono Regular face bytes (SIL OFL 1.1).
pub const MONO_REGULAR: &[u8] = include_bytes!("../assets/GeistMono-Regular.ttf");
/// Geist Mono SemiBold face bytes (SIL OFL 1.1).
pub const MONO_SEMIBOLD: &[u8] = include_bytes!("../assets/GeistMono-SemiBold.ttf");
/// Geist Pixel Square face bytes (SIL OFL 1.1).
pub const PIXEL_SQUARE: &[u8] = include_bytes!("../assets/GeistPixel-Square.ttf");

/// Returns the cached studio body face.
#[must_use]
pub fn sans_body() -> Font {
    static FONT: LazyLock<Font> = LazyLock::new(|| studio_face("Body", SANS_BODY, BODY_FALLBACK));
    FONT.clone()
}

/// Returns the cached studio head face.
#[must_use]
pub fn sans_head() -> Font {
    static FONT: LazyLock<Font> = LazyLock::new(|| studio_face("Head", SANS_HEAD, HEAD_FALLBACK));
    FONT.clone()
}

/// Returns the cached studio brand face.
#[must_use]
pub fn sans_brand() -> Font {
    static FONT: LazyLock<Font> =
        LazyLock::new(|| studio_face("Brand", SANS_BRAND, BRAND_FALLBACK));
    FONT.clone()
}

/// Returns the bundled Geist Mono Regular face (parsed once and cached).
#[must_use]
pub fn mono_regular() -> Font {
    static FONT: LazyLock<Font> = LazyLock::new(|| {
        Font::from_bytes("Geist Mono", MONO_REGULAR)
            .expect("bundled Geist Mono Regular face parses")
    });
    FONT.clone()
}

/// Returns the bundled Geist Mono SemiBold face (parsed once and cached).
#[must_use]
pub fn mono_semibold() -> Font {
    static FONT: LazyLock<Font> = LazyLock::new(|| {
        Font::from_bytes("Geist Mono SemiBold", MONO_SEMIBOLD)
            .expect("bundled Geist Mono SemiBold face parses")
    });
    FONT.clone()
}

/// Returns the bundled Geist Pixel Square face (parsed once and cached).
#[must_use]
pub fn pixel_square() -> Font {
    static FONT: LazyLock<Font> = LazyLock::new(|| {
        Font::from_bytes("Geist Pixel Square", PIXEL_SQUARE)
            .expect("bundled Geist Pixel Square face parses")
    });
    FONT.clone()
}

/// Builds a [`Faces`] table populated with the unified studio faces (`Body`, `Head`, `Brand`,
/// and `Mono`). Icon and music slots remain `None` so callers supply their own symbol fonts.
#[must_use]
pub fn studio_faces() -> Faces {
    Faces {
        body: Some(sans_body()),
        mono: Some(mono_regular()),
        head: Some(sans_head()),
        brand: Some(sans_brand()),
        icons: None,
        music: None,
    }
}

/// Sets the studio body face as `ui`'s default font when none is already set.
pub fn use_studio_fonts(ui: &mut Ui) {
    if ui.default_font().is_none() {
        ui.set_default_font(sans_body());
    }
}

/// Installs the unified studio faces (`Body`, `Head`, `Brand`, and `Mono`) onto `tokens.fonts`,
/// preserving any existing `icons` or `music` font slots.
pub fn apply_studio_fonts(tokens: &mut Tokens) {
    let faces = studio_faces();
    tokens.fonts.body = faces.body;
    tokens.fonts.mono = faces.mono;
    tokens.fonts.head = faces.head;
    tokens.fonts.brand = faces.brand;
}

/// The colours of the default look: Adobe Spectrum 2 dark, gray-50 ground and blue-900 accent.
#[must_use]
pub fn spectrum2_dark_spec() -> ThemeSpec {
    ThemeSpec::new(Color::from_rgb8(27, 27, 27), Color::from_rgb8(86, 129, 255))
}

/// [`spectrum2_dark_spec`] on a light ground.
#[must_use]
pub fn spectrum2_light_spec() -> ThemeSpec {
    ThemeSpec::new(
        Color::from_rgb8(233, 233, 233),
        Color::from_rgb8(59, 99, 251),
    )
}

/// The default look, [`spectrum2`] in [`spectrum2_dark_spec`].
#[must_use]
pub fn spectrum2_dark() -> Tokens {
    spectrum2(spectrum2_dark_spec())
}

/// The default look in the colours of `spec`: the studio faces, one for names and numbers, and
/// square corners.
#[must_use]
pub fn spectrum2(spec: ThemeSpec) -> Tokens {
    let mut t = tokens_from_style(&Style {
        spec,
        body_px: 12.0,
        radii: Radii {
            control: 0.0,
            panel: 0.0,
            pill: 0.0,
        },
        ..Style::STUDIO
    });
    apply_studio_fonts(&mut t);
    t.fonts.mono.clone_from(&t.fonts.body);
    t
}

/// Convenience helper that installs the unified studio default font on `ui` (if unset) and writes
/// the `Body`, `Head`, `Brand`, and `Mono` slots into `tokens.fonts` (preserving icons and music).
pub fn register_studio_fonts(ui: &mut Ui, tokens: &mut Tokens) {
    use_studio_fonts(ui);
    apply_studio_fonts(tokens);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn repeated_studio_font_calls_share_cached_face_and_metrics() {
        type FontGetter = fn() -> Font;
        let getters: [(&str, FontGetter); 6] = [
            ("sans_body", sans_body),
            ("sans_head", sans_head),
            ("sans_brand", sans_brand),
            ("mono_regular", mono_regular),
            ("mono_semibold", mono_semibold),
            ("pixel_square", pixel_square),
        ];

        for (label, get_font) in getters {
            let first = get_font();
            let second = get_font();
            assert_eq!(first, second, "{label} calls must produce equal Fonts");

            let face_a = first.face.as_ref().expect("first face parsed");
            let face_b = second.face.as_ref().expect("second face parsed");
            assert!(
                Arc::ptr_eq(face_a, face_b),
                "{label} must reuse the cached FontFace Arc"
            );
            assert!(
                Arc::ptr_eq(&first.family, &second.family),
                "{label} must reuse the cached family Arc"
            );

            let metrics_a = first.measure("Studio -6.0 dB", 12.0, &[]);
            let metrics_b = second.measure("Studio -6.0 dB", 12.0, &[]);
            assert_eq!(
                metrics_a, metrics_b,
                "{label} must report identical text metrics across calls"
            );
            assert!(
                metrics_a.w > 0.0 && metrics_a.h > 0.0,
                "{label} must measure non-empty glyph bounds"
            );
        }

        let faces = studio_faces();
        for (slot, expected) in [
            (&faces.body, sans_body()),
            (&faces.mono, mono_regular()),
            (&faces.head, sans_head()),
            (&faces.brand, sans_brand()),
        ] {
            let slot_face = slot.as_ref().expect("slot").face.as_ref().expect("face");
            let expected_face = expected.face.as_ref().expect("expected face");
            assert!(Arc::ptr_eq(slot_face, expected_face));
        }
    }

    #[test]
    fn all_bundled_studio_fonts_parse_and_populate_faces() {
        let _ = sans_body();
        let _ = sans_head();
        let _ = sans_brand();
        let _ = mono_regular();
        let _ = mono_semibold();
        let _ = pixel_square();

        let faces = studio_faces();
        assert!(faces.body.is_some());
        assert!(faces.head.is_some());
        assert!(faces.brand.is_some());
        assert!(faces.mono.is_some());
        assert!(faces.icons.is_none());
        assert!(faces.music.is_none());
    }

    #[test]
    fn register_studio_fonts_sets_default_once_and_preserves_icons() {
        let mut ui = Ui::default();
        let mut tokens = Tokens::studio();
        let custom_icon = pixel_square();
        tokens.fonts.icons = Some(custom_icon.clone());

        register_studio_fonts(&mut ui, &mut tokens);
        assert!(ui.default_font().is_some());
        assert_eq!(ui.default_font(), tokens.fonts.body.as_ref());
        assert!(tokens.fonts.head.is_some());
        assert!(tokens.fonts.brand.is_some());
        assert!(tokens.fonts.mono.is_some());
        assert_eq!(tokens.fonts.icons.as_ref(), Some(&custom_icon));

        // Calling again must not overwrite an already-configured default font.
        let other = mono_semibold();
        ui.set_default_font(other.clone());
        use_studio_fonts(&mut ui);
        assert_eq!(ui.default_font(), Some(&other));
    }

    #[cfg(studio_font_override)]
    #[test]
    fn studio_faces_set_labels_directly_and_keep_fallback_coverage() {
        for font in [sans_body(), sans_head(), sans_brand()] {
            let face = font.face.as_ref().unwrap();
            assert!(
                "Stereo 128 Hz −6.0 dB"
                    .chars()
                    .all(|ch| face.glyph_index(ch).is_some())
            );
            assert!(
                face.fallbacks()
                    .iter()
                    .any(|f| f.glyph_index('Ø').is_some())
            );
        }
    }

    #[cfg(studio_font_override)]
    #[test]
    fn studio_faces_shape_opentype_calt_and_ss03_interlocks() {
        let brand = sans_brand();
        let face = brand.face.as_ref().expect("brand face parsed");
        let shaped_ids = |text: &str, feats: &[([u8; 4], bool)]| -> Vec<u16> {
            face.shape_text_with_features(text, 24.0, &[], feats)
                .iter()
                .map(|g| g.glyph_id)
                .collect()
        };
        let raw_ids = |text: &str| -> Vec<u16> { text.chars().map(|c| face.glyph_id(c)).collect() };

        // `calt` (default on) joins `MA` and substitutes ALL-CAPS `A` while leaving mixed-case neutral.
        assert_ne!(shaped_ids("MATARI", &[]), raw_ids("MATARI"));
        assert_eq!(shaped_ids("Kola", &[(*b"ss03", true)]), raw_ids("Kola"));

        // `ss03` activates pair interlocks (`KO`, `AT`, `LA`, `RA`, `FF`) compared to plain `calt`.
        let ss03 = &[(*b"calt", true), (*b"ss03", true)];
        for word in ["KO", "FLAT", "SOLAR", "CRAFT", "OFF"] {
            assert_ne!(
                shaped_ids(word, ss03),
                shaped_ids(word, &[]),
                "expected ss03 to alter shaping for {word}"
            );
            // Measured width with features must match shaped glyph advance exactly.
            let measured = face.measure_text_width_with_features(word, 24.0, &[], ss03);
            let shaped = face.shape_text_with_features(word, 24.0, &[], ss03);
            let shaped_w = shaped.last().map_or(0.0, |g| g.x_offset + g.x_advance);
            assert!(
                (measured - shaped_w).abs() < 1e-3,
                "{word}: measured={measured} != shaped={shaped_w}"
            );
        }

        // `rclt` (default on) vertically centers colons between digits on `Body`.
        let body = sans_body();
        let body_face = body.face.as_ref().expect("body face parsed");
        let time_default: Vec<u16> = body_face
            .shape_text("02:48", 16.0, &[])
            .iter()
            .map(|g| g.glyph_id)
            .collect();
        let time_no_rclt: Vec<u16> = body_face
            .shape_text_with_features("02:48", 16.0, &[], &[(*b"rclt", false)])
            .iter()
            .map(|g| g.glyph_id)
            .collect();
        assert_ne!(time_default[2], time_no_rclt[2]);
    }

    #[test]
    fn bundled_studio_fonts_cover_required_symbols() {
        fn has_all_glyphs(font: &Font, symbols: &[char], label: &str) {
            let face = font.face.as_ref().expect("font face parsed");
            for &ch in symbols {
                assert!(
                    face.faces()
                        .any(|candidate| candidate.glyph_index(ch).is_some()),
                    "{label} is missing required glyph '{ch}' (U+{:04X})",
                    u32::from(ch)
                );
            }
        }

        // Studio symbols present in upstream Google Sans Flex variable source.
        // (`Δ` U+0394, `→` U+2192, and `∞` U+221E are absent in the upstream Google Sans Flex font.)
        let sans_required = [
            'µ', '•', '±', '°', '×', '—', '–', 'Ø', '−', '≈', '≠', '≤', '≥', '÷', '√', '…', '·',
        ];
        has_all_glyphs(&sans_body(), &sans_required, "Studio Body");
        has_all_glyphs(&sans_head(), &sans_required, "Studio Head");
        has_all_glyphs(&sans_brand(), &sans_required, "Studio Brand");

        // Studio symbols present in upstream Geist Mono source.
        // (`Δ` U+0394 is absent in upstream Geist Mono.)
        let mono_required = [
            'µ', '→', '•', '±', '°', '×', '—', '–', 'Ø', '∞', '−', '≈', '≠', '≤', '≥', '÷', '√',
            '…', '·',
        ];
        has_all_glyphs(&mono_regular(), &mono_required, "GeistMono-Regular");
        has_all_glyphs(&mono_semibold(), &mono_required, "GeistMono-SemiBold");
    }
}
