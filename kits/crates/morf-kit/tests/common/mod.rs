//! Shared fixtures for the music-art tests: a one-glyph SMuFL face and a staff of shapes.
#![allow(dead_code, unreachable_pub)]

use morf::prelude::Font;
use morf_kit::{Ink, Shape, Tokens, Tone};

/// Bravura's units per em and ascent (= descent): SMuFL faces sit two em above and below the baseline.
pub const UPM: i16 = 1000;
pub const ASCENT: i16 = 2012;
/// `noteheadBlack`'s SMuFL box, 0..1.18 by -0.5..0.5 staff spaces at 250 units each: `[x0, y0, x1, y1]`, y up.
pub const HEAD: [i16; 4] = [0, -125, 295, 125];
pub const NOTEHEAD: char = '\u{E0A4}';

/// A TrueType face mapping [`NOTEHEAD`] to an octagon with exactly the box [`HEAD`].
#[must_use]
pub fn music_face() -> Font {
    let [x0, y0, x1, y1] = HEAD;
    let (cx, q) = ((x0 + x1) / 2, (x1 - x0) / 8);
    let pts: [(i16, i16); 8] = [
        (x0, 0),
        (x0 + q, y0 + 40),
        (cx, y0),
        (x1 - q, y0 + 40),
        (x1, 0),
        (x1 - q, y1 - 40),
        (cx, y1),
        (x0 + q, y1 - 40),
    ];
    let mut g = Vec::new();
    for v in [1i16, x0, y0, x1, y1] {
        g.extend_from_slice(&v.to_be_bytes());
    }
    g.extend_from_slice(&7u16.to_be_bytes());
    g.extend_from_slice(&0u16.to_be_bytes());
    g.extend([1u8; 8]);
    let (mut px, mut py) = (0i16, 0i16);
    for p in &pts {
        g.extend_from_slice(&(p.0 - px).to_be_bytes());
        px = p.0;
    }
    for p in &pts {
        g.extend_from_slice(&(p.1 - py).to_be_bytes());
        py = p.1;
    }
    while g.len() % 4 != 0 {
        g.push(0);
    }
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&UPM.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&ASCENT.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-ASCENT).to_be_bytes());
    hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
    maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
    for adv in [500u16, 295] {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }
    let mut sub = Vec::new();
    for v in [12u16, 0] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [28u32, 0, 1, NOTEHEAD as u32, NOTEHEAD as u32, 1] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);
    let loca: Vec<u8> = [0u32, 0, g.len() as u32]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect();
    let mut tables = vec![
        (*b"cmap", cmap),
        (*b"glyf", g),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
    ];
    let (mut out, mut off) = (Vec::new(), 12 + tables.len() * 16);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    for v in [tables.len() as u16, 64, 2, 48] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for (tag, data) in &mut tables {
        while data.len() % 4 != 0 {
            data.push(0);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(off as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        off += data.len();
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
    }
    Font::from_bytes("Music", &out).expect("music face")
}

/// Tokens with the music face set.
#[must_use]
pub fn music_tokens() -> Tokens {
    let mut t = Tokens::default();
    t.fonts.music = Some(music_face());
    t
}

/// A staff in view units (a staff space is 1, the em 4): five lines `len` long from y = `top`, and a
/// notehead at each `(x, staff position)` (0 the top line, 1 the next space down, … 8 the bottom line).
#[must_use]
pub fn staff(len: f32, top: f32, heads: &[(f32, f32)], ink: Ink) -> Vec<Shape> {
    let mut v: Vec<Shape> = (0..5)
        .map(|k| Shape::Line {
            pts: vec![(0.0, top + k as f32), (len, top + k as f32)],
            width: 0.13,
            closed: false,
            ink: Tone::Ink.into(),
            alpha: 1.0,
        })
        .collect();
    v.extend(heads.iter().map(|&(x, pos)| Shape::Glyph {
        ch: NOTEHEAD,
        at: (x, top + pos * 0.5),
        em: 4.0,
        ink,
    }));
    v
}
