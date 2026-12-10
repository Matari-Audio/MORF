//! Normalized, single-valued cubic Bézier curves for editors and response shapers.
//! No renderer, plugin, allocation or locking is needed to evaluate an existing curve.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurvePoint {
    pub phase: f32,
    pub value: f32,
}
impl CurvePoint {
    pub const fn new(phase: f32, value: f32) -> Self {
        Self { phase, value }
    }
    fn valid(self) -> bool {
        self.phase.is_finite()
            && self.value.is_finite()
            && (0. ..=1.).contains(&self.phase)
            && (0. ..=1.).contains(&self.value)
    }
    fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            phase: self.phase * (1. - t) + other.phase * t,
            value: self.value * (1. - t) + other.value * t,
        }
    }
}

/// Handles are absolute normalized coordinates, ordered horizontally within their segment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveHandles {
    pub outgoing: CurvePoint,
    pub incoming: CurvePoint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Outgoing,
    Incoming,
}

/// A single cubic, also the exact data a renderer consumes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicSegment {
    pub start: CurvePoint,
    pub handles: CurveHandles,
    pub end: CurvePoint,
}
impl CubicSegment {
    pub fn at(self, t: f32) -> CurvePoint {
        let t = if t.is_nan() { 0. } else { t.clamp(0., 1.) };
        let a = self.start.lerp(self.handles.outgoing, t);
        let b = self.handles.outgoing.lerp(self.handles.incoming, t);
        let c = self.handles.incoming.lerp(self.end, t);
        a.lerp(b, t).lerp(b.lerp(c, t), t)
    }
    fn time_at(self, phase: f32) -> f32 {
        let (mut low, mut high) = (0., 1.);
        // Bounded bisection handles vertical tangents without Newton's zero-derivative failure.
        for _ in 0..24 {
            let mid = (low + high) * 0.5;
            if self.at(mid).phase < phase {
                low = mid;
            } else {
                high = mid;
            }
        }
        (low + high) * 0.5
    }
    fn split(self, t: f32) -> (CurveHandles, CurvePoint, CurveHandles) {
        let a = self.start.lerp(self.handles.outgoing, t);
        let b = self.handles.outgoing.lerp(self.handles.incoming, t);
        let c = self.handles.incoming.lerp(self.end, t);
        let d = a.lerp(b, t);
        let e = b.lerp(c, t);
        (
            CurveHandles {
                outgoing: a,
                incoming: d,
            },
            d.lerp(e, t),
            CurveHandles {
                outgoing: e,
                incoming: c,
            },
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Curve {
    points: Vec<CurvePoint>,
    handles: Vec<CurveHandles>,
}
impl Curve {
    pub const MAX_POINTS: usize = 64;
    fn default_handles(points: &[CurvePoint]) -> Vec<CurveHandles> {
        points
            .windows(2)
            .map(|p| CurveHandles {
                outgoing: p[0].lerp(p[1], 1. / 3.),
                incoming: p[0].lerp(p[1], 2. / 3.),
            })
            .collect()
    }
    pub fn new(points: Vec<CurvePoint>) -> Result<Self, &'static str> {
        if !(2..=Self::MAX_POINTS).contains(&points.len()) {
            return Err("invalid curve point count");
        }
        let handles = Self::default_handles(&points);
        Self::from_parts(points, handles)
    }
    /// Validated import boundary for an owner's persistence format. Failure changes no live state.
    pub fn from_parts(
        points: Vec<CurvePoint>,
        handles: Vec<CurveHandles>,
    ) -> Result<Self, &'static str> {
        if !(2..=Self::MAX_POINTS).contains(&points.len())
            || handles.len() + 1 != points.len()
            || points[0].phase != 0.
            || points.last().is_none_or(|p| p.phase != 1.)
            || points.iter().any(|p| !p.valid())
            || points.windows(2).any(|p| p[0].phase >= p[1].phase)
            || handles.iter().enumerate().any(|(i, h)| {
                !h.outgoing.valid()
                    || !h.incoming.valid()
                    || h.outgoing.phase < points[i].phase
                    || h.incoming.phase > points[i + 1].phase
                    || h.outgoing.phase > h.incoming.phase
            })
        {
            return Err("invalid normalized Bézier curve");
        }
        Ok(Self { points, handles })
    }
    pub fn points(&self) -> &[CurvePoint] {
        &self.points
    }
    pub fn handles(&self) -> &[CurveHandles] {
        &self.handles
    }
    pub fn segment(&self, index: usize) -> Option<CubicSegment> {
        Some(CubicSegment {
            start: *self.points.get(index)?,
            handles: *self.handles.get(index)?,
            end: *self.points.get(index + 1)?,
        })
    }
    /// Clamp outside the domain. NaN chooses the start value; infinities choose their endpoint.
    pub fn evaluate(&self, phase: f32) -> f32 {
        if phase.is_nan() || phase <= 0. {
            return self.points[0].value;
        }
        if phase >= 1. {
            return self.points[self.points.len() - 1].value;
        }
        let index = self.points.partition_point(|p| p.phase <= phase) - 1;
        let Some(segment) = self.segment(index) else {
            return self.points[0].value;
        };
        segment.at(segment.time_at(phase)).value
    }
    fn constrain(&mut self, index: usize) {
        let h = &mut self.handles[index];
        h.outgoing.phase = h
            .outgoing
            .phase
            .clamp(self.points[index].phase, self.points[index + 1].phase);
        h.incoming.phase = h
            .incoming
            .phase
            .clamp(h.outgoing.phase, self.points[index + 1].phase);
        h.outgoing.value = h.outgoing.value.clamp(0., 1.);
        h.incoming.value = h.incoming.value.clamp(0., 1.);
    }
    pub fn move_point(&mut self, index: usize, phase: f32, value: f32) {
        if index >= self.points.len() || !phase.is_finite() || !value.is_finite() {
            return;
        }
        let phase = if index == 0 {
            0.
        } else if index == self.points.len() - 1 {
            1.
        } else {
            phase.clamp(
                self.points[index - 1].phase.next_up(),
                self.points[index + 1].phase.next_down(),
            )
        };
        let value = value.clamp(0., 1.);
        let old = self.points[index];
        self.points[index] = CurvePoint { phase, value };
        let translate = |h: &mut CurvePoint| {
            h.phase += phase - old.phase;
            h.value += value - old.value;
        };
        if index > 0 {
            translate(&mut self.handles[index - 1].incoming);
            self.constrain(index - 1);
        }
        if index < self.handles.len() {
            translate(&mut self.handles[index].outgoing);
            self.constrain(index);
        }
    }
    pub fn move_handle(&mut self, segment: usize, handle: Handle, point: CurvePoint) {
        if segment >= self.handles.len() || !point.phase.is_finite() || !point.value.is_finite() {
            return;
        }
        let h = &mut self.handles[segment];
        match handle {
            Handle::Outgoing => {
                h.outgoing = CurvePoint {
                    phase: point
                        .phase
                        .clamp(self.points[segment].phase, h.incoming.phase),
                    value: point.value.clamp(0., 1.),
                }
            }
            Handle::Incoming => {
                h.incoming = CurvePoint {
                    phase: point
                        .phase
                        .clamp(h.outgoing.phase, self.points[segment + 1].phase),
                    value: point.value.clamp(0., 1.),
                }
            }
        }
    }
    /// De Casteljau subdivision retains the curve's shape (up to f32 rounding).
    pub fn split(&mut self, phase: f32) -> Option<usize> {
        if !phase.is_finite() || phase <= 0. || phase >= 1. || self.points.len() == Self::MAX_POINTS
        {
            return None;
        }
        let index = self.points.partition_point(|p| p.phase < phase);
        if self.points[index].phase == phase {
            return None;
        }
        let segment = self.segment(index - 1)?;
        let (left, point, right) = segment.split(segment.time_at(phase));
        if point.phase <= segment.start.phase || point.phase >= segment.end.phase {
            return None;
        }
        self.points.insert(index, point);
        self.handles[index - 1] = left;
        self.handles.insert(index, right);
        Some(index)
    }
    pub fn insert(&mut self, point: CurvePoint) -> Option<usize> {
        if !point.valid() {
            return None;
        }
        let index = self.split(point.phase)?;
        self.move_point(index, point.phase, point.value);
        Some(index)
    }
    /// Removing a knot joins its neighbours with the two surviving outer handles.
    pub fn remove(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.points.len() - 1 {
            return false;
        }
        let incoming = self.handles.remove(index).incoming;
        self.handles[index - 1].incoming = incoming;
        self.points.remove(index);
        self.constrain(index - 1);
        true
    }
    pub fn linear() -> Self {
        let points = vec![CurvePoint::new(0., 0.), CurvePoint::new(1., 1.)];
        let handles = Self::default_handles(&points);
        Self { points, handles }
    }
}
impl Default for Curve {
    fn default() -> Self {
        let points = vec![
            CurvePoint::new(0., 0.5),
            CurvePoint::new(0.25, 1.),
            CurvePoint::new(0.75, 0.),
            CurvePoint::new(1., 0.5),
        ];
        let mut handles = Self::default_handles(&points);
        for (i, h) in handles.iter_mut().enumerate() {
            h.outgoing.value = points[i].value;
            h.incoming.value = points[i + 1].value;
        }
        Self { points, handles }
    }
}
