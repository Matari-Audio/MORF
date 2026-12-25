//! Pure, zero-dependency value normalization, modulation-span math, gesture reducer, and bounded
//! unique-ID animation/state set.
//!
//! Kept free of `morf` / platform dependencies so formal symbolic proofs (`#[cfg(kani)]`) verify
//! the exact production code with zero stubs or mocks.

/// Fine-drag pointer scaling factor (`Shift` held). Pinned equal to `morf::prelude::FINE_DRAG` by
/// a compile-time assertion in `value.rs`.
pub(crate) const FINE_DRAG_SCALE: f32 = 0.1;

/// Maximum discrete step count where `((k / s) * s).round() == k` holds across all IEEE-754 `f64`
/// grid points (`2^50` steps is far finer than any display or parameter resolution).
pub(crate) const MAX_SNAP_STEPS: usize = 1 << 50;

/// How a control's active span originates: from the minimum (`0.0`) or from centre (`0.5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Polarity {
    /// Active span runs `0.0 -> norm`.
    #[default]
    Unipolar,
    /// Active span runs `0.5 -> norm` (either side of centre).
    Bipolar,
}

impl Polarity {
    /// Neutral origin in normalized `0..=1` space (`0.0` unipolar, `0.5` bipolar).
    #[must_use]
    pub const fn origin(self) -> f32 {
        match self {
            Self::Unipolar => 0.0,
            Self::Bipolar => 0.5,
        }
    }

    /// Ordered `(lo, hi)` active span in `0..=1` for `norm`.
    #[must_use]
    pub fn span(self, norm: f32) -> (f32, f32) {
        let o = self.origin();
        let n = if norm.is_nan() {
            o
        } else {
            norm.clamp(0.0, 1.0)
        };
        (o.min(n), o.max(n))
    }

    /// Whether `norm` lies on the negative side of [`Self::origin`].
    #[must_use]
    pub fn is_negative(self, norm: f32) -> bool {
        self == Self::Bipolar && norm.is_finite() && norm < 0.5
    }
}

/// Ordered `(lo, hi)` modulation span starting from `norm` by `delta`, or `None` if empty/`NaN`.
#[must_use]
pub(crate) fn mod_span(norm: f32, delta: f32) -> Option<(f32, f32)> {
    if norm.is_nan() || delta.is_nan() {
        return None;
    }
    let a = norm.clamp(0.0, 1.0);
    let b = (a + delta).clamp(0.0, 1.0);
    ((b - a).abs() > 1e-4).then(|| (a.min(b), a.max(b)))
}

/// Ordered `(lo, hi)` modulation reach bounds in `[0.0, 1.0]`, or `None` if empty/`NaN`.
#[must_use]
pub(crate) fn mod_reach_bounds(lo: f32, hi: f32) -> Option<(f32, f32)> {
    if lo.is_nan() || hi.is_nan() {
        return None;
    }
    let a = lo.clamp(0.0, 1.0);
    let b = hi.clamp(0.0, 1.0);
    let (min, max) = (a.min(b), a.max(b));
    (max - min > 1e-4).then_some((min, max))
}

/// Ordered `((lo, hi), negative)` instantaneous modulation span from `norm` to `live`.
#[must_use]
pub(crate) fn mod_reach_live_span(live: Option<f32>, norm: f32) -> Option<((f32, f32), bool)> {
    let live = live?;
    if norm.is_nan() || live.is_nan() {
        return None;
    }
    let a = norm.clamp(0.0, 1.0);
    let b = live.clamp(0.0, 1.0);
    ((b - a).abs() > 1e-4).then(|| ((a.min(b), a.max(b)), b < a))
}

/// Snaps `norm` to the nearest of `steps + 1` positions; continuous when `steps` is 0.
/// Total on all IEEE-754 inputs: `NaN` and `-inf` map to `0.0`, `+inf` maps to `1.0`, and the
/// result is always finite and in `[0.0, 1.0]`.
#[must_use]
pub fn snap(norm: f64, steps: usize) -> f64 {
    if !norm.is_finite() {
        return if norm.is_infinite() && norm.is_sign_positive() {
            1.0
        } else {
            0.0
        };
    }
    let n = norm.clamp(0.0, 1.0);
    if steps == 0 || steps >= MAX_SNAP_STEPS {
        return n;
    }
    let s = steps as f64;
    ((n * s).round() / s).clamp(0.0, 1.0)
}

/// Maps `plain` in `lo..=hi` into normalized `[0.0, 1.0]`. Total on all inputs: non-finite bounds
/// or degenerate ranges (`lo >= hi`) return `0.0`, `NaN`/`-inf` return `0.0`, `+inf` returns `1.0`.
#[must_use]
pub(crate) fn ranged_to_norm(plain: f32, lo: f32, hi: f32) -> f64 {
    if !lo.is_finite() || !hi.is_finite() || hi <= lo {
        return 0.0;
    }
    if !plain.is_finite() {
        return if plain.is_infinite() && plain.is_sign_positive() {
            1.0
        } else {
            0.0
        };
    }
    let lo64 = f64::from(lo);
    let hi64 = f64::from(hi);
    let n = (f64::from(plain) - lo64) / (hi64 - lo64);
    if n.is_finite() {
        n.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub(crate) fn clamp_travel(travel: f32, base: f64, extent: f32) -> f32 {
    if !extent.is_finite() || extent <= 0.0 || !travel.is_finite() {
        return 0.0;
    }
    let b = if base.is_finite() {
        base.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    travel.clamp(-b * extent, (1.0 - b) * extent)
}

/// How far a hand has moved a value from where it took hold. It never rounds, so a value held on
/// a snap point still leaves it, however slow the drag.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Grip {
    anchor: f64,
    travel: f32,
}

impl Grip {
    pub(crate) fn new(at: f64) -> Self {
        Self {
            anchor: snap(at, 0),
            travel: 0.0,
        }
    }

    /// Moves by `delta_px` out of `extent` and returns the unrounded value, or `None` when
    /// nothing moved. `clamp` drops travel past the ends, so turning back acts at once.
    pub(crate) fn drag(
        &mut self,
        delta_px: f32,
        extent: f32,
        fine: bool,
        clamp: bool,
    ) -> Option<f64> {
        if !delta_px.is_finite() || delta_px == 0.0 || !extent.is_finite() || extent <= 0.0 {
            return None;
        }
        let travel = self.travel + delta_px * if fine { FINE_DRAG_SCALE } else { 1.0 };
        if !travel.is_finite() {
            return None;
        }
        self.travel = if clamp {
            clamp_travel(travel, self.anchor, extent)
        } else {
            travel
        };
        Some(snap(self.anchor + f64::from(self.travel / extent), 0))
    }
}

/// Compact bounded unique-ID map/set shared by `hover` and `press`.
/// Zero heap allocation when idle, strict capacity cap `CAP`, and zero duplicate keys.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimSet<K: Copy + Eq, V: Copy, const CAP: usize = 64> {
    entries: [Option<(K, V)>; CAP],
    len: usize,
}

impl<K: Copy + Eq, V: Copy, const CAP: usize> Default for AnimSet<K, V, CAP> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy + Eq, V: Copy, const CAP: usize> AnimSet<K, V, CAP> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: [None; CAP],
            len: 0,
        }
    }

    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        CAP
    }

    #[must_use]
    pub fn contains(&self, key: K) -> bool {
        self.get(key).is_some()
    }

    #[must_use]
    pub fn get(&self, key: K) -> Option<V> {
        let mut i = 0;
        while i < self.len {
            if let Some((k, v)) = self.entries[i]
                && k == key
            {
                return Some(v);
            }
            i += 1;
        }
        None
    }

    /// Inserts or updates `(key, value)`. If full (`CAP > 0`), evicts the oldest entry (slot 0)
    /// so capacity and uniqueness invariants always hold without panicking.
    pub fn insert(&mut self, key: K, value: V) {
        if CAP == 0 {
            return;
        }
        let mut i = 0;
        while i < self.len {
            if let Some((k, _)) = self.entries[i]
                && k == key
            {
                self.entries[i] = Some((key, value));
                return;
            }
            i += 1;
        }
        if self.len < CAP {
            self.entries[self.len] = Some((key, value));
            self.len += 1;
        } else {
            let mut j = 1;
            while j < CAP {
                self.entries[j - 1] = self.entries[j];
                j += 1;
            }
            self.entries[CAP - 1] = Some((key, value));
        }
    }

    /// Removes `key` if present, returning its previous value.
    pub fn remove(&mut self, key: K) -> Option<V> {
        let mut i = 0;
        while i < self.len {
            if let Some((k, v)) = self.entries[i]
                && k == key
            {
                self.len -= 1;
                self.entries[i] = self.entries[self.len];
                self.entries[self.len] = None;
                return Some(v);
            }
            i += 1;
        }
        None
    }

    pub fn clear(&mut self) {
        let mut i = 0;
        while i < self.len {
            self.entries[i] = None;
            i += 1;
        }
        self.len = 0;
    }

    #[cfg(kani)]
    pub(crate) fn check_invariants(&self) {
        assert!(self.len <= CAP);
        let mut i = 0;
        while i < CAP {
            if i < self.len {
                let Some((ki, _)) = self.entries[i] else {
                    panic!("active slot must be Some");
                };
                let mut j = i + 1;
                while j < self.len {
                    if let Some((kj, _)) = self.entries[j] {
                        assert!(ki != kj, "duplicate key in AnimSet");
                    }
                    j += 1;
                }
            } else {
                assert!(self.entries[i].is_none(), "trailing slot must be None");
            }
            i += 1;
        }
    }
}
