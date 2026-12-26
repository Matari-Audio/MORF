//! What stands beside a plot and floats over it: the output meter with its handle, and the tags
//! that name what is pointed at.

use morf::prelude::{A11y, Align, Cursor, El, Len, Vec2};
use morf_kit::{Face, Tokens, Tone, Type, container, ink_text};

use crate::{Ballistics, Meter, MeterPalette};

/// The highest and the lowest level on a [`level_meter`], in dB.
pub const METER_TOP_DB: f32 = 12.0;
pub const METER_FLOOR_DB: f32 = -60.0;

/// A level in dB as the [`Ballistics`] of a [`level_meter`] take it: over the top of that.
#[must_use]
pub const fn on_meter(db: f32) -> f32 {
    db - METER_TOP_DB
}

/// Where a level in dB is on a [`level_meter`], 0 at its bottom and 1 at its top.
#[must_use]
pub fn meter_height(db: f32) -> f32 {
    ((db - METER_FLOOR_DB) / (METER_TOP_DB - METER_FLOOR_DB)).clamp(0.0, 1.0)
}

/// The peak level of both sides, `width` wide, with its scale inside and a handle for the output
/// level, `handle` thick, at `gain` (`0..=1`) of the height, on top.
#[must_use]
pub fn level_meter(
    t: &Tokens,
    [left, right]: [Ballistics; 2],
    gain: f32,
    width: f32,
    handle: f32,
) -> El {
    Meter::stereo(t, [left, right])
        .palette(MeterPalette::Accent)
        .width(width)
        .db_scale(true)
        .handle(gain, handle)
        .el()
        .cursor(Cursor::NsResize)
        .control(A11y::new("Output level", "slider"))
        .h(Len::Fill)
}

fn number(t: &Tokens, s: String) -> El {
    ink_text(t, s, Type::Label, Face::Mono, t.tone(Tone::Ink)).lines(1)
}

/// The tag at the right edge of a plot that holds what is pointed at, at the top or the bottom.
/// `reserve` is the widest text that it will show.
#[must_use]
pub fn readout_tag(t: &Tokens, text: String, reserve: &str, low: bool) -> El {
    let (align, by) = if low {
        (Align::End, -t.space.s)
    } else {
        (Align::Start, t.space.s)
    };
    container::frosted(t, 1.0, [number(t, text).reserve(reserve)])
        .anchor_xy(Align::End, align)
        .nudge(-t.space.s, by)
        .pass_through()
}

/// The tag beside the point at `x` and `y` (`0..=1`) of a plot of `size`. It stays inside.
#[must_use]
pub fn point_tag(t: &Tokens, (x, y): (f32, f32), size: Vec2, text: String) -> El {
    let beside = |at: f32, len: f32| {
        if at < 0.5 {
            (Align::Start, at * len + t.space.l)
        } else {
            (Align::End, (at - 1.0) * len - t.space.l)
        }
    };
    let ((ax, dx), (ay, dy)) = (beside(x, size.x), beside(y, size.y));
    container::frosted(t, 1.0, [number(t, text)])
        .anchor_xy(ax, ay)
        .nudge(dx, dy)
        .pass_through()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_ends_where_the_ballistics_do() {
        assert_eq!(meter_height(METER_TOP_DB), 1.0);
        assert_eq!(meter_height(METER_FLOOR_DB), 0.0);
        let mut b = Ballistics::new(on_meter(METER_FLOOR_DB));
        b.shown = on_meter(-24.0);
        assert!((1.0 - b.depth(b.shown) - meter_height(-24.0)).abs() < 1e-6);
    }
}
