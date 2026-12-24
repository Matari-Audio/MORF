//! The few marks kit chrome needs everywhere, drawn as strokes so they never depend on an icon font.

use morf::geometry::Point;
use morf::prelude::{Color, El};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};

use crate::paint::{solid, stroke};
use crate::tokens::Tokens;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Symbol {
    Power,
    Minus,
    Plus,
    Check,
    Left,
    Right,
    Down,
    Undo,
    Redo,
    Sliders,
    Cross,
}

/// Points along a circle about the middle of the unit box, from `from` to `to` degrees clockwise
/// from three o'clock.
fn arc(r: f32, from: f32, to: f32) -> Vec<(f32, f32)> {
    const STEPS: u8 = 20;
    (0..=STEPS)
        .map(|i| {
            let a = (from + (to - from) * f32::from(i) / f32::from(STEPS)).to_radians();
            (0.5 + r * a.cos(), 0.5 + r * a.sin())
        })
        .collect()
}

impl Symbol {
    /// The strokes, in a unit box.
    fn strokes(self) -> Vec<Vec<(f32, f32)>> {
        let mirrored = |s: Self| {
            let mut lines = s.strokes();
            lines.iter_mut().flatten().for_each(|p| p.0 = 1.0 - p.0);
            lines
        };
        match self {
            Self::Power => vec![arc(0.34, -55.0, 235.0), vec![(0.5, 0.12), (0.5, 0.48)]],
            Self::Minus => vec![vec![(0.2, 0.5), (0.8, 0.5)]],
            Self::Plus => vec![vec![(0.2, 0.5), (0.8, 0.5)], vec![(0.5, 0.2), (0.5, 0.8)]],
            Self::Check => vec![vec![(0.18, 0.52), (0.4, 0.74), (0.82, 0.28)]],
            Self::Cross => vec![
                vec![(0.24, 0.24), (0.76, 0.76)],
                vec![(0.76, 0.24), (0.24, 0.76)],
            ],
            Self::Left => mirrored(Self::Right),
            Self::Right => vec![vec![(0.38, 0.22), (0.66, 0.5), (0.38, 0.78)]],
            Self::Down => vec![vec![(0.22, 0.38), (0.5, 0.66), (0.78, 0.38)]],
            Self::Undo => vec![
                vec![
                    (0.16, 0.38),
                    (0.62, 0.38),
                    (0.8, 0.46),
                    (0.84, 0.6),
                    (0.76, 0.74),
                    (0.6, 0.8),
                    (0.4, 0.8),
                ],
                vec![(0.34, 0.2), (0.16, 0.38), (0.34, 0.56)],
            ],
            Self::Redo => mirrored(Self::Undo),
            Self::Sliders => [(0.24, 0.66), (0.5, 0.34), (0.76, 0.58)]
                .into_iter()
                .flat_map(|(y, x)| {
                    [
                        vec![(0.14, y), (0.86, y)],
                        vec![(x, y - 0.09), (x, y + 0.09)],
                    ]
                })
                .collect(),
        }
    }
}

/// `s` in `ink`, as big as an icon glyph.
#[must_use]
pub fn symbol(t: &Tokens, s: Symbol, ink: Color) -> El {
    let (side, width) = (t.size.icon, t.stroke.regular);
    let key = CanvasKey::new(0x7379_6d62)
        .of(&s)
        .color(ink)
        .f32(width)
        .finish();
    canvas_keyed(key, move |r| {
        s.strokes()
            .iter()
            .map(|line| {
                let pts: Vec<Point> = line
                    .iter()
                    .map(|&(x, y)| Point::new(r.x + x * r.w, r.y + y * r.h))
                    .collect();
                Draw::stroke(Path::polyline(&pts), solid(ink), stroke(width, true))
            })
            .collect()
    })
    .size(side, side)
    .fixed()
}

/// A small picture on a control: a [`Symbol`], or a glyph of the host's icon font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mark {
    Symbol(Symbol),
    Glyph(char),
}

impl From<Symbol> for Mark {
    fn from(s: Symbol) -> Self {
        Self::Symbol(s)
    }
}

impl From<char> for Mark {
    fn from(ch: char) -> Self {
        Self::Glyph(ch)
    }
}

impl Mark {
    #[must_use]
    pub fn el(self, t: &Tokens, ink: Color) -> El {
        match self {
            Self::Symbol(s) => symbol(t, s, ink),
            Self::Glyph(ch) => crate::glyph(t, ch, ink, t.size.icon),
        }
    }
}
