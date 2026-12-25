//! OpenType `CFF ` (Compact Font Format v1) table parser and Type 2 CharString
//! outline interpreter with cubic-to-quadratic Bezier flattening.

#![forbid(unsafe_code)]

use crate::{BBox, Contour, FontError, Point, Segment};

const MAX_STACK: usize = 48;
const MAX_SUBR_DEPTH: u8 = 10;

#[derive(Debug, Clone)]
pub(crate) struct CffTable {
    data: Vec<u8>,
    charstrings: Vec<(usize, usize)>,
    global_subrs: Vec<(usize, usize)>,
    local_subrs: Vec<(usize, usize)>,
}

impl CffTable {
    pub(crate) fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 4 {
            return Err(FontError::UnexpectedEof);
        }
        let hdr_size = usize::from(data[2]);
        if data[0] != 1 || hdr_size < 4 || hdr_size > data.len() {
            return Err(FontError::MalformedTable("CFF "));
        }
        let (_, pos) = parse_index(data, hdr_size)?; // Name INDEX
        let (top_dicts, pos) = parse_index(data, pos)?; // Top DICT INDEX
        let &(td_s, td_e) = top_dicts
            .first()
            .ok_or(FontError::MalformedTable("CFF TopDICT"))?;
        let (cs_off, private_span) = parse_top_dict(&data[td_s..td_e])?;
        let cs_off = cs_off.ok_or(FontError::MalformedTable("CFF charstrings"))?;
        let (_, pos) = parse_index(data, pos)?; // String INDEX
        let (global_subrs, _) = if pos < data.len() {
            parse_index(data, pos)?
        } else {
            (Vec::new(), pos)
        };
        let (charstrings, _) = parse_index(data, cs_off)?;
        let local_subrs = if let Some((priv_size, priv_off)) = private_span {
            let priv_end = priv_off
                .checked_add(priv_size)
                .ok_or(FontError::UnexpectedEof)?;
            let priv_slice = data
                .get(priv_off..priv_end)
                .ok_or(FontError::UnexpectedEof)?;
            if let Some(subrs_rel) = parse_private_dict_subrs(priv_slice)? {
                parse_index(
                    data,
                    priv_off
                        .checked_add(subrs_rel)
                        .ok_or(FontError::UnexpectedEof)?,
                )?
                .0
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        Ok(Self {
            data: data.to_vec(),
            charstrings,
            global_subrs,
            local_subrs,
        })
    }

    pub(crate) fn outline_glyph(&self, glyph_id: u16) -> Result<(Vec<Contour>, BBox), FontError> {
        let &(start, end) = self
            .charstrings
            .get(usize::from(glyph_id))
            .ok_or(FontError::InvalidGlyphId(glyph_id))?;
        let mut interp = CharStringInterp::new(&self.data, &self.global_subrs, &self.local_subrs);
        interp.exec(&self.data[start..end], 0)?;
        interp.close_contour();
        let bbox = compute_bbox(&interp.contours);
        Ok((interp.contours, bbox))
    }
}

fn read_offset(data: &[u8], pos: usize, off_size: usize) -> Result<usize, FontError> {
    let end = pos.checked_add(off_size).ok_or(FontError::UnexpectedEof)?;
    Ok(data
        .get(pos..end)
        .ok_or(FontError::UnexpectedEof)?
        .iter()
        .fold(0usize, |acc, &b| (acc << 8) | usize::from(b)))
}

fn parse_index(data: &[u8], start: usize) -> Result<(Vec<(usize, usize)>, usize), FontError> {
    let hdr = data
        .get(start..start.checked_add(2).ok_or(FontError::UnexpectedEof)?)
        .ok_or(FontError::UnexpectedEof)?;
    let count = usize::from(u16::from_be_bytes([hdr[0], hdr[1]]));
    if count == 0 {
        return Ok((Vec::new(), start + 2));
    }
    let off_size = usize::from(*data.get(start + 2).ok_or(FontError::UnexpectedEof)?);
    if !(1..=4).contains(&off_size) {
        return Err(FontError::MalformedTable("CFF INDEX offSize"));
    }
    let offsets_start = start + 3;
    let data_start = (count + 1)
        .checked_mul(off_size)
        .and_then(|b| offsets_start.checked_add(b))
        .ok_or(FontError::MalformedTable("CFF INDEX"))?;
    if data_start > data.len() {
        return Err(FontError::UnexpectedEof);
    }
    let (data_base, mut items, mut prev) = (
        data_start - 1,
        Vec::with_capacity(count),
        read_offset(data, offsets_start, off_size)?,
    );
    if prev == 0 {
        return Err(FontError::MalformedTable("CFF INDEX offset 0"));
    }
    for i in 1..=count {
        let next = read_offset(data, offsets_start + i * off_size, off_size)?;
        let (s, e) = (
            data_base
                .checked_add(prev)
                .ok_or(FontError::UnexpectedEof)?,
            data_base
                .checked_add(next)
                .ok_or(FontError::UnexpectedEof)?,
        );
        if s > e || e > data.len() {
            return Err(FontError::MalformedTable("CFF INDEX bounds"));
        }
        items.push((s, e));
        prev = next;
    }
    Ok((
        items,
        data_base
            .checked_add(prev)
            .ok_or(FontError::UnexpectedEof)?,
    ))
}

fn parse_dict_iter(
    dict: &[u8],
    mut on_op: impl FnMut(u8, &[i32]) -> Result<(), FontError>,
) -> Result<(), FontError> {
    let (mut stack, mut i) = (Vec::with_capacity(MAX_STACK), 0usize);
    let push = |stack: &mut Vec<i32>, v: i32| {
        if stack.len() >= MAX_STACK {
            return Err(FontError::MalformedTable("CFF DICT stack"));
        }
        stack.push(v);
        Ok(())
    };
    while i < dict.len() {
        let b0 = dict[i];
        i += 1;
        match b0 {
            0..=21 => {
                if b0 == 12 {
                    if i >= dict.len() {
                        return Err(FontError::UnexpectedEof);
                    }
                    i += 1;
                } else {
                    on_op(b0, &stack)?;
                }
                stack.clear();
            }
            28 => {
                let b = dict.get(i..i + 2).ok_or(FontError::UnexpectedEof)?;
                push(&mut stack, i32::from(i16::from_be_bytes([b[0], b[1]])))?;
                i += 2;
            }
            29 => {
                let b = dict.get(i..i + 4).ok_or(FontError::UnexpectedEof)?;
                push(&mut stack, i32::from_be_bytes([b[0], b[1], b[2], b[3]]))?;
                i += 4;
            }
            30 => {
                while i < dict.len() {
                    let b = dict[i];
                    i += 1;
                    if (b >> 4) == 0x0F || (b & 0x0F) == 0x0F {
                        break;
                    }
                }
                push(&mut stack, 0)?;
            }
            32..=246 => push(&mut stack, i32::from(b0) - 139)?,
            247..=250 => {
                let b1 = *dict.get(i).ok_or(FontError::UnexpectedEof)?;
                i += 1;
                push(
                    &mut stack,
                    (i32::from(b0) - 247) * 256 + i32::from(b1) + 108,
                )?;
            }
            251..=254 => {
                let b1 = *dict.get(i).ok_or(FontError::UnexpectedEof)?;
                i += 1;
                push(
                    &mut stack,
                    -(i32::from(b0) - 251) * 256 - i32::from(b1) - 108,
                )?;
            }
            _ => return Err(FontError::MalformedTable("CFF DICT byte")),
        }
    }
    Ok(())
}

type TopDict = (Option<usize>, Option<(usize, usize)>);

fn parse_top_dict(dict: &[u8]) -> Result<TopDict, FontError> {
    let (mut cs_off, mut priv_span) = (None, None);
    parse_dict_iter(dict, |op, stack| {
        if op == 17 {
            cs_off =
                usize::try_from(*stack.last().ok_or(FontError::MalformedTable("CFF op 17"))?).ok();
        } else if op == 18
            && stack.len() >= 2
            && let (Some(sz), Some(off)) = (
                usize::try_from(stack[stack.len() - 2]).ok(),
                usize::try_from(stack[stack.len() - 1]).ok(),
            )
            && sz > 0
        {
            priv_span = Some((sz, off));
        }
        Ok(())
    })?;
    Ok((cs_off, priv_span))
}

fn parse_private_dict_subrs(dict: &[u8]) -> Result<Option<usize>, FontError> {
    let mut subrs_off = None;
    parse_dict_iter(dict, |op, stack| {
        if op == 19 {
            subrs_off = stack.last().and_then(|&v| usize::try_from(v).ok());
        }
        Ok(())
    })?;
    Ok(subrs_off)
}

struct CharStringInterp<'a> {
    data: &'a [u8],
    gsubrs: &'a [(usize, usize)],
    lsubrs: &'a [(usize, usize)],
    stack: Vec<f32>,
    cx: f32,
    cy: f32,
    has_width: bool,
    stem_count: usize,
    contours: Vec<Contour>,
    cur_start: Option<Point>,
    cur_segs: Vec<Segment>,
    done: bool,
}

impl<'a> CharStringInterp<'a> {
    fn new(data: &'a [u8], gsubrs: &'a [(usize, usize)], lsubrs: &'a [(usize, usize)]) -> Self {
        Self {
            data,
            gsubrs,
            lsubrs,
            stack: Vec::with_capacity(MAX_STACK),
            cx: 0.0,
            cy: 0.0,
            has_width: false,
            stem_count: 0,
            contours: Vec::new(),
            cur_start: None,
            cur_segs: Vec::new(),
            done: false,
        }
    }

    #[inline]
    fn push(&mut self, v: f32) -> Result<(), FontError> {
        if self.stack.len() >= MAX_STACK {
            return Err(FontError::MalformedTable("CFF stack overflow"));
        }
        self.stack.push(v);
        Ok(())
    }

    fn call_subr(
        &mut self,
        subrs: &'a [(usize, usize)],
        depth: u8,
        tag: &'static str,
    ) -> Result<(), FontError> {
        let v = self.stack.pop().ok_or(FontError::MalformedTable(tag))?;
        let bias: i32 = if subrs.len() < 1240 {
            107
        } else if subrs.len() < 33900 {
            1131
        } else {
            32768
        };
        let sub_idx =
            usize::try_from(v as i32 + bias).map_err(|_| FontError::MalformedTable(tag))?;
        let &(s, e) = subrs.get(sub_idx).ok_or(FontError::MalformedTable(tag))?;
        self.exec(&self.data[s..e], depth + 1)
    }

    fn strip_width(&mut self, expected: usize, is_exact: bool) {
        if !self.has_width {
            let extra = if is_exact {
                self.stack.len() > expected
            } else {
                self.stack.len() % 2 == 1
            };
            if extra && !self.stack.is_empty() {
                self.stack.remove(0);
            }
            self.has_width = true;
        }
    }

    fn close_contour(&mut self) {
        if let Some(start) = self.cur_start.take() {
            if !self.cur_segs.is_empty() {
                if (self.cx - start.x).abs() > 1e-4 || (self.cy - start.y).abs() > 1e-4 {
                    self.cur_segs.push(Segment::Line { to: start });
                }
                self.contours.push(Contour {
                    start,
                    segments: std::mem::take(&mut self.cur_segs),
                });
            } else {
                self.cur_segs.clear();
            }
        }
    }

    fn move_to(&mut self, dx: f32, dy: f32) {
        self.close_contour();
        self.cx += dx;
        self.cy += dy;
        self.cur_start = Some(Point::new(self.cx, self.cy));
    }

    fn line_to(&mut self, dx: f32, dy: f32) {
        if self.cur_start.is_none() {
            self.cur_start = Some(Point::new(self.cx, self.cy));
        }
        self.cx += dx;
        self.cy += dy;
        self.cur_segs.push(Segment::Line {
            to: Point::new(self.cx, self.cy),
        });
    }

    fn cubic_to(&mut self, dx1: f32, dy1: f32, dx2: f32, dy2: f32, dx3: f32, dy3: f32) {
        if self.cur_start.is_none() {
            self.cur_start = Some(Point::new(self.cx, self.cy));
        }
        let p0 = Point::new(self.cx, self.cy);
        let p1 = Point::new(p0.x + dx1, p0.y + dy1);
        let p2 = Point::new(p1.x + dx2, p1.y + dy2);
        let p3 = Point::new(p2.x + dx3, p2.y + dy3);
        flatten_cubic_to_quads(p0, p1, p2, p3, &mut self.cur_segs);
        (self.cx, self.cy) = (p3.x, p3.y);
    }

    fn exec(&mut self, cs: &[u8], depth: u8) -> Result<(), FontError> {
        if depth > MAX_SUBR_DEPTH {
            return Err(FontError::MalformedTable("CFF subr depth"));
        }
        let mut i = 0usize;
        while i < cs.len() && !self.done {
            let b0 = cs[i];
            i += 1;
            match b0 {
                1 | 3 | 18 | 23 => {
                    self.strip_width(0, false);
                    self.stem_count += self.stack.len() / 2;
                    self.stack.clear();
                }
                4 => {
                    self.strip_width(1, true);
                    if let Some(&dy) = self.stack.first() {
                        self.move_to(0.0, dy);
                    }
                    self.stack.clear();
                }
                5 => {
                    let args = std::mem::take(&mut self.stack);
                    for &[dx, dy] in args.as_chunks::<2>().0 {
                        self.line_to(dx, dy);
                    }
                }
                6 | 7 => {
                    let (args, mut horiz) = (std::mem::take(&mut self.stack), b0 == 6);
                    for &d in &args {
                        if horiz {
                            self.line_to(d, 0.0);
                        } else {
                            self.line_to(0.0, d);
                        }
                        horiz = !horiz;
                    }
                }
                8 => {
                    let args = std::mem::take(&mut self.stack);
                    for &[a, b, c, d, e, f] in args.as_chunks::<6>().0 {
                        self.cubic_to(a, b, c, d, e, f);
                    }
                }
                10 => self.call_subr(self.lsubrs, depth, "CFF subr")?,
                11 => return Ok(()),
                12 => {
                    if i >= cs.len() {
                        return Err(FontError::UnexpectedEof);
                    }
                    i += 1;
                    self.stack.clear();
                }
                14 => {
                    self.strip_width(0, true);
                    self.close_contour();
                    self.done = true;
                    self.stack.clear();
                }
                19 | 20 => {
                    if !self.stack.is_empty() {
                        self.strip_width(0, false);
                        self.stem_count += self.stack.len() / 2;
                        self.stack.clear();
                    }
                    i = i
                        .checked_add(self.stem_count.div_ceil(8))
                        .ok_or(FontError::UnexpectedEof)?;
                    if i > cs.len() {
                        return Err(FontError::UnexpectedEof);
                    }
                }
                21 => {
                    self.strip_width(2, true);
                    if self.stack.len() >= 2 {
                        let (dx, dy) = (self.stack[0], self.stack[1]);
                        self.move_to(dx, dy);
                    }
                    self.stack.clear();
                }
                22 => {
                    self.strip_width(1, true);
                    if let Some(&dx) = self.stack.first() {
                        self.move_to(dx, 0.0);
                    }
                    self.stack.clear();
                }
                24 => {
                    let args = std::mem::take(&mut self.stack);
                    if args.len() >= 8 && (args.len() - 2) % 6 == 0 {
                        let ce = args.len() - 2;
                        for &[a, b, c, d, e, f] in args[..ce].as_chunks::<6>().0 {
                            self.cubic_to(a, b, c, d, e, f);
                        }
                        self.line_to(args[ce], args[ce + 1]);
                    }
                }
                25 => {
                    let args = std::mem::take(&mut self.stack);
                    if args.len() >= 8 && (args.len() - 6) % 2 == 0 {
                        let le = args.len() - 6;
                        for &[dx, dy] in args[..le].as_chunks::<2>().0 {
                            self.line_to(dx, dy);
                        }
                        let c = &args[le..];
                        self.cubic_to(c[0], c[1], c[2], c[3], c[4], c[5]);
                    }
                }
                26 | 27 => {
                    let args = std::mem::take(&mut self.stack);
                    let (mut idx, mut opt) = if args.len() % 4 == 1 {
                        (1, args[0])
                    } else {
                        (0, 0.0)
                    };
                    while idx + 4 <= args.len() {
                        if b0 == 26 {
                            self.cubic_to(
                                opt,
                                args[idx],
                                args[idx + 1],
                                args[idx + 2],
                                0.0,
                                args[idx + 3],
                            );
                        } else {
                            self.cubic_to(
                                args[idx],
                                opt,
                                args[idx + 1],
                                args[idx + 2],
                                args[idx + 3],
                                0.0,
                            );
                        }
                        opt = 0.0;
                        idx += 4;
                    }
                }
                28 => {
                    let b = cs.get(i..i + 2).ok_or(FontError::UnexpectedEof)?;
                    self.push(f32::from(i16::from_be_bytes([b[0], b[1]])))?;
                    i += 2;
                }
                29 => self.call_subr(self.gsubrs, depth, "CFF gsubr")?,
                30 | 31 => {
                    let (args, mut horiz, mut idx) =
                        (std::mem::take(&mut self.stack), b0 == 31, 0usize);
                    while idx + 4 <= args.len() {
                        let rem = args.len() - idx;
                        let extra = if rem == 5 { args[idx + 4] } else { 0.0 };
                        if horiz {
                            self.cubic_to(
                                args[idx],
                                0.0,
                                args[idx + 1],
                                args[idx + 2],
                                extra,
                                args[idx + 3],
                            );
                        } else {
                            self.cubic_to(
                                0.0,
                                args[idx],
                                args[idx + 1],
                                args[idx + 2],
                                args[idx + 3],
                                extra,
                            );
                        }
                        idx += if rem == 5 { 5 } else { 4 };
                        horiz = !horiz;
                    }
                }
                32..=246 => self.push(f32::from(i16::from(b0) - 139))?,
                247..=250 => {
                    let b1 = *cs.get(i).ok_or(FontError::UnexpectedEof)?;
                    i += 1;
                    self.push(((i32::from(b0) - 247) * 256 + i32::from(b1) + 108) as f32)?;
                }
                251..=254 => {
                    let b1 = *cs.get(i).ok_or(FontError::UnexpectedEof)?;
                    i += 1;
                    self.push((-(i32::from(b0) - 251) * 256 - i32::from(b1) - 108) as f32)?;
                }
                255 => {
                    let b = cs.get(i..i + 4).ok_or(FontError::UnexpectedEof)?;
                    self.push(i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32 / 65536.0)?;
                    i += 4;
                }
                _ => self.stack.clear(),
            }
        }
        Ok(())
    }
}

fn flatten_cubic_to_quads(p0: Point, p1: Point, p2: Point, p3: Point, out: &mut Vec<Segment>) {
    let split = |a: Point, b: Point, c: Point, d: Point| {
        let (ab, bc, cd) = (a.midpoint(b), b.midpoint(c), c.midpoint(d));
        let (abc, bcd) = (ab.midpoint(bc), bc.midpoint(cd));
        let mid = abc.midpoint(bcd);
        ((a, ab, abc, mid), (mid, bcd, cd, d))
    };
    let (l, r) = split(p0, p1, p2, p3);
    let ((ll, lr), (rl, rr)) = (split(l.0, l.1, l.2, l.3), split(r.0, r.1, r.2, r.3));
    for (q0, q1, q2, q3) in [ll, lr, rl, rr] {
        out.push(Segment::Quad {
            ctrl: Point::new(
                0.75 * (q1.x + q2.x) - 0.25 * (q0.x + q3.x),
                0.75 * (q1.y + q2.y) - 0.25 * (q0.y + q3.y),
            ),
            to: q3,
        });
    }
}

pub(crate) fn compute_bbox(contours: &[Contour]) -> BBox {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    let mut visit = |p: Point| {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    };
    for c in contours {
        visit(c.start);
        for &seg in &c.segments {
            match seg {
                Segment::Line { to } => visit(to),
                Segment::Quad { ctrl, to } => {
                    visit(ctrl);
                    visit(to);
                }
            }
        }
    }
    if !min_x.is_finite() {
        return BBox::default();
    }
    BBox {
        x_min: min_x.floor() as i16,
        y_min: min_y.floor() as i16,
        x_max: max_x.ceil() as i16,
        y_max: max_y.ceil() as i16,
    }
}
