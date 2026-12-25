//! OpenType variable font tables (`fvar`, `gvar`, `HVAR`), pair kerning
//! (`kern` Format 0), and multi-face `FontStack` fallback shaping.

#![forbid(unsafe_code)]

use crate::{
    FontError, GlyphOutline, Point, Segment, i16_at as read_i16, u16_at as read_u16,
    u32_at as read_u32,
};

#[inline]
fn read_i32(d: &[u8], o: usize) -> Result<i32, FontError> {
    Ok(read_u32(d, o)? as i32)
}
#[inline]
fn read_fixed_16_16(d: &[u8], o: usize) -> Result<f32, FontError> {
    Ok(read_i32(d, o)? as f32 / 65536.0)
}
#[inline]
fn read_f2dot14(d: &[u8], o: usize) -> Result<f32, FontError> {
    Ok(f32::from(read_i16(d, o)?) / 16384.0)
}

// 1. Variable Font Axes (`fvar`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AxisTag(pub [u8; 4]);

impl AxisTag {
    pub const WGHT: Self = Self(*b"wght");
    pub const WDTH: Self = Self(*b"wdth");
    pub const OPSZ: Self = Self(*b"opsz");
    pub const SLNT: Self = Self(*b"slnt");
    pub const ITAL: Self = Self(*b"ital");
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VariationAxis {
    pub tag: AxisTag,
    pub min_value: f32,
    pub default_value: f32,
    pub max_value: f32,
}

impl VariationAxis {
    #[must_use]
    pub fn normalize(self, user_value: f32) -> f32 {
        if !user_value.is_finite() {
            return 0.0;
        }
        let c = user_value.clamp(self.min_value, self.max_value);
        if c < self.default_value {
            let s = self.default_value - self.min_value;
            if s <= 0.0 {
                0.0
            } else {
                ((c - self.default_value) / s).clamp(-1.0, 0.0)
            }
        } else if c > self.default_value {
            let s = self.max_value - self.default_value;
            if s <= 0.0 {
                0.0
            } else {
                ((c - self.default_value) / s).clamp(0.0, 1.0)
            }
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FvarTable {
    pub axes: Vec<VariationAxis>,
}

impl FvarTable {
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 16 {
            return Err(FontError::UnexpectedEof);
        }
        let (major, axes_off, axis_count, axis_size) = (
            read_u16(data, 0)?,
            usize::from(read_u16(data, 4)?),
            usize::from(read_u16(data, 8)?),
            usize::from(read_u16(data, 10)?),
        );
        if major != 1 || axes_off < 16 || axis_size < 20 {
            return Err(FontError::MalformedTable("fvar"));
        }
        if axis_count
            .checked_mul(axis_size)
            .and_then(|b| axes_off.checked_add(b))
            .ok_or(FontError::UnexpectedEof)?
            > data.len()
        {
            return Err(FontError::UnexpectedEof);
        }
        let mut axes = Vec::with_capacity(axis_count);
        for i in 0..axis_count {
            let b = axes_off + i * axis_size;
            let (min_value, default_value, max_value) = (
                read_fixed_16_16(data, b + 4)?,
                read_fixed_16_16(data, b + 8)?,
                read_fixed_16_16(data, b + 12)?,
            );
            if min_value > default_value || default_value > max_value {
                return Err(FontError::MalformedTable("fvar"));
            }
            axes.push(VariationAxis {
                tag: AxisTag([data[b], data[b + 1], data[b + 2], data[b + 3]]),
                min_value,
                default_value,
                max_value,
            });
        }
        Ok(Self { axes })
    }

    #[must_use]
    pub fn axis(&self, tag: AxisTag) -> Option<VariationAxis> {
        self.axes.iter().copied().find(|a| a.tag == tag)
    }
    #[must_use]
    pub fn normalize_axes(&self, user_axes: &[(&str, f32)]) -> Vec<f32> {
        self.axes
            .iter()
            .map(|ax| {
                user_axes
                    .iter()
                    .find(|(t, _)| t.as_bytes() == ax.tag.0.as_slice())
                    .map_or(0.0, |&(_, v)| ax.normalize(v))
            })
            .collect()
    }
}

pub fn apply_variation_deltas(
    outline: &mut GlyphOutline,
    normalized_coord: f32,
    deltas: &[(f32, f32)],
) {
    if !normalized_coord.is_finite() || normalized_coord == 0.0 || deltas.is_empty() {
        return;
    }
    let (scale, mut idx) = (normalized_coord.clamp(-1.0, 1.0), 0usize);
    let mut shift = |pt: &mut Point| {
        if let Some(&(dx, dy)) = deltas.get(idx) {
            pt.x += dx * scale;
            pt.y += dy * scale;
            idx += 1;
        }
    };
    for contour in &mut outline.contours {
        shift(&mut contour.start);
        for seg in &mut contour.segments {
            match seg {
                Segment::Line { to } => shift(to),
                Segment::Quad { ctrl, to } => {
                    shift(ctrl);
                    shift(to);
                }
            }
        }
    }
}

// 2. Glyph Variations (`gvar`)

#[derive(Debug, Clone)]
pub struct GvarTable {
    data: Vec<u8>,
    axis_count: usize,
    shared_tuples: Vec<Vec<f32>>,
    data_array_offset: usize,
    offsets: Vec<usize>,
}

impl GvarTable {
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 20 {
            return Err(FontError::UnexpectedEof);
        }
        if read_u16(data, 0)? != 1 {
            return Err(FontError::MalformedTable("gvar"));
        }
        let (axis_count, st_count, st_off) = (
            usize::from(read_u16(data, 4)?),
            usize::from(read_u16(data, 6)?),
            read_u32(data, 8)? as usize,
        );
        let (glyph_count, flags, data_array_offset) = (
            usize::from(read_u16(data, 12)?),
            read_u16(data, 14)?,
            read_u32(data, 16)? as usize,
        );
        let (off_sz, off_cnt) = (
            if flags & 1 != 0 { 4usize } else { 2usize },
            glyph_count.checked_add(1).ok_or(FontError::UnexpectedEof)?,
        );
        if !off_cnt
            .checked_mul(off_sz)
            .is_some_and(|n| n <= data.len().saturating_sub(20))
        {
            return Err(FontError::UnexpectedEof);
        }
        let (mut offsets, mut cur) = (Vec::with_capacity(off_cnt), 20usize);
        for _ in 0..off_cnt {
            if flags & 1 != 0 {
                offsets.push(read_u32(data, cur)? as usize);
                cur += 4;
            } else {
                offsets.push(usize::from(read_u16(data, cur)?) * 2);
                cur += 2;
            }
        }
        if st_off > data.len()
            || !st_count
                .checked_mul(axis_count)
                .and_then(|n| n.checked_mul(2))
                .is_some_and(|n| n <= data.len() - st_off)
        {
            return Err(FontError::UnexpectedEof);
        }
        let shared_tuples = if axis_count == 0 {
            Vec::new()
        } else {
            (0..st_count)
                .map(|t| {
                    (0..axis_count)
                        .map(|a| read_f2dot14(data, st_off + (t * axis_count + a) * 2))
                        .collect::<Result<_, _>>()
                })
                .collect::<Result<_, _>>()?
        };
        Ok(Self {
            data: data.to_vec(),
            axis_count,
            shared_tuples,
            data_array_offset,
            offsets,
        })
    }

    #[must_use]
    pub fn compute_deltas(
        &self,
        gid: u16,
        base_x: &[f32],
        base_y: &[f32],
        end_pts: &[usize],
        coords: &[f32],
    ) -> Vec<(f32, f32)> {
        let n = base_x.len().min(base_y.len());
        self.compute_deltas_inner(gid, &base_x[..n], &base_y[..n], end_pts, coords)
            .unwrap_or_else(|_| vec![(0.0f32, 0.0f32); n])
    }

    fn compute_deltas_inner(
        &self,
        gid: u16,
        base_x: &[f32],
        base_y: &[f32],
        end_pts: &[usize],
        coords: &[f32],
    ) -> Result<Vec<(f32, f32)>, FontError> {
        let (num_points, idx) = (base_x.len(), usize::from(gid));
        let mut out = vec![(0.0f32, 0.0f32); num_points];
        if self.axis_count == 0
            || num_points == 0
            || coords.iter().all(|&c| c == 0.0)
            || idx + 1 >= self.offsets.len()
        {
            return Ok(out);
        }
        let (s, e) = (
            self.data_array_offset.saturating_add(self.offsets[idx]),
            self.data_array_offset.saturating_add(self.offsets[idx + 1]),
        );
        let Some(slice) = self.data.get(s..e).filter(|sl| !sl.is_empty()) else {
            return Ok(out);
        };
        let (tvc, data_off) = (read_u16(slice, 0)?, usize::from(read_u16(slice, 2)?));
        let (count, has_shared) = (usize::from(tvc & 0x0FFF), (tvc & 0x8000) != 0);
        if !count
            .checked_mul(4)
            .is_some_and(|n| n <= slice.len().saturating_sub(4))
        {
            return Err(FontError::UnexpectedEof);
        }
        let (mut hpos, mut headers) = (4usize, Vec::with_capacity(count));
        for _ in 0..count {
            let (var_sz, tidx) = (
                usize::from(read_u16(slice, hpos)?),
                read_u16(slice, hpos + 2)?,
            );
            hpos += 4;
            let peak = if tidx & 0x8000 != 0 {
                if !self
                    .axis_count
                    .checked_mul(2)
                    .is_some_and(|n| n <= slice.len().saturating_sub(hpos))
                {
                    return Err(FontError::UnexpectedEof);
                }
                let mut v = Vec::with_capacity(self.axis_count);
                for _ in 0..self.axis_count {
                    v.push(read_f2dot14(slice, hpos)?);
                    hpos += 2;
                }
                v
            } else {
                self.shared_tuples
                    .get(usize::from(tidx & 0x0FFF))
                    .cloned()
                    .unwrap_or_default()
            };
            let inter = if tidx & 0x4000 != 0 {
                if !self
                    .axis_count
                    .checked_mul(4)
                    .is_some_and(|n| n <= slice.len().saturating_sub(hpos))
                {
                    return Err(FontError::UnexpectedEof);
                }
                let (mut st, mut en) = (
                    Vec::with_capacity(self.axis_count),
                    Vec::with_capacity(self.axis_count),
                );
                for _ in 0..self.axis_count {
                    st.push(read_f2dot14(slice, hpos)?);
                    hpos += 2;
                }
                for _ in 0..self.axis_count {
                    en.push(read_f2dot14(slice, hpos)?);
                    hpos += 2;
                }
                Some((st, en))
            } else {
                None
            };
            headers.push((var_sz, peak, inter, (tidx & 0x2000) != 0));
        }
        let mut ser_pos = data_off;
        let shared_pts = if has_shared {
            read_packed_points(slice, &mut ser_pos)?
        } else {
            None
        };
        for (var_sz, peak, inter, priv_pts) in headers {
            let Some(end_ser) = ser_pos.checked_add(var_sz) else {
                break;
            };
            let Some(tslice) = slice.get(ser_pos..end_ser) else {
                break;
            };
            ser_pos = end_ser;
            let sc = gvar_tuple_scalar(&peak, inter.as_ref(), coords);
            if sc == 0.0 {
                continue;
            }
            let mut tpos = 0usize;
            let pts = if priv_pts {
                read_packed_points(tslice, &mut tpos)?
            } else {
                shared_pts.clone()
            };
            let n_deltas = pts.as_ref().map_or(num_points + 4, Vec::len);
            let (dx, dy) = (
                read_packed_deltas(tslice, &mut tpos, n_deltas),
                read_packed_deltas(tslice, &mut tpos, n_deltas),
            );
            match pts {
                Some(ref list) => {
                    let (mut tdx, mut tdy, mut touched) = (
                        vec![0.0f32; num_points],
                        vec![0.0f32; num_points],
                        vec![false; num_points],
                    );
                    for (k, &pt) in list.iter().enumerate() {
                        let pi = usize::from(pt);
                        if pi < num_points
                            && let (Some(&x), Some(&y)) = (dx.get(k), dy.get(k))
                        {
                            tdx[pi] = x as f32;
                            tdy[pi] = y as f32;
                            touched[pi] = true;
                        }
                    }
                    let mut c_start = 0usize;
                    for &c_end in end_pts {
                        if c_end >= num_points || c_end < c_start {
                            break;
                        }
                        iup_contour_axis(base_x, &mut tdx, &touched, c_start, c_end);
                        iup_contour_axis(base_y, &mut tdy, &touched, c_start, c_end);
                        c_start = c_end + 1;
                    }
                    for k in 0..num_points {
                        out[k].0 += tdx[k] * sc;
                        out[k].1 += tdy[k] * sc;
                    }
                }
                None => {
                    for (k, slot) in out.iter_mut().enumerate() {
                        if let (Some(&x), Some(&y)) = (dx.get(k), dy.get(k)) {
                            slot.0 += x as f32 * sc;
                            slot.1 += y as f32 * sc;
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

fn iup_contour_axis(orig: &[f32], deltas: &mut [f32], touched: &[bool], start: usize, end: usize) {
    let n = end - start + 1;
    let t_idxs: Vec<usize> = (0..n).filter(|&i| touched[start + i]).collect();
    if t_idxs.is_empty() {
        return;
    }
    if t_idxs.len() == 1 {
        let d = deltas[start + t_idxs[0]];
        for i in 0..n {
            if !touched[start + i] {
                deltas[start + i] = d;
            }
        }
        return;
    }
    let m = t_idxs.len();
    for seg in 0..m {
        let (p0, p1) = (t_idxs[seg], t_idxs[(seg + 1) % m]);
        let ((c0, c1), (d0, d1)) = (
            (orig[start + p0], orig[start + p1]),
            (deltas[start + p0], deltas[start + p1]),
        );
        let (lo_c, lo_d, hi_c, hi_d) = if c0 <= c1 {
            (c0, d0, c1, d1)
        } else {
            (c1, d1, c0, d0)
        };
        let mut u = (p0 + 1) % n;
        while u != p1 {
            let cu = orig[start + u];
            deltas[start + u] = if lo_c == hi_c {
                if lo_d == hi_d { lo_d } else { 0.0 }
            } else if cu <= lo_c {
                lo_d
            } else if cu >= hi_c {
                hi_d
            } else {
                lo_d + ((cu - lo_c) / (hi_c - lo_c)) * (hi_d - lo_d)
            };
            u = (u + 1) % n;
        }
    }
}

fn gvar_tuple_scalar(peak: &[f32], inter: Option<&(Vec<f32>, Vec<f32>)>, coords: &[f32]) -> f32 {
    if peak.is_empty() {
        return 0.0;
    }
    let mut scalar = 1.0f32;
    for (a, &p) in peak.iter().enumerate() {
        if !p.is_finite() {
            return 0.0;
        }
        if p == 0.0 {
            continue;
        }
        let c = coords.get(a).copied().unwrap_or(0.0);
        if !c.is_finite() || c == 0.0 {
            return 0.0;
        }
        if let Some((starts, ends)) = inter {
            let (s, e) = (
                starts.get(a).copied().unwrap_or(0.0),
                ends.get(a).copied().unwrap_or(0.0),
            );
            if !s.is_finite() || !e.is_finite() || !(s <= p && p <= e) || c < s || c > e {
                return 0.0;
            }
            if c < p {
                scalar *= (c - s) / (p - s);
            } else if c > p {
                scalar *= (e - c) / (e - p);
            }
        } else {
            if (c < 0.0 && p > 0.0) || (c > 0.0 && p < 0.0) || c.abs() > p.abs() {
                return 0.0;
            }
            if c != p {
                scalar *= c / p;
            }
        }
    }
    scalar
}

fn read_packed_points(data: &[u8], pos: &mut usize) -> Result<Option<Vec<u16>>, FontError> {
    let b0 = *data.get(*pos).ok_or(FontError::UnexpectedEof)?;
    *pos += 1;
    if b0 == 0 {
        return Ok(None);
    }
    let count = if b0 & 0x80 != 0 {
        let b1 = *data.get(*pos).ok_or(FontError::UnexpectedEof)?;
        *pos += 1;
        (usize::from(b0 & 0x7F) << 8) | usize::from(b1)
    } else {
        usize::from(b0)
    };
    if count > data.len().saturating_sub(*pos) {
        return Err(FontError::UnexpectedEof);
    }
    let (mut pts, mut cur) = (Vec::with_capacity(count), 0u16);
    while pts.len() < count {
        let ctrl = *data.get(*pos).ok_or(FontError::UnexpectedEof)?;
        *pos += 1;
        let (run, is_u16) = (usize::from(ctrl & 0x7F) + 1, (ctrl & 0x80) != 0);
        for _ in 0..run {
            if pts.len() >= count {
                break;
            }
            let d = if is_u16 {
                let v = read_u16(data, *pos)?;
                *pos += 2;
                v
            } else {
                let v = u16::from(*data.get(*pos).ok_or(FontError::UnexpectedEof)?);
                *pos += 1;
                v
            };
            cur = cur.wrapping_add(d);
            pts.push(cur);
        }
    }
    Ok(Some(pts))
}

fn read_packed_deltas(data: &[u8], pos: &mut usize, count: usize) -> Vec<i16> {
    let mut deltas = Vec::with_capacity(count.min(65_536));
    while deltas.len() < count && *pos < data.len() {
        let ctrl = data[*pos];
        *pos += 1;
        let run = (usize::from(ctrl & 0x3F) + 1).min(count - deltas.len());
        if ctrl & 0x80 != 0 {
            deltas.resize(deltas.len() + run, 0);
        } else if ctrl & 0x40 != 0 {
            for _ in 0..run {
                let Ok(v) = read_i16(data, *pos) else {
                    return deltas;
                };
                *pos += 2;
                deltas.push(v);
            }
        } else {
            for _ in 0..run {
                let Some(&b) = data.get(*pos) else {
                    return deltas;
                };
                *pos += 1;
                deltas.push(i16::from(b as i8));
            }
        }
    }
    deltas
}

// 3. Horizontal Metrics Variations (`HVAR` / ItemVariationStore)

#[derive(Debug, Clone)]
struct ItemVarData {
    region_indexes: Vec<u16>,
    delta_sets: Vec<Vec<i32>>,
}

#[derive(Debug, Clone)]
pub struct HvarTable {
    regions: Vec<Vec<(f32, f32, f32)>>,
    var_data: Vec<Option<ItemVarData>>,
    adv_map: Option<Vec<(u16, u16)>>,
}

impl HvarTable {
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 20 {
            return Err(FontError::UnexpectedEof);
        }
        if read_u16(data, 0)? != 1 {
            return Err(FontError::MalformedTable("HVAR"));
        }
        let (ivs_off, adv_map_off) = (read_u32(data, 4)? as usize, read_u32(data, 8)? as usize);
        if read_u16(data, ivs_off)? != 1 {
            return Err(FontError::MalformedTable("IVS"));
        }
        let reg_off = ivs_off
            .checked_add(read_u32(
                data,
                ivs_off.checked_add(2).ok_or(FontError::UnexpectedEof)?,
            )? as usize)
            .ok_or(FontError::UnexpectedEof)?;
        let data_count = usize::from(read_u16(
            data,
            ivs_off.checked_add(6).ok_or(FontError::UnexpectedEof)?,
        )?);
        let (axis_count, reg_count) = (
            usize::from(read_u16(data, reg_off)?),
            usize::from(read_u16(
                data,
                reg_off.checked_add(2).ok_or(FontError::UnexpectedEof)?,
            )?),
        );
        let mut rpos = reg_off.checked_add(4).ok_or(FontError::UnexpectedEof)?;
        if !reg_count
            .checked_mul(axis_count)
            .and_then(|n| n.checked_mul(6))
            .is_some_and(|n| n <= data.len().saturating_sub(rpos))
        {
            return Err(FontError::UnexpectedEof);
        }
        let regions = if axis_count == 0 {
            Vec::new()
        } else {
            let mut regs = Vec::with_capacity(reg_count);
            for _ in 0..reg_count {
                let mut ax = Vec::with_capacity(axis_count);
                for _ in 0..axis_count {
                    ax.push((
                        read_f2dot14(data, rpos)?,
                        read_f2dot14(data, rpos + 2)?,
                        read_f2dot14(data, rpos + 4)?,
                    ));
                    rpos += 6;
                }
                regs.push(ax);
            }
            regs
        };
        let vd_off_base = ivs_off.checked_add(8).ok_or(FontError::UnexpectedEof)?;
        if !data_count
            .checked_mul(4)
            .is_some_and(|n| n <= data.len().saturating_sub(vd_off_base))
        {
            return Err(FontError::UnexpectedEof);
        }
        let mut var_data = Vec::with_capacity(data_count);
        for i in 0..data_count {
            let sub_off = read_u32(data, vd_off_base + i * 4)? as usize;
            if sub_off == 0 {
                var_data.push(None);
                continue;
            }
            let sub = ivs_off
                .checked_add(sub_off)
                .ok_or(FontError::UnexpectedEof)?;
            let (item_cnt, wdc, reg_cnt) = (
                usize::from(read_u16(data, sub)?),
                read_u16(data, sub.checked_add(2).ok_or(FontError::UnexpectedEof)?)?,
                usize::from(read_u16(
                    data,
                    sub.checked_add(4).ok_or(FontError::UnexpectedEof)?,
                )?),
            );
            let (long_w, short_cnt, mut cur) = (
                (wdc & 0x8000) != 0,
                usize::from(wdc & 0x7FFF),
                sub.checked_add(6).ok_or(FontError::UnexpectedEof)?,
            );
            if !reg_cnt
                .checked_mul(2)
                .is_some_and(|n| n <= data.len().saturating_sub(cur))
            {
                return Err(FontError::UnexpectedEof);
            }
            let mut region_indexes = Vec::with_capacity(reg_cnt);
            for _ in 0..reg_cnt {
                region_indexes.push(read_u16(data, cur)?);
                cur += 2;
            }
            let long_cols = short_cnt.min(reg_cnt);
            let row_sz = if long_w {
                long_cols * 4 + (reg_cnt - long_cols) * 2
            } else {
                long_cols * 2 + (reg_cnt - long_cols)
            };
            let delta_sets = if row_sz == 0 {
                Vec::new()
            } else {
                if !item_cnt
                    .checked_mul(row_sz)
                    .is_some_and(|n| n <= data.len().saturating_sub(cur))
                {
                    return Err(FontError::UnexpectedEof);
                }
                let mut sets = Vec::with_capacity(item_cnt);
                for _ in 0..item_cnt {
                    let mut row = Vec::with_capacity(reg_cnt);
                    for k in 0..reg_cnt {
                        let v = if long_w && k < short_cnt {
                            let v = read_i32(data, cur)?;
                            cur += 4;
                            v
                        } else if long_w || k < short_cnt {
                            let v = i32::from(read_i16(data, cur)?);
                            cur += 2;
                            v
                        } else {
                            let v =
                                i32::from(*data.get(cur).ok_or(FontError::UnexpectedEof)? as i8);
                            cur += 1;
                            v
                        };
                        row.push(v);
                    }
                    sets.push(row);
                }
                sets
            };
            var_data.push(Some(ItemVarData {
                region_indexes,
                delta_sets,
            }));
        }
        let adv_map = if adv_map_off != 0 {
            Some(parse_delta_set_index_map(data, adv_map_off)?)
        } else {
            None
        };
        Ok(Self {
            regions,
            var_data,
            adv_map,
        })
    }

    #[must_use]
    pub fn advance_width_delta(&self, gid: u16, coords: &[f32]) -> f32 {
        if coords.iter().all(|&c| c == 0.0) {
            return 0.0;
        }
        let (outer, inner) = match &self.adv_map {
            Some(map) if !map.is_empty() => map[usize::from(gid).min(map.len() - 1)],
            _ => (0, gid),
        };
        let Some(Some(vd)) = self.var_data.get(usize::from(outer)) else {
            return 0.0;
        };
        let Some(row) = vd.delta_sets.get(usize::from(inner)) else {
            return 0.0;
        };
        vd.region_indexes
            .iter()
            .zip(row.iter())
            .fold(0.0f32, |acc, (&ri, &d)| {
                self.regions
                    .get(usize::from(ri))
                    .map_or(acc, |reg| acc + d as f32 * region_scalar(reg, coords))
            })
    }
}

fn parse_delta_set_index_map(data: &[u8], off: usize) -> Result<Vec<(u16, u16)>, FontError> {
    let (off1, off2) = (
        off.checked_add(1).ok_or(FontError::UnexpectedEof)?,
        off.checked_add(2).ok_or(FontError::UnexpectedEof)?,
    );
    let (fmt, ef) = (
        *data.get(off).ok_or(FontError::UnexpectedEof)?,
        *data.get(off1).ok_or(FontError::UnexpectedEof)?,
    );
    let (inner_bits, entry_sz) = (u32::from(ef & 0x0F) + 1, usize::from((ef & 0x30) >> 4) + 1);
    let (count, mut cur) = match fmt {
        0 => (
            usize::from(read_u16(data, off2)?),
            off.checked_add(4).ok_or(FontError::UnexpectedEof)?,
        ),
        1 => (
            read_u32(data, off2)? as usize,
            off.checked_add(6).ok_or(FontError::UnexpectedEof)?,
        ),
        _ => return Err(FontError::MalformedTable("DeltaSetIndexMap")),
    };
    if !count
        .checked_mul(entry_sz)
        .is_some_and(|n| n <= data.len().saturating_sub(cur))
    {
        return Err(FontError::UnexpectedEof);
    }
    let (mask, mut out) = ((1u32 << inner_bits) - 1, Vec::with_capacity(count));
    for _ in 0..count {
        let entry = data
            .get(cur..cur + entry_sz)
            .ok_or(FontError::UnexpectedEof)?
            .iter()
            .fold(0u32, |a, &b| (a << 8) | u32::from(b));
        cur += entry_sz;
        out.push(((entry >> inner_bits) as u16, (entry & mask) as u16));
    }
    Ok(out)
}

fn region_scalar(region: &[(f32, f32, f32)], coords: &[f32]) -> f32 {
    if region.is_empty() {
        return 0.0;
    }
    let mut scalar = 1.0f32;
    for (a, &(start, peak, end)) in region.iter().enumerate() {
        if !start.is_finite()
            || !peak.is_finite()
            || !end.is_finite()
            || !(start <= peak && peak <= end)
        {
            return 0.0;
        }
        if peak == 0.0 {
            continue;
        }
        let c = coords.get(a).copied().unwrap_or(0.0);
        if !c.is_finite() || c < start || c > end {
            return 0.0;
        }
        if c < peak {
            scalar *= (c - start) / (peak - start);
        } else if c > peak {
            scalar *= (end - c) / (end - peak);
        }
    }
    scalar
}

// 4. Pair Kerning (`kern` Format 0) & Multi-Face `FontStack`

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernPair {
    pub left: u16,
    pub right: u16,
    pub value: i16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KernTable {
    pairs: Vec<KernPair>,
}

impl KernTable {
    #[must_use]
    pub fn from_pairs(mut pairs: Vec<KernPair>) -> Self {
        pairs.sort_unstable_by_key(|p| (p.left, p.right));
        Self { pairs }
    }

    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 4 {
            return Err(FontError::UnexpectedEof);
        }
        if read_u16(data, 0)? != 0 {
            return Err(FontError::MalformedTable("kern"));
        }
        let (n_tables, mut off, mut pairs) = (usize::from(read_u16(data, 2)?), 4usize, Vec::new());
        for _ in 0..n_tables {
            if off + 6 > data.len() {
                return Err(FontError::UnexpectedEof);
            }
            let (len, cov) = (
                usize::from(read_u16(data, off + 2)?),
                read_u16(data, off + 4)?,
            );
            let end = off.checked_add(len).ok_or(FontError::UnexpectedEof)?;
            if len < 6 || end > data.len() {
                return Err(FontError::UnexpectedEof);
            }
            if (cov >> 8) == 0 && (cov & 0x0001) != 0 && (cov & 0x0006) == 0 {
                if len < 14 {
                    return Err(FontError::UnexpectedEof);
                }
                let n_pairs = usize::from(read_u16(data, off + 6)?);
                if n_pairs
                    .checked_mul(6)
                    .and_then(|b| 14usize.checked_add(b))
                    .is_none_or(|b| b > len)
                {
                    return Err(FontError::UnexpectedEof);
                }
                if (cov & 0x0008) != 0 {
                    pairs.clear();
                }
                let mut c = off + 14;
                for _ in 0..n_pairs {
                    pairs.push(KernPair {
                        left: read_u16(data, c)?,
                        right: read_u16(data, c + 2)?,
                        value: read_i16(data, c + 4)?,
                    });
                    c += 6;
                }
            }
            off = end;
        }
        pairs.sort_unstable_by_key(|p| (p.left, p.right));
        Ok(Self { pairs })
    }

    #[must_use]
    pub fn kerning(&self, left: u16, right: u16) -> i16 {
        self.pairs
            .binary_search_by_key(&(left, right), |p| (p.left, p.right))
            .map_or(0, |i| self.pairs[i].value)
    }
    #[must_use]
    pub fn pairs(&self) -> &[KernPair] {
        &self.pairs
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontEntry {
    pub id: u32,
    pub units_per_em: u16,
    pub glyphs: Vec<(char, u16, u16)>,
    pub kern: KernTable,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapedGlyph {
    pub font_id: u32,
    pub glyph_id: u16,
    pub x_offset_px: f32,
    pub advance_px: f32,
}

#[derive(Debug, Clone, Default)]
pub struct FontStack {
    faces: Vec<FontEntry>,
}

impl FontStack {
    #[must_use]
    pub fn new(mut faces: Vec<FontEntry>) -> Self {
        for f in &mut faces {
            f.glyphs.sort_unstable_by_key(|&(c, _, _)| c);
        }
        Self { faces }
    }
    pub fn push(&mut self, mut face: FontEntry) {
        face.glyphs.sort_unstable_by_key(|&(c, _, _)| c);
        self.faces.push(face);
    }

    fn resolve_with_index(&self, ch: char) -> Option<(usize, u16, u16)> {
        for (i, face) in self.faces.iter().enumerate() {
            if let Ok(pos) = face.glyphs.binary_search_by_key(&ch, |&(c, _, _)| c) {
                let (_, gid, adv) = face.glyphs[pos];
                return Some((i, gid, adv));
            }
        }
        None
    }

    #[must_use]
    pub fn resolve_char(&self, ch: char) -> Option<(u32, u16, u16, u16)> {
        let (i, gid, adv) = self.resolve_with_index(ch)?;
        Some((self.faces[i].id, gid, adv, self.faces[i].units_per_em))
    }

    #[must_use]
    pub fn shape_line(&self, text: &str, px_size: f32) -> Vec<ShapedGlyph> {
        if !px_size.is_finite() || px_size <= 0.0 || text.is_empty() {
            return Vec::new();
        }
        let (mut shaped, mut cursor_x, mut prev) = (
            Vec::<ShapedGlyph>::with_capacity(text.len()),
            0.0f32,
            None::<(usize, u16)>,
        );
        for ch in text.chars() {
            let Some((fi, gid, adv)) = self.resolve_with_index(ch) else {
                prev = None;
                continue;
            };
            let face = &self.faces[fi];
            let scale = if face.units_per_em == 0 {
                0.0
            } else {
                px_size / f32::from(face.units_per_em)
            };
            if let Some((pfi, pgid)) = prev
                && pfi == fi
            {
                let ku = face.kern.kerning(pgid, gid);
                if ku != 0 {
                    let kp = f32::from(ku) * scale;
                    cursor_x += kp;
                    if let Some(last) = shaped.last_mut() {
                        last.advance_px += kp;
                    }
                }
            }
            let advance_px = f32::from(adv) * scale;
            shaped.push(ShapedGlyph {
                font_id: face.id,
                glyph_id: gid,
                x_offset_px: cursor_x,
                advance_px,
            });
            cursor_x += advance_px;
            prev = Some((fi, gid));
        }
        shaped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_scalar_guards_degenerate_and_nan() {
        assert_eq!(region_scalar(&[(0.5, 0.2, 1.0)], &[0.5]), 0.0);
        assert_eq!(region_scalar(&[(0.0, 1.0, 1.0)], &[f32::NAN]), 0.0);
    }

    #[test]
    fn adversarial_zero_axis_count_gvar_and_hvar() {
        let mut gvar = Vec::new();
        for v in [1u16, 0, 0, u16::MAX] {
            gvar.extend_from_slice(&v.to_be_bytes());
        }
        gvar.extend_from_slice(&20u32.to_be_bytes());
        for v in [0u16, 0] {
            gvar.extend_from_slice(&v.to_be_bytes());
        }
        gvar.extend_from_slice(&22u32.to_be_bytes());
        gvar.extend_from_slice(&0u16.to_be_bytes());
        assert!(
            GvarTable::parse(&gvar)
                .expect("gvar axis_count=0")
                .shared_tuples
                .is_empty()
        );

        let mut hvar = Vec::new();
        for v in [1u16, 0] {
            hvar.extend_from_slice(&v.to_be_bytes());
        }
        for v in [20u32, 0, 0, 0] {
            hvar.extend_from_slice(&v.to_be_bytes());
        }
        hvar.extend_from_slice(&1u16.to_be_bytes());
        hvar.extend_from_slice(&8u32.to_be_bytes());
        for v in [0u16, 0, u16::MAX] {
            hvar.extend_from_slice(&v.to_be_bytes());
        }
        assert!(
            HvarTable::parse(&hvar)
                .expect("hvar axis_count=0")
                .regions
                .is_empty()
        );
    }
}
