//! Bidirectional Hex and OKLCH color parsing and formatting for the unified color picker.

use morf::prelude::Color;

/// Display/entry notation selected in the unified color picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorFormat {
    #[default]
    Hex,
    Oklch,
}

impl ColorFormat {
    /// Short human-readable label for compact format toggles.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hex => "Hex",
            Self::Oklch => "OKLCH",
        }
    }
}

/// Formats `color` as uppercase `#RRGGBB`.
#[must_use]
pub fn format_hex(color: Color) -> String {
    let [r, g, b, _] = color.to_srgb_rgba8();
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Formats `color` as CSS Color 4 `oklch(L C H)` with enough precision (`0.0001` L/C, `0.01°` H)
/// to round-trip back into sRGB within 1 channel step across the entire gamut, including deep shadows.
#[must_use]
pub fn format_oklch(color: Color) -> String {
    let o = color.0;
    let l = if o.l.is_finite() {
        o.l.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let c = if o.c.is_finite() {
        o.c.clamp(0.0, 0.5)
    } else {
        0.0
    };
    let h = if c < 1e-4 || !o.h.is_finite() {
        0.0
    } else {
        let wrapped = o.h.rem_euclid(360.0);
        if (wrapped - 360.0).abs() < 0.005 {
            0.0
        } else {
            wrapped
        }
    };
    format!("oklch({l:.4} {c:.4} {h:.2})")
}

/// Formats `color` in the requested [`ColorFormat`].
#[must_use]
pub fn format_color(color: Color, format: ColorFormat) -> String {
    match format {
        ColorFormat::Hex => format_hex(color),
        ColorFormat::Oklch => format_oklch(color),
    }
}

/// Parses a `#RRGGBB`, `RRGGBB`, `#RGB`, or `RGB` hex color string (case-insensitive).
/// Returns `None` for any invalid length, non-hex character, or extra prefix.
#[must_use]
pub fn parse_hex(input: &str) -> Option<Color> {
    let s = input.trim();
    let hex = s.strip_prefix('#').unwrap_or(s);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 => {
            let expand = |b: u8| -> Option<u8> {
                let d = char::from(b).to_digit(16)? as u8;
                Some(d * 17)
            };
            let bytes = hex.as_bytes();
            Some(Color::from_rgba8(
                expand(bytes[0])?,
                expand(bytes[1])?,
                expand(bytes[2])?,
                255,
            ))
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Color::from_rgba8(r, g, b, 255))
        }
        _ => None,
    }
}

/// Parses an OKLCH color string in any of the forms:
/// - `oklch(0.77 0.14 220)` (case-insensitive, optional commas, optional `deg` on hue)
/// - `oklch(77% 0.14 220)` (percentage lightness in `0%..=100%`)
/// - `0.77 0.14 220` or `77% 0.14 220` (bare triple)
#[must_use]
pub fn parse_oklch(input: &str) -> Option<Color> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("oklch(") {
        let inner = trimmed[6..].strip_suffix(')')?;
        inner.trim()
    } else if trimmed.contains('(') || trimmed.contains(')') {
        return None;
    } else {
        trimmed
    };
    let parts: Vec<&str> = body
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() != 3 {
        return None;
    }

    let l = if let Some(pct) = parts[0].strip_suffix('%') {
        let v: f32 = pct.parse().ok()?;
        if !v.is_finite() || !(0.0..=100.0).contains(&v) {
            return None;
        }
        v / 100.0
    } else {
        let v: f32 = parts[0].parse().ok()?;
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return None;
        }
        v
    };

    let c: f32 = parts[1].parse().ok()?;
    if !c.is_finite() || !(0.0..=0.5).contains(&c) {
        return None;
    }

    let h_raw = parts[2]
        .strip_suffix("deg")
        .or_else(|| parts[2].strip_suffix("DEG"))
        .unwrap_or(parts[2]);
    let h: f32 = h_raw.parse().ok()?;
    if !h.is_finite() {
        return None;
    }

    Some(Color::oklch(l, c, h.rem_euclid(360.0)))
}

/// Parses either a Hex color (`#43C5EF`, `43c5ef`, `#fff`) or an OKLCH color
/// (`oklch(0.77 0.14 220)`, `oklch(77% 0.14 220)`, `0.77 0.14 220`).
#[must_use]
pub fn parse_color(input: &str) -> Option<Color> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('#') {
        return parse_hex(trimmed);
    }
    parse_hex(trimmed).or_else(|| parse_oklch(trimmed))
}
