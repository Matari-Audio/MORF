//! Unified Studio Typography (SIL OFL 1.1):
//!
//! - **Google Sans Flex** (`assets/LICENSE-GoogleSansFlex.txt`) for body text, headings, and brand
//!   marks (sentence case across UI chrome).
//! - **Geist Mono** (`assets/LICENSE-Geist.txt`) for tabular numeric readouts, timestamps, meters,
//!   and technical labels.
//! - **Geist Pixel Square** (`assets/LICENSE-Geist.txt`) for compact retro/pixel badges and brand
//!   accents where crisp bitmap geometry is intended.
//!
//! Bundled alongside the legacy Barlow assets in `assets/` so existing callers remain unaffected.

use morf::prelude::Color;
use morf::{Font, Ui};
use morf_kit::{Faces, Radii, Style, ThemeSpec, Tokens, tokens_from_style};

/// Google Sans Flex body face bytes (SIL OFL 1.1).
pub const SANS_BODY: &[u8] = include_bytes!("../assets/GoogleSansFlex-Body.ttf");
/// Google Sans Flex heading face bytes (SIL OFL 1.1).
pub const SANS_HEAD: &[u8] = include_bytes!("../assets/GoogleSansFlex-Head.ttf");
/// Google Sans Flex brand face bytes (SIL OFL 1.1).
pub const SANS_BRAND: &[u8] = include_bytes!("../assets/GoogleSansFlex-Brand.ttf");
/// Geist Mono Regular face bytes (SIL OFL 1.1).
pub const MONO_REGULAR: &[u8] = include_bytes!("../assets/GeistMono-Regular.ttf");
/// Geist Mono SemiBold face bytes (SIL OFL 1.1).
pub const MONO_SEMIBOLD: &[u8] = include_bytes!("../assets/GeistMono-SemiBold.ttf");
/// Geist Pixel Square face bytes (SIL OFL 1.1).
pub const PIXEL_SQUARE: &[u8] = include_bytes!("../assets/GeistPixel-Square.ttf");

/// Parses the bundled Google Sans Flex body face.
#[must_use]
pub fn sans_body() -> Font {
    Font::from_bytes("Google Sans Flex Body", SANS_BODY)
        .expect("bundled Google Sans Flex Body face parses")
}

/// Parses the bundled Google Sans Flex heading face.
#[must_use]
pub fn sans_head() -> Font {
    Font::from_bytes("Google Sans Flex Head", SANS_HEAD)
        .expect("bundled Google Sans Flex Head face parses")
}

/// Parses the bundled Google Sans Flex brand face.
#[must_use]
pub fn sans_brand() -> Font {
    Font::from_bytes("Google Sans Flex Brand", SANS_BRAND)
        .expect("bundled Google Sans Flex Brand face parses")
}

/// Parses the bundled Geist Mono Regular face.
#[must_use]
pub fn mono_regular() -> Font {
    Font::from_bytes("Geist Mono", MONO_REGULAR).expect("bundled Geist Mono Regular face parses")
}

/// Parses the bundled Geist Mono SemiBold face.
#[must_use]
pub fn mono_semibold() -> Font {
    Font::from_bytes("Geist Mono SemiBold", MONO_SEMIBOLD)
        .expect("bundled Geist Mono SemiBold face parses")
}

/// Parses the bundled Geist Pixel Square face.
#[must_use]
pub fn pixel_square() -> Font {
    Font::from_bytes("Geist Pixel Square", PIXEL_SQUARE)
        .expect("bundled Geist Pixel Square face parses")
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

/// Sets the bundled Google Sans Flex body face as `ui`'s default font when none is already set.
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
    use super::*;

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

    #[test]
    fn bundled_studio_fonts_cover_required_symbols() {
        fn has_all_glyphs(font: &Font, symbols: &[char], label: &str) {
            let face = font.face.as_ref().expect("font face parsed");
            for &ch in symbols {
                assert!(
                    face.glyph_index(ch).is_some(),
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
        has_all_glyphs(&sans_body(), &sans_required, "GoogleSansFlex-Body");
        has_all_glyphs(&sans_head(), &sans_required, "GoogleSansFlex-Head");
        has_all_glyphs(&sans_brand(), &sans_required, "GoogleSansFlex-Brand");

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
