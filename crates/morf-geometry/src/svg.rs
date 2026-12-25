#![forbid(unsafe_code)]

use std::f64::consts::{FRAC_PI_2, TAU};
use std::fmt;

use crate::{
    Point, Rect,
    vector::{Cap, Draw, FillRule, Join, Paint, Path, StrokeStyle},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgError {
    InvalidPath(&'static str),
    InvalidNumber,
    InvalidDocument(&'static str),
}

impl fmt::Display for SvgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(msg) => write!(f, "invalid SVG path: {msg}"),
            Self::InvalidNumber => f.write_str("invalid SVG number"),
            Self::InvalidDocument(msg) => write!(f, "invalid SVG document: {msg}"),
        }
    }
}
impl std::error::Error for SvgError {}

struct PathCursor<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathCursor<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }
    fn skip_sep(&mut self) {
        self.skip_ws();
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b',' {
            self.pos += 1;
            self.skip_ws();
        }
    }
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn peek_number(&mut self) -> bool {
        self.skip_sep();
        matches!(self.peek(), Some(b'0'..=b'9' | b'.' | b'+' | b'-'))
    }

    fn next_f32(&mut self) -> Result<f32, SvgError> {
        self.skip_sep();
        let start = self.pos;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let mut has_digits = false;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            has_digits = true;
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                has_digits = true;
                self.pos += 1;
            }
        }
        if !has_digits {
            return Err(SvgError::InvalidNumber);
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                exp_digits = true;
                self.pos += 1;
            }
            if !exp_digits {
                return Err(SvgError::InvalidNumber);
            }
        }
        self.src[start..self.pos]
            .parse::<f32>()
            .map_err(|_| SvgError::InvalidNumber)
    }

    fn next_flag(&mut self) -> Result<bool, SvgError> {
        self.skip_sep();
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                Ok(false)
            }
            Some(b'1') => {
                self.pos += 1;
                Ok(true)
            }
            _ => Err(SvgError::InvalidPath("expected arc flag '0' or '1'")),
        }
    }
}

pub fn parse_svg_path_data(d: &str) -> Result<Path, SvgError> {
    let (mut cur_reader, mut path) = (PathCursor::new(d), Path::new());
    let (mut cur, mut subpath_start) = (Point::new(0.0, 0.0), Point::new(0.0, 0.0));
    let (mut last_cubic_ctrl, mut last_quad_ctrl, mut cmd) =
        (None::<Point>, None::<Point>, None::<u8>);

    loop {
        cur_reader.skip_sep();
        let Some(b) = cur_reader.peek() else { break };
        if b.is_ascii_alphabetic() {
            cmd = Some(b);
            cur_reader.pos += 1;
        } else if cmd.is_none() {
            return Err(SvgError::InvalidPath("expected path command"));
        }

        let active = cmd.ok_or(SvgError::InvalidPath("missing command"))?;
        let rel = active.is_ascii_lowercase();
        let abs_pt = |x: f32, y: f32, cur: Point| {
            if rel {
                Point::new(cur.x + x, cur.y + y)
            } else {
                Point::new(x, y)
            }
        };

        match active {
            b'M' | b'm' => {
                let p = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                path.move_to(p);
                (cur, subpath_start, last_cubic_ctrl, last_quad_ctrl, cmd) =
                    (p, p, None, None, Some(if rel { b'l' } else { b'L' }));
            }
            b'L' | b'l' => {
                let p = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                path.line_to(p);
                (cur, last_cubic_ctrl, last_quad_ctrl) = (p, None, None);
            }
            b'H' | b'h' => {
                let x = cur_reader.next_f32()?;
                cur = Point::new(if rel { cur.x + x } else { x }, cur.y);
                path.line_to(cur);
                (last_cubic_ctrl, last_quad_ctrl) = (None, None);
            }
            b'V' | b'v' => {
                let y = cur_reader.next_f32()?;
                cur = Point::new(cur.x, if rel { cur.y + y } else { y });
                path.line_to(cur);
                (last_cubic_ctrl, last_quad_ctrl) = (None, None);
            }
            b'C' | b'c' => {
                let c1 = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                let c2 = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                let p = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                path.cubic_to(c1, c2, p);
                (last_cubic_ctrl, last_quad_ctrl, cur) = (Some(c2), None, p);
            }
            b'S' | b's' => {
                let c1 = last_cubic_ctrl.map_or(cur, |prev| {
                    Point::new(2.0 * cur.x - prev.x, 2.0 * cur.y - prev.y)
                });
                let c2 = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                let p = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                path.cubic_to(c1, c2, p);
                (last_cubic_ctrl, last_quad_ctrl, cur) = (Some(c2), None, p);
            }
            b'Q' | b'q' => {
                let c1 = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                let p = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                path.quad_to(c1, p);
                (last_quad_ctrl, last_cubic_ctrl, cur) = (Some(c1), None, p);
            }
            b'T' | b't' => {
                let c1 = last_quad_ctrl.map_or(cur, |prev| {
                    Point::new(2.0 * cur.x - prev.x, 2.0 * cur.y - prev.y)
                });
                let p = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                path.quad_to(c1, p);
                (last_quad_ctrl, last_cubic_ctrl, cur) = (Some(c1), None, p);
            }
            b'A' | b'a' => {
                let (rx, ry, x_rot) = (
                    cur_reader.next_f32()?,
                    cur_reader.next_f32()?,
                    cur_reader.next_f32()?,
                );
                let (large_arc, sweep) = (cur_reader.next_flag()?, cur_reader.next_flag()?);
                let p = abs_pt(cur_reader.next_f32()?, cur_reader.next_f32()?, cur);
                push_arc_cubics(&mut path, cur, p, rx, ry, x_rot, large_arc, sweep);
                (cur, last_cubic_ctrl, last_quad_ctrl) = (p, None, None);
            }
            b'Z' | b'z' => {
                path.close();
                (cur, last_cubic_ctrl, last_quad_ctrl, cmd) = (subpath_start, None, None, None);
            }
            _ => return Err(SvgError::InvalidPath("unknown path command")),
        }
        if cmd.is_some() && !cur_reader.peek_number() {
            cmd = None;
        }
    }
    Ok(path)
}

#[allow(clippy::too_many_arguments)]
fn push_arc_cubics(
    path: &mut Path,
    from: Point,
    to: Point,
    rx: f32,
    ry: f32,
    x_rot_deg: f32,
    large_arc: bool,
    sweep: bool,
) {
    let (x1, y1, x2, y2) = (from.x as f64, from.y as f64, to.x as f64, to.y as f64);
    if (x1 - x2).abs() < 1e-9 && (y1 - y2).abs() < 1e-9 {
        return;
    }
    let (mut rx, mut ry) = ((rx as f64).abs(), (ry as f64).abs());
    if rx < 1e-9 || ry < 1e-9 {
        path.line_to(to);
        return;
    }
    let (sin_p, cos_p) = (x_rot_deg as f64).to_radians().sin_cos();
    let (dx, dy) = ((x1 - x2) * 0.5, (y1 - y2) * 0.5);
    let (x1p, y1p) = (cos_p * dx + sin_p * dy, -sin_p * dx + cos_p * dy);

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let (rx2, ry2, x1p2, y1p2) = (rx * rx, ry * ry, x1p * x1p, y1p * y1p);
    let den = rx2 * y1p2 + ry2 * x1p2;
    let coef = if den > 1e-12 {
        ((rx2 * ry2 - den).max(0.0) / den).sqrt()
    } else {
        0.0
    } * if large_arc == sweep { -1.0 } else { 1.0 };
    let (cxp, cyp) = (coef * (rx * y1p / ry), coef * -(ry * x1p / rx));
    let (cx, cy) = (
        cos_p * cxp - sin_p * cyp + (x1 + x2) * 0.5,
        sin_p * cxp + cos_p * cyp + (y1 + y2) * 0.5,
    );

    let vec_angle =
        |ux: f64, uy: f64, vx: f64, vy: f64| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let ((ux, uy), (vx, vy)) = (
        ((x1p - cxp) / rx, (y1p - cyp) / ry),
        ((-x1p - cxp) / rx, (-y1p - cyp) / ry),
    );
    let theta1 = vec_angle(1.0, 0.0, ux, uy);
    let mut dtheta = vec_angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += TAU;
    }

    let segs = (dtheta.abs() / FRAC_PI_2).ceil().max(1.0) as usize;
    let (delta, t) = (
        dtheta / segs as f64,
        (4.0 / 3.0) * (dtheta / segs as f64 * 0.25).tan(),
    );
    let map_pt = |px: f64, py: f64| {
        Point::new(
            (cx + cos_p * rx * px - sin_p * ry * py) as f32,
            (cy + sin_p * rx * px + cos_p * ry * py) as f32,
        )
    };

    for i in 0..segs {
        let a1 = theta1 + i as f64 * delta;
        let ((s1, c1), (s2, c2)) = (a1.sin_cos(), (a1 + delta).sin_cos());
        path.cubic_to(
            map_pt(c1 - t * s1, s1 + t * c1),
            map_pt(c2 + t * s2, s2 - t * c2),
            if i + 1 == segs { to } else { map_pt(c2, s2) },
        );
    }
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub fn parse_svg_color(s: &str, current_color: [f32; 4]) -> Option<[f32; 4]> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("none") {
        return None;
    }
    if s.eq_ignore_ascii_case("currentcolor") {
        return Some(current_color);
    }
    if s.eq_ignore_ascii_case("transparent") {
        return Some([0.0, 0.0, 0.0, 0.0]);
    }
    if s.eq_ignore_ascii_case("black") {
        return Some([0.0, 0.0, 0.0, 1.0]);
    }
    if s.eq_ignore_ascii_case("white") {
        return Some([1.0, 1.0, 1.0, 1.0]);
    }
    if s.eq_ignore_ascii_case("red") {
        return Some([1.0, 0.0, 0.0, 1.0]);
    }
    if s.eq_ignore_ascii_case("green") {
        return Some([0.0, srgb_to_linear(128.0 / 255.0), 0.0, 1.0]);
    }
    if s.eq_ignore_ascii_case("blue") {
        return Some([0.0, 0.0, 1.0, 1.0]);
    }
    let hex = s.strip_prefix('#')?;
    let (r, g, b, a) = match hex.len() {
        3 => {
            let n = |i| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|v| v * 17);
            (n(0)?, n(1)?, n(2)?, 255)
        }
        6 => {
            let n = |i| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            (n(0)?, n(2)?, n(4)?, 255)
        }
        8 => {
            let n = |i| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            (n(0)?, n(2)?, n(4)?, n(6)?)
        }
        _ => return None,
    };
    Some([
        srgb_to_linear(r as f32 / 255.0),
        srgb_to_linear(g as f32 / 255.0),
        srgb_to_linear(b as f32 / 255.0),
        a as f32 / 255.0,
    ])
}

#[derive(Debug, Clone)]
pub struct SvgShape {
    pub path: Path,
    pub fill: Option<String>,
    pub fill_rule: FillRule,
    pub stroke: Option<String>,
    pub stroke_width: f32,
}

#[derive(Debug, Clone)]
pub struct SvgDocument {
    pub view_box: Rect,
    pub shapes: Vec<SvgShape>,
}

pub(crate) fn parse_attrs(raw: &str) -> Vec<(&str, &str)> {
    let (mut attrs, bytes, mut i) = (Vec::new(), raw.as_bytes(), 0);
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let k_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let key = &raw[k_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            continue;
        }
        let (quote, v_start) = (bytes[i], i + 1);
        i = v_start;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i < bytes.len() {
            attrs.push((key, &raw[v_start..i]));
            i += 1;
        }
    }
    attrs
}

pub(crate) fn attr<'a>(attrs: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| *v)
}

pub(crate) fn attr_f32(attrs: &[(&str, &str)], name: &str, default: f32) -> Result<f32, SvgError> {
    match attr(attrs, name) {
        Some(v) => v
            .trim()
            .trim_end_matches("px")
            .parse::<f32>()
            .map_err(|_| SvgError::InvalidNumber),
        None => Ok(default),
    }
}

impl SvgDocument {
    pub fn parse(xml: &str) -> Result<Self, SvgError> {
        let (mut view_box, mut root_fill, mut root_rule, mut root_stroke, mut root_sw, mut shapes) = (
            None,
            Some("black".to_owned()),
            FillRule::NonZero,
            None,
            1.0_f32,
            Vec::new(),
        );
        let mut rest = xml;
        while let Some(open) = rest.find('<') {
            rest = &rest[open + 1..];
            if let Some(after) = rest.strip_prefix("!--") {
                rest = after.find("-->").map_or("", |e| &after[e + 3..]);
                continue;
            }
            let Some(close) = rest.find('>') else {
                return Err(SvgError::InvalidDocument("unclosed tag"));
            };
            let tag = rest[..close].trim();
            rest = &rest[close + 1..];
            if tag.is_empty()
                || tag.starts_with('/')
                || tag.starts_with('?')
                || tag.starts_with('!')
            {
                continue;
            }
            let name_end = tag
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(tag.len());
            let (name, attrs) = (&tag[..name_end], parse_attrs(&tag[name_end..]));

            if name.eq_ignore_ascii_case("svg") {
                view_box = Some(if let Some(vb) = attr(&attrs, "viewBox") {
                    let mut c = PathCursor::new(vb);
                    Rect::new(c.next_f32()?, c.next_f32()?, c.next_f32()?, c.next_f32()?)
                } else {
                    Rect::new(
                        0.0,
                        0.0,
                        attr_f32(&attrs, "width", 0.0)?,
                        attr_f32(&attrs, "height", 0.0)?,
                    )
                });
                if let Some(f) = attr(&attrs, "fill") {
                    root_fill = Some(f.to_owned());
                }
                if let Some(r) = attr(&attrs, "fill-rule") {
                    root_rule = if r.trim().eq_ignore_ascii_case("evenodd") {
                        FillRule::EvenOdd
                    } else {
                        FillRule::NonZero
                    };
                }
                if let Some(s) = attr(&attrs, "stroke") {
                    root_stroke = Some(s.to_owned());
                }
                root_sw = attr_f32(&attrs, "stroke-width", root_sw)?;
                continue;
            }

            let path = match name {
                "path" => parse_svg_path_data(
                    attr(&attrs, "d").ok_or(SvgError::InvalidDocument("<path> missing d"))?,
                )?,
                "rect" => {
                    let (x, y, w, h) = (
                        attr_f32(&attrs, "x", 0.0)?,
                        attr_f32(&attrs, "y", 0.0)?,
                        attr_f32(&attrs, "width", 0.0)?,
                        attr_f32(&attrs, "height", 0.0)?,
                    );
                    let mut p = Path::new();
                    p.move_to(Point::new(x, y))
                        .line_to(Point::new(x + w, y))
                        .line_to(Point::new(x + w, y + h))
                        .line_to(Point::new(x, y + h))
                        .close();
                    p
                }
                "circle" => {
                    let (cx, cy, r) = (
                        attr_f32(&attrs, "cx", 0.0)?,
                        attr_f32(&attrs, "cy", 0.0)?,
                        attr_f32(&attrs, "r", 0.0)?,
                    );
                    let (k, mut p) = (r * 0.552_284_8, Path::new());
                    p.move_to(Point::new(cx + r, cy))
                        .cubic_to(
                            Point::new(cx + r, cy + k),
                            Point::new(cx + k, cy + r),
                            Point::new(cx, cy + r),
                        )
                        .cubic_to(
                            Point::new(cx - k, cy + r),
                            Point::new(cx - r, cy + k),
                            Point::new(cx - r, cy),
                        )
                        .cubic_to(
                            Point::new(cx - r, cy - k),
                            Point::new(cx - k, cy - r),
                            Point::new(cx, cy - r),
                        )
                        .cubic_to(
                            Point::new(cx + k, cy - r),
                            Point::new(cx + r, cy - k),
                            Point::new(cx + r, cy),
                        )
                        .close();
                    p
                }
                "line" => {
                    let mut p = Path::new();
                    p.move_to(Point::new(
                        attr_f32(&attrs, "x1", 0.0)?,
                        attr_f32(&attrs, "y1", 0.0)?,
                    ))
                    .line_to(Point::new(
                        attr_f32(&attrs, "x2", 0.0)?,
                        attr_f32(&attrs, "y2", 0.0)?,
                    ));
                    p
                }
                _ => continue,
            };
            let fill = attr(&attrs, "fill").map(str::to_owned).or_else(|| {
                if name == "line" {
                    None
                } else {
                    root_fill.clone()
                }
            });
            let fill_rule = attr(&attrs, "fill-rule").map_or(root_rule, |r| {
                if r.trim().eq_ignore_ascii_case("evenodd") {
                    FillRule::EvenOdd
                } else {
                    FillRule::NonZero
                }
            });
            let stroke = attr(&attrs, "stroke")
                .map(str::to_owned)
                .or_else(|| root_stroke.clone());
            shapes.push(SvgShape {
                path,
                fill,
                fill_rule,
                stroke,
                stroke_width: attr_f32(&attrs, "stroke-width", root_sw)?,
            });
        }

        let vb = view_box.ok_or(SvgError::InvalidDocument("missing <svg> root"))?;
        if vb.w <= 0.0 || vb.h <= 0.0 {
            return Err(SvgError::InvalidDocument("invalid viewBox dimensions"));
        }
        Ok(Self {
            view_box: vb,
            shapes,
        })
    }

    pub fn to_draw_list(&self, target: Rect, current_color: [f32; 4]) -> Vec<Draw> {
        if self.view_box.w <= 0.0 || self.view_box.h <= 0.0 {
            return Vec::new();
        }
        let (sx, sy) = (target.w / self.view_box.w, target.h / self.view_box.h);
        let (stroke_scale, mut draws) = ((sx * sy).sqrt(), Vec::with_capacity(self.shapes.len()));
        for shape in &self.shapes {
            let transformed = shape.path.map_points(|p| {
                Point::new(
                    target.x + (p.x - self.view_box.x) * sx,
                    target.y + (p.y - self.view_box.y) * sy,
                )
            });
            if let Some(fill) = shape
                .fill
                .as_deref()
                .and_then(|c| parse_svg_color(c, current_color))
            {
                draws.push(Draw::Fill {
                    path: transformed.clone(),
                    paint: Paint::Solid(fill),
                    rule: shape.fill_rule,
                });
            }
            if let Some(stroke) = shape
                .stroke
                .as_deref()
                .and_then(|c| parse_svg_color(c, current_color))
                && shape.stroke_width > 0.0
            {
                draws.push(Draw::Stroke {
                    path: transformed,
                    paint: Paint::Solid(stroke),
                    style: StrokeStyle {
                        width: shape.stroke_width * stroke_scale,
                        cap: Cap::Butt,
                        join: Join::Miter,
                        miter_limit: 4.0,
                        ..StrokeStyle::default()
                    },
                });
            }
        }
        draws
    }
}
