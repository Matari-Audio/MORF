//! A horizontal meter for a signed value: stereo correlation, balance, gain change.

use morf::geometry::{ColorStop, Point, Rect};
use morf::prelude::{Align, Color, El, Font, IntoEl, Len, row, spacer, stack, text};
use morf::raw::{CanvasKey, Draw, Gradient, Paint, Path, canvas_keyed};
use morf_kit::paint::solid;
use morf_kit::{Face, Tokens, Tone};

#[derive(Clone, Copy, Debug)]
struct BipolarBar {
    value: f32,
    held: Option<f32>,
    track: Color,
    ink: Color,
    mark: Color,
    above: Color,
    below: Color,
    line: f32,
}

impl BipolarBar {
    fn key(self) -> u64 {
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
        let mut draws = Vec::with_capacity(7);
        draws.push(Draw::fill(square(r), solid(self.track)));
        draws.push(Draw::fill(square(bar), Paint::Gradient(fill)));
        draws.extend(quarters);
        draws.push(post(0.0, 0.2 * r.h, self.line, self.mark));
        draws.extend(self.held.map(|v| post(v, 0.2 * r.h, self.line, self.below)));
        draws.push(post(self.value, 0.0, 2.0 * self.line, self.ink));
        draws
    }
}

/// A bar that fills from its centre to `value` (`-1..=1`, +1 on the right), with optional
/// left/right scale end labels and a centred formatted readout.
#[derive(Clone, Debug)]
pub struct BipolarMeter {
    bar: BipolarBar,
    labels: Option<(String, String)>,
    readout: Option<String>,
    label_size: f32,
    label_pad: f32,
    label_font: Option<Font>,
}

impl BipolarMeter {
    /// A meter themed from `t`: accent above zero, danger below.
    #[must_use]
    pub fn from_tokens(t: &Tokens, value: f32) -> Self {
        Self {
            bar: BipolarBar {
                value,
                held: None,
                track: t.tone(Tone::Well),
                ink: t.tone(Tone::Ink),
                mark: t.tone(Tone::Dim),
                above: t.tone(Tone::Accent),
                below: t.tone(Tone::Danger),
                line: t.stroke.regular,
            },
            labels: None,
            readout: None,
            label_size: t.text.micro,
            label_pad: t.space.xs,
            label_font: t.fonts.get(Face::Mono).cloned(),
        }
    }

    /// Marks an extreme the value has left, such as its held minimum.
    #[must_use]
    pub fn held(mut self, held: Option<f32>) -> Self {
        self.bar.held = held;
        self
    }

    /// The fill's colours above and below zero.
    #[must_use]
    pub fn colors(mut self, above: Color, below: Color) -> Self {
        (self.bar.above, self.bar.below) = (above, below);
        self
    }

    /// Optional left and right end labels overlaid inside the bar (for example `"-1"` and `"+1"`,
    /// or `"L"` and `"R"`).
    #[must_use]
    pub fn labels(mut self, left: impl Into<String>, right: impl Into<String>) -> Self {
        self.labels = Some((left.into(), right.into()));
        self
    }

    /// Optional formatted numeric readout overlaid in the centre of the bar (for example `"+0.84"`).
    #[must_use]
    pub fn readout(mut self, text: impl Into<String>) -> Self {
        self.readout = Some(text.into());
        self
    }

    #[cfg(test)]
    fn key(&self) -> u64 {
        self.bar.key()
    }

    /// The meter, filling its slot by default.
    #[must_use]
    pub fn el(self) -> El {
        let Self {
            bar,
            labels,
            readout,
            label_size,
            label_pad,
            label_font,
        } = self;
        let ink = bar.ink;

        let bar_el = canvas_keyed(bar.key(), move |b| {
            bar.draw(Rect {
                x: b.x,
                y: b.y,
                w: b.w,
                h: b.h,
            })
        });

        if labels.is_none() && readout.is_none() {
            return bar_el.w(Len::Fill).h(Len::Fill);
        }

        let make_text = |s: String| {
            let mut el = text(s).text_size(label_size).fill(ink).lines(1).fixed();
            if let Some(f) = &label_font {
                el = el.font(f.clone());
            }
            el
        };

        let mut items = Vec::with_capacity(5);
        match (labels, readout) {
            (Some((left, right)), Some(mid)) => {
                items.push(make_text(left));
                items.push(spacer());
                items.push(make_text(mid));
                items.push(spacer());
                items.push(make_text(right));
            }
            (Some((left, right)), None) => {
                items.push(make_text(left));
                items.push(spacer());
                items.push(make_text(right));
            }
            (None, Some(mid)) => {
                items.push(spacer());
                items.push(make_text(mid));
                items.push(spacer());
            }
            (None, None) => {}
        }

        let overlay = row(items)
            .align(Align::Center)
            .pad((label_pad, 0.0))
            .full()
            .clip()
            .pass_through();

        stack([bar_el.full().pass_through(), overlay])
            .clip()
            .w(Len::Fill)
            .h(Len::Fill)
    }

    /// Signed vertical meter aligned to the plot’s five-percent end margins.
    #[must_use]
    pub fn vertical_plot(self) -> El {
        let bar = self.bar;
        canvas_keyed(bar.key() ^ 0x565254, move |b| {
            let y = |v: f32| b.y + b.h * (0.50 - 0.45 * v.clamp(-1.0, 1.0));
            let rect = |x, y, w, h, col| {
                let mut p = Path::new();
                p.rect(Rect { x, y, w, h });
                Draw::fill(p, solid(col))
            };
            let v = y(bar.value);
            let z = y(0.0);
            let color = if bar.value < 0.0 {
                bar.below
            } else {
                bar.above
            };
            let mut draws = vec![
                rect(b.x, b.y, b.w, b.h, bar.track),
                rect(b.x, v.min(z), b.w, (v - z).abs(), color.with_alpha(0.68)),
            ];
            for n in [-3_i32, -2, -1, 1, 2, 3] {
                let w = if n.abs() == 2 { b.w * 0.45 } else { b.w * 0.22 };
                draws.push(rect(
                    b.x + (b.w - w) * 0.5,
                    y(n as f32 * 0.25).round(),
                    w,
                    1.0,
                    bar.mark.with_alpha(if n.abs() == 2 { 0.56 } else { 0.30 }),
                ));
            }
            if let Some(held) = bar.held {
                draws.push(rect(b.x, y(held), b.w, 1.0, bar.below));
            }
            draws
        })
        .full()
    }

    #[cfg(test)]
    fn draw(&self, r: Rect) -> Vec<Draw> {
        self.bar.draw(r)
    }
}

impl IntoEl for BipolarMeter {
    fn into_el(self) -> El {
        self.el()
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
            assert_ne!(m.key(), m.clone().held(None).key());
            assert_ne!(
                m.key(),
                BipolarMeter {
                    bar: BipolarBar {
                        value: value + 0.1,
                        ..m.bar
                    },
                    ..m.clone()
                }
                .key()
            );
        }
    }

    #[test]
    fn labels_and_readout_compose_overlay_without_changing_bare_mode() {
        let t = Tokens::studio();
        let bare = BipolarMeter::from_tokens(&t, 0.5).el();
        assert!(bare.children.is_empty(), "bare meter returns single canvas");

        let labeled = BipolarMeter::from_tokens(&t, 0.5)
            .labels("-1", "+1")
            .readout("+0.50")
            .el();
        assert_eq!(
            labeled.children.len(),
            2,
            "labeled meter wraps bar + overlay"
        );
    }
}
