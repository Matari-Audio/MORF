#![forbid(unsafe_code)]

use crate::{
    Point, signed_area,
    svg::{SvgError, attr, attr_f32, parse_attrs, parse_svg_color, parse_svg_path_data},
    vector::{Draw, Paint, Path},
};

fn centroid(pts: &[Point]) -> Point {
    if pts.is_empty() {
        return Point::ZERO;
    }
    let ((sx, sy), inv) = (
        pts.iter()
            .fold((0.0_f32, 0.0_f32), |(x, y), p| (x + p.x, y + p.y)),
        1.0 / pts.len() as f32,
    );
    Point::new(sx * inv, sy * inv)
}

fn resample_mode(pts: &[Point], samples: usize, closed: bool) -> Vec<Point> {
    if samples == 0 || pts.is_empty() {
        return Vec::new();
    }
    let safe_pt = pts
        .iter()
        .copied()
        .find(|p| p.x.is_finite() && p.y.is_finite())
        .unwrap_or(Point::ZERO);
    if pts.len() == 1 {
        return vec![safe_pt; samples];
    }
    let segs = if closed { pts.len() } else { pts.len() - 1 };
    let mut cum = Vec::with_capacity(segs + 1);
    cum.push(0.0_f32);
    for i in 0..segs {
        cum.push(cum[i] + pts[i].dist(pts[(i + 1) % pts.len()]));
    }
    let total = *cum.last().unwrap_or(&0.0);
    if !total.is_finite() || total <= 1e-9 {
        return vec![safe_pt; samples];
    }

    let (mut out, mut seg) = (Vec::with_capacity(samples), 0usize);
    for i in 0..samples {
        let target = if closed {
            total * (i as f32 / samples as f32)
        } else if samples == 1 {
            0.0
        } else {
            total * (i as f32 / (samples - 1) as f32)
        };
        while seg + 1 < segs && cum[seg + 1] < target {
            seg += 1;
        }
        let span = cum[seg + 1] - cum[seg];
        let u = if !span.is_finite() || span <= 1e-9 {
            0.0
        } else {
            ((target - cum[seg]) / span).clamp(0.0, 1.0)
        };
        out.push(pts[seg].lerp(pts[(seg + 1) % pts.len()], u));
    }
    out
}

/// Resamples a closed contour into `samples` uniformly spaced points along arc length.
pub fn resample_contour(pts: &[Point], samples: usize) -> Vec<Point> {
    resample_mode(pts, samples, true)
}

/// Finds the cyclic rotation of `b` minimizing sum-of-squared distances to `a`.
pub fn align_contour_phase(a: &[Point], b: &[Point]) -> Vec<Point> {
    if b.is_empty() {
        return Vec::new();
    }
    if a.is_empty() {
        return b.to_vec();
    }
    let ((n, m), mut best_shift, mut best_cost) =
        ((b.len(), a.len().min(b.len())), 0usize, f32::INFINITY);
    for shift in 0..n {
        let cost: f32 = (0..m).map(|i| a[i].dist_sq(b[(i + shift) % n])).sum();
        if cost < best_cost {
            best_cost = cost;
            best_shift = shift;
        }
    }
    (0..n).map(|i| b[(i + best_shift) % n]).collect()
}

/// Morphs between two paths at `t` in `[0.0, 1.0]` with contour balancing and phase alignment.
pub fn morph_paths(from: &Path, to: &Path, t: f32, samples_per_contour: usize) -> Path {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if t <= 0.0 {
        return from.clone();
    }
    if t >= 1.0 {
        return to.clone();
    }
    let samples = samples_per_contour.max(2);
    let mut a: Vec<(Vec<Point>, bool)> = from
        .flatten(0.25)
        .into_iter()
        .filter(|(p, _)| !p.is_empty())
        .collect();
    let mut b: Vec<(Vec<Point>, bool)> = to
        .flatten(0.25)
        .into_iter()
        .filter(|(p, _)| !p.is_empty())
        .collect();
    if a.is_empty() && b.is_empty() {
        return Path::new();
    }
    while a.len() < b.len() {
        let (ref pts, c) = b[a.len()];
        a.push((vec![centroid(pts)], c));
    }
    while b.len() < a.len() {
        let (ref pts, c) = a[b.len()];
        b.push((vec![centroid(pts)], c));
    }

    let mut out = Path::new();
    for ((mut pa, ca), (mut pb, cb)) in a.into_iter().zip(b) {
        let closed = ca || cb;
        let (ra, rb) = if closed {
            if pa.len() >= 3 && signed_area(&pa) < 0.0 {
                pa.reverse();
            }
            if pb.len() >= 3 && signed_area(&pb) < 0.0 {
                pb.reverse();
            }
            let ra = resample_contour(&pa, samples);
            let rb = align_contour_phase(&ra, &resample_contour(&pb, samples));
            (ra, rb)
        } else {
            let (ra, mut rb) = (
                resample_mode(&pa, samples, false),
                resample_mode(&pb, samples, false),
            );
            if ra
                .iter()
                .zip(rb.iter().rev())
                .map(|(p, q)| p.dist_sq(*q))
                .sum::<f32>()
                < ra.iter().zip(&rb).map(|(p, q)| p.dist_sq(*q)).sum::<f32>()
            {
                rb.reverse();
            }
            (ra, rb)
        };
        if let Some((&p0, &q0)) = ra.first().zip(rb.first()) {
            out.move_to(p0.lerp(q0, t));
            for (&p, &q) in ra[1..].iter().zip(&rb[1..]) {
                out.line_to(p.lerp(q, t));
            }
            if closed {
                out.close();
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct SvgKeyframe {
    pub time_s: f32,
    pub path: Path,
    pub fill: Option<[f32; 4]>,
    pub opacity: f32,
    pub scale: f32,
    pub rotate_rad: f32,
    pub translate: Point,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnimatedSvg {
    pub width: f32,
    pub height: f32,
    pub keyframes: Vec<SvgKeyframe>,
    pub duration_s: f32,
    pub looping: bool,
}

#[inline]
fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
#[inline]
fn lerp_rgba(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        lerp_f32(a[0], b[0], t),
        lerp_f32(a[1], b[1], t),
        lerp_f32(a[2], b[2], t),
        lerp_f32(a[3], b[3], t),
    ]
}
#[inline]
fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

fn find_tag_close(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            _ => {}
        }
    }
    None
}

fn parse_dur(raw: &str) -> Result<f32, SvgError> {
    let s = raw.trim();
    let val = if let Some(ms) = s.strip_suffix("ms") {
        ms.trim()
            .parse::<f32>()
            .map_err(|_| SvgError::InvalidNumber)?
            * 0.001
    } else if let Some(sec) = s.strip_suffix('s') {
        sec.trim()
            .parse::<f32>()
            .map_err(|_| SvgError::InvalidNumber)?
    } else {
        s.parse::<f32>().map_err(|_| SvgError::InvalidNumber)?
    };
    if !val.is_finite() || val < 0.0 {
        return Err(SvgError::InvalidDocument("invalid duration"));
    }
    Ok(val)
}

fn parse_nums(raw: &str) -> Result<Vec<f32>, SvgError> {
    raw.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f32>().map_err(|_| SvgError::InvalidNumber))
        .collect()
}

fn smil_values<'a>(attrs: &[(&'a str, &'a str)]) -> Vec<&'a str> {
    if let Some(vals) = attr(attrs, "values") {
        vals.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else if let (Some(f), Some(t)) = (attr(attrs, "from"), attr(attrs, "to")) {
        vec![f.trim(), t.trim()]
    } else {
        Vec::new()
    }
}

fn sample_track<T: Copy>(vals: &[T], u: f32, lerp_fn: impl Fn(T, T, f32) -> T) -> T {
    if vals.len() <= 1 || u <= 0.0 {
        return vals[0];
    }
    if u >= 1.0 {
        return vals[vals.len() - 1];
    }
    let s = u * (vals.len() - 1) as f32;
    let i = (s.floor() as usize).min(vals.len() - 2);
    lerp_fn(vals[i], vals[i + 1], s - i as f32)
}

fn sample_path_track(vals: &[Path], u: f32) -> Path {
    if vals.len() <= 1 || u <= 0.0 {
        return vals[0].clone();
    }
    if u >= 1.0 {
        return vals[vals.len() - 1].clone();
    }
    let s = u * (vals.len() - 1) as f32;
    let i = (s.floor() as usize).min(vals.len() - 2);
    morph_paths(&vals[i], &vals[i + 1], s - i as f32, 32)
}

impl AnimatedSvg {
    pub fn morph_between(from: Path, to: Path, duration_s: f32, fill: [f32; 4]) -> Self {
        let (b0, b1) = (from.bounds(), to.bounds());
        let (width, height) = (
            b0.max_x().max(b1.max_x()).max(b0.w.max(b1.w)),
            b0.max_y().max(b1.max_y()).max(b0.h.max(b1.h)),
        );
        let dur = if duration_s.is_finite() {
            duration_s.max(0.0)
        } else {
            0.0
        };
        let kf = |time_s, path| SvgKeyframe {
            time_s,
            path,
            fill: Some(fill),
            opacity: 1.0,
            scale: 1.0,
            rotate_rad: 0.0,
            translate: Point::ZERO,
        };
        Self {
            width,
            height,
            keyframes: vec![kf(0.0, from), kf(dur, to)],
            duration_s: dur,
            looping: false,
        }
    }

    pub fn parse_smil(xml: &str) -> Result<Self, SvgError> {
        let (mut found_svg, mut width, mut height, mut duration_s, mut looping) =
            (false, 0.0_f32, 0.0_f32, 0.0_f32, false);
        let (mut root_fill, mut base_fill, mut base_opacity) =
            (Some([0.0, 0.0, 0.0, 1.0]), None, 1.0_f32);
        let (mut base_path, mut path_vals, mut opacity_vals, mut fill_vals) =
            (None, None, None, None);
        let (mut rot_vals, mut scale_vals, mut trans_vals) = (None, None, None);

        let mut rest = xml;
        while let Some(open) = rest.find('<') {
            rest = &rest[open + 1..];
            if let Some(after) = rest.strip_prefix("!--") {
                let Some(end) = after.find("-->") else {
                    return Err(SvgError::InvalidDocument("unclosed comment"));
                };
                rest = &after[end + 3..];
                continue;
            }
            let Some(close) = find_tag_close(rest) else {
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
            let end = tag
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(tag.len());
            let (name, attrs) = (&tag[..end], parse_attrs(&tag[end..]));

            if name.eq_ignore_ascii_case("svg") {
                found_svg = true;
                if let Some(vb) = attr(&attrs, "viewBox") {
                    let nums = parse_nums(vb)?;
                    if nums.len() >= 4 {
                        width = finite_or(nums[2], 0.0).max(0.0);
                        height = finite_or(nums[3], 0.0).max(0.0);
                    }
                } else {
                    width = finite_or(attr_f32(&attrs, "width", 0.0)?, 0.0).max(0.0);
                    height = finite_or(attr_f32(&attrs, "height", 0.0)?, 0.0).max(0.0);
                }
                if let Some(f) = attr(&attrs, "fill") {
                    root_fill = parse_svg_color(f, [1.0; 4]);
                }
            } else if name.eq_ignore_ascii_case("path") {
                if let Some(d) = attr(&attrs, "d") {
                    base_path = Some(parse_svg_path_data(d)?);
                }
                if let Some(f) = attr(&attrs, "fill") {
                    base_fill = parse_svg_color(f, [1.0; 4]);
                }
                base_opacity =
                    finite_or(attr_f32(&attrs, "opacity", base_opacity)?, 1.0).clamp(0.0, 1.0);
            } else if name.eq_ignore_ascii_case("animate")
                || name.eq_ignore_ascii_case("animateTransform")
            {
                if let Some(d) = attr(&attrs, "dur") {
                    duration_s = duration_s.max(parse_dur(d)?);
                }
                if attr(&attrs, "repeatCount").is_some_and(|r| r.eq_ignore_ascii_case("indefinite"))
                {
                    looping = true;
                }
                let vals = smil_values(&attrs);
                if vals.is_empty() {
                    continue;
                }
                if name.eq_ignore_ascii_case("animate") {
                    match attr(&attrs, "attributeName")
                        .map(str::to_ascii_lowercase)
                        .as_deref()
                    {
                        Some("d") => {
                            path_vals = Some(
                                vals.into_iter()
                                    .map(parse_svg_path_data)
                                    .collect::<Result<Vec<_>, _>>()?,
                            )
                        }
                        Some("opacity") => {
                            opacity_vals = Some(
                                vals.into_iter()
                                    .map(|v| {
                                        Ok(finite_or(
                                            v.parse::<f32>()
                                                .map_err(|_| SvgError::InvalidNumber)?,
                                            1.0,
                                        )
                                        .clamp(0.0, 1.0))
                                    })
                                    .collect::<Result<Vec<_>, _>>()?,
                            )
                        }
                        Some("fill") => {
                            fill_vals = Some(
                                vals.into_iter()
                                    .map(|v| {
                                        parse_svg_color(v, [1.0; 4]).unwrap_or([0.0, 0.0, 0.0, 1.0])
                                    })
                                    .collect(),
                            )
                        }
                        _ => {}
                    }
                } else {
                    match attr(&attrs, "type").map(str::to_ascii_lowercase).as_deref() {
                        Some("rotate") => {
                            rot_vals = Some(
                                vals.into_iter()
                                    .map(|v| {
                                        Ok(finite_or(
                                            parse_nums(v)?
                                                .first()
                                                .copied()
                                                .ok_or(SvgError::InvalidNumber)?,
                                            0.0,
                                        )
                                        .to_radians())
                                    })
                                    .collect::<Result<Vec<_>, _>>()?,
                            )
                        }
                        Some("scale") => {
                            scale_vals = Some(
                                vals.into_iter()
                                    .map(|v| {
                                        Ok(finite_or(
                                            parse_nums(v)?
                                                .first()
                                                .copied()
                                                .ok_or(SvgError::InvalidNumber)?,
                                            1.0,
                                        ))
                                    })
                                    .collect::<Result<Vec<_>, _>>()?,
                            )
                        }
                        Some("translate") => {
                            trans_vals = Some(
                                vals.into_iter()
                                    .map(|v| {
                                        let n = parse_nums(v)?;
                                        Ok(Point::new(
                                            finite_or(
                                                n.first()
                                                    .copied()
                                                    .ok_or(SvgError::InvalidNumber)?,
                                                0.0,
                                            ),
                                            finite_or(n.get(1).copied().unwrap_or(0.0), 0.0),
                                        ))
                                    })
                                    .collect::<Result<Vec<_>, _>>()?,
                            )
                        }
                        _ => {}
                    }
                }
            }
        }

        if !found_svg {
            return Err(SvgError::InvalidDocument("missing <svg> root"));
        }
        let n = [
            path_vals.as_ref().map_or(0, Vec::len),
            opacity_vals.as_ref().map_or(0, Vec::len),
            fill_vals.as_ref().map_or(0, Vec::len),
            rot_vals.as_ref().map_or(0, Vec::len),
            scale_vals.as_ref().map_or(0, Vec::len),
            trans_vals.as_ref().map_or(0, Vec::len),
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        let kf_count = if n > 0 {
            n
        } else if base_path.is_some() {
            1
        } else {
            return Err(SvgError::InvalidDocument("missing animated path"));
        };

        let mut keyframes = Vec::with_capacity(kf_count);
        for i in 0..kf_count {
            let u = if kf_count <= 1 {
                0.0
            } else {
                i as f32 / (kf_count - 1) as f32
            };
            let path = match path_vals {
                Some(ref pvs) if pvs.len() == kf_count => pvs[i].clone(),
                Some(ref pvs) => sample_path_track(pvs, u),
                None => base_path
                    .clone()
                    .ok_or(SvgError::InvalidDocument("missing path geometry"))?,
            };
            keyframes.push(SvgKeyframe {
                time_s: duration_s * u,
                path,
                fill: fill_vals
                    .as_ref()
                    .map(|fv| sample_track(fv, u, lerp_rgba))
                    .or(base_fill)
                    .or(root_fill),
                opacity: opacity_vals.as_ref().map_or(base_opacity, |ov| {
                    finite_or(sample_track(ov, u, lerp_f32), 1.0).clamp(0.0, 1.0)
                }),
                scale: scale_vals
                    .as_ref()
                    .map_or(1.0, |sv| finite_or(sample_track(sv, u, lerp_f32), 1.0)),
                rotate_rad: rot_vals
                    .as_ref()
                    .map_or(0.0, |rv| finite_or(sample_track(rv, u, lerp_f32), 0.0)),
                translate: trans_vals.as_ref().map_or(Point::ZERO, |tv| {
                    let p = sample_track(tv, u, Point::lerp);
                    Point::new(finite_or(p.x, 0.0), finite_or(p.y, 0.0))
                }),
            });
        }
        if width <= 0.0 || height <= 0.0 {
            for kf in &keyframes {
                let b = kf.path.bounds();
                width = width.max(b.max_x()).max(b.w);
                height = height.max(b.max_y()).max(b.h);
            }
        }
        Ok(Self {
            width,
            height,
            keyframes,
            duration_s,
            looping,
        })
    }

    pub fn sample(&self, time_s: f32) -> Draw {
        if self.keyframes.is_empty() {
            return Draw::fill(Path::new(), Paint::Solid([0.0; 4]));
        }
        let time_s = finite_or(time_s, 0.0);
        let t_eff = if !self.duration_s.is_finite() || self.duration_s <= 0.0 {
            0.0
        } else if self.looping {
            time_s.rem_euclid(self.duration_s)
        } else {
            time_s.clamp(0.0, self.duration_s)
        };

        let (k0, k1, u) = if self.keyframes.len() == 1 || t_eff <= self.keyframes[0].time_s {
            (&self.keyframes[0], &self.keyframes[0], 0.0)
        } else if let Some(pos) = self.keyframes.windows(2).position(|w| t_eff <= w[1].time_s) {
            let (a, b) = (&self.keyframes[pos], &self.keyframes[pos + 1]);
            let span = b.time_s - a.time_s;
            (
                a,
                b,
                if !span.is_finite() || span <= 1e-6 {
                    1.0
                } else {
                    ((t_eff - a.time_s) / span).clamp(0.0, 1.0)
                },
            )
        } else {
            let last = &self.keyframes[self.keyframes.len() - 1];
            (last, last, 1.0)
        };

        let mut path = morph_paths(&k0.path, &k1.path, u, 32);
        let (scale, rotate_rad, raw_tr) = (
            finite_or(lerp_f32(k0.scale, k1.scale, u), 1.0),
            finite_or(lerp_f32(k0.rotate_rad, k1.rotate_rad, u), 0.0),
            k0.translate.lerp(k1.translate, u),
        );
        let translate = Point::new(finite_or(raw_tr.x, 0.0), finite_or(raw_tr.y, 0.0));
        if (scale - 1.0).abs() > 1e-6 || rotate_rad.abs() > 1e-6 || translate != Point::ZERO {
            let c = if self.width > 0.0 && self.height > 0.0 {
                Point::new(self.width * 0.5, self.height * 0.5)
            } else {
                path.bounds().center()
            };
            let (sin_r, cos_r) = rotate_rad.sin_cos();
            path = path.map_points(|p| {
                let (dx, dy) = ((p.x - c.x) * scale, (p.y - c.y) * scale);
                Point::new(
                    c.x + dx * cos_r - dy * sin_r + translate.x,
                    c.y + dx * sin_r + dy * cos_r + translate.y,
                )
            });
        }
        let def = [0.0, 0.0, 0.0, 1.0];
        let mut rgba = lerp_rgba(k0.fill.unwrap_or(def), k1.fill.unwrap_or(def), u);
        rgba[3] *= finite_or(lerp_f32(k0.opacity, k1.opacity, u), 1.0).clamp(0.0, 1.0);
        Draw::fill(path, Paint::Solid(rgba))
    }
}
