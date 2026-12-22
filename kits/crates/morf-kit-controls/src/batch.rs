//! Whole rows of controls from a list of names and keys.

use morf::Ui;
use morf::prelude::{Align, El, grid, row};
use morf_kit::{Tokens, Tone, Values};

use crate::value_control::{ControlFace, ControlSize, Modulation, value};

/// One control of a batch: `("Drive", P::Drive)`, or a [`cell`] when it needs more than a name.
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub struct Cell<K> {
    label: String,
    key: K,
    face: Option<ControlFace>,
    size: ControlSize,
    accent: Option<Tone>,
    modulation: Option<Modulation>,
}

pub fn cell<K>(label: impl Into<String>, key: K) -> Cell<K> {
    Cell {
        label: label.into(),
        key,
        face: None,
        size: ControlSize::default(),
        accent: None,
        modulation: None,
    }
}

impl<K, L: Into<String>> From<(L, K)> for Cell<K> {
    fn from((label, key): (L, K)) -> Self {
        cell(label, key)
    }
}

impl<K> Cell<K> {
    pub fn face(mut self, face: ControlFace) -> Self {
        self.face = Some(face);
        self
    }
    pub fn size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }
    pub fn accent(mut self, tone: Tone) -> Self {
        self.accent = Some(tone);
        self
    }
    pub fn modulated(mut self, by: impl Into<Modulation>) -> Self {
        self.modulation = Some(by.into());
        self
    }

    fn el<S: Values<K> + ?Sized>(
        self,
        ui: &mut Ui,
        t: &Tokens,
        from: &mut S,
        face: ControlFace,
    ) -> El {
        let mut control = value(from.value(self.key))
            .label(self.label)
            .face(self.face.unwrap_or(face))
            .size(self.size)
            .inline_edit();
        if let Some(tone) = self.accent {
            control = control.accent(tone);
        }
        if let Some(by) = self.modulation {
            control = control.modulated(by);
        }
        control.el(ui, t)
    }
}

fn cells<K, S: Values<K> + ?Sized, C: Into<Cell<K>>>(
    ui: &mut Ui,
    t: &Tokens,
    from: &mut S,
    face: ControlFace,
    items: impl IntoIterator<Item = C>,
) -> Vec<El> {
    items
        .into_iter()
        .map(|c| c.into().el(ui, t, from, face))
        .collect()
}

/// Knobs side by side, wrapping when the row runs out.
///
/// ```
/// # use morf::prelude::{El, Ui};
/// # use morf_kit::{Tokens, Values};
/// use morf_kit_controls::knob_row;
/// # #[derive(Clone, Copy)] enum P { Attack, Decay, Sustain, Release }
/// # fn view(ui: &mut Ui, t: &Tokens, params: &mut impl Values<P>) -> El {
/// knob_row(ui, t, params, [
///     ("Attack", P::Attack),
///     ("Decay", P::Decay),
///     ("Sustain", P::Sustain),
///     ("Release", P::Release),
/// ])
/// # }
/// ```
pub fn knob_row<K, S: Values<K> + ?Sized, C: Into<Cell<K>>>(
    ui: &mut Ui,
    t: &Tokens,
    from: &mut S,
    items: impl IntoIterator<Item = C>,
) -> El {
    row(cells(ui, t, from, ControlFace::Knob, items))
        .gap(t.rhythm().group)
        .align(Align::Start)
        .wrap()
}

/// Number boxes side by side, sharing the width equally: the dense strip under a display.
pub fn param_strip<K, S: Values<K> + ?Sized, C: Into<Cell<K>>>(
    ui: &mut Ui,
    t: &Tokens,
    from: &mut S,
    items: impl IntoIterator<Item = C>,
) -> El {
    let boxes = cells(ui, t, from, ControlFace::Pill, items);
    row(boxes.into_iter().map(|el| el.grow(1.0).basis(0.0)))
        .gap(t.rhythm().pair)
        .align(Align::Center)
}

/// Sliders in `cols` equal columns. Give a [`cell`] a face to mix in other controls.
pub fn control_grid<K, S: Values<K> + ?Sized, C: Into<Cell<K>>>(
    ui: &mut Ui,
    t: &Tokens,
    from: &mut S,
    cols: usize,
    items: impl IntoIterator<Item = C>,
) -> El {
    grid(cols.max(1), cells(ui, t, from, ControlFace::Slider, items)).gap(t.rhythm().peer)
}
