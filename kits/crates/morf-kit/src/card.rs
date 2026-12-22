//! A titled [`container::card`] with the header every module wants: power, solo and extra controls.

use morf::prelude::{A11y, Align, Cursor, El, Id, Ui, row};

use crate::plane::{Emphasis, Skin, State};
use crate::prim::{dot, ink_text};
use crate::symbol::{Symbol, symbol};
use crate::tokens::{Face, Ink, Tokens, Tone, Type};
use crate::value::Switch;
use crate::{activated, container, hover, press};

/// Opacity of what is off, or silenced by another card's solo.
const MUTED: f32 = 0.45;

/// A power button for `on`, lit while it is on. Returns it and whether this frame flipped it.
pub fn power_button(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    name: impl Into<String>,
    on: &mut dyn Switch,
) -> (El, bool) {
    let id = id.into();
    let flipped = activated(ui, id);
    if flipped {
        on.set_on(!on.is_on());
    }
    let (lit, name) = (on.is_on(), name.into());
    let ink = t.tone(if lit { Tone::Accent } else { Tone::Dim });
    let el = header_button(ui, t, id, State::NONE, symbol(t, Symbol::Power, ink))
        .a11y(A11y::new(name, "switch").value(if lit { "on" } else { "off" }));
    (el, flipped)
}

/// A quiet button in a card header: no chrome at rest, a wash under the pointer.
fn header_button(ui: &mut Ui, t: &Tokens, id: Id, state: State, body: El) -> El {
    let (h, p) = (hover(ui, t, id), press(ui, t, id));
    let state = if ui.focus_visible(id) {
        state.with(State::FOCUS_VISIBLE)
    } else {
        state
    };
    Skin::control(Emphasis::Quiet)
        .state(state)
        .hover(h)
        .press(p)
        .apply(
            t,
            row([body])
                .center()
                .min_h(t.size.line)
                .pad((t.space.xs, 0.0)),
        )
        .cursor(Cursor::Pointer)
        .focusable()
        .id(id)
}

struct Power<'a> {
    switch: &'a mut dyn Switch,
    /// The switch is on while the card is bypassed.
    bypass: bool,
}

/// A switch seen from the other side: a bypass shown as a power button.
pub struct Inverted<'a>(pub &'a mut dyn Switch);

impl std::fmt::Debug for Inverted<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Inverted").field(&self.0.is_on()).finish()
    }
}

impl Switch for Inverted<'_> {
    fn is_on(&self) -> bool {
        !self.0.is_on()
    }
    fn set_on(&mut self, on: bool) {
        self.0.set_on(!on);
    }
}

struct Solo<'a> {
    on: bool,
    other: bool,
    toggle: Box<dyn FnOnce() + 'a>,
}

/// What a card's header did this frame, and the card.
#[derive(Debug, Clone)]
pub struct CardResponse {
    pub power_changed: bool,
    pub solo_changed: bool,
    pub el: El,
}

/// Builds a titled card; see [`card`].
#[must_use]
pub struct CardBuilder<'a> {
    id: Id,
    title: String,
    accent: Option<Ink>,
    power: Option<Power<'a>>,
    solo: Option<Solo<'a>>,
    extra: Vec<El>,
    trailing: Vec<El>,
    body: Vec<El>,
}

impl std::fmt::Debug for CardBuilder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CardBuilder")
            .field("id", &self.id)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// A module card: a header over a body, on the plane above whatever it sits on.
///
/// ```
/// # use morf::prelude::{El, Ui};
/// # use morf_kit::{Tokens, Tone, card};
/// #[derive(Clone, Copy, PartialEq)]
/// enum Gen { Tone, Noise }
/// # fn view(ui: &mut Ui, t: &Tokens, on: &mut bool, solo: &mut Option<Gen>, rows: Vec<El>) -> El {
/// card("Noise").accent(Tone::Success).power(on).solo(solo, Gen::Noise).rows(rows).el(ui, t)
/// # }
/// ```
///
/// The title is the card's id; its buttons are `"{id}::power"` and `"{id}::solo"`. Two cards with
/// one title need an [`CardBuilder::id`] each.
pub fn card<'a>(title: impl Into<String>) -> CardBuilder<'a> {
    let title = title.into();
    CardBuilder {
        id: Id::of(&title),
        title,
        accent: None,
        power: None,
        solo: None,
        extra: Vec::new(),
        trailing: Vec::new(),
        body: Vec::new(),
    }
}

impl<'a> CardBuilder<'a> {
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = id.into();
        self
    }
    /// The title's colour.
    pub fn accent(mut self, ink: impl Into<Ink>) -> Self {
        self.accent = Some(ink.into());
        self
    }
    /// A power button before the title; the body dims while it is off.
    pub fn power(mut self, on: &'a mut dyn Switch) -> Self {
        self.power = Some(Power {
            switch: on,
            bypass: false,
        });
        self
    }
    /// [`Self::power`] over a switch that is on while the module is bypassed.
    pub fn bypass(mut self, bypassed: &'a mut dyn Switch) -> Self {
        self.power = Some(Power {
            switch: bypassed,
            bypass: true,
        });
        self
    }
    /// Clicking the title solos `key`, or ends its solo. The card dims while another key is soloed.
    pub fn solo<K: PartialEq + 'a>(mut self, state: &'a mut Option<K>, key: K) -> Self {
        let on = state.as_ref() == Some(&key);
        self.solo = Some(Solo {
            on,
            other: !on && state.is_some(),
            toggle: Box::new(move || *state = if on { None } else { Some(key) }),
        });
        self
    }
    /// Something right after the title: a readout, a mode switch.
    pub fn header_extra(mut self, el: El) -> Self {
        self.extra.push(el);
        self
    }
    /// Something at the header's far end; repeat it for more.
    pub fn trailing(mut self, el: El) -> Self {
        self.trailing.push(el);
        self
    }
    pub fn body(mut self, el: El) -> Self {
        self.body.push(el);
        self
    }
    pub fn rows(mut self, els: impl IntoIterator<Item = El>) -> Self {
        self.body.extend(els);
        self
    }

    pub fn el(self, ui: &mut Ui, t: &Tokens) -> El {
        self.show(ui, t).el
    }

    pub fn show(self, ui: &mut Ui, t: &Tokens) -> CardResponse {
        let mut head = Vec::with_capacity(2 + self.extra.len());
        let (mut on, mut power_changed) = (true, false);
        if let Some(Power { switch, bypass }) = self.power {
            let mut inverted;
            let switch: &mut dyn Switch = if bypass {
                inverted = Inverted(switch);
                &mut inverted
            } else {
                switch
            };
            let name = format!("{} power", self.title);
            let (el, flipped) = power_button(ui, t, self.id.join("power"), name, switch);
            head.push(el);
            (on, power_changed) = (switch.is_on(), flipped);
        }
        let ink = self.accent.map_or(t.tone(Tone::Ink), |ink| t.ink(ink));
        let title = |s: String| {
            ink_text(t, s, Type::Body, Face::Head, ink)
                .lines(1)
                .min_w(0.0)
        };
        let (mut muted, mut solo_changed) = (!on, false);
        match self.solo {
            Some(solo) => {
                let id = self.id.join("solo");
                solo_changed = activated(ui, id);
                let lit = solo.on != solo_changed;
                // A click on a silenced card moves the solo here; on the soloed one, ends it.
                muted |= solo.other && !solo_changed;
                if solo_changed {
                    (solo.toggle)();
                }
                let mut parts = vec![title(self.title.clone())];
                if lit {
                    parts.push(dot(t, Tone::Accent));
                }
                let name = format!("Solo {}", self.title);
                let face = row(parts).gap(t.rhythm().pair).align(Align::Center);
                head.push(
                    header_button(ui, t, id, State::NONE, face)
                        .a11y(A11y::new(name, "switch").value(if lit { "on" } else { "off" })),
                );
            }
            None => head.push(title(self.title)),
        }
        head.extend(self.extra);
        // A narrow card wraps extra header pills and moves the far end to a line of its own
        // instead of colliding with or squeezing the controls.
        let zone = |els: Vec<El>| {
            row(els)
                .gap(t.rhythm().pair)
                .align(Align::Center)
                .min_h(t.size.line)
        };
        let mut primary = zone(head).min_w(0.0).wrap().grow(1.0);
        primary.shrink = 1.0;
        let mut zones = vec![primary];
        if !self.trailing.is_empty() {
            let mut trail = zone(self.trailing);
            trail.shrink = 0.0;
            zones.push(trail);
        }
        let head = row(zones)
            .gap(t.rhythm().pair)
            .align(Align::Center)
            .min_w(0.0)
            .wrap();
        let mut rows = vec![head];
        if !self.body.is_empty() {
            let body = container::group(t, self.body);
            rows.push(if muted { body.opacity(MUTED) } else { body });
        }
        CardResponse {
            power_changed,
            solo_changed,
            el: container::card(t, rows).id(self.id),
        }
    }
}
