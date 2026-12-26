//! Splits a many-edge path clip into square cells, so a clipped primitive tests only the edges near it.
//!
//! `clip_coverage` in the quad and stroke shaders sums [`edge_area`](crate::fill::edge_area) over every edge of
//! the clip, for every pixel. A waveform outline has thousands of edges and is drawn under many layers, so the
//! whole list per pixel is far too much work. An edge right of a pixel adds nothing, and an edge left of it adds
//! only its height; a cell therefore keeps the edges that cross its columns and rows, and replaces everything to
//! its left with a few upright edges of the same height. The coverage stays the same.

use crate::fill::fill_coverage;
use morf_geometry::vector::FillRule;

/// Side of a cell, device px.
pub const CLIP_CELL: f32 = 32.0;
/// Winding within this of a whole number is that number (sums of many `f32` heights).
const WHOLE: f32 = 1e-3;

/// What a block of cells needs from the clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellClip {
    /// Every pixel is fully inside: no clip test.
    Inside,
    /// Every pixel is fully outside: nothing to draw.
    Outside,
    /// The edges written to `out` give the coverage.
    Edges,
}

/// Inclusive cell block `[col0, row0, col1, row1]`.
pub type CellBlock = [usize; 4];

/// The edges of one path clip, sorted into cells over its whole-pixel bounds.
#[derive(Debug)]
pub struct ClipCells<'a> {
    edges: &'a [[f32; 4]],
    origin: [f32; 2],
    height: usize,
    cols: usize,
    rows: usize,
    /// `(edge, first column it crosses)` per column.
    crossing: Vec<Vec<(u32, u32)>>,
    /// Winding of all edges fully left of a column, per pixel row: `cols * height`.
    left: Vec<f32>,
}

impl<'a> ClipCells<'a> {
    /// `bounds` is the visible device-px rect `[x, y, w, h]` of the clip.
    #[must_use]
    pub fn new(edges: &'a [[f32; 4]], bounds: [f32; 4]) -> Self {
        let origin = [bounds[0].floor(), bounds[1].floor()];
        let extent = |i: usize| (bounds[i] + bounds[i + 2]).ceil() - origin[i];
        let (width, height) = (extent(0).max(1.0), extent(1).max(1.0) as usize);
        let cells = |v: f32| (v / CLIP_CELL).ceil().max(1.0) as usize;
        let (cols, rows) = (cells(width), cells(height as f32));
        let mut crossing = vec![Vec::new(); cols];
        let mut left = vec![0.0f32; cols * height];
        for (i, e) in edges.iter().enumerate() {
            let (x0, x1) = (e[0].min(e[2]) - origin[0], e[0].max(e[2]) - origin[0]);
            // Column `c` starts at `c * CLIP_CELL`: the edge is fully left of it from `past` on.
            let past = (x1 / CLIP_CELL).ceil().max(0.0) as usize;
            let first = (x0 / CLIP_CELL).floor().max(0.0) as usize;
            for col in crossing.iter_mut().take(past).skip(first) {
                col.push((i as u32, first as u32));
            }
            if past >= cols {
                continue;
            }
            let (y0, y1) = (e[1].min(e[3]) - origin[1], e[1].max(e[3]) - origin[1]);
            let sign = if e[3] > e[1] { 1.0 } else { -1.0 };
            let first_row = y0.floor().max(0.0) as usize;
            for row in first_row..(y1.ceil().max(0.0) as usize).min(height) {
                let top = row as f32;
                left[past * height + row] += sign * (y1.min(top + 1.0) - y0.max(top)).max(0.0);
            }
        }
        for at in height..left.len() {
            left[at] += left[at - height];
        }
        Self {
            edges,
            origin,
            height,
            cols,
            rows,
            crossing,
            left,
        }
    }

    /// The cells `rect` touches, or `None` when it lies outside the clip.
    #[must_use]
    pub fn block(&self, rect: [f32; 4]) -> Option<CellBlock> {
        let axis = |i: usize, count: usize| {
            let lo = ((rect[i] - self.origin[i]) / CLIP_CELL).floor();
            let hi = ((rect[i] + rect[i + 2] - self.origin[i]) / CLIP_CELL).ceil() - 1.0;
            (rect[i + 2] > 0.0 && hi >= 0.0 && lo < count as f32)
                .then(|| (lo.max(0.0) as usize, (hi as usize).min(count - 1)))
        };
        let ((c0, c1), (r0, r1)) = (axis(0, self.cols)?, axis(1, self.rows)?);
        Some([c0, r0, c1, r1])
    }

    /// Device-px rect of a block.
    #[must_use]
    pub fn rect(&self, [c0, r0, c1, r1]: CellBlock) -> [f32; 4] {
        [
            self.origin[0] + c0 as f32 * CLIP_CELL,
            self.origin[1] + r0 as f32 * CLIP_CELL,
            (c1 + 1 - c0) as f32 * CLIP_CELL,
            (r1 + 1 - r0) as f32 * CLIP_CELL,
        ]
    }

    /// Writes the edges a pixel inside `block` needs to `out` (cleared first).
    pub fn clip(&self, block: CellBlock, rule: FillRule, out: &mut Vec<[f32; 4]>) -> CellClip {
        out.clear();
        let [c0, r0, c1, r1] = block;
        let [x, y, _, h] = self.rect(block);
        for (c, col) in self.crossing.iter().enumerate().take(c1 + 1).skip(c0) {
            out.extend(col.iter().filter_map(|&(i, first)| {
                let e = self.edges[i as usize];
                let seen = c > c0 && (first as usize) < c;
                (!seen && e[1].max(e[3]) > y && e[1].min(e[3]) < y + h).then_some(e)
            }));
        }
        let px = CLIP_CELL as usize;
        let rows = r0 * px..((r1 + 1) * px).min(self.height);
        let left = &self.left[c0 * self.height..][rows];
        let whole = |v: f32| (v - v.round()).abs() <= WHOLE;
        if out.is_empty()
            && let Some(&w) = left.first()
            && whole(w)
            && left.iter().all(|v| (v - w).abs() <= WHOLE)
        {
            return if fill_coverage(w.round(), rule) > 0.5 {
                CellClip::Inside
            } else {
                CellClip::Outside
            };
        }
        let mut upright = |top: f32, height: f32, sign: f32| {
            let (a, b) = if sign > 0.0 {
                (top, top + height)
            } else {
                (top + height, top)
            };
            out.push([x - 1.0, a, x - 1.0, b]);
        };
        let mut row = 0;
        while row < left.len() {
            let (w, top) = (left[row], y + row as f32);
            let mut end = row + 1;
            if whole(w) {
                while end < left.len() && (left[end] - w.round()).abs() <= WHOLE {
                    end += 1;
                }
                for _ in 0..w.round().abs() as usize {
                    upright(top, (end - row) as f32, w);
                }
            } else {
                for _ in 0..w.abs() as usize {
                    upright(top, 1.0, w);
                }
                upright(top, w.abs().fract(), w);
            }
            row = end;
        }
        CellClip::Edges
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fill::{edge_area, edges_bounds};

    fn coverage(edges: &[[f32; 4]], x: f32, y: f32, rule: FillRule) -> f32 {
        fill_coverage(edges.iter().map(|&e| edge_area(e, x, y)).sum(), rule)
    }

    /// A closed ring through pseudo-random points: self-crossing, with winding above one.
    fn ring(seed: u64, points: usize, w: f32, h: f32) -> Vec<[f32; 4]> {
        let mut state = seed;
        let mut next = |range: f32| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 40) as f32 / (1u64 << 24) as f32 * range - 9.0
        };
        let pts: Vec<[f32; 2]> = (0..points).map(|_| [next(w), next(h)]).collect();
        (0..points)
            .map(|i| (pts[i], pts[(i + 1) % points]))
            .map(|(a, b)| [a[0], a[1], b[0], b[1]])
            .collect()
    }

    /// The outline of a decaying tone, the shape that made this necessary.
    fn wave(columns: usize) -> Vec<[f32; 4]> {
        let at = |i: usize| {
            let x = i as f32 * 0.5;
            let y = 90.0 + 80.0 * (-x / 120.0).exp() * (x * 0.21).sin();
            [x + 3.3, y]
        };
        let (mut top, mut bottom): (Vec<_>, Vec<_>) = (0..=columns)
            .map(|i| (at(i), at(i)))
            .map(|(t, b)| ([t[0], t[1].min(90.0)], [b[0], b[1].max(90.0)]))
            .unzip();
        bottom.reverse();
        top.append(&mut bottom);
        (0..top.len())
            .map(|i| (top[i], top[(i + 1) % top.len()]))
            .map(|(a, b)| [a[0], a[1], b[0], b[1]])
            .collect()
    }

    #[test]
    fn every_block_gives_the_coverage_of_the_whole_clip() {
        let mut shapes: Vec<_> = (1..5).map(|s| ring(s, 60, 170.0, 130.0)).collect();
        shapes.push(wave(300));
        // Large enough to have cells that no edge crosses.
        let round = |i: usize| (i as f32 / 64.0 * core::f32::consts::TAU).sin_cos();
        shapes.push(
            (0..64)
                .map(|i| (round(i), round(i + 1)))
                .map(|(a, b)| [90.3 * a.0, 90.3 * a.1, 90.3 * b.0, 90.3 * b.1])
                .collect(),
        );
        let mut out = Vec::new();
        let mut kinds = [0usize; 3];
        for edges in &shapes {
            let [x0, y0, x1, y1] = edges_bounds(edges)
                .map(|[x, y, w, h]| [x, y, x + w, y + h])
                .unwrap();
            // Cut into the shape on every side, as a scrolled or damaged view does.
            let bounds = [x0 + 5.0, y0 + 3.0, x1 - x0 - 11.0, y1 - y0 - 8.0];
            let cells = ClipCells::new(edges, bounds);
            let [cols, rows] = [cells.cols - 1, cells.rows - 1];
            let mut blocks: Vec<CellBlock> = (0..=rows)
                .flat_map(|r| (0..=cols).map(move |c| [c, r, c, r]))
                .collect();
            blocks.extend([
                [0, 0, cols, rows],
                [cols / 2, 0, cols, rows],
                [0, rows, cols, rows],
            ]);
            for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                for &block in &blocks {
                    let kind = cells.clip(block, rule, &mut out);
                    kinds[kind as usize] += 1;
                    let [bx, by, bw, bh] = cells.rect(block);
                    let (right, bottom) = (
                        bx + bw,
                        (by + bh).min(cells.origin[1] + cells.height as f32),
                    );
                    let (mut y, step) = (by, if block[0] == block[2] { 1.0 } else { 3.0 });
                    while y < bottom {
                        let mut x = bx;
                        while x < right {
                            let want = coverage(edges, x, y, rule);
                            let got = match kind {
                                CellClip::Inside => 1.0,
                                CellClip::Outside => 0.0,
                                CellClip::Edges => coverage(&out, x, y, rule),
                            };
                            assert!(
                                (want - got).abs() < 4e-3,
                                "{block:?} {kind:?} at {x},{y}: {want} vs {got}"
                            );
                            x += step;
                        }
                        y += step;
                    }
                }
            }
        }
        assert!(
            kinds.iter().all(|&n| n > 0),
            "every kind must occur: {kinds:?}"
        );
    }

    #[test]
    fn a_wave_cell_keeps_only_the_edges_near_it() {
        let edges = wave(1800);
        let cells = ClipCells::new(&edges, edges_bounds(&edges).unwrap());
        let mut out = Vec::new();
        let worst = (0..cells.rows)
            .flat_map(|r| (0..cells.cols).map(move |c| [c, r, c, r]))
            .map(|b| {
                cells.clip(b, FillRule::NonZero, &mut out);
                out.len()
            })
            .max()
            .unwrap();
        assert!(
            worst * 10 < edges.len(),
            "{worst} of {} edges in one cell",
            edges.len()
        );
    }
}
