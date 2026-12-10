//! Architectural C2 Meridian Lathe, Nodal Circle Indicators & ±60° Oblique Strike Protractor.
//!
//! Pure plain-data rendering (`Vec<Draw>`) and pixel-exact screen projection / handle picking
//! so the Foundry editor can drive 1:1 dragging on the 5 profile stations, crown height,
//! strike height, and oblique strike angle without any `bell-fdtd` dependency.

use morf::Rect;
use morf::geometry::Point;
use morf::geometry::vector::{Draw, Path};

use super::theme::{DraftPalette, arrowhead, dashed, paint, segment, srgb_color, stroke};

/// One sampled station along the bell's meridian (`xi = 0.0` lip -> `1.0` crown).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeridianPoint {
    pub xi: f64,
    pub r_out: f64,
    pub r_in: f64,
    pub z: f64,
}

/// Modal nodal circle marker along the meridian.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodalTick {
    pub xi: f64,
    /// `true` when the active strike height sits near this nodal circle (suppresses the partial).
    pub suppressed: bool,
}

/// One editable C2 profile station handle (`Lip`, `Flare`, `Waist`, `Shoulder`, `Crown`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KnotHandle {
    pub xi: f64,
    pub r_out: f64,
    pub z: f64,
    pub active: bool,
}

/// Optional exterior laminate coating or interior water fill visualization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeridianCoating {
    None,
    Layer { thickness_mm: f64 },
    WaterFill { fill_frac: f64 },
}

/// Plain-data snapshot rendered by the architectural meridian lathe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeridianState<'a> {
    pub samples: &'a [MeridianPoint],
    pub knots: &'a [KnotHandle],
    pub nodes: &'a [NodalTick],
    pub show_nodes: bool,
    pub coating: MeridianCoating,
    pub strike_xi: f64,
    pub strike_angle_deg: f64,
    pub is_clapper: bool,
    pub pulse: f64,
    pub rim_flex: f64,
    pub material_rgb: [f32; 3],
}

/// Grabbable interactive target on the meridian drafting canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeridianHit {
    Knot(usize),
    CrownHeight,
    StrikeHeight,
    StrikeAngle,
}

/// Screen-space coordinate mapping shared identically between rendering and hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeridianLayout {
    pub bed: Rect,
    pub center_x: f32,
    pub base_y: f32,
    pub scale: f32,
    pub max_r: f64,
    pub max_z: f64,
}

/// Exact screen-space geometry of the oblique strike protractor & exciter head.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrikeGeometry {
    /// Contact point on the left outer wall (mallet) or left inner wall (clapper).
    pub impact: Point,
    /// Unit vector normal to the wall pointing toward the exciter side.
    pub normal: (f32, f32),
    /// Unit vector tangent to the wall pointing upward toward the crown.
    pub tangent: (f32, f32),
    /// Unit vector along the oblique strike angle (`normal * cos θ + tangent * sin θ`).
    pub approach: (f32, f32),
    /// Screen position of the draggable angle handle on the protractor arc.
    pub angle_handle: Point,
    /// Protractor arc radius in logical pixels.
    pub protractor_r: f32,
}

const MAX_STRIKE_ANGLE_DEG: f64 = 60.0;
const GRAB_R_PX: f32 = 12.0;

#[inline]
fn flex_offset(xi: f64, rim_flex: f64, max_r: f64) -> f64 {
    if !rim_flex.is_finite() {
        return 0.0;
    }
    let w = (1.0 - xi.clamp(0.0, 1.0)).powi(2);
    rim_flex.clamp(-1.0, 1.0) * 0.04 * max_r * w
}

impl MeridianLayout {
    /// Compute uniform-aspect screen mapping inside `r` with room for nodal ticks, knots,
    /// crown height grip, and the ±60° strike protractor.
    #[must_use]
    pub fn compute(r: Rect, samples: &[MeridianPoint]) -> Self {
        let bed = Rect {
            x: r.x + 1.0,
            y: r.y + 1.0,
            w: (r.w - 2.0).max(24.0),
            h: (r.h - 2.0).max(24.0),
        };
        let mut max_r = 0.15_f64;
        let mut max_z = 0.25_f64;
        for s in samples {
            if s.r_out.is_finite() {
                max_r = max_r.max(s.r_out.abs());
            }
            if s.z.is_finite() {
                max_z = max_z.max(s.z);
            }
        }
        // Fill the frame boldly while keeping clean room for the ±60° protractor and right knots.
        let scale_x = (bed.w * 0.46) / (max_r as f32 * 1.16).max(0.05);
        let scale_y = (bed.h * 0.82) / (max_z as f32).max(0.05);
        let scale = scale_x.min(scale_y).max(1.0);
        let center_x = bed.x + bed.w * 0.52;
        let base_y = bed.y + bed.h * 0.90;
        Self {
            bed,
            center_x,
            base_y,
            scale,
            max_r,
            max_z,
        }
    }

    /// Map `(signed_r_m, z_m)` into logical screen coordinates.
    #[must_use]
    pub fn to_screen(&self, signed_r: f64, z: f64) -> Point {
        Point::new(
            self.center_x + signed_r as f32 * self.scale,
            self.base_y - z as f32 * self.scale,
        )
    }

    /// Inverse of [`Self::to_screen`]: logical screen coordinates -> `(signed_r_m, z_m)`.
    #[must_use]
    pub fn from_screen(&self, pt: Point) -> (f64, f64) {
        (
            f64::from((pt.x - self.center_x) / self.scale),
            f64::from((self.base_y - pt.y) / self.scale),
        )
    }

    /// Screen position of the crown height handle centered above the bell apex.
    #[must_use]
    pub fn crown_handle(&self, samples: &[MeridianPoint]) -> Point {
        let top_z =
            samples.last().map_or(
                self.max_z,
                |s| if s.z.is_finite() { s.z } else { self.max_z },
            );
        let apex = self.to_screen(0.0, top_z);
        Point::new(apex.x, apex.y - 10.0)
    }

    /// Screen position of one editable C2 profile station handle on the right outer wall.
    #[must_use]
    pub fn knot_point(&self, knot: &KnotHandle, rim_flex: f64) -> Point {
        let flex = flex_offset(knot.xi, rim_flex, self.max_r);
        self.to_screen((knot.r_out + flex).max(0.005), knot.z)
    }

    /// Compute exact screen-space impact point, local wall normal/tangent, and ±60° angle handle.
    #[must_use]
    pub fn strike_geometry(&self, state: &MeridianState<'_>) -> StrikeGeometry {
        let xi = if state.strike_xi.is_finite() {
            state.strike_xi.clamp(0.02, 0.96)
        } else {
            0.15
        };
        let p_mid = sample_at_xi(state.samples, xi);
        let eps = 0.025;
        let p_lo = sample_at_xi(state.samples, (xi - eps).max(0.0));
        let p_hi = sample_at_xi(state.samples, (xi + eps).min(1.0));

        let r_at = |p: MeridianPoint| {
            let base = if state.is_clapper { p.r_in } else { p.r_out };
            (base + flex_offset(p.xi, state.rim_flex, self.max_r)).max(0.004)
        };

        let s_mid = self.to_screen(-r_at(p_mid), p_mid.z);
        let s_lo = self.to_screen(-r_at(p_lo), p_lo.z);
        let s_hi = self.to_screen(-r_at(p_hi), p_hi.z);

        let mut tx = s_hi.x - s_lo.x;
        let mut ty = s_hi.y - s_lo.y;
        let t_len = tx.hypot(ty);
        if t_len < 1e-4 {
            tx = 0.0;
            ty = -1.0;
        } else {
            tx /= t_len;
            ty /= t_len;
            if ty > 0.0 {
                tx = -tx;
                ty = -ty;
            }
        }
        // Left-side wall: tangent points up (ty <= 0).
        // Outward normal (external mallet) points left: (ty, -tx).
        // Inward normal (internal clapper) points right into bore: (-ty, tx).
        let (nx, ny) = if state.is_clapper {
            (-ty, tx)
        } else {
            (ty, -tx)
        };

        let angle_rad = if state.strike_angle_deg.is_finite() {
            state
                .strike_angle_deg
                .clamp(-MAX_STRIKE_ANGLE_DEG, MAX_STRIKE_ANGLE_DEG)
                .to_radians() as f32
        } else {
            0.0
        };
        let (sa, ca) = angle_rad.sin_cos();
        let approach = (nx * ca + tx * sa, ny * ca + ty * sa);

        let r_in_px = (r_at(p_mid) as f32 * self.scale).max(10.0);
        let protractor_r = if state.is_clapper {
            (r_in_px * 0.82).clamp(18.0, 34.0)
        } else {
            (self.bed.w * 0.13).clamp(24.0, 40.0)
        };

        let angle_handle = Point::new(
            s_mid.x + approach.0 * protractor_r,
            s_mid.y + approach.1 * protractor_r,
        );
        StrikeGeometry {
            impact: s_mid,
            normal: (nx, ny),
            tangent: (tx, ty),
            approach,
            angle_handle,
            protractor_r,
        }
    }
}

/// Linearly interpolate the meridian profile at normalized arc coordinate `xi` (`0..=1`).
#[must_use]
pub fn sample_at_xi(samples: &[MeridianPoint], xi: f64) -> MeridianPoint {
    if samples.is_empty() {
        return MeridianPoint {
            xi: xi.clamp(0.0, 1.0),
            r_out: 0.25,
            r_in: 0.22,
            z: xi.clamp(0.0, 1.0) * 0.5,
        };
    }
    if samples.len() == 1 {
        return samples[0];
    }
    let q = xi.clamp(0.0, 1.0);
    if q <= samples[0].xi {
        return samples[0];
    }
    for win in samples.windows(2) {
        let (a, b) = (win[0], win[1]);
        if q <= b.xi {
            let span = (b.xi - a.xi).max(1e-9);
            let t = ((q - a.xi) / span).clamp(0.0, 1.0);
            return MeridianPoint {
                xi: q,
                r_out: a.r_out + (b.r_out - a.r_out) * t,
                r_in: a.r_in + (b.r_in - a.r_in) * t,
                z: a.z + (b.z - a.z) * t,
            };
        }
    }
    *samples.last().expect("non-empty samples")
}

/// Interpolate `(r_in, r_out)` at a given physical height `z` along the profile.
fn radii_at_z(samples: &[MeridianPoint], z: f64) -> Option<(f64, f64)> {
    if samples.len() < 2 {
        return None;
    }
    for win in samples.windows(2) {
        let (a, b) = (win[0], win[1]);
        let (lo, hi) = if a.z <= b.z { (a, b) } else { (b, a) };
        if z >= lo.z && z <= hi.z {
            let span = (hi.z - lo.z).max(1e-9);
            let t = ((z - lo.z) / span).clamp(0.0, 1.0);
            return Some((
                lo.r_in + (hi.r_in - lo.r_in) * t,
                lo.r_out + (hi.r_out - lo.r_out) * t,
            ));
        }
    }
    None
}

/// Pick the closest interactive meridian handle within grab radius of `pt`.
#[must_use]
pub fn pick_handle(r: Rect, pt: Point, state: &MeridianState<'_>) -> Option<MeridianHit> {
    if !pt.x.is_finite() || !pt.y.is_finite() {
        return None;
    }
    let lay = MeridianLayout::compute(r, state.samples);
    let sg = lay.strike_geometry(state);

    let mut best: Option<(MeridianHit, f32)> = None;
    let mut consider = |hit: MeridianHit, target: Point, bias: f32| {
        let d = (target.x - pt.x).hypot(target.y - pt.y);
        if d <= GRAB_R_PX {
            let score = d - bias;
            if best.is_none_or(|(_, s)| score < s) {
                best = Some((hit, score));
            }
        }
    };

    // Prioritize angle handle slightly when close to the strike point.
    consider(MeridianHit::StrikeAngle, sg.angle_handle, 2.0);
    consider(MeridianHit::StrikeHeight, sg.impact, 1.0);
    consider(
        MeridianHit::CrownHeight,
        lay.crown_handle(state.samples),
        0.5,
    );
    for (idx, knot) in state.knots.iter().enumerate() {
        consider(
            MeridianHit::Knot(idx),
            lay.knot_point(knot, state.rim_flex),
            0.0,
        );
    }
    best.map(|(h, _)| h)
}

/// Convert a pointer position during a `StrikeAngle` drag into a clamped `±60°` angle.
#[must_use]
pub fn strike_angle_from_point(r: Rect, pt: Point, state: &MeridianState<'_>) -> f64 {
    let lay = MeridianLayout::compute(r, state.samples);
    let sg = lay.strike_geometry(state);
    let vx = pt.x - sg.impact.x;
    let vy = pt.y - sg.impact.y;
    let v_n = vx * sg.normal.0 + vy * sg.normal.1;
    let v_t = vx * sg.tangent.0 + vy * sg.tangent.1;
    f64::from(v_t.atan2(v_n.max(1e-3)).to_degrees())
        .clamp(-MAX_STRIKE_ANGLE_DEG, MAX_STRIKE_ANGLE_DEG)
}

/// Convert a pointer position during a `StrikeHeight` drag into normalized meridian `xi`.
#[must_use]
pub fn strike_xi_from_point(r: Rect, pt: Point, samples: &[MeridianPoint]) -> f64 {
    let lay = MeridianLayout::compute(r, samples);
    let (_, z) = lay.from_screen(pt);
    if samples.len() < 2 {
        return (z / lay.max_z.max(1e-4)).clamp(0.02, 0.95);
    }
    let mut best_xi = 0.15_f64;
    let mut best_err = f64::INFINITY;
    for win in samples.windows(2) {
        let (a, b) = (win[0], win[1]);
        let dz = b.z - a.z;
        let t = if dz.abs() > 1e-9 {
            ((z - a.z) / dz).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let z_interp = a.z + dz * t;
        let err = (z_interp - z).abs();
        if err < best_err {
            best_err = err;
            best_xi = a.xi + (b.xi - a.xi) * t;
        }
    }
    best_xi.clamp(0.02, 0.95)
}

/// Render the architectural meridian lathe using the canonical foundry drafting palette.
#[must_use]
pub fn draw_meridian(r: Rect, state: &MeridianState<'_>) -> Vec<Draw> {
    draw_meridian_with_palette(r, state, &DraftPalette::default())
}

/// Render the architectural meridian lathe with an explicit [`DraftPalette`].
#[must_use]
pub fn draw_meridian_with_palette(
    r: Rect,
    state: &MeridianState<'_>,
    pal: &DraftPalette,
) -> Vec<Draw> {
    let lay = MeridianLayout::compute(r, state.samples);
    let bed_geo = morf::geometry::Rect::new(lay.bed.x, lay.bed.y, lay.bed.w, lay.bed.h);

    let mut ops = Vec::with_capacity(4);
    let mut inner = Vec::with_capacity(96);

    // 1. Minimal center axis hairline (nestless & borderless directly on the white canvas).
    draw_grid(&mut inner, &lay, pal);

    if state.samples.len() >= 2 {
        // 2. Optional water fill inside cavity (drawn behind walls).
        if let MeridianCoating::WaterFill { fill_frac } = state.coating {
            draw_water_fill(&mut inner, &lay, state, fill_frac, pal);
        }

        // 3. Full mirrored body wash + left outer silhouette + dashed inner bore.
        draw_silhouette(&mut inner, &lay, state, pal);

        // 4. Optional exterior laminate coating offset line.
        if let MeridianCoating::Layer { thickness_mm } = state.coating {
            draw_coating_layer(&mut inner, &lay, state, thickness_mm, pal);
        }

        // 5. Right-half wall cross-section (tinted fill + 45° architectural hatching + crisp ink rim).
        draw_right_wall_section(&mut inner, &lay, state, pal);

        // 6. Left-side nodal circle ticks & suppressed-node oxide alerts.
        if state.show_nodes {
            draw_nodal_ticks(&mut inner, &lay, state, pal);
        }

        // 7. ±60° oblique strike protractor, force vectors (F_n / F_t), and recoil exciter head.
        draw_strike_protractor(&mut inner, &lay, state, pal);

        // 8. Editable C2 knot handles (right) & crown height handle (apex).
        draw_handles(&mut inner, &lay, state, pal);
    }

    ops.push(Draw::Clip {
        rect: bed_geo,
        ops: inner,
    });
    ops
}

fn draw_grid(ops: &mut Vec<Draw>, lay: &MeridianLayout, pal: &DraftPalette) {
    // Whisper lip baseline only — no horizontal grid cage.
    let y0 = lay.to_screen(0.0, 0.0).y;
    ops.push(Draw::stroke(
        segment(
            Point::new(lay.bed.x + 12.0, y0),
            Point::new(lay.bed.x + lay.bed.w - 12.0, y0),
        ),
        paint(pal.rule()),
        stroke(1.0),
    ));
    // Vertical dashed drafting centerline.
    ops.push(Draw::stroke(
        segment(
            Point::new(lay.center_x, lay.bed.y + 8.0),
            Point::new(lay.center_x, lay.bed.y + lay.bed.h - 8.0),
        ),
        paint(pal.blueprint_alpha(0.45)),
        dashed(1.0, &[6.0, 4.0]),
    ));
}

fn draw_silhouette(
    ops: &mut Vec<Draw>,
    lay: &MeridianLayout,
    state: &MeridianState<'_>,
    pal: &DraftPalette,
) {
    // Full outer silhouette body wash.
    let mut body = Path::new();
    for (i, s) in state.samples.iter().enumerate() {
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        let p = lay.to_screen(-(s.r_out + flex).max(0.004), s.z);
        if i == 0 {
            body.move_to(p);
        } else {
            body.line_to(p);
        }
    }
    for s in state.samples.iter().rev() {
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        let p = lay.to_screen((s.r_out + flex).max(0.004), s.z);
        body.line_to(p);
    }
    body.close();
    let wash = srgb_color(state.material_rgb, 1.0)
        .mix(pal.card(), 0.72)
        .with_alpha(0.55);
    ops.push(Draw::fill(body, paint(wash)));

    // Left outer contour + crown cap bridge.
    let mut left_out = Path::new();
    for (i, s) in state.samples.iter().enumerate() {
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        let p = lay.to_screen(-(s.r_out + flex).max(0.004), s.z);
        if i == 0 {
            left_out.move_to(p);
        } else {
            left_out.line_to(p);
        }
    }
    if let Some(last) = state.samples.last() {
        let flex = flex_offset(last.xi, state.rim_flex, lay.max_r);
        left_out.line_to(lay.to_screen((last.r_out + flex).max(0.004), last.z));
    }
    ops.push(Draw::stroke(left_out, paint(pal.ink()), stroke(2.4)));

    // Crisp dashed left inner bore wall so the user reads shell thickness on both halves.
    let mut left_in = Path::new();
    for (i, s) in state.samples.iter().enumerate() {
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        let p = lay.to_screen(-(s.r_in + flex).max(0.002), s.z);
        if i == 0 {
            left_in.move_to(p);
        } else {
            left_in.line_to(p);
        }
    }
    ops.push(Draw::stroke(
        left_in,
        paint(pal.ink_alpha(0.45)),
        dashed(1.4, &[4.0, 3.0]),
    ));
}

fn draw_water_fill(
    ops: &mut Vec<Draw>,
    lay: &MeridianLayout,
    state: &MeridianState<'_>,
    fill_frac: f64,
    pal: &DraftPalette,
) {
    if !fill_frac.is_finite() || fill_frac <= 0.005 {
        return;
    }
    let z_water = fill_frac.clamp(0.01, 0.95) * lay.max_z;
    let Some((r_top_in, _)) = radii_at_z(state.samples, z_water) else {
        return;
    };

    let mut fill_path = Path::new();
    let mut started = false;
    // Climb left inner wall from lip up to water level.
    for s in state.samples {
        if s.z > z_water {
            break;
        }
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        let p = lay.to_screen(-(s.r_in + flex).max(0.002), s.z);
        if !started {
            fill_path.move_to(p);
            started = true;
        } else {
            fill_path.line_to(p);
        }
    }
    let left_meniscus = lay.to_screen(-r_top_in.max(0.002), z_water);
    let right_meniscus = lay.to_screen(r_top_in.max(0.002), z_water);
    if !started {
        fill_path.move_to(left_meniscus);
    } else {
        fill_path.line_to(left_meniscus);
    }

    // Concave capillary meniscus across the bore.
    let sag = ((right_meniscus.x - left_meniscus.x) * 0.06).clamp(1.5, 6.0);
    let c1 = Point::new(
        left_meniscus.x + (right_meniscus.x - left_meniscus.x) * 0.25,
        left_meniscus.y + sag,
    );
    let c2 = Point::new(
        left_meniscus.x + (right_meniscus.x - left_meniscus.x) * 0.75,
        right_meniscus.y + sag,
    );
    fill_path.cubic_to(c1, c2, right_meniscus);

    // Descend right inner wall back to lip.
    for s in state.samples.iter().rev() {
        if s.z > z_water {
            continue;
        }
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        fill_path.line_to(lay.to_screen((s.r_in + flex).max(0.002), s.z));
    }
    fill_path.close();
    ops.push(Draw::fill(fill_path, paint(pal.blueprint_alpha(0.16))));

    // Crisp meniscus highlight line.
    let mut meniscus = Path::new();
    meniscus
        .move_to(left_meniscus)
        .cubic_to(c1, c2, right_meniscus);
    ops.push(Draw::stroke(meniscus, paint(pal.blueprint()), stroke(1.5)));
}

fn draw_coating_layer(
    ops: &mut Vec<Draw>,
    lay: &MeridianLayout,
    state: &MeridianState<'_>,
    thickness_mm: f64,
    pal: &DraftPalette,
) {
    if !thickness_mm.is_finite() || thickness_mm <= 0.01 {
        return;
    }
    let off_px = (thickness_mm as f32 * 0.65).clamp(2.2, 6.5);
    let off_m = f64::from(off_px / lay.scale);

    for sign in [-1.0_f64, 1.0_f64] {
        let mut coat = Path::new();
        for (i, s) in state.samples.iter().enumerate() {
            let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
            let p = lay.to_screen(sign * (s.r_out + flex + off_m), s.z);
            if i == 0 {
                coat.move_to(p);
            } else {
                coat.line_to(p);
            }
        }
        ops.push(Draw::stroke(coat, paint(pal.brass()), stroke(1.5)));
    }
}

fn draw_right_wall_section(
    ops: &mut Vec<Draw>,
    lay: &MeridianLayout,
    state: &MeridianState<'_>,
    pal: &DraftPalette,
) {
    let mut wall = Path::new();
    for (i, s) in state.samples.iter().enumerate() {
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        let p = lay.to_screen((s.r_out + flex).max(0.004), s.z);
        if i == 0 {
            wall.move_to(p);
        } else {
            wall.line_to(p);
        }
    }
    for s in state.samples.iter().rev() {
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        let p = lay.to_screen((s.r_in + flex).max(0.002), s.z);
        wall.line_to(p);
    }
    wall.close();

    let mat_fill = srgb_color(state.material_rgb, 1.0)
        .mix(pal.brass(), 0.20)
        .with_alpha(0.28);
    ops.push(Draw::fill(wall.clone(), paint(mat_fill)));

    // 45° section cross-hatching strictly inside the right wall cross-section.
    let z_lo = state.samples.first().map_or(0.0, |s| s.z);
    let z_hi = state.samples.last().map_or(lay.max_z, |s| s.z);
    let y_bot = lay.to_screen(0.0, z_lo).y;
    let y_top = lay.to_screen(0.0, z_hi).y;
    let x_min = lay.center_x;
    let x_max = lay.to_screen(lay.max_r * 1.08, 0.0).x;

    let spacing = 6.5_f32;
    let step = 2.0_f32;
    let hatch_paint = paint(pal.hatch());
    let hatch_style = stroke(0.9);
    // Lines of form y = x - c (45° rising left-to-right in screen coords: y = -x + c).
    let c_start = x_min + y_top;
    let c_end = x_max + y_bot;
    let mut c = c_start;
    while c <= c_end {
        let x0 = (c - y_bot).max(x_min);
        let x1 = (c - y_top).min(x_max);
        if x1 > x0 + 1.0 {
            let steps = ((x1 - x0) / step).ceil().max(2.0) as usize;
            let mut run_start: Option<Point> = None;
            let mut last_in: Option<Point> = None;
            for k in 0..=steps {
                let x = x0 + (x1 - x0) * (k as f32 / steps as f32);
                let y = c - x;
                let (r_m, z_m) = lay.from_screen(Point::new(x, y));
                let inside = if let Some((r_in, r_out)) = radii_at_z(state.samples, z_m) {
                    let xi_est = (z_m / lay.max_z.max(1e-4)).clamp(0.0, 1.0);
                    let flex = flex_offset(xi_est, state.rim_flex, lay.max_r);
                    r_m >= (r_in + flex).max(0.002) && r_m <= (r_out + flex).max(0.004)
                } else {
                    false
                };
                if inside {
                    let q = Point::new(x, y);
                    if run_start.is_none() {
                        run_start = Some(q);
                    }
                    last_in = Some(q);
                } else if let (Some(a), Some(b)) = (run_start.take(), last_in.take())
                    && (b.x - a.x).hypot(b.y - a.y) > 1.2
                {
                    ops.push(Draw::stroke(
                        segment(a, b),
                        hatch_paint.clone(),
                        hatch_style.clone(),
                    ));
                }
            }
            if let (Some(a), Some(b)) = (run_start, last_in)
                && (b.x - a.x).hypot(b.y - a.y) > 1.2
            {
                ops.push(Draw::stroke(
                    segment(a, b),
                    hatch_paint.clone(),
                    hatch_style.clone(),
                ));
            }
        }
        c += spacing;
    }

    // Crisp wall cross-section perimeter.
    ops.push(Draw::stroke(wall, paint(pal.ink()), stroke(1.7)));
}

fn draw_nodal_ticks(
    ops: &mut Vec<Draw>,
    lay: &MeridianLayout,
    state: &MeridianState<'_>,
    pal: &DraftPalette,
) {
    for tick in state.nodes {
        if !tick.xi.is_finite() {
            continue;
        }
        let s = sample_at_xi(state.samples, tick.xi);
        let flex = flex_offset(s.xi, state.rim_flex, lay.max_r);
        let p_out = lay.to_screen(-(s.r_out + flex).max(0.004), s.z);
        let p_mid = Point::new(lay.center_x, p_out.y);

        if tick.suppressed {
            // Signal Oxide Red alert: strike sits near this nodal circle.
            ops.push(Draw::stroke(
                segment(p_out, p_mid),
                paint(pal.alert().with_alpha(0.55)),
                dashed(1.2, &[4.0, 3.0]),
            ));
            ops.push(Draw::stroke(
                segment(Point::new(p_out.x - 13.0, p_out.y), p_out),
                paint(pal.alert()),
                stroke(1.8),
            ));
            let mut halo = Path::new();
            halo.circle(p_out, 8.5);
            ops.push(Draw::fill(halo, paint(pal.alert_soft())));
            let mut dot = Path::new();
            dot.circle(p_out, 4.4);
            ops.push(Draw::fill(dot.clone(), paint(pal.alert())));
            ops.push(Draw::stroke(dot, paint(pal.card()), stroke(1.1)));
        } else {
            ops.push(Draw::stroke(
                segment(p_out, p_mid),
                paint(pal.blueprint_alpha(0.32)),
                dashed(1.0, &[3.0, 4.0]),
            ));
            ops.push(Draw::stroke(
                segment(Point::new(p_out.x - 9.0, p_out.y), p_out),
                paint(pal.blueprint()),
                stroke(1.3),
            ));
            let mut dot = Path::new();
            dot.circle(p_out, 2.8);
            ops.push(Draw::fill(dot, paint(pal.blueprint())));
        }
    }
}

fn draw_strike_protractor(
    ops: &mut Vec<Draw>,
    lay: &MeridianLayout,
    state: &MeridianState<'_>,
    pal: &DraftPalette,
) {
    let sg = lay.strike_geometry(state);
    let pulse = if state.pulse.is_finite() {
        state.pulse.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };

    // If internal clapper, draw the suspension stem from crown pivot to the clapper head.
    if state.is_clapper
        && let Some(top) = state.samples.last()
    {
        let pivot = lay.to_screen(0.0, top.z * 0.92);
        let clapper_center = Point::new(
            sg.impact.x + sg.approach.0 * (10.0 + pulse * 4.5),
            sg.impact.y + sg.approach.1 * (10.0 + pulse * 4.5),
        );
        ops.push(Draw::stroke(
            segment(pivot, clapper_center),
            paint(pal.ink_alpha(0.55)),
            stroke(1.5),
        ));
        let mut piv = Path::new();
        piv.circle(pivot, 2.6);
        ops.push(Draw::fill(piv, paint(pal.ink())));
    }

    // 1. Protractor ±60° arc around the surface normal.
    let n_angle = sg.normal.1.atan2(sg.normal.0);
    // Determine orientation so +angle moves along `tangent`.
    let cross = sg.normal.0 * sg.tangent.1 - sg.normal.1 * sg.tangent.0;
    let sign = if cross >= 0.0 { 1.0_f32 } else { -1.0_f32 };
    let span_rad = (MAX_STRIKE_ANGLE_DEG as f32).to_radians();

    let mut arc = Path::new();
    arc.arc(
        sg.impact,
        sg.protractor_r,
        n_angle - sign * span_rad,
        sign * 2.0 * span_rad,
    );
    ops.push(Draw::stroke(
        arc,
        paint(pal.blueprint_alpha(0.58)),
        stroke(1.2),
    ));

    // Degree tick marks every 15° along the ±60° protractor.
    for deg in (-60..=60).step_by(15) {
        let rad = (deg as f32).to_radians();
        let (sa, ca) = rad.sin_cos();
        let dir = (
            sg.normal.0 * ca + sg.tangent.0 * sa,
            sg.normal.1 * ca + sg.tangent.1 * sa,
        );
        let major = deg % 30 == 0;
        let r0 = sg.protractor_r - if major { 4.0 } else { 2.5 };
        let r1 = sg.protractor_r + if major { 3.5 } else { 1.5 };
        ops.push(Draw::stroke(
            segment(
                Point::new(sg.impact.x + dir.0 * r0, sg.impact.y + dir.1 * r0),
                Point::new(sg.impact.x + dir.0 * r1, sg.impact.y + dir.1 * r1),
            ),
            paint(if deg == 0 {
                pal.blueprint()
            } else {
                pal.blueprint_alpha(0.55)
            }),
            stroke(if major { 1.2 } else { 0.9 }),
        ));
    }

    // 2. Normal (F_n, ink) & Tangential (F_t, brass) force vector decomposition.
    let angle_rad = if state.strike_angle_deg.is_finite() {
        state
            .strike_angle_deg
            .clamp(-MAX_STRIKE_ANGLE_DEG, MAX_STRIKE_ANGLE_DEG)
            .to_radians() as f32
    } else {
        0.0
    };
    let (sa, ca) = angle_rad.sin_cos();
    let vec_len = sg.protractor_r * 0.86;
    let fn_tip = Point::new(
        sg.impact.x + sg.normal.0 * (vec_len * ca),
        sg.impact.y + sg.normal.1 * (vec_len * ca),
    );
    ops.push(Draw::stroke(
        segment(sg.impact, fn_tip),
        paint(pal.ink()),
        stroke(1.7),
    ));
    ops.push(Draw::fill(
        arrowhead(fn_tip, sg.normal, 5.5, 2.5),
        paint(pal.ink()),
    ));

    if sa.abs() > 0.03 {
        let ft_len = vec_len * sa.abs();
        let ft_dir = if sa >= 0.0 {
            sg.tangent
        } else {
            (-sg.tangent.0, -sg.tangent.1)
        };
        let ft_tip = Point::new(
            sg.impact.x + ft_dir.0 * ft_len,
            sg.impact.y + ft_dir.1 * ft_len,
        );
        // Subtle orthogonal projection leg from angle tip to F_n / F_t.
        let sum_tip = Point::new(
            sg.impact.x + sg.approach.0 * vec_len,
            sg.impact.y + sg.approach.1 * vec_len,
        );
        ops.push(Draw::stroke(
            segment(fn_tip, sum_tip),
            paint(pal.brass_alpha(0.45)),
            dashed(1.0, &[2.5, 2.5]),
        ));
        ops.push(Draw::stroke(
            segment(sg.impact, ft_tip),
            paint(pal.brass()),
            stroke(1.8),
        ));
        ops.push(Draw::fill(
            arrowhead(ft_tip, ft_dir, 5.5, 2.5),
            paint(pal.brass()),
        ));
    }

    // 3. Recoil-animated mallet / clapper head & shaft along the oblique strike axis.
    let recoil = pulse * 5.0;
    let head_dist = 8.5 + recoil;
    let head_center = Point::new(
        sg.impact.x + sg.approach.0 * head_dist,
        sg.impact.y + sg.approach.1 * head_dist,
    );
    ops.push(Draw::stroke(
        segment(head_center, sg.angle_handle),
        paint(pal.brass_alpha(0.85)),
        stroke(1.6),
    ));

    // Impact acoustic ripple when struck.
    if pulse > 0.02 {
        let mut ripple = Path::new();
        ripple.circle(sg.impact, 4.0 + pulse * 11.0);
        ops.push(Draw::stroke(
            ripple,
            paint(pal.brass_alpha((1.0 - pulse * 0.65) * 0.75)),
            stroke(1.4),
        ));
    }

    // Chunky stylized mallet / clapper head disc with bold dark cartoon outline.
    let mut head = Path::new();
    head.circle(head_center, if state.is_clapper { 5.8 } else { 6.6 });
    ops.push(Draw::fill(head.clone(), paint(pal.brass())));
    ops.push(Draw::stroke(head, paint(pal.paper()), stroke(2.2)));

    // Strike height anchor diamond right on the wall.
    let mut anchor = Path::new();
    let d = 3.8;
    anchor
        .move_to(Point::new(sg.impact.x, sg.impact.y - d))
        .line_to(Point::new(sg.impact.x + d, sg.impact.y))
        .line_to(Point::new(sg.impact.x, sg.impact.y + d))
        .line_to(Point::new(sg.impact.x - d, sg.impact.y))
        .close();
    ops.push(Draw::fill(anchor.clone(), paint(pal.card())));
    ops.push(Draw::stroke(anchor, paint(pal.brass()), stroke(1.5)));

    // Angle drag handle ring on the protractor arc.
    let mut handle = Path::new();
    handle.circle(sg.angle_handle, 4.6);
    ops.push(Draw::fill(handle.clone(), paint(pal.card())));
    ops.push(Draw::stroke(handle, paint(pal.brass()), stroke(1.8)));
}

fn draw_handles(
    ops: &mut Vec<Draw>,
    lay: &MeridianLayout,
    state: &MeridianState<'_>,
    pal: &DraftPalette,
) {
    // 5 editable C2 profile station rings along the right outer wall.
    for knot in state.knots {
        let pt = lay.knot_point(knot, state.rim_flex);
        if knot.active {
            // Horizontal radius dimension leader to centerline when active.
            ops.push(Draw::stroke(
                segment(Point::new(lay.center_x, pt.y), pt),
                paint(pal.brass_alpha(0.55)),
                dashed(1.0, &[3.0, 3.0]),
            ));
            let mut halo = Path::new();
            halo.circle(pt, 8.0);
            ops.push(Draw::fill(halo, paint(pal.brass_soft())));
        }
        let mut ring = Path::new();
        ring.circle(pt, if knot.active { 4.8 } else { 4.0 });
        ops.push(Draw::fill(
            ring.clone(),
            paint(if knot.active { pal.brass() } else { pal.card() }),
        ));
        ops.push(Draw::stroke(
            ring,
            paint(if knot.active { pal.ink() } else { pal.brass() }),
            stroke(1.6),
        ));
    }

    // Crown height handle centered above the bell apex.
    let crown = lay.crown_handle(state.samples);
    let mut grip = Path::new();
    grip.move_to(Point::new(crown.x, crown.y - 4.5))
        .line_to(Point::new(crown.x + 5.0, crown.y))
        .line_to(Point::new(crown.x, crown.y + 4.5))
        .line_to(Point::new(crown.x - 5.0, crown.y))
        .close();
    ops.push(Draw::fill(grip.clone(), paint(pal.card())));
    ops.push(Draw::stroke(grip, paint(pal.blueprint()), stroke(1.5)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bell() -> Vec<MeridianPoint> {
        (0..=24)
            .map(|i| {
                let xi = f64::from(i) / 24.0;
                let r_out = 0.34 - 0.16 * xi.powf(0.75) - 0.04 * (xi * std::f64::consts::PI).sin();
                let wall = 0.028 * (1.0 - 0.45 * xi);
                MeridianPoint {
                    xi,
                    r_out,
                    r_in: (r_out - wall).max(0.02),
                    z: xi * 0.52,
                }
            })
            .collect()
    }

    fn sample_knots(samples: &[MeridianPoint]) -> Vec<KnotHandle> {
        [0.0, 0.12, 0.50, 0.72, 1.0]
            .into_iter()
            .enumerate()
            .map(|(i, xi)| {
                let s = sample_at_xi(samples, xi);
                KnotHandle {
                    xi,
                    r_out: s.r_out,
                    z: s.z,
                    active: i == 0,
                }
            })
            .collect()
    }

    #[test]
    fn layout_to_screen_and_from_screen_round_trip() {
        let samples = sample_bell();
        let r = Rect {
            x: 20.0,
            y: 10.0,
            w: 360.0,
            h: 300.0,
        };
        let lay = MeridianLayout::compute(r, &samples);
        for (sr, z) in [(-0.30, 0.05), (0.22, 0.28), (0.0, 0.50)] {
            let p = lay.to_screen(sr, z);
            let (sr2, z2) = lay.from_screen(p);
            assert!((sr - sr2).abs() < 1e-4, "{sr} vs {sr2}");
            assert!((z - z2).abs() < 1e-4, "{z} vs {z2}");
        }
    }

    #[test]
    fn knot_crown_and_strike_angle_pick_round_trip() {
        let samples = sample_bell();
        let knots = sample_knots(&samples);
        let nodes = [
            NodalTick {
                xi: 0.20,
                suppressed: true,
            },
            NodalTick {
                xi: 0.55,
                suppressed: false,
            },
        ];
        let state = MeridianState {
            samples: &samples,
            knots: &knots,
            nodes: &nodes,
            show_nodes: true,
            coating: MeridianCoating::WaterFill { fill_frac: 0.45 },
            strike_xi: 0.18,
            strike_angle_deg: 32.0,
            is_clapper: false,
            pulse: 0.4,
            rim_flex: 0.1,
            material_rgb: [0.76, 0.56, 0.30],
        };
        let r = Rect {
            x: 0.0,
            y: 0.0,
            w: 360.0,
            h: 320.0,
        };
        let lay = MeridianLayout::compute(r, &samples);

        for (i, knot) in knots.iter().enumerate() {
            let pt = lay.knot_point(knot, state.rim_flex);
            assert_eq!(pick_handle(r, pt, &state), Some(MeridianHit::Knot(i)));
        }
        assert_eq!(
            pick_handle(r, lay.crown_handle(&samples), &state),
            Some(MeridianHit::CrownHeight)
        );

        let sg = lay.strike_geometry(&state);
        assert_eq!(
            pick_handle(r, sg.angle_handle, &state),
            Some(MeridianHit::StrikeAngle)
        );
        assert_eq!(
            pick_handle(r, sg.impact, &state),
            Some(MeridianHit::StrikeHeight)
        );

        // Round-trip angle recovery at -45°, 0°, +32°, +60°.
        for deg in [-45.0, 0.0, 32.0, 60.0] {
            let mut st = state;
            st.strike_angle_deg = deg;
            let sg2 = lay.strike_geometry(&st);
            let recovered = strike_angle_from_point(r, sg2.angle_handle, &st);
            assert!(
                (recovered - deg).abs() < 0.25,
                "expected {deg}, got {recovered}"
            );
        }
    }

    #[test]
    fn clapper_flips_inside_wall_while_mallet_stays_outside() {
        let samples = sample_bell();
        let knots = sample_knots(&samples);
        let r = Rect {
            x: 0.0,
            y: 0.0,
            w: 360.0,
            h: 320.0,
        };
        let lay = MeridianLayout::compute(r, &samples);

        let mallet = MeridianState {
            samples: &samples,
            knots: &knots,
            nodes: &[],
            show_nodes: false,
            coating: MeridianCoating::Layer { thickness_mm: 4.0 },
            strike_xi: 0.20,
            strike_angle_deg: 0.0,
            is_clapper: false,
            pulse: 0.0,
            rim_flex: 0.0,
            material_rgb: [0.76, 0.56, 0.30],
        };
        let mut clapper = mallet;
        clapper.is_clapper = true;

        let sg_m = lay.strike_geometry(&mallet);
        let sg_c = lay.strike_geometry(&clapper);

        // External mallet points left (outside the left wall); internal clapper points right (into cavity).
        assert!(
            sg_m.normal.0 < -0.5,
            "mallet normal should point outward left: {:?}",
            sg_m.normal
        );
        assert!(
            sg_c.normal.0 > 0.5,
            "clapper normal should point inward right: {:?}",
            sg_c.normal
        );
        assert!(sg_m.angle_handle.x < sg_m.impact.x);
        assert!(sg_c.angle_handle.x > sg_c.impact.x);
        assert!(
            sg_c.impact.x > sg_m.impact.x,
            "clapper impacts inner bore, mallet impacts outer wall"
        );

        // Both modes render cleanly with coatings and nodes.
        assert!(!draw_meridian(r, &mallet).is_empty());
        assert!(!draw_meridian(r, &clapper).is_empty());
    }
}
