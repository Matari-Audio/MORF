//! Intrinsic circular optical phase scope for Material 3 Expressive audio instruments:
//! hardware-accelerated HD full-body `Draw::Columns` waveform and tactile wavy bipolar
//! phase correlation meter (`− .. 0 .. +`).

use std::sync::Arc;

use morf::geometry::{Point, Rect};
use morf::prelude::{Color, El};
use morf::raw::{Draw, Path, canvas_keyed};

use crate::paint::{solid, stroke};

/// Payload drawn by [`phase_scope`].
#[derive(Debug, Clone)]
pub struct PhaseScopeData {
    pub active: bool,
    /// Per-column dry `[min, max]` normalized to `-1..=1`.
    pub dry: Vec<[f32; 2]>,
    /// Per-column wet `[min, max, -rms, +rms]` normalized to `-1..=1`.
    pub wet: Vec<[f32; 4]>,
    pub dry_corr: Option<f32>,
    pub wet_corr: Option<f32>,
    pub dry_color: Color,
    pub wet_color: Color,
    pub neg_phase_color: Color,
    pub warn_color: Color,
    pub track_color: Color,
    pub axis_color: Color,
    pub ink_dim: Color,
}

/// Renders the intrinsic 2-zone circular optical phase lens (fat HD full-body waveform
/// + wavy bipolar correlation meter).
#[must_use]
pub fn phase_scope(data: Arc<PhaseScopeData>, key: u64) -> El {
    canvas_keyed(key, move |rect| {
        let rad = rect.w.min(rect.h) * 0.5 * 0.875;
        if rad < 12.0 {
            return Vec::new();
        }
        let mut stage = Stage(
            &data,
            Lens(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, rad),
            Vec::with_capacity(24),
        );
        stage.waveform();
        stage.correlation();
        stage.2
    })
    .full()
    .pass_through()
}

#[derive(Clone, Copy)]
struct Lens(f32, f32, f32);

impl Lens {
    fn chord(self, offset: f32) -> f32 {
        (self.2 * self.2 - offset * offset).max(0.0).sqrt()
    }
}

struct Stage<'a>(&'a PhaseScopeData, Lens, Vec<Draw>);

impl Stage<'_> {
    fn line(&mut self, pts: &[Point], col: Color, wd: f32, round: bool) {
        if pts.len() >= 2 {
            self.2.push(Draw::stroke(
                Path::polyline(pts),
                solid(col),
                stroke(wd, round),
            ));
        }
    }

    fn hl(&mut self, hw: f32, py: f32, col: Color, wd: f32) {
        let lens = self.1;
        self.line(
            &[Point::new(lens.0 - hw, py), Point::new(lens.0 + hw, py)],
            col,
            wd,
            false,
        );
    }

    fn vl(&mut self, px: f32, y0: f32, y1: f32, col: Color, wd: f32) {
        self.line(&[Point::new(px, y0), Point::new(px, y1)], col, wd, false);
    }

    fn pill(&mut self, bx: f32, by: f32, bw: f32, bh: f32, col: Color) {
        let r = (bw.min(bh) * 0.5).max(0.5);
        let mut p = Path::new();
        p.rounded_rect(Rect::new(bx, by, bw.max(0.5), bh.max(0.5)), r);
        self.2.push(Draw::fill(p, solid(col)));
    }

    /// Zone 1: Fat, full, high-definition bipolar dry/wet waveform rendered via hardware
    /// `Draw::Columns` (zero polygon tessellation, zero comb-tooth slits, analytically
    /// clamped to the circular lens) with silky 512-point anti-aliased top & bottom contours.
    fn waveform(&mut self) {
        let (data, lens) = (self.0, self.1);
        let (wave_y, amp) = (lens.1 - 0.04 * lens.2, 0.44 * lens.2);
        let hw = lens.chord(wave_y - lens.1) * 0.90;
        if !data.active || data.dry.len() < 2 || data.wet.len() != data.dry.len() {
            self.hl(hw * 0.84, wave_y, data.axis_color.with_alpha(0.45), 1.0);
            return;
        }
        let cols = data.dry.len();
        let w = 2.0 * hw;
        let step = w / cols as f32;
        let max_r = lens.2 * 0.96;
        let wave_rect = Rect::new(lens.0 - hw, lens.1 - max_r, w, 2.0 * max_r);

        let mut reduced_spans = Vec::with_capacity(cols);
        let mut base_spans = Vec::with_capacity(cols);
        let mut added_spans = Vec::with_capacity(cols);
        let mut dry_top_pts = Vec::with_capacity(cols);
        let mut dry_bot_pts = Vec::with_capacity(cols);
        let mut top_pts = Vec::with_capacity(cols);
        let mut bot_pts = Vec::with_capacity(cols);

        for i in 0..cols {
            let px = (lens.0 - hw) + (i as f32 + 0.5) * step;
            let dx = px - lens.0;
            let chord_y = (max_r * max_r - dx * dx).max(0.0).sqrt();
            let y_top_lim = lens.1 - chord_y;
            let y_bot_lim = lens.1 + chord_y;
            let clamp_y = |v: f32| (wave_y - v * amp).clamp(y_top_lim, y_bot_lim);

            let [dl, dh] = data.dry[i];
            let [wl, wh, rlo, rhi] = data.wet[i];

            let dy_hi = clamp_y(dh.max(0.0));
            let dy_lo = clamp_y(dl.min(0.0));
            let mut wy_hi = clamp_y(wh.max(0.0));
            let mut wy_lo = clamp_y(wl.min(0.0));
            if (wy_lo - wy_hi) < 1.0 {
                wy_hi = (wave_y - 0.5).max(y_top_lim);
                wy_lo = (wave_y + 0.5).min(y_bot_lim);
            }
            let ry_hi = clamp_y(rhi.max(0.0)).max(wy_hi);
            let ry_lo = clamp_y(rlo.min(0.0)).min(wy_lo);

            // 1. Dimmed reduced delta: where dry extended past wet (shaved/reduced peaks).
            let red_top_hi = dy_hi;
            let red_top_lo = if dh > wh + 0.004 { wy_hi } else { dy_hi };
            let red_bot_hi = if dl < wl - 0.004 { wy_lo } else { dy_lo };
            let red_bot_lo = dy_lo;
            reduced_spans.push([red_top_hi, red_top_lo, red_bot_hi, red_bot_lo]);

            // 2. Crisp full-bodied shared wet core (`min(|dry|, |wet|)` per polarity) + RMS depth.
            let mut base_hi = wy_hi.max(dy_hi);
            let mut base_lo = wy_lo.min(dy_lo);
            if (base_lo - base_hi) < 1.0 {
                base_hi = (wave_y - 0.5).max(y_top_lim);
                base_lo = (wave_y + 0.5).min(y_bot_lim);
            }
            base_spans.push([base_hi, base_lo, ry_hi.max(base_hi), ry_lo.min(base_lo)]);

            // 3. Vibrant green added delta: where wet rises beyond dry (centred/sharpened lift).
            let add_top_hi = wy_hi;
            let add_top_lo = if wh > dh + 0.004 { dy_hi } else { wy_hi };
            let add_bot_hi = if wl < dl - 0.004 { dy_lo } else { wy_lo };
            let add_bot_lo = wy_lo;
            added_spans.push([add_top_hi, add_top_lo, add_bot_hi, add_bot_lo]);

            dry_top_pts.push(Point::new(px, dy_hi));
            dry_bot_pts.push(Point::new(px, dy_lo));
            top_pts.push(Point::new(px, wy_hi));
            bot_pts.push(Point::new(px, wy_lo));
        }

        // Dimmed reduced-peak delta (gain reduction)
        let dim_red = data.dry_color.with_alpha(0.32).to_linear_rgba().to_array();
        self.2.push(Draw::Columns {
            rect: wave_rect,
            spans: reduced_spans,
            peak: dim_red,
            rms: dim_red,
        });
        // Subtle dimmed outline on the original dry boundary so reduced caps read crisply
        let dry_rim = data.dry_color.with_alpha(0.42);
        self.line(&dry_top_pts, dry_rim, 0.85, true);
        self.line(&dry_bot_pts, dry_rim, 0.85, true);

        // Full, crisp, solid wet body with slightly brighter inner RMS core for HD depth
        let body = data.wet_color.with_alpha(0.86).to_linear_rgba().to_array();
        let core = data.wet_color.with_alpha(0.98).to_linear_rgba().to_array();
        self.2.push(Draw::Columns {
            rect: wave_rect,
            spans: base_spans,
            peak: body,
            rms: core,
        });

        // Vibrant green added-peak delta (weaker polarity lifted to centre / transient sharpened)
        let green_add = data
            .neg_phase_color
            .with_alpha(0.86)
            .to_linear_rgba()
            .to_array();
        self.2.push(Draw::Columns {
            rect: wave_rect,
            spans: added_spans,
            peak: green_add,
            rms: green_add,
        });

        // Razor-sharp anti-aliased top & bottom HD contour strokes
        let rim = data.wet_color.with_alpha(0.96);
        self.line(&top_pts, rim, 1.0, true);
        self.line(&bot_pts, rim, 1.0, true);
    }

    /// Zone 2: Tactile Material 3 Expressive wavy bipolar correlation meter (`− .. 0 .. +`).
    fn correlation(&mut self) {
        let (data, lens) = (self.0, self.1);
        let (dy, bh) = (0.58 * lens.2, 4.5_f32);
        let (corr_y, hw, top) = (lens.1 + dy, lens.chord(dy) * 0.64, lens.1 + dy - bh * 0.5);
        self.pill(lens.0 - hw, top, 2.0 * hw, bh, data.track_color);
        self.vl(lens.0, corr_y - 5.0, corr_y + 5.0, data.axis_color, 1.0);
        if let Some(raw) = data.wet_corr {
            let wc = raw.clamp(-1.0, 1.0);
            let wd = wc.abs() * hw;
            if wd > 1.5 {
                let col = pick(wc >= 0.0, data.neg_phase_color, data.warn_color);
                let sgn = if wc >= 0.0 { 1.0_f32 } else { -1.0_f32 };
                let steps = ((wd * 1.4).ceil() as usize).clamp(12, 96);
                let mut pts = Vec::with_capacity(steps + 1);
                for i in 0..=steps {
                    let u = i as f32 / steps as f32;
                    let edge = (u / 0.12).min((1.0 - u) / 0.12).clamp(0.0, 1.0);
                    let env = edge * edge * (3.0 - 2.0 * edge);
                    let px = lens.0 + sgn * u * wd;
                    let py = corr_y + 1.8 * env * ((u * wd / 13.0) * std::f32::consts::TAU).sin();
                    pts.push(Point::new(px, py));
                }
                self.line(&pts, col, 3.6, true);
            }
        }
        if let Some(dc) = data.dry_corr {
            let tx = lens.0 + dc.clamp(-1.0, 1.0) * hw;
            self.pill(tx - 1.25, corr_y - 5.5, 2.5, 11.0, data.ink_dim);
        }
        let (dim, m) = (data.ink_dim.with_alpha(0.55), 2.5_f32);
        let (lx, rx) = (lens.0 - hw - 8.0, lens.0 + hw + 8.0);
        self.line(
            &[Point::new(lx - m, corr_y), Point::new(lx + m, corr_y)],
            dim,
            1.2,
            true,
        );
        self.line(
            &[Point::new(rx - m, corr_y), Point::new(rx + m, corr_y)],
            dim,
            1.2,
            true,
        );
        self.line(
            &[Point::new(rx, corr_y - m), Point::new(rx, corr_y + m)],
            dim,
            1.2,
            true,
        );
    }
}

const fn pick(cond: bool, on_true: Color, on_false: Color) -> Color {
    if cond { on_true } else { on_false }
}
