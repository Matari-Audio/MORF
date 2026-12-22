//! Panels docked round a stage, each with a handle that resizes it.

use std::ops::RangeInclusive;

use morf::Ui;
use morf::prelude::{A11y, Align, Cursor, El, Id, Len, block, col, row};
use morf_kit::behavior::{Bind, Cx, DragValue};
use morf_kit::{Tokens, Tone, hover};

/// The side of the stage a panel stands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Edge {
    Left,
    Right,
    Bottom,
}

impl Edge {
    const fn part(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Bottom => "bottom",
        }
    }
}

/// Builds a resize handle; see [`splitter`].
#[derive(Debug)]
#[must_use]
pub struct Splitter<'a> {
    id: Id,
    size: &'a mut f32,
    edge: Edge,
    range: RangeInclusive<f32>,
    default: Option<f32>,
}

/// The handle of a panel `size` px wide on `edge` (or tall, at the bottom), kept in `range`. A
/// drag or the arrow keys resize it, and a double click goes back to [`Splitter::default_size`].
pub fn splitter(
    id: impl Into<Id>,
    size: &mut f32,
    edge: Edge,
    range: RangeInclusive<f32>,
) -> Splitter<'_> {
    Splitter {
        id: id.into(),
        size,
        edge,
        range,
        default: None,
    }
}

impl Splitter<'_> {
    /// What a double click restores; the middle of the range unless set.
    pub fn default_size(mut self, px: f32) -> Self {
        self.default = Some(px);
        self
    }

    pub fn el(self, ui: &mut Ui, t: &Tokens) -> El {
        let (id, edge) = (self.id, self.edge);
        let lo = self.range.start().max(0.0);
        // A range the wrong way round holds the panel at its start.
        let span = (self.range.end() - lo).max(0.0);
        // Towards the stage grows the panel, whichever side it is on.
        let turn = move |n: f64| if edge == Edge::Right { 1.0 - n } else { n };
        let norm = move |px: &f32| {
            let share = if span > 0.0 { (px - lo) / span } else { 0.0 };
            turn(f64::from(share.clamp(0.0, 1.0)))
        };
        let default = norm(&self.default.unwrap_or(lo + span / 2.0));
        let drag = match edge {
            Edge::Left | Edge::Right => DragValue::horizontal(),
            Edge::Bottom => DragValue::vertical(),
        };
        // A range with no room still needs some travel to divide by.
        let drag = drag.throw(span.max(1.0)).default(default).no_wheel();
        let held = if self.size.is_finite() {
            *self.size
        } else {
            lo
        };
        *self.size = held.clamp(lo, lo + span);
        let action = Bind::new(self.size, norm, move |n: &f64| lo + turn(*n) as f32 * span).drive(
            &mut Cx::new(ui),
            id,
            &drag,
        );

        let lit = if action.open || action.focus_ring {
            1.0
        } else {
            hover(ui, t, id)
        };
        let line = t.tone(Tone::Hairline).mix(t.tone(Tone::Accent), lit);
        let (el, cursor) = match edge {
            Edge::Left | Edge::Right => (
                row([block(t.stroke.regular, Len::Fill).fill(line)])
                    .w(t.space.s)
                    .align(Align::Stretch),
                Cursor::EwResize,
            ),
            Edge::Bottom => (
                col([block(Len::Fill, t.stroke.regular).fill(line)])
                    .h(t.space.s)
                    .align(Align::Stretch),
                Cursor::NsResize,
            ),
        };
        el.justify(morf::prelude::Justify::Center)
            .fixed()
            .a11y(A11y::new("Resize panel", "separator"))
            .cursor(cursor)
            .focusable()
            .id(id)
    }
}

/// One panel of a [`dock`].
#[derive(Debug)]
#[must_use]
pub struct DockPanel<'a> {
    body: El,
    open: bool,
    seam: bool,
    sized: Option<(&'a mut f32, RangeInclusive<f32>, Option<f32>)>,
}

impl<'a> DockPanel<'a> {
    /// A panel as big as its content.
    pub const fn new(body: El) -> Self {
        Self {
            body,
            open: true,
            seam: false,
            sized: None,
        }
    }
    /// Slides the panel away while `false`.
    pub const fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }
    /// Draws one quiet, non-interactive structural hairline between a fixed panel and the stage.
    pub const fn seam(mut self) -> Self {
        self.seam = true;
        self
    }
    /// Gives it a [`splitter`] that keeps `size` px in `range`.
    pub fn resizable(mut self, size: &'a mut f32, range: RangeInclusive<f32>) -> Self {
        self.sized = Some((size, range, None));
        self
    }
    /// What a double click on the splitter restores.
    pub fn default_size(mut self, px: f32) -> Self {
        if let Some((_, _, default)) = &mut self.sized {
            *default = Some(px);
        }
        self
    }

    /// The panel and its handle or structural seam, in that order.
    fn show(self, ui: &mut Ui, t: &Tokens, dock: Id, edge: Edge, with_seam: bool) -> Vec<El> {
        let id = dock.join(edge.part());
        let amount = ui.tween(id.join("open"), f32::from(u8::from(self.open)));
        let amount = amount.clamp(0.0, 1.0);
        if amount == 0.0 {
            return Vec::new();
        }
        let Some((size, range, default)) = self.sized else {
            // Its size is its own, so there is nothing to slide it by.
            if !self.open {
                return Vec::new();
            }
            let body = self.body.id(id);
            if !(self.seam || with_seam) {
                return vec![body];
            }
            let seam = match edge {
                Edge::Left | Edge::Right => block(t.stroke.hairline, Len::Fill),
                Edge::Bottom => block(Len::Fill, t.stroke.hairline),
            }
            .fill(t.tone(Tone::Hairline))
            .fixed()
            .pass_through()
            .id(id.join("seam"));
            return vec![body, seam];
        };
        let mut handle = splitter(id.join("split"), size, edge, range);
        handle.default = default;
        let handle = handle.el(ui, t);
        let px = *size;
        let panel = match edge {
            Edge::Left | Edge::Right => row([self.body.w(px).fixed()]).w(px * amount),
            Edge::Bottom => col([self.body.h(px).fixed()]).h(px * amount),
        };
        vec![panel.align(Align::Stretch).clip().id(id), handle]
    }
}

/// Builds a stage with panels round it; see [`dock`].
#[derive(Debug)]
#[must_use]
pub struct Dock<'a> {
    id: Id,
    stage: El,
    left: Option<DockPanel<'a>>,
    right: Option<DockPanel<'a>>,
    bottom: Option<DockPanel<'a>>,
    seams: bool,
}

/// `stage` with panels docked to it. The stage takes what the panels leave.
///
/// ```
/// # use morf::prelude::{El, Ui};
/// # use morf_kit::Tokens;
/// use morf_kit_overlay::{DockPanel, dock};
/// # fn view(ui: &mut Ui, t: &Tokens, stage: El, inspector: El, w: &mut f32, open: bool) -> El {
/// dock("main", stage)
///     .right(DockPanel::new(inspector).resizable(w, 160.0..=360.0).open(open))
///     .el(ui, t)
/// # }
/// ```
///
/// The panels are `"{id}::left"`, `"::right"` and `"::bottom"`; resizable panels own a `"::split"`
/// handle while fixed panels own a quiet non-interactive `"::seam"` hairline.
pub fn dock<'a>(id: impl Into<Id>, stage: El) -> Dock<'a> {
    Dock {
        id: id.into(),
        stage,
        left: None,
        right: None,
        bottom: None,
        seams: false,
    }
}

impl<'a> Dock<'a> {
    pub fn left(mut self, panel: DockPanel<'a>) -> Self {
        self.left = Some(panel);
        self
    }
    pub fn right(mut self, panel: DockPanel<'a>) -> Self {
        self.right = Some(panel);
        self
    }
    /// Spans the whole width, under the side panels too.
    pub fn bottom(mut self, panel: DockPanel<'a>) -> Self {
        self.bottom = Some(panel);
        self
    }
    /// Adds quiet, non-interactive structural hairlines beside fixed docked panels.
    pub const fn seams(mut self) -> Self {
        self.seams = true;
        self
    }

    pub fn el(self, ui: &mut Ui, t: &Tokens) -> El {
        let (id, with_seam) = (self.id, self.seams);
        let mut show = |panel: Option<DockPanel<'a>>, edge| {
            panel.map_or_else(Vec::new, |p| p.show(ui, t, id, edge, with_seam))
        };
        let left = show(self.left, Edge::Left);
        let right = show(self.right, Edge::Right);
        let bottom = show(self.bottom, Edge::Bottom);
        let fill = |el: El| el.grow(1.0).basis(0.0).min_w(0.0).min_h(0.0);
        let middle = left
            .into_iter()
            .chain([fill(self.stage)])
            .chain(right.into_iter().rev());
        let middle = fill(row(middle).align(Align::Stretch));
        col(std::iter::once(middle).chain(bottom.into_iter().rev()))
            .align(Align::Stretch)
            .w(Len::Fill)
            .h(Len::Fill)
            .id(id)
    }
}
