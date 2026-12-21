//! Click, double click, secondary click, hold and keyboard activation.

use morf::prelude::{Button, DRAG_THRESHOLD, Key, Vec2};

use super::event::{distance, is_shortcut};
use super::{Behavior, Event, Flow, Geometry};

/// What a press turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PressOut {
    /// Released on the element, or Enter / Space under a focus ring.
    Click,
    /// The second click of a pair, in place of its `Click`.
    DoubleClick,
    SecondaryClick,
    /// Held still for [`Press::hold`]. The release that follows is not a click.
    Hold,
    /// Escape or a lost capture ended the press.
    Cancel,
}

/// A button: anything that acts on press and release rather than on travel.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Press {
    hold_s: Option<f64>,
}

impl Press {
    #[must_use]
    pub const fn new() -> Self {
        Self { hold_s: None }
    }

    /// Reports [`PressOut::Hold`] after `seconds` without travel.
    #[must_use]
    pub const fn hold(mut self, seconds: f64) -> Self {
        self.hold_s = Some(seconds);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Down {
    button: Button,
    at: Vec2,
    clicks: u8,
    since: Option<f64>,
    /// Still able to become a hold.
    still: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PressState(Option<Down>);

impl PressState {
    /// Whether the button is down: what draws the pressed look.
    #[must_use]
    pub const fn is_down(&self) -> bool {
        self.0.is_some()
    }
}

impl Behavior for Press {
    type Value = ();
    type State = PressState;
    type Out = PressOut;

    fn event(
        &self,
        state: &mut PressState,
        (): &mut (),
        event: &Event<'_>,
        _g: &Geometry,
    ) -> Flow<PressOut> {
        if !event.is_finite() {
            return Flow::default();
        }
        if event.cancels() {
            return match state.0.take() {
                Some(_) => Flow::used(vec![PressOut::Cancel]),
                None => Flow::default(),
            };
        }
        match *event {
            Event::Press {
                pos,
                button: button @ (Button::Primary | Button::Secondary),
                clicks,
                ..
            } => {
                state.0 = Some(Down {
                    button,
                    at: pos,
                    clicks,
                    since: None,
                    still: button == Button::Primary && self.hold_s.is_some(),
                });
                Flow::used(Vec::new())
            }
            Event::Move { pos, .. } => {
                if let Some(d) = &mut state.0
                    && distance(pos, d.at) > DRAG_THRESHOLD
                {
                    d.still = false;
                }
                Flow::default()
            }
            Event::Release {
                pos, button, over, ..
            } => match state.0.take_if(|d| d.button == button) {
                Some(d) if over && distance(pos, d.at) <= DRAG_THRESHOLD => {
                    Flow::used(vec![match (d.button, d.clicks) {
                        (Button::Secondary, _) => PressOut::SecondaryClick,
                        (_, 2) => PressOut::DoubleClick,
                        _ => PressOut::Click,
                    }])
                }
                Some(_) => Flow::used(Vec::new()),
                None => Flow::default(),
            },
            Event::Tick { now } => {
                let (Some(d), Some(hold)) = (&mut state.0, self.hold_s) else {
                    return Flow::default();
                };
                if !d.still {
                    return Flow::default();
                }
                if now - *d.since.get_or_insert(now) >= hold {
                    state.0 = None;
                    return Flow::used(vec![PressOut::Hold]);
                }
                Flow {
                    wake: true,
                    ..Flow::default()
                }
            }
            Event::Key { press, ring: true }
                if matches!(press.key, Key::Enter | Key::Space) && !is_shortcut(press.mods) =>
            {
                Flow::used(vec![PressOut::Click])
            }
            _ => Flow::default(),
        }
    }

    fn is_open(state: &PressState) -> bool {
        state.is_down()
    }
}
