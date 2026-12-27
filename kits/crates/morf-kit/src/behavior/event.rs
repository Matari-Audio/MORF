//! What a behaviour hears and what it answers.

use morf::prelude::{Button, Key, KeyPress, Mods, Rect, Vec2};

/// One input step. Positions are logical px in the same space as [`Geometry::rect`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event<'a> {
    /// A button went down on this element. `clicks` is 2 for the second press of a double click.
    Press {
        pos: Vec2,
        button: Button,
        clicks: u8,
        mods: Mods,
    },
    Move {
        pos: Vec2,
        mods: Mods,
    },
    /// A button this element holds went up. `over`: the pointer is still on the element.
    Release {
        pos: Vec2,
        button: Button,
        over: bool,
        mods: Mods,
    },
    /// Scroll px over the element. Down is positive; one mouse notch is [`Event::WHEEL_NOTCH`].
    Wheel {
        pos: Vec2,
        delta: Vec2,
        mods: Mods,
    },
    /// A key while focused. `ring`: the focus is the keyboard's, so its ring shows.
    Key {
        press: KeyPress,
        ring: bool,
    },
    Text(&'a str),
    /// Clipboard text pasted into an active text-editing behaviour.
    Paste(&'a str),
    /// The UI clock, once per frame, in seconds.
    Tick {
        now: f64,
    },
    /// Keyboard focus went elsewhere.
    Blur,
    /// A press landed outside this element and everything nested in it.
    Outside,
    /// The pointer capture was taken away: nothing the hand did may land.
    Lost,
}

impl Event<'_> {
    /// Scroll px of one mouse wheel notch.
    pub const WHEEL_NOTCH: f32 = 40.0;

    #[must_use]
    pub const fn press(pos: Vec2, button: Button, clicks: u8, mods: Mods) -> Self {
        Self::Press {
            pos,
            button,
            clicks,
            mods,
        }
    }

    /// An unmodified key press under keyboard focus.
    #[must_use]
    pub const fn key(key: Key) -> Self {
        Self::Key {
            press: KeyPress {
                key,
                mods: Mods {
                    shift: false,
                    ctrl: false,
                    alt: false,
                    meta: false,
                },
            },
            ring: true,
        }
    }

    /// Whether this ends an open gesture without keeping it.
    #[must_use]
    pub const fn cancels(&self) -> bool {
        matches!(
            self,
            Self::Lost
                | Self::Key {
                    press: KeyPress {
                        key: Key::Escape,
                        ..
                    },
                    ..
                }
        )
    }

    /// Whether every coordinate is a real number. Behaviours skip pointer events that are not.
    #[must_use]
    pub fn is_finite(&self) -> bool {
        let ok = |v: &Vec2| v.x.is_finite() && v.y.is_finite();
        match self {
            Self::Press { pos, .. } | Self::Move { pos, .. } => ok(pos),
            Self::Wheel { pos, delta, .. } => ok(pos) && ok(delta),
            // A release must always land, wherever it claims to be.
            _ => true,
        }
    }
}

/// Where the behaviour's surface is.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Geometry {
    pub rect: Rect,
}

impl Geometry {
    #[must_use]
    pub const fn new(rect: Rect) -> Self {
        Self { rect }
    }

    /// The rect when it has a usable area to map px over.
    #[must_use]
    pub fn area(&self) -> Option<Rect> {
        let r = self.rect;
        (r.x.is_finite()
            && r.y.is_finite()
            && r.w.is_finite()
            && r.h.is_finite()
            && r.w > 0.0
            && r.h > 0.0)
            .then_some(r)
    }
}

/// What a behaviour answered to one event.
#[derive(Debug, Clone, PartialEq)]
pub struct Flow<O> {
    /// Outputs in order; most events have none, and an empty `Vec` allocates nothing.
    pub out: Vec<O>,
    /// Whether the behaviour used the event. An unused key belongs to someone else.
    pub consumed: bool,
    /// Whether it needs another frame without input, for a timer.
    pub wake: bool,
}

impl<O> Default for Flow<O> {
    fn default() -> Self {
        Self {
            out: Vec::new(),
            consumed: false,
            wake: false,
        }
    }
}

impl<O> Flow<O> {
    /// The event was used and produced `out`.
    #[must_use]
    pub const fn used(out: Vec<O>) -> Self {
        Self {
            out,
            consumed: true,
            wake: false,
        }
    }
}

/// `v` held inside the range between `a` and `b`, in either order. Never panics:
/// a `NaN` bound collapses the range onto the other one.
pub(super) fn hold(v: f64, a: f64, b: f64) -> f64 {
    v.max(a.min(b)).min(a.max(b))
}

/// The distance between two points, in px.
pub(super) fn distance(a: Vec2, b: Vec2) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// Whether `m` holds a modifier that makes a key press a shortcut rather than an activation.
pub(super) const fn is_shortcut(m: Mods) -> bool {
    m.ctrl || m.alt || m.meta
}
