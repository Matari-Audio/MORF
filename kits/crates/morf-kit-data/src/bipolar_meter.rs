//! A horizontal meter for a signed value: stereo correlation, balance, gain change.

use morf::geometry::{ColorStop, Point, Rect};
use morf::prelude::{Color, El};
use morf::raw::{CanvasKey, Draw, Gradient, Paint, Path, canvas_keyed};
use morf_kit::paint::solid;
use morf_kit::{Tokens, Tone};

/// A bar that fills from its centre to `value` (`-1..=1`, +1 on the right).
#[derive(Clone, Copy, Debug)]
pub struct BipolarMeter {
    value: f32,
    held: Option<f32>,
    track: Color,
    ink: Color,
    mark: Color,
    above: Color,
    below: Color,
    line: f32,
}

impl BipolarMeter {
    /// A meter themed from `t`: accent above zero, danger below.
    #[must_use]
    pub fn from_tokens(t: &Tokens, value: f32) -> Self {
        Self {
            value,
            held: None,
            track: t.tone(Tone::Well),
            ink: t.tone(Tone::Ink),
            mark: t.tone(Tone::Dim),
            above: t.tone(Tone::Accent),
            below: t.tone(Tone::Danger),
            line: t.stroke.regular,
        }
    }

    /// Marks an extreme the value has left, such as its held minimum.
    #[must_use]
    pub fn held(mut self, held: Option<f32>) -> Self {
        self.held = held;
        self
    }

    /// The fill's colours above and below zero.
    #[must_use]
    pub fn colors(mut self, above: Color, below: Color) -> Self {
        (self.above, self.below) = (above, below);
        self
    }

    fn key(&self) -> u64 {
        CanvasKey::new(0x4249_504D)
            .f32(self.value)
            .f32(self.held.unwrap_or(f32::NAN))
            .color(self.track)
            .color(self.ink)
            .color(self.mark)
            .color(self.above)
            .color(self.below)
            .f32(self.line)
            .finish()
    }

    /// The meter, as large as its slot.
    #[must_use]
    pub fn el(self) -> El {
        canvas_keyed(self.key(), move |b| {
            self.draw(Rect {
                x: b.x,
                y: b.y,
                w: b.w,
                h: b.h,
            })
        })
    }

    fn draw(self, r: Rect) -> Vec<Draw> {
        let x = |v: f32| r.x + 0.5 * r.w * (1.0 + v.clamp(-1.0, 1.0));
        let square = |slot: Rect| {
            let mut path = Path::new();
            path.rect(slot);
            path
        };
        let post = |v: f32, inset: f32, w: f32, ink| {
            let slot = Rect {
                // Whole inside the bar at both ends.
                x: (x(v) - 0.5 * w).clamp(r.x, (r.x + r.w - w).max(r.x)),
                y: r.y + inset,
                w,
                h: r.h - 2.0 * inset,
            };
            Draw::fill(square(slot), solid(ink))
        };
        let (zero, at) = (x(0.0), x(self.value));
        let color = if self.value < 0.0 {
            self.below
        } else {
            self.above
        };
        let stop = |offset, alpha| ColorStop {
            offset,
            rgba: color.with_alpha(alpha).to_linear_rgba().to_array(),
        };
        let bar = Rect {
            x: zero.min(at),
            w: (at - zero).abs(),
            ..r
        };
        let end = x(1_f32.copysign(self.value));
        let fill = Gradient::linear(
            Point::new(zero, r.y),
            Point::new(end, r.y),
            vec![stop(0.0, 0.25), stop(1.0, 1.0)],
        );
        let quarters = [-0.5, 0.5].map(|v| post(v, 0.35 * r.h, self.line, self.mark));
        let mut draws = vec![
            Draw::fill(square(r), solid(self.track)),
            Draw::fill(square(bar), Paint::Gradient(fill)),
        ];
        draws.extend(quarters);
        draws.push(post(0.0, 0.2 * r.h, self.line, self.mark));
        draws.extend(self.held.map(|v| post(v, 0.2 * r.h, self.line, self.below)));
        draws.push(post(self.value, 0.0, 2.0 * self.line, self.ink));
        draws
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_inside_its_slot_and_repaints_on_every_input() {
        let t = Tokens::studio();
        let slot = Rect {
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 16.0,
        };
        for value in [-2.0, -1.0, -0.3, 0.0, 0.7, 1.0, 2.0] {
            let m = BipolarMeter::from_tokens(&t, value).held(Some(-value));
            for draw in m.draw(slot) {
                let Draw::Fill { path, .. } = draw else {
                    panic!("only fills")
                };
                let b = path.bounds();
                assert!(b.x >= slot.x && b.x + b.w <= slot.x + slot.w + 1e-3);
                assert!(b.y >= slot.y && b.y + b.h <= slot.y + slot.h + 1e-3);
            }
            assert_ne!(m.key(), m.held(None).key());
            assert_ne!(
                m.key(),
                BipolarMeter {
                    value: value + 0.1,
                    ..m
                }
                .key()
            );
        }
    }
}
