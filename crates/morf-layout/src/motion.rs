//! Analytical closed-form harmonic `Spring` solver (unconditionally stable for any `dt`).
//!
//! Supports critically damped, underdamped, and overdamped motion, mid-flight
//! velocity-preserving retargeting, exact 0 Hz idle settle detection, and
//! `LayoutSpring` frame interpolation.

use morf_core::Rect;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping_ratio: f32,
    pub pos_eps: f32,
    pub vel_eps: f32,
}

impl Spring {
    /// Critically damped studio UI spring (snappy, zero overshoot).
    #[must_use]
    pub const fn snappy(initial: f32) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness: 420.0,
            damping_ratio: 1.0,
            pos_eps: 1e-3,
            vel_eps: 1e-2,
        }
    }

    /// Retarget mid-flight preserving velocity (never restarts).
    #[inline]
    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    #[must_use]
    #[inline]
    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() <= self.pos_eps && self.velocity.abs() <= self.vel_eps
    }

    /// Exact closed-form ODE step. Returns `true` if still animating, `false` when settled (0 Hz idle).
    pub fn step(&mut self, dt: f32) -> bool {
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        if dt <= 0.0 {
            return false;
        }
        let omega = self.stiffness.max(1e-4).sqrt();
        let zeta = self.damping_ratio.max(0.0);
        let (x0, v0) = (self.value - self.target, self.velocity);

        let (x, v) = if (zeta - 1.0).abs() < 1e-4 {
            let exp = (-omega * dt).exp();
            let c2 = v0 + omega * x0;
            let nx = (x0 + c2 * dt) * exp;
            (nx, (c2 - omega * (x0 + c2 * dt)) * exp)
        } else if zeta < 1.0 {
            let wd = omega * (1.0 - zeta * zeta).sqrt();
            let exp = (-zeta * omega * dt).exp();
            let c2 = (v0 + zeta * omega * x0) / wd;
            let (sin, cos) = (wd * dt).sin_cos();
            (
                exp * (x0 * cos + c2 * sin),
                exp * ((c2 * wd - zeta * omega * x0) * cos - (x0 * wd + zeta * omega * c2) * sin),
            )
        } else {
            let root = (zeta * zeta - 1.0).sqrt();
            let (r1, r2) = (-omega * (zeta - root), -omega * (zeta + root));
            let c2 = (v0 - r1 * x0) / (r2 - r1);
            let c1 = x0 - c2;
            let (e1, e2) = ((r1 * dt).exp(), (r2 * dt).exp());
            (c1 * e1 + c2 * e2, c1 * r1 * e1 + c2 * r2 * e2)
        };

        self.value = self.target + x;
        self.velocity = v;
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

/// 4-channel analytical layout frame spring for `.animate_layout()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutSpring {
    pub x: Spring,
    pub y: Spring,
    pub w: Spring,
    pub h: Spring,
}

impl LayoutSpring {
    #[must_use]
    pub const fn new(r: Rect) -> Self {
        Self {
            x: Spring::snappy(r.x),
            y: Spring::snappy(r.y),
            w: Spring::snappy(r.w),
            h: Spring::snappy(r.h),
        }
    }

    pub fn set_target(&mut self, r: Rect) {
        self.x.set_target(r.x);
        self.y.set_target(r.y);
        self.w.set_target(r.w);
        self.h.set_target(r.h);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.x.step(dt) | self.y.step(dt) | self.w.step(dt) | self.h.step(dt)
    }

    #[must_use]
    pub const fn current(&self) -> Rect {
        Rect::new(self.x.value, self.y.value, self.w.value, self.h.value)
    }
}

/// Parametric easing curve over normalized time `t ∈ [0, 1]`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Ease {
    Linear,
    InQuad,
    OutQuad,
    InOutQuad,
    InCubic,
    #[default]
    OutCubic,
    InOutCubic,
    OutExpo,
    CubicBezier(f32, f32, f32, f32),
}

impl Ease {
    pub const OUT: Self = Self::OutCubic;
    pub const IN_OUT: Self = Self::InOutCubic;

    #[must_use]
    pub fn eval(self, t: f32) -> f32 {
        if !t.is_finite() || t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        match self {
            Self::Linear => t,
            Self::InQuad => t * t,
            Self::OutQuad => 1.0 - (1.0 - t) * (1.0 - t),
            Self::InOutQuad => {
                if t < 0.5 {
                    2.0 * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(2) * 0.5
                }
            }
            Self::InCubic => t * t * t,
            Self::OutCubic => 1.0 - (1.0 - t).powi(3),
            Self::InOutCubic => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
                }
            }
            Self::OutExpo => 1.0 - 2.0_f32.powf(-10.0 * t),
            Self::CubicBezier(x1, y1, x2, y2) => {
                eval_cubic_bezier(x1.clamp(0.0, 1.0), y1, x2.clamp(0.0, 1.0), y2, t)
            }
        }
    }
}

fn eval_cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let sample = |a: f32, b: f32, u: f32| {
        (((3.0 * a - 3.0 * b + 1.0) * u + (3.0 * b - 6.0 * a)) * u + 3.0 * a) * u
    };
    let slope = |a: f32, b: f32, u: f32| {
        (3.0 * (3.0 * a - 3.0 * b + 1.0) * u + 2.0 * (3.0 * b - 6.0 * a)) * u + 3.0 * a
    };
    let (mut lo, mut hi, mut u) = (0.0_f32, 1.0_f32, x);
    for _ in 0..8 {
        let err = sample(x1, x2, u) - x;
        if err.abs() < 1e-5 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let d = slope(x1, x2, u);
        let next = if d.abs() > 1e-5 {
            u - err / d
        } else {
            0.5 * (lo + hi)
        };
        u = if next > lo && next < hi {
            next
        } else {
            0.5 * (lo + hi)
        };
    }
    sample(y1, y2, u)
}

/// Retargetable timed transition with a parametric [`Ease`] curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tween {
    pub from: f32,
    pub to: f32,
    pub value: f32,
    pub elapsed: f32,
    pub duration: f32,
    pub ease: Ease,
}

impl Tween {
    #[must_use]
    pub const fn new(initial: f32, duration: f32, ease: Ease) -> Self {
        Self {
            from: initial,
            to: initial,
            value: initial,
            elapsed: duration,
            duration,
            ease,
        }
    }
    #[inline]
    #[must_use]
    pub fn is_settled(&self) -> bool {
        (self.value - self.to).abs() <= 1e-5 && self.elapsed >= self.duration
    }
    #[inline]
    pub fn snap(&mut self, target: f32) {
        (self.from, self.to, self.value, self.elapsed) = (target, target, target, self.duration);
    }
    pub fn retarget(&mut self, target: f32, duration: f32, ease: Ease) {
        (self.duration, self.ease) = (duration.max(0.0), ease);
        if (self.to - target).abs() > 1e-5 {
            (self.from, self.to, self.elapsed) = (self.value, target, 0.0);
        }
    }
    /// Advances by `dt` seconds; returns `true` while still animating, `false` when settled.
    pub fn step(&mut self, dt: f32) -> bool {
        if self.is_settled() {
            self.value = self.to;
            return false;
        }
        if dt <= 0.0 {
            return true;
        }
        self.elapsed += dt;
        if self.duration <= 0.0 || self.elapsed >= self.duration {
            (self.value, self.elapsed) = (self.to, self.duration);
            false
        } else {
            self.value =
                self.from + (self.to - self.from) * self.ease.eval(self.elapsed / self.duration);
            true
        }
    }
}
