#![forbid(unsafe_code)]
//! Unified exhaustive content hashing for [`Draw`], [`Paint`], [`Gradient`], [`Path`],
//! [`Border`], [`Image`], [`ImageStyle`], and [`crate::EffectChain`].
//!
//! Shared by retained [`crate::slot_tree`] change detection and [`crate::renderer`] diffing
//! so both layers hash every field identically (including `Draw::Text`'s `font.content_hash()`).

use morf_core::Rect;
use morf_geometry::vector::{Border, ColorStop, Draw, Gradient, Paint, Path, PathCmd};
use morf_theme::Color;

use crate::dsl::CanvasKey;
use crate::image::{Image, ImageStyle};

/// Exhaustive content hasher delegating its FxHash core to [`CanvasKey`].
pub(crate) struct Mix64(CanvasKey);

impl Mix64 {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self(CanvasKey::raw(0xcbf2_9ce4_8422_2325))
    }
    #[inline]
    pub(crate) const fn from_key(key: CanvasKey) -> Self {
        Self(key)
    }
    #[inline]
    pub(crate) const fn into_key(self) -> CanvasKey {
        self.0
    }
    #[inline]
    pub(crate) const fn finish(self) -> u64 {
        self.0.finish()
    }
    #[inline]
    pub(crate) fn u64(&mut self, v: u64) {
        self.0 = self.0.u64(v);
    }
    #[inline]
    pub(crate) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }
    #[inline]
    pub(crate) fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    #[inline]
    pub(crate) fn f32s(&mut self, xs: &[f32]) {
        for &v in xs {
            self.f32(v);
        }
    }
    #[inline]
    pub(crate) fn bytes(&mut self, bs: &[u8]) {
        self.0 = self.0.bytes(bs);
    }
    #[inline]
    pub(crate) fn rect(&mut self, r: Rect) {
        self.f32s(&[r.x, r.y, r.w, r.h]);
    }
    #[inline]
    pub(crate) fn geo_rect(&mut self, r: morf_geometry::Rect) {
        self.f32s(&[r.x, r.y, r.w, r.h]);
    }
    #[inline]
    pub(crate) fn color(&mut self, c: Color) {
        self.f32s(&c.to_linear_rgba().to_array());
    }
    #[inline]
    pub(crate) fn pt(&mut self, p: morf_geometry::Point) {
        self.u64(u64::from(p.x.to_bits()) | (u64::from(p.y.to_bits()) << 32));
    }

    pub(crate) fn stops(&mut self, stops: &[ColorStop]) {
        self.u32(stops.len() as u32);
        for st in stops {
            self.f32(st.offset);
            self.f32s(&st.rgba);
        }
    }

    pub(crate) fn opt_border(&mut self, stroke: Option<&Border>) {
        match stroke {
            None => self.u32(0),
            Some(b) => {
                self.u32(1);
                self.paint(&b.paint);
                self.f32(b.width);
                self.u32(b.align as u32);
            }
        }
    }

    pub(crate) fn paint(&mut self, p: &Paint) {
        match p {
            Paint::Solid(a) => {
                self.u32(1);
                self.f32s(a);
            }
            Paint::Gradient(g) => {
                self.u32(2);
                let stops = match g {
                    Gradient::Linear { start, end, stops } => {
                        self.u32(1);
                        self.pt(*start);
                        self.pt(*end);
                        stops
                    }
                    Gradient::Radial {
                        center,
                        radius,
                        stops,
                    } => {
                        self.u32(2);
                        self.pt(*center);
                        self.f32(*radius);
                        stops
                    }
                    Gradient::Conic {
                        center,
                        start_angle,
                        stops,
                    } => {
                        self.u32(3);
                        self.pt(*center);
                        self.f32(*start_angle);
                        stops
                    }
                    Gradient::LinearEx {
                        start,
                        end,
                        spread,
                        stops,
                    } => {
                        self.u32(4);
                        self.pt(*start);
                        self.pt(*end);
                        self.u32(spread.code());
                        stops
                    }
                    Gradient::FocalRadial {
                        center,
                        radius,
                        focal,
                        focal_radius,
                        spread,
                        stops,
                    } => {
                        self.u32(5);
                        self.pt(*center);
                        self.pt(*focal);
                        self.f32s(&[*radius, *focal_radius]);
                        self.u32(spread.code());
                        stops
                    }
                    Gradient::ConicEx {
                        center,
                        start_angle,
                        sweep_angle,
                        spread,
                        stops,
                    } => {
                        self.u32(6);
                        self.pt(*center);
                        self.f32s(&[*start_angle, *sweep_angle]);
                        self.u32(spread.code());
                        stops
                    }
                    Gradient::BoxLinear { angle_deg, stops } => {
                        self.u32(7);
                        self.f32(*angle_deg);
                        stops
                    }
                    Gradient::BoxRadial {
                        center,
                        radius,
                        stops,
                    } => {
                        self.u32(8);
                        self.pt(*center);
                        self.f32(*radius);
                        stops
                    }
                };
                self.stops(stops);
            }
        }
    }

    pub(crate) fn path(&mut self, p: &Path) {
        self.u32(p.cmds.len() as u32);
        for c in &p.cmds {
            match *c {
                PathCmd::MoveTo(a) => {
                    self.u32(1);
                    self.pt(a);
                }
                PathCmd::LineTo(a) => {
                    self.u32(2);
                    self.pt(a);
                }
                PathCmd::QuadTo(a, b) => {
                    self.u32(3);
                    self.pt(a);
                    self.pt(b);
                }
                PathCmd::CubicTo(a, b, c) => {
                    self.u32(4);
                    self.pt(a);
                    self.pt(b);
                    self.pt(c);
                }
                PathCmd::Close => self.u32(5),
            }
        }
    }

    pub(crate) fn draws(&mut self, ops: &[Draw]) {
        self.u32(ops.len() as u32);
        for op in ops {
            self.draw(op);
        }
    }

    pub(crate) fn draw(&mut self, d: &Draw) {
        match d {
            Draw::Fill { path, paint, rule } => {
                self.u32(1);
                self.path(path);
                self.paint(paint);
                self.u32(*rule as u32);
            }
            Draw::Stroke { path, paint, style } => {
                self.u32(2);
                self.path(path);
                self.paint(paint);
                self.f32s(&[style.width, style.miter_limit, style.dash_offset]);
                self.u32(style.cap as u32);
                self.u32(style.join as u32);
                self.u32(style.dash.len() as u32);
                self.f32s(&style.dash);
            }
            Draw::Clip { rect, ops } => {
                self.u32(3);
                self.geo_rect(*rect);
                self.draws(ops);
            }
            Draw::Hit { path, tag } => {
                self.u32(4);
                self.path(path);
                self.bytes(tag.as_bytes());
            }
            Draw::Polyline { points, paint, cap } => {
                self.u32(5);
                self.u32(points.len() as u32);
                for &(p, w) in points {
                    self.pt(p);
                    self.f32(w);
                }
                self.paint(paint);
                self.u32(*cap as u32);
            }
            Draw::Columns {
                rect,
                spans,
                peak,
                rms,
            } => {
                self.u32(6);
                self.geo_rect(*rect);
                self.u32(spans.len() as u32);
                for v in spans.iter().flatten().chain(peak).chain(rms) {
                    self.f32(*v);
                }
            }
            Draw::Wedge {
                center,
                radius,
                start_angle,
                sweep,
                paint,
            } => {
                self.u32(7);
                self.pt(*center);
                self.f32s(&[*radius, *start_angle, *sweep]);
                self.paint(paint);
            }
            Draw::GraphFill {
                rect,
                values,
                baseline,
                fill_pos,
                fill_neg,
            } => {
                self.u32(8);
                self.geo_rect(*rect);
                self.u32(values.len() as u32);
                self.f32(*baseline);
                self.f32s(values);
                self.f32s(fill_pos);
                self.f32s(fill_neg);
            }
            Draw::Image { rect, image, style } => {
                self.u32(9);
                self.geo_rect(*rect);
                self.image(image, style);
            }
            Draw::Text(t) => {
                self.u32(10);
                self.geo_rect(t.rect);
                self.bytes(t.text.as_bytes());
                self.f32(t.size_px);
                self.f32s(&t.color);
                self.u64(t.font.as_ref().map_or(0, |f| f.content_hash()));
                self.u32(u32::from(t.weight));
                self.u32(t.axes.len() as u32);
                for (tag, val) in &t.axes {
                    self.bytes(tag);
                    self.f32(*val);
                }
                self.u32(t.features.len() as u32);
                for &(tag, enabled) in &t.features {
                    self.bytes(&tag);
                    self.u32(u32::from(enabled));
                }
                self.u32(t.align as u32);
                match t.clip {
                    None => self.u32(0),
                    Some(c) => {
                        self.u32(1);
                        self.geo_rect(c);
                    }
                }
            }
            Draw::ClipRounded {
                rect,
                radii,
                squircle_n,
                ops,
            } => {
                self.u32(11);
                self.geo_rect(*rect);
                self.f32s(radii);
                self.f32(*squircle_n);
                self.draws(ops);
            }
            Draw::ClipPath { path, rule, ops } => {
                self.u32(12);
                self.path(path);
                self.u32(*rule as u32);
                self.draws(ops);
            }
        }
    }

    pub(crate) fn image(&mut self, image: &Image, style: &ImageStyle) {
        self.u64(image.content_hash());
        self.stops(image.ramp());
        self.u32(style.filter as u32);
        self.u32(style.fit as u32);
        self.f32s(&style.tint);
        self.f32s(&style.radii);
        self.f32(style.texel_scale);
        match style.nine_slice {
            None => self.u32(0),
            Some(ins) => {
                self.u32(1);
                self.f32s(&ins);
            }
        }
        match style.tone_map {
            None => self.u32(0),
            Some(tm) => {
                self.u32(1);
                self.f32s(&[tm.cutoff, tm.base, tm.inv_span, tm.gamma]);
            }
        }
    }

    pub(crate) fn effects(&mut self, chain: &crate::EffectChain) {
        self.u32(chain.effects.len() as u32);
        for e in &chain.effects {
            match e {
                crate::Effect::Blur { radius } => {
                    self.u32(1);
                    self.f32(*radius);
                }
                crate::Effect::Bloom {
                    threshold,
                    radius,
                    intensity,
                } => {
                    self.u32(2);
                    self.f32s(&[*threshold, *radius, *intensity]);
                }
                crate::Effect::Glow {
                    color,
                    radius,
                    intensity,
                } => {
                    self.u32(3);
                    self.color(*color);
                    self.f32s(&[*radius, *intensity]);
                }
                crate::Effect::Shadow {
                    offset,
                    radius,
                    color,
                } => {
                    self.u32(4);
                    self.f32s(&[offset[0], offset[1], *radius]);
                    self.color(*color);
                }
                crate::Effect::ColorMatrix(m) => {
                    self.u32(5);
                    self.f32s(m);
                }
                crate::Effect::Custom {
                    effect,
                    params,
                    time,
                } => {
                    self.u32(6);
                    self.u64(effect.id);
                    self.u32(params.len() as u32);
                    self.f32s(params);
                    self.f32(*time);
                }
            }
        }
    }
}

#[inline]
pub(crate) fn mix_key(k: CanvasKey, f: impl FnOnce(&mut Mix64)) -> CanvasKey {
    let mut h = Mix64::from_key(k);
    f(&mut h);
    h.into_key()
}
