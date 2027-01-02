//! A moose plugin param as a kit [`Value`]: name, steps, default, metadata, semantic snap/detents
//! and text come from the param, and every gesture reaches the host through the param's
//! `TypedBridge`, or a host-invisible store for `Params::local`.

use std::borrow::Cow;

use moose_morf::plugin::{ParamHints, ParamInfo, ParamSnap, ParamUnit};
use moose_morf::{Param, Params};
use morf::prelude::Mods;

use crate::snap::{SnapGrid, SnapMode, SnapSpec, coarse_ticks, snap_norm};
use crate::value::{BindingKey, Value, Values};

/// One param of a plugin's [`Params`], borrowed for one control call.
///
/// Multiple `Bound` handles may coexist for the same [`Params`] store because [`Params`]
/// coordinates parameter gestures via interior mutability.
#[derive(Debug, Clone, Copy)]
pub struct Bound<'a, P: Param> {
    params: &'a Params<P>,
    p: P,
}

/// Binds a param to a control: `knob(ui, t, &mut v.p.bind(P::Gain))`.
pub trait Bind<P: Param> {
    fn bind(&self, p: P) -> Bound<'_, P>;
}

impl<P: Param> Bind<P> for Params<P> {
    fn bind(&self, p: P) -> Bound<'_, P> {
        Bound { params: self, p }
    }
}

impl<P: Param + Copy> Values<P> for Params<P> {
    fn value(&mut self, p: P) -> impl Value {
        self.bind(p)
    }
}

impl<P: Param + Copy> Bound<'_, P> {
    /// Resolves the semantic [`SnapSpec`] from `ParamHints::{snap, detents}` and
    /// `ParamInfo::{unit, range}`. Returns `None` for discrete params, invalid ranges, or
    /// `ParamSnap::None` with no explicit detents.
    #[must_use]
    pub fn snap_spec(&self) -> Option<SnapSpec> {
        if self.steps() > 0 {
            return None;
        }
        let info = self.params.info(self.p)?;
        let hints = self.params.hints(self.p);
        resolve_snap_spec(info, hints)
    }
}

fn resolve_snap_spec(info: &ParamInfo, hints: ParamHints) -> Option<SnapSpec> {
    let min = info.range.min();
    let max = info.range.max();
    if !min.is_finite() || !max.is_finite() || max <= min {
        return None;
    }
    let crosses_zero = min < 0.0 && max > 0.0;
    let with_zero = |mut spec: SnapSpec| {
        if crosses_zero {
            spec = spec.detents(&[0.0][..]);
        }
        spec
    };

    let mut spec = match hints.snap {
        ParamSnap::None => {
            if hints.detents.is_empty() {
                return None;
            }
            SnapSpec::new(SnapGrid::None)
        }
        ParamSnap::Auto => match info.unit {
            ParamUnit::Db => SnapSpec::db(min, max),
            ParamUnit::Hz => SnapSpec::hz(),
            ParamUnit::Milliseconds => SnapSpec::from_unit("ms", min, max),
            ParamUnit::Seconds => SnapSpec::from_unit("s", min, max),
            ParamUnit::Percent => SnapSpec::percent(min, max),
            ParamUnit::Semitones => SnapSpec::semitones(min, max),
            ParamUnit::Pan => SnapSpec::pan_range(min, max),
            ParamUnit::Degrees => SnapSpec::from_unit("°", min, max),
            ParamUnit::Custom(s) => SnapSpec::from_unit(s, min, max),
            ParamUnit::None => {
                if crosses_zero {
                    SnapSpec::bipolar_unit()
                } else {
                    SnapSpec::new(SnapGrid::LinearDivisions(12))
                }
            }
        },
        ParamSnap::Percent => SnapSpec::percent(min, max),
        ParamSnap::Pan => SnapSpec::pan_range(min, max),
        ParamSnap::Db => SnapSpec::db(min, max),
        ParamSnap::LinearGain => SnapSpec::new(SnapGrid::LinearGain3Db),
        ParamSnap::Hz => SnapSpec::hz(),
        ParamSnap::Cutoff => SnapSpec::cutoff(),
        ParamSnap::Time => SnapSpec::from_unit("ms", min, max),
        ParamSnap::Q => SnapSpec::new(SnapGrid::FilterQ),
        ParamSnap::Semitones => SnapSpec::semitones(min, max),
        ParamSnap::Transpose => with_zero(SnapSpec::new(SnapGrid::PitchLandmarks)),
        ParamSnap::Cents => SnapSpec::cents(min, max),
        ParamSnap::Phase => with_zero(SnapSpec::new(SnapGrid::Phase24)),
        ParamSnap::Degrees => SnapSpec::from_unit("°", min, max),
        ParamSnap::Slope => SnapSpec::new(SnapGrid::Slope6Db),
        ParamSnap::Ratio => SnapSpec::new(SnapGrid::PowersOfTwo),
        ParamSnap::Voices => SnapSpec::new(SnapGrid::Voices),
        ParamSnap::Divisions(0) => {
            if hints.detents.is_empty() {
                return None;
            }
            SnapSpec::new(SnapGrid::None)
        }
        ParamSnap::Divisions(n) => with_zero(SnapSpec::new(SnapGrid::LinearDivisions(n))),
    };

    if !hints.detents.is_empty() {
        spec.detents = merge_detents(spec.detents, hints.detents);
    }

    Some(spec)
}

fn merge_detents(base: Cow<'static, [f64]>, extra: &'static [f64]) -> Cow<'static, [f64]> {
    if base.is_empty() {
        return Cow::Borrowed(extra);
    }
    let all_base_in_extra = base.iter().all(|b| {
        b.is_finite()
            && extra
                .iter()
                .any(|e| e.is_finite() && (*e - *b).abs() <= 1e-9)
    });
    if all_base_in_extra {
        return Cow::Borrowed(extra);
    }
    let mut merged: Vec<f64> = Vec::with_capacity(base.len() + extra.len());
    for &d in base.iter().chain(extra.iter()) {
        if !d.is_finite() {
            continue;
        }
        if !merged.iter().any(|&prev| (prev - d).abs() <= 1e-9) {
            merged.push(d);
        }
    }
    Cow::Owned(merged)
}

impl<P: Param + Copy> Value for Bound<'_, P> {
    fn id(&self) -> String {
        self.p.id()
    }
    fn name(&self) -> String {
        self.params.name(self.p).to_owned()
    }
    fn hit_id(&self) -> morf::Id {
        self.params.id(self.p)
    }
    fn label(&self) -> Cow<'static, str> {
        self.params.name(self.p).into()
    }
    fn description(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.params.hints(self.p).description)
    }
    fn norm(&self) -> f64 {
        self.params.norm(self.p)
    }
    fn default_norm(&self) -> f64 {
        self.params.default_norm(self.p)
    }
    fn bipolar(&self) -> bool {
        self.params.bipolar(self.p)
    }
    fn steps(&self) -> usize {
        self.params.step_count(self.p)
    }
    fn text(&self) -> String {
        self.params.text(self.p)
    }
    fn format_at(&self, norm: f64) -> Option<String> {
        self.params
            .info(self.p)
            .map(|_| self.params.format_at(self.p, norm))
    }
    fn widest_text(&self) -> Option<Cow<'static, str>> {
        let s = self.params.widest_text(self.p);
        (!s.is_empty()).then(|| Cow::Owned(s.to_owned()))
    }
    fn snap_ticks(&self) -> Option<Cow<'_, [f32]>> {
        let info = self.params.info(self.p)?;
        let spec = self.snap_spec()?;
        let ticks = coarse_ticks(
            |n| info.range.denormalize(n),
            |p| info.range.normalize(p),
            &spec,
        );
        (!ticks.is_empty()).then_some(Cow::Owned(ticks))
    }
    fn detents(&self) -> Option<Cow<'_, [f32]>> {
        let slice = self.params.cached_detents(self.p, || {
            let Some(info) = self.params.info(self.p) else {
                return Vec::new();
            };
            let Some(spec) = self.snap_spec() else {
                return Vec::new();
            };
            if spec.detents.is_empty() {
                return Vec::new();
            }
            let min = info.range.min();
            let max = info.range.max();
            let mut out: Vec<f32> = spec
                .detents
                .iter()
                .copied()
                .filter(|d| d.is_finite() && *d >= min && *d <= max)
                .map(|d| info.range.normalize(d) as f32)
                .filter(|n| (0.0..=1.0).contains(n))
                .collect();
            out.sort_by(f32::total_cmp);
            out.dedup_by(|a, b| (*a - *b).abs() <= 1e-6);
            out
        });
        (!slice.is_empty()).then_some(Cow::Borrowed(slice))
    }
    fn parse(&self, text: &str) -> Option<f64> {
        self.params.parse(self.p, text)
    }
    fn snapped(&self, norm: f64, mods: Mods) -> Option<f64> {
        self.snapped_detail(norm, mods).map(|(n, _)| n)
    }
    fn snapped_detail(&self, norm: f64, mods: Mods) -> Option<(f64, SnapMode)> {
        let info = self.params.info(self.p)?;
        let spec = self.snap_spec()?;
        let outcome = snap_norm(
            norm,
            |n| info.range.denormalize(n),
            |p| info.range.normalize(p),
            &spec,
            mods.command(),
            mods.alt || (mods.shift && !mods.command()),
        );
        match outcome.mode {
            SnapMode::Free => None,
            mode => Some((outcome.norm, mode)),
        }
    }
    fn begin(&mut self) {
        self.params.begin(self.p);
    }
    fn set(&mut self, norm: f64) {
        self.params.update(self.p, norm);
    }
    fn end(&mut self) {
        self.params.end(self.p);
    }
    fn binding_key(&self) -> Option<BindingKey> {
        Some(BindingKey::moose(
            self.params.store_id(),
            self.p.index() as u64,
        ))
    }
}
