//! Marks the tiles that differ between two recorded command lists.
//!
//! A [`Walk`] steps through last frame's and this frame's records together. Records with the same hash in the same
//! scopes paint the same pixels and mark nothing. Everything else marks what it touched, seen through the clips
//! and layers it was painted in.

use std::sync::Arc;

use morf_geometry::vector::Draw;
use morf_gpu::BlendMode;
use morf_gpu::compositor::TileGrid;

use crate::Rect;
use crate::draw_hash::Mix64;
use crate::dsl::FastMap;
use crate::renderer::{
    CachedGroup, CmdRec, RecKind, Shape, draw_bounds, intersect_core, rect_minus, shift_bounds,
    to_core, to_px_rect,
};

/// One open clip or layer. `id` names it: two sides with the same ids see the same thing, except where the
/// opening commands were paired, and that difference is marked already.
#[derive(Debug, Clone, Copy)]
struct Scope {
    id: u64,
    rect: Rect,
    /// `Some(reach)` for a layer: its effects carry a change this many device px further, inside `rect`.
    layer: Option<f32>,
}

/// The scopes and blend mode at one point of a command list.
#[derive(Debug, Default)]
pub(crate) struct Side {
    scopes: Vec<Scope>,
    pub(crate) blend: BlendMode,
}

impl Side {
    pub(crate) fn clear(&mut self) {
        self.scopes.clear();
        self.blend = BlendMode::SrcOver;
    }
    /// Nothing is open, so the commands before this point can be painted on their own.
    pub(crate) fn is_neutral(&self) -> bool {
        self.scopes.is_empty() && self.blend == BlendMode::SrcOver
    }
    fn open(&mut self, id: u64, rect: Rect, layer: Option<f32>) {
        self.scopes.push(Scope { id, rect, layer });
    }
    /// As the painters do: a layer closes with the clips left open in it, and a pop inside it closes none outside.
    fn close(&mut self, layer: bool) {
        if layer {
            if let Some(i) = self.scopes.iter().rposition(|s| s.layer.is_some()) {
                self.scopes.truncate(i);
            }
        } else if self.scopes.last().is_some_and(|s| s.layer.is_none()) {
            self.scopes.pop();
        }
    }
    /// Passes one command; `id` names the scope it may open.
    pub(crate) fn step(&mut self, c: &CmdRec, id: u64) {
        match c.kind {
            RecKind::Push(clip, _) => self.open(id, clip, None),
            RecKind::PushLayer(rect, reach) => self.open(id, rect, Some(reach)),
            RecKind::Pop => self.close(false),
            RecKind::PopLayer => self.close(true),
            RecKind::Blend(m) => self.blend = m,
            _ => {}
        }
    }
    /// Where a change of `r` shows on screen: each layer spreads it by its effects, each clip cuts it.
    fn visible(&self, mut r: Rect) -> Rect {
        for s in self.scopes.iter().rev() {
            if r.w <= 0.0 || r.h <= 0.0 {
                break;
            }
            r = match s.layer {
                Some(f32::INFINITY) => s.rect,
                Some(reach) => intersect_core(inflate(r, reach), s.rect),
                None => intersect_core(r, s.rect),
            };
        }
        r
    }
    /// The outermost layer that spreads what is drawn in it, if any.
    pub(crate) fn spreading_layer(&self) -> Option<Rect> {
        self.scopes
            .iter()
            .find(|s| s.layer.is_some_and(|reach| reach > 0.0))
            .map(|s| s.rect)
    }
}

fn same(a: &Side, b: &Side) -> bool {
    a.blend == b.blend
        && a.scopes.len() == b.scopes.len()
        && a.scopes.iter().zip(&b.scopes).all(|(x, y)| x.id == y.id)
}

fn inflate(r: Rect, by: f32) -> Rect {
    Rect {
        x: r.x - by,
        y: r.y - by,
        w: r.w + 2.0 * by,
        h: r.h + 2.0 * by,
    }
}

/// Where each hash sits in both lists; `u32::MAX` when it is not unique there.
#[derive(Debug, Default)]
pub(crate) struct Anchors {
    prev: FastMap<u64, u32>,
    curr: FastMap<u64, u32>,
}

/// The draws of every canvas of both frames, so a changed canvas marks the draws that changed.
/// [`RecKind::Draws`] holds an index into its frame's list.
#[derive(Debug, Default)]
pub(crate) struct DrawLists {
    pub(crate) prev: Vec<Arc<[Draw]>>,
    pub(crate) curr: Vec<Arc<[Draw]>>,
    p: Vec<CmdRec>,
    c: Vec<CmdRec>,
    anchors: Anchors,
}

fn index(list: &[CmdRec], at: &mut FastMap<u64, u32>) {
    at.clear();
    for (i, r) in list.iter().enumerate() {
        at.entry(r.hash)
            .and_modify(|slot| *slot = u32::MAX)
            .or_insert(i as u32);
    }
}

/// Records `draws` the way a scene records commands: a clip becomes a push, its contents and a pop.
fn record_draws(draws: &[Draw], s: f32, offset: [f32; 2], out: &mut Vec<CmdRec>) {
    for d in draws {
        let bounds = shift_bounds(draw_bounds(d, s), offset, s);
        let (tag, ops) = match d {
            Draw::Clip { ops, .. } => (1, ops),
            Draw::ClipRounded { ops, .. } => (2, ops),
            Draw::ClipPath { ops, .. } => (3, ops),
            _ => {
                let mut h = Mix64::new();
                h.draw(d);
                out.push(CmdRec {
                    hash: h.finish(),
                    bounds: Some(bounds),
                    kind: RecKind::Other,
                });
                continue;
            }
        };
        let mut h = Mix64::new();
        h.u32(tag);
        match d {
            Draw::Clip { rect, .. } => h.rect(to_core(*rect)),
            Draw::ClipRounded {
                rect,
                radii,
                squircle_n,
                ..
            } => {
                h.rect(to_core(*rect));
                h.f32s(radii);
                h.f32(*squircle_n);
            }
            Draw::ClipPath { path, rule, .. } => {
                h.path(path);
                h.u32(*rule as u32);
            }
            _ => {}
        }
        let hash = h.finish();
        out.push(CmdRec {
            hash,
            bounds: None,
            kind: RecKind::Push(
                bounds,
                Shape {
                    style: hash,
                    rect: bounds,
                    edge: 0.0,
                    corner: 0.0,
                },
            ),
        });
        record_draws(ops, s, offset, out);
        out.push(CmdRec {
            hash: u64::from(tag),
            bounds: None,
            kind: RecKind::Pop,
        });
    }
}

/// Balanced groups of both frames, which [`Walk::align`] can pass or find again as a whole.
pub(crate) struct Groups<'a> {
    pub(crate) prev: &'a [CachedGroup],
    pub(crate) curr: &'a [CachedGroup],
    /// Index in `curr` by hash; `usize::MAX` when the hash is not unique.
    pub(crate) at: &'a FastMap<u64, usize>,
    /// Scene index of the first record of the aligned slices.
    pub(crate) base: usize,
}

impl Groups<'_> {
    /// This frame's copy of `pg`, when it is unique.
    fn find(&self, pg: &CachedGroup) -> Option<&CachedGroup> {
        let cg = self
            .curr
            .get(*self.at.get(&pg.hash)?)
            .filter(|cg| cg.len == pg.len && cg.bounds_bits == pg.bounds_bits)?;
        Some(cg)
    }
}

pub(crate) struct Walk<'a> {
    pub(crate) grid: &'a mut TileGrid,
    pub(crate) size: [u32; 2],
    pub(crate) scale: f32,
    pub(crate) prev: &'a mut Side,
    pub(crate) curr: &'a mut Side,
    pub(crate) lists: &'a mut DrawLists,
}

impl Walk<'_> {
    fn mark(&mut self, r: Rect) {
        let clipped = intersect_core(
            r,
            Rect {
                x: 0.0,
                y: 0.0,
                w: self.size[0] as f32,
                h: self.size[1] as f32,
            },
        );
        if clipped.w > 0.0 && clipped.h > 0.0 {
            let px = to_px_rect(clipped, self.size[0], self.size[1]);
            if px[2] > 0 && px[3] > 0 {
                self.grid.mark_rect(px);
            }
        }
    }
    fn mark_both(&mut self, r: Rect) {
        self.mark(self.prev.visible(r));
        self.mark(self.curr.visible(r));
    }

    /// Passes two records with the same hash.
    pub(crate) fn step(&mut self, a: &CmdRec, b: &CmdRec) {
        self.prev.step(a, b.hash);
        self.curr.step(b, b.hash);
    }

    /// Marks a record that only one frame has. `None` when its bounds are unknown.
    fn lone(&mut self, c: &CmdRec, was: bool) -> Option<()> {
        let side = if was {
            &mut *self.prev
        } else {
            &mut *self.curr
        };
        let shown = match c.kind {
            RecKind::Push(..) | RecKind::Pop | RecKind::PopLayer | RecKind::Blend(_) => None,
            RecKind::PushLayer(rect, _) => Some(side.visible(rect)),
            _ => Some(side.visible(c.bounds?)),
        };
        side.step(c, c.hash);
        if let Some(r) = shown {
            self.mark(r);
        }
        Some(())
    }

    /// Passes two records with the same hash, marking both when they are painted in different scopes.
    fn pass(&mut self, a: &CmdRec, b: &CmdRec) -> Option<()> {
        if same(self.prev, self.curr) {
            self.step(a, b);
            return Some(());
        }
        self.lone(a, true)?;
        self.lone(b, false)
    }

    /// Passes a tail that both lists share, marking it for as long as the scopes before it differ.
    pub(crate) fn tail(&mut self, p: &[CmdRec], c: &[CmdRec]) -> Option<()> {
        for (a, b) in p.iter().zip(c) {
            if same(self.prev, self.curr) {
                break;
            }
            self.pass(a, b)?;
        }
        Some(())
    }

    /// Marks the difference between two records that stand in each other's place. Returns `false`, with nothing
    /// passed, when they are not the same sort of command.
    pub(crate) fn pair(&mut self, a: &CmdRec, b: &CmdRec) -> bool {
        match (a.kind, b.kind) {
            (RecKind::Push(ra, sa), RecKind::Push(rb, sb)) => {
                if sa.style == sb.style {
                    self.mark_reshaped(sa, sb);
                } else {
                    self.mark(self.prev.visible(ra));
                    self.mark(self.curr.visible(rb));
                }
                self.step(a, b);
            }
            (RecKind::PushLayer(ra, _), RecKind::PushLayer(rb, _)) => {
                self.mark(self.prev.visible(ra));
                self.mark(self.curr.visible(rb));
                self.step(a, b);
            }
            (RecKind::Rect(sa, stroked), RecKind::Rect(sb, _))
                if sa.style == sb.style
                    && (!stroked || (sa.rect.x == sb.rect.x && sa.rect.y == sb.rect.y))
                    && same(self.prev, self.curr) =>
            {
                self.mark_reshaped(sa, sb);
            }
            _ => {
                let (Some(ba), Some(bb)) = (a.bounds, b.bounds) else {
                    return false;
                };
                if matches!(a.kind, RecKind::PushLayer(..))
                    || matches!(b.kind, RecKind::PushLayer(..))
                {
                    return false;
                }
                if let (RecKind::Draws(da, oa), RecKind::Draws(db, ob)) = (a.kind, b.kind)
                    && oa == ob
                    && same(self.prev, self.curr)
                    && self.pair_draws(da, db, oa)
                {
                    return true;
                }
                self.mark(self.prev.visible(ba));
                self.mark(self.curr.visible(bb));
            }
        }
        true
    }

    /// Marks what a shape of one style gains and loses when only its rect changes.
    fn mark_reshaped(&mut self, a: Shape, b: Shape) {
        let (e, c) = (b.edge, b.corner);
        let corners = |r: Rect| {
            [
                (r.x, r.y),
                (r.x + r.w - c, r.y),
                (r.x, r.y + r.h - c),
                (r.x + r.w - c, r.y + r.h - c),
            ]
            .map(|(x, y)| Rect { x, y, w: c, h: c })
        };
        let moved = corners(a.rect)
            .into_iter()
            .zip(corners(b.rect))
            .filter(|(p, q)| p != q)
            .flat_map(|(p, q)| [p, q]);
        for d in rect_minus(a.rect, b.rect)
            .chain(rect_minus(b.rect, a.rect))
            .chain(moved)
        {
            self.mark_both(inflate(d, e));
        }
    }

    /// Marks the draws that differ between two canvases at the same place. `false` when their lists are gone.
    fn pair_draws(&mut self, a: u32, b: u32, offset: [f32; 2]) -> bool {
        let (Some(da), Some(db)) = (
            self.lists.prev.get(a as usize),
            self.lists.curr.get(b as usize),
        ) else {
            return false;
        };
        let (da, db) = (Arc::clone(da), Arc::clone(db));
        let (mut p, mut c, mut anchors) = (
            std::mem::take(&mut self.lists.p),
            std::mem::take(&mut self.lists.c),
            std::mem::take(&mut self.lists.anchors),
        );
        p.clear();
        c.clear();
        record_draws(&da, self.scale, offset, &mut p);
        record_draws(&db, self.scale, offset, &mut c);
        let done = self.align(&p, &c, &mut anchors, None).is_some();
        (self.lists.p, self.lists.c, self.lists.anchors) = (p, c, anchors);
        done
    }

    /// Marks the difference between two lists, finding records that moved along the list. `None` when a record
    /// has no known bounds.
    pub(crate) fn align(
        &mut self,
        p: &[CmdRec],
        c: &[CmdRec],
        anchors: &mut Anchors,
        groups: Option<&Groups<'_>>,
    ) -> Option<()> {
        /// Records, and groups, looked at for the next common one.
        const SCAN: usize = 256;
        index(p, &mut anchors.prev);
        index(c, &mut anchors.curr);
        let prev_groups = groups.map_or(&[][..], |g| g.prev);
        let base = groups.map_or(0, |g| g.base);
        let mut next_group = prev_groups.partition_point(|g| g.start < base);
        let (mut pi, mut ci) = (0usize, 0usize);
        while pi < p.len() || ci < c.len() {
            while prev_groups
                .get(next_group)
                .is_some_and(|g| g.start < base + pi)
            {
                next_group += 1;
            }
            let aligned = same(self.prev, self.curr);
            // A parent and its first children start at the same record: the widest unchanged one is passed whole.
            if aligned
                && self.curr.blend == BlendMode::SrcOver
                && let Some(gs) = groups
                && let Some(len) = prev_groups[next_group..]
                    .iter()
                    .take_while(|pg| pg.start == base + pi)
                    .filter(|pg| pg.balanced && pg.hash != 0 && pi + pg.len <= p.len())
                    .find(|pg| {
                        gs.find(pg)
                            .is_some_and(|cg| cg.start == base + ci && ci + cg.len <= c.len())
                    })
                    .map(|pg| pg.len)
            {
                pi += len;
                ci += len;
                continue;
            }
            let same_head = pi < p.len() && ci < c.len() && p[pi].hash == c[ci].hash;
            if same_head && aligned {
                self.step(&p[pi], &c[ci]);
                pi += 1;
                ci += 1;
                continue;
            }
            // The nearest record, or group, that both lists still have.
            let mut best = None;
            let mut best_cost = usize::MAX;
            // From both lists, so a long run that only one of them has is crossed from the other.
            for k in 0..SCAN {
                if k >= best_cost {
                    break;
                }
                let (i, j) = (pi + k, ci + k);
                let ahead = p.get(i).and_then(|r| anchors.curr.get(&r.hash));
                let behind = c.get(j).and_then(|r| anchors.prev.get(&r.hash));
                let found = [
                    ahead.map(|&at| (i, at as usize, at)),
                    behind.map(|&at| (at as usize, j, at)),
                ];
                for (i, j, at) in found.into_iter().flatten() {
                    if at == u32::MAX || i < pi || j < ci || (i, j) == (pi, ci) {
                        continue;
                    }
                    let cost = (i - pi) + (j - ci);
                    if cost < best_cost {
                        (best_cost, best) = (cost, Some((i, j)));
                    }
                }
            }
            if let Some(gs) = groups {
                let end = prev_groups.len().min(next_group.saturating_add(SCAN));
                for pg in &prev_groups[next_group..end] {
                    if !pg.balanced || pg.hash == 0 || pg.start + pg.len > base + p.len() {
                        continue;
                    }
                    let i = pg.start - base;
                    if i - pi >= best_cost {
                        break;
                    }
                    if let Some(cg) = gs.find(pg)
                        && cg.start >= base + ci
                        && (i > pi || cg.start > base + ci)
                    {
                        let at = cg.start - base;
                        let cost = (i - pi) + (at - ci);
                        if cost < best_cost {
                            (best_cost, best) = (cost, Some((i, at)));
                        }
                    }
                }
            }
            let (pa, ca) = best.unwrap_or(if same_head {
                (pi + 1, ci + 1)
            } else {
                (p.len(), c.len())
            });
            while pi < pa || ci < ca {
                if pi < pa && ci < ca {
                    let (a, b) = (&p[pi], &c[ci]);
                    let equal = a.hash == b.hash;
                    let passed = if equal {
                        self.pass(a, b)?;
                        true
                    } else {
                        self.pair(a, b)
                    };
                    if passed {
                        (pi, ci) = (pi + 1, ci + 1);
                        continue;
                    }
                }
                if pi < pa {
                    self.lone(&p[pi], true)?;
                    pi += 1;
                } else {
                    self.lone(&c[ci], false)?;
                    ci += 1;
                }
            }
        }
        Some(())
    }
}
