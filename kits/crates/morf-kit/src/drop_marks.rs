//! What a drag shows in a list: the line where the item lands, and an empty place to land in.

use morf::Id;
use morf::prelude::{A11y, Align, Axis, El, Justify, Rect, block, row};

use crate::{Face, Ink, Tokens, Tone, Type, ink_text};

/// The line at slot boundary `insertion` of `slots`, springing to where the item lands. `slots`
/// must not be empty.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn insertion_bar(
    t: &Tokens,
    axis: Axis,
    accent: Ink,
    rack_rect: Rect,
    slots: &[Rect],
    insertion: usize,
    gap: f32,
    spring_period_s: f32,
    spring_damping: f32,
) -> El {
    let color = t.color.ink(accent);
    let thickness = t.stroke.bold;
    let clamped = insertion.min(slots.len());
    let (x, y, w, h) = match axis {
        Axis::X => {
            let edge_x = if clamped == 0 {
                slots[0].x - gap * 0.5
            } else if clamped >= slots.len() {
                let last = slots[slots.len() - 1];
                last.x + last.w + gap * 0.5
            } else {
                let prev = slots[clamped - 1];
                let next = slots[clamped];
                (prev.x + prev.w + next.x) * 0.5
            };
            let top = slots[0].y;
            let height = slots
                .iter()
                .fold(0.0_f32, |acc, r| acc.max(r.h))
                .max(t.size.control);
            (
                edge_x - rack_rect.x - thickness * 0.5,
                top - rack_rect.y,
                thickness,
                height,
            )
        }
        Axis::Y => {
            let edge_y = if clamped == 0 {
                slots[0].y - gap * 0.5
            } else if clamped >= slots.len() {
                let last = slots[slots.len() - 1];
                last.y + last.h + gap * 0.5
            } else {
                let prev = slots[clamped - 1];
                let next = slots[clamped];
                (prev.y + prev.h + next.y) * 0.5
            };
            let left = slots[0].x;
            let width = slots
                .iter()
                .fold(0.0_f32, |acc, r| acc.max(r.w))
                .max(t.size.control);
            (
                left - rack_rect.x,
                edge_y - rack_rect.y - thickness * 0.5,
                width,
                thickness,
            )
        }
    };
    block(w, h)
        .radius(t.radius.pill)
        .fill(color)
        .overlay_at(x.max(0.0), y.max(0.0))
        .animate_layout_spring(spring_period_s, spring_damping)
}

/// An empty place to drop into, in the accent while `active`.
#[must_use]
pub fn drop_zone(
    t: &Tokens,
    id: impl Into<Id>,
    label: impl Into<String>,
    active: bool,
    axis: Axis,
    accent: Ink,
) -> El {
    let accent_color = t.color.ink(accent);
    let fill = if active {
        t.tone(Tone::Raised).mix(accent_color, 0.22)
    } else {
        t.tone(Tone::Surface).mix(t.tone(Tone::Well), 0.35)
    };
    let ink = if active {
        t.tone(Tone::Ink)
    } else {
        t.tone(Tone::Dim)
    };
    let label_str = label.into();
    let mut el = row([ink_text(t, label_str.clone(), Type::Caption, Face::Head, ink).lines(1)])
        .align(Align::Center)
        .justify(Justify::Center)
        .pad(t.space.s)
        .radius(t.radius.panel)
        .fill(fill)
        .a11y(A11y::new(label_str, "region"))
        .id(id.into());
    el = match axis {
        Axis::X => el.min_w(t.size.control * 1.5),
        Axis::Y => el.min_h(t.size.control * 1.25),
    };
    if active {
        el = el.stroke(accent_color, t.stroke.regular);
    }
    el
}
