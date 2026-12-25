//! Generic ADSR / multi-stage envelope viewport, snapping helpers, and pointer/keyboard drag
//! surface ([`EnvelopeSurface`]).
//!
//! Owns viewport scaling, target selection, grab lifecycle, Escape cancellation, and snapping;
//! draws nothing so each editor renders its own envelope picture.

use morf::prelude::Key;

/// Log-time knee used by [`EnvelopeViewport`] when operating in logarithmic mode.
pub const ENVELOPE_VIEWPORT_KNEE: f32 = 0.003;
const GESTURE_SPAN: f32 = 60.0;
const GESTURE_KNEE: f32 = 0.01 / (std::f32::consts::E - 1.0);

/// Time-axis viewport for envelope plots supporting logarithmic (fast-attack detail) and linear
/// horizontal scales.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvelopeViewport {
    pub seconds: f32,
    pub linear: bool,
}

impl Default for EnvelopeViewport {
    fn default() -> Self {
        Self {
            seconds: 0.5,
            linear: false,
        }
    }
}

impl EnvelopeViewport {
    /// Fit the horizontal window around the given stage durations with 15% breathing room.
    pub fn fit(&mut self, attack: f32, decay: f32, release: f32) {
        let drawn = self.visual(attack) + self.visual(decay) + self.visual(release);
        if !self.linear {
            self.seconds = drawn.max(ENVELOPE_VIEWPORT_KNEE) / 0.85;
            return;
        }
        let duration = drawn.max(0.01) / 0.85;
        let decade = 10_f32.powf(duration.log10().floor());
        let units = duration / decade;
        self.seconds = ([1.0, 2.0, 5.0, 10.0]
            .into_iter()
            .find(|n| *n >= units)
            .unwrap_or(10.0)
            * decade)
            .clamp(0.01, 120.0);
    }

    /// Scale the visible time window by `factor`, clamped to safe bounds.
    pub fn zoom(&mut self, factor: f32) {
        self.seconds = (self.seconds * factor).clamp(ENVELOPE_VIEWPORT_KNEE * 0.1, 120.0);
    }

    /// Convert real duration in seconds into visual viewport units.
    #[must_use]
    pub fn visual(self, seconds: f32) -> f32 {
        if self.linear {
            seconds
        } else {
            ENVELOPE_VIEWPORT_KNEE * (seconds.max(0.0) / ENVELOPE_VIEWPORT_KNEE).ln_1p()
        }
    }

    /// Inverse of [`Self::visual`]: convert visual viewport units back to seconds.
    #[must_use]
    pub fn actual(self, visual: f32) -> f32 {
        if self.linear {
            visual
        } else {
            ENVELOPE_VIEWPORT_KNEE * (visual.max(0.0) / ENVELOPE_VIEWPORT_KNEE).exp_m1()
        }
    }

    /// Map `seconds` (in visual units) to a horizontal pixel coordinate inside `width` with
    /// symmetric `inset` padding.
    #[must_use]
    pub fn x(self, seconds: f32, width: f64, inset: f64) -> f64 {
        inset + f64::from(seconds / self.seconds) * (width - 2.0 * inset).max(1.0)
    }

    /// Inverse of [`Self::x`]: map a horizontal pixel coordinate to visual viewport units.
    #[must_use]
    pub fn seconds_at(self, x: f64, width: f64, inset: f64) -> f32 {
        ((x - inset) / (width - 2.0 * inset).max(1.0)) as f32 * self.seconds
    }

    /// Map a vertical pixel coordinate inside `height` (with symmetric `inset`) to `[0, 1]`
    /// (`1.0` at top, `0.0` at bottom).
    #[must_use]
    pub fn value_at(self, y: f64, height: f64, inset: f64) -> f32 {
        (1.0 - (y - inset) / (height - 2.0 * inset).max(1.0)) as f32
    }
}

/// Snap a duration in seconds to musician-friendly decade increments (`1ms`, `10ms`, `100ms`, `1s`).
#[must_use]
pub fn snap_seconds(seconds: f32) -> f32 {
    let step = match seconds {
        s if s < 0.1 => 0.001,
        s if s < 1.0 => 0.01,
        s if s < 10.0 => 0.1,
        _ => 1.0,
    };
    (seconds / step).round() * step
}

/// Convert a duration in seconds to its logarithmic drag-ramp pixel position.
#[must_use]
pub fn gesture_position(seconds: f32) -> f32 {
    GESTURE_SPAN * (seconds.max(0.0) / GESTURE_KNEE).ln_1p()
}

/// Inverse of [`gesture_position`], with optional decade-stepped snapping.
#[must_use]
pub fn gesture_seconds(position: f32, snap: bool) -> f32 {
    let seconds = GESTURE_KNEE * (position.max(0.0) / GESTURE_SPAN).exp_m1();
    if !snap {
        return seconds;
    }
    let step = match seconds {
        s if s < 0.01 => 0.001,
        s if s < 0.1 => 0.005,
        s if s < 1.0 => 0.01,
        _ => 0.1,
    };
    (seconds / step).round() * step
}

/// Format a duration in seconds concisely (`7ms`, `1.3s`).
#[must_use]
pub fn format_duration(seconds: f32) -> String {
    if seconds < 0.9995 {
        format!("{:.0}ms", seconds * 1000.0)
    } else {
        format!("{seconds:.1}s")
    }
}

/// Snap a normalized level in `[0, 1]` to 1% steps.
#[must_use]
pub fn snap_level(level: f32) -> f32 {
    (level * 100.0).round() / 100.0
}

/// Snap a bipolar bend in `[-1, 1]` with a center deadzone at `0.0` and 5% steps.
#[must_use]
pub fn snap_bend(bend: f32) -> f32 {
    if bend.abs() < 0.04 {
        0.0
    } else {
        (bend * 20.0).round() / 20.0
    }
}

/// Active pointer grab on an [`EnvelopeSurface`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvelopeGrab<T, S> {
    /// Target handle or stage captured on press.
    pub target: T,
    /// Pointer coordinate at press (caller-defined units: pixels or `[time, level]`).
    pub origin: [f32; 2],
    /// Most recent pointer coordinate observed during this grab.
    pub last: [f32; 2],
    /// Caller-owned initial or live drag state (restored on Escape cancel).
    pub state: S,
}

/// One frame of pointer/gesture input fed into [`EnvelopeSurface::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvelopeInput<T> {
    /// Whether the surface accepts edits this frame.
    pub enabled: bool,
    /// Primary button transitioned down this frame.
    pub primary_pressed: bool,
    /// Primary button is currently held / dragging.
    pub primary_down: bool,
    /// Primary button released this frame.
    pub primary_released: bool,
    /// Reset gesture (double-click or Alt-click) triggered this frame.
    pub reset_gesture: bool,
    /// Secondary button clicked this frame.
    pub secondary_clicked: bool,
    /// Escape pressed this frame while focused/active.
    pub escape: bool,
    /// Pointer coordinate in caller-chosen units (pixels or `[time, level]`).
    pub pointer: Option<[f32; 2]>,
    /// Target hit under the pointer this frame, if any.
    pub hit: Option<T>,
}

impl<T> Default for EnvelopeInput<T> {
    fn default() -> Self {
        Self {
            enabled: true,
            primary_pressed: false,
            primary_down: false,
            primary_released: false,
            reset_gesture: false,
            secondary_clicked: false,
            escape: false,
            pointer: None,
            hit: None,
        }
    }
}

/// Lifecycle transition produced by [`EnvelopeSurface::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EnvelopeStep<T, S> {
    /// No lifecycle transition occurred.
    Idle,
    /// A new grab started on `target`.
    Began { target: T },
    /// Active drag moved from `prev` to `pointer` (`delta = pointer - prev`,
    /// `total = pointer - origin`).
    Moved {
        target: T,
        origin: [f32; 2],
        prev: [f32; 2],
        pointer: [f32; 2],
        delta: [f32; 2],
        total: [f32; 2],
    },
    /// Grab committed cleanly on pointer release or disable.
    Ended { target: T },
    /// Active grab was cancelled by Escape; caller should restore `grab.state`.
    Cancelled { grab: EnvelopeGrab<T, S> },
    /// Reset gesture (double-click / Alt-click) requested on `target` (or whole envelope if `None`).
    Reset { target: Option<T> },
    /// Secondary click occurred on `target` (or ground if `None`).
    SecondaryClick { target: Option<T> },
}

/// Shared stateful controller for interactive multi-stage envelope surfaces.
///
/// Unifies viewport management, target selection, pointer grab lifecycle, Escape cancellation,
/// and keyboard-claim queries across envelope widgets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvelopeSurface<T, S> {
    pub viewport: EnvelopeViewport,
    pub selected: Option<T>,
    grab: Option<EnvelopeGrab<T, S>>,
}

impl<T, S> Default for EnvelopeSurface<T, S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, S> EnvelopeSurface<T, S> {
    /// Create a fresh envelope surface with the default logarithmic viewport.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            viewport: EnvelopeViewport {
                seconds: 0.5,
                linear: false,
            },
            selected: None,
            grab: None,
        }
    }

    /// Create an envelope surface with an explicit initial viewport.
    #[must_use]
    pub const fn with_viewport(viewport: EnvelopeViewport) -> Self {
        Self {
            viewport,
            selected: None,
            grab: None,
        }
    }

    /// Whether a pointer grab is currently active.
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// Read the active grab, if any.
    #[must_use]
    pub const fn grab(&self) -> Option<&EnvelopeGrab<T, S>> {
        self.grab.as_ref()
    }

    /// Mutably borrow the active grab's caller state during a drag.
    #[must_use]
    pub const fn grab_mut(&mut self) -> Option<&mut EnvelopeGrab<T, S>> {
        self.grab.as_mut()
    }

    /// Drop any active grab without signalling a cancel.
    pub const fn clear_grab(&mut self) -> Option<EnvelopeGrab<T, S>> {
        self.grab.take()
    }

    /// Whether `key` should be claimed by this envelope surface rather than passed to the host.
    #[must_use]
    pub const fn claims(&self, key: &Key) -> bool {
        match key {
            Key::Escape => self.grab.is_some(),
            Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::Enter
            | Key::Space
            | Key::Delete => self.selected.is_some(),
            _ => false,
        }
    }

    /// Advance the grab state machine by one frame.
    ///
    /// `make_state` is invoked only when a new primary drag begins on a hit target.
    pub fn step(
        &mut self,
        input: EnvelopeInput<T>,
        make_state: impl FnOnce(T) -> S,
    ) -> EnvelopeStep<T, S>
    where
        T: Copy,
        S: Copy,
    {
        if !input.enabled {
            return match self.grab.take() {
                Some(grab) => EnvelopeStep::Ended {
                    target: grab.target,
                },
                None => EnvelopeStep::Idle,
            };
        }

        if input.escape
            && let Some(grab) = self.grab.take()
        {
            return EnvelopeStep::Cancelled { grab };
        }

        if input.reset_gesture {
            self.grab = None;
            return EnvelopeStep::Reset { target: input.hit };
        }

        if input.primary_pressed {
            if let (Some(target), Some(pointer)) = (input.hit, input.pointer) {
                self.selected = Some(target);
                self.grab = Some(EnvelopeGrab {
                    target,
                    origin: pointer,
                    last: pointer,
                    state: make_state(target),
                });
                return EnvelopeStep::Began { target };
            }
            self.grab = None;
            return EnvelopeStep::Idle;
        }

        if input.primary_released
            && let Some(grab) = self.grab.take()
        {
            return EnvelopeStep::Ended {
                target: grab.target,
            };
        }

        if input.primary_down
            && let (Some(grab), Some(pointer)) = (self.grab.as_mut(), input.pointer)
            && pointer != grab.last
        {
            let prev = grab.last;
            grab.last = pointer;
            return EnvelopeStep::Moved {
                target: grab.target,
                origin: grab.origin,
                prev,
                pointer,
                delta: [pointer[0] - prev[0], pointer[1] - prev[1]],
                total: [pointer[0] - grab.origin[0], pointer[1] - grab.origin[1]],
            };
        }

        if input.secondary_clicked {
            return EnvelopeStep::SecondaryClick { target: input.hit };
        }

        EnvelopeStep::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_log_and_linear_roundtrip_and_fit() {
        let mut log_vp = EnvelopeViewport::default();
        let v = log_vp.visual(0.25);
        assert!((log_vp.actual(v) - 0.25).abs() < 1e-5);
        log_vp.fit(0.05, 0.2, 0.4);
        assert!(log_vp.seconds > 0.0);

        let mut lin_vp = EnvelopeViewport {
            seconds: 1.0,
            linear: true,
        };
        assert_eq!(lin_vp.visual(0.42), 0.42);
        assert_eq!(lin_vp.actual(0.42), 0.42);
        lin_vp.fit(0.1, 0.2, 0.3);
        assert!(lin_vp.seconds >= 0.6);
        let x = lin_vp.x(0.3, 240.0, 4.0);
        assert!((lin_vp.seconds_at(x, 240.0, 4.0) - 0.3).abs() < 1e-4);
        assert!((lin_vp.value_at(4.0, 104.0, 4.0) - 1.0).abs() < 1e-4);
        assert!((lin_vp.value_at(100.0, 104.0, 4.0) - 0.0).abs() < 1e-4);
    }

    #[test]
    fn gesture_ramp_and_snappers_match_musical_steps() {
        assert_eq!(gesture_seconds(0.0, true), 0.0);
        let first = (0..20)
            .find(|px| gesture_seconds(*px as f32, true) >= 0.001)
            .expect("millisecond within first 20 px");
        assert!((4..=12).contains(&first));
        assert!((gesture_seconds(60.0, true) - 0.01).abs() < 1e-6);
        let at = gesture_position(0.25);
        assert!((gesture_seconds(at, false) - 0.25).abs() < 1e-5);
        assert_eq!(format_duration(0.007), "7ms");
        assert_eq!(format_duration(1.3), "1.3s");
        assert_eq!(snap_bend(0.02), 0.0);
        assert_eq!(snap_bend(0.23), 0.25);
        assert_eq!(snap_level(0.456), 0.46);
        assert!((snap_seconds(0.0456) - 0.046).abs() < 1e-6);
    }

    #[test]
    fn surface_drag_commit_escape_cancel_and_disable_release() {
        let mut surf = EnvelopeSurface::<u8, f32>::new();
        assert!(!surf.is_dragging());
        assert!(!surf.claims(&Key::Escape));

        // Begin drag on target 1 with initial state 0.5.
        let step = surf.step(
            EnvelopeInput {
                primary_pressed: true,
                primary_down: true,
                pointer: Some([10.0, 20.0]),
                hit: Some(1),
                ..Default::default()
            },
            |_| 0.5,
        );
        assert_eq!(step, EnvelopeStep::Began { target: 1 });
        assert!(surf.is_dragging());
        assert!(surf.claims(&Key::Escape));
        assert_eq!(surf.selected, Some(1));

        // Move updates last and reports exact delta & total.
        let step = surf.step(
            EnvelopeInput {
                primary_down: true,
                pointer: Some([14.0, 15.0]),
                ..Default::default()
            },
            |_| 0.0,
        );
        assert_eq!(
            step,
            EnvelopeStep::Moved {
                target: 1,
                origin: [10.0, 20.0],
                prev: [10.0, 20.0],
                pointer: [14.0, 15.0],
                delta: [4.0, -5.0],
                total: [4.0, -5.0],
            }
        );

        // Escape cancels and returns the original state for exact restoration.
        let step = surf.step(
            EnvelopeInput {
                escape: true,
                primary_down: true,
                ..Default::default()
            },
            |_| 0.0,
        );
        assert!(matches!(
            step,
            EnvelopeStep::Cancelled {
                grab: EnvelopeGrab {
                    target: 1,
                    state,
                    ..
                }
            } if (state - 0.5).abs() < 1e-6
        ));
        assert!(!surf.is_dragging());

        // Disabling mid-drag releases cleanly.
        let _ = surf.step(
            EnvelopeInput {
                primary_pressed: true,
                pointer: Some([5.0, 5.0]),
                hit: Some(2),
                ..Default::default()
            },
            |_| 0.8,
        );
        let step = surf.step(
            EnvelopeInput {
                enabled: false,
                ..Default::default()
            },
            |_| 0.0,
        );
        assert_eq!(step, EnvelopeStep::Ended { target: 2 });
        assert!(!surf.is_dragging());

        // Reset gesture clears grab and reports target.
        let step = surf.step(
            EnvelopeInput {
                reset_gesture: true,
                hit: Some(2),
                ..Default::default()
            },
            |_| 0.0,
        );
        assert_eq!(step, EnvelopeStep::Reset { target: Some(2) });
    }
}
