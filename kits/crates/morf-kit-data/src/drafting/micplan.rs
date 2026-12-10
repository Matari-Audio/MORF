//! The mic window: the room to scale from above, each mic as its pickup lobe pointing where it
//! listens, and a height rail beside it where each mic stands at its height with its tilt.
//!
//! Plan coordinates are the audio engine's: metres from the bell, `x` across (right positive), `y`
//! out front, `z` height above the floor. The plan puts the front at the bottom of the screen; the
//! rail is a vertical height scale with one lane per mic. Drawing and picking share one mapping,
//! so a part is grabbed exactly where it is drawn.

use std::f64::consts::{PI, TAU};

use morf::Rect;
use morf::geometry::Point;
use morf::geometry::vector::{Draw, Path};

use super::theme::{DraftPalette, dashed, paint, segment, srgb64_paint, stroke, weight};

/// First-order pickup weight per `PolarPatternParam`: gain `|(1 - a) + a cos(theta)|`.
pub const POLAR_ALPHA: [f64; 6] = [0.0, 0.3, 0.5, 0.63, 0.75, 1.0];

/// One placeable mic.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanMic {
    pub on: bool,
    pub x_m: f64,
    pub y_m: f64,
    pub z_m: f64,
    /// Turn away from the bell, degrees; 0 points at it.
    pub aim_deg: f64,
    /// `PolarPatternParam` index.
    pub pattern: usize,
    /// Tilt up from level, degrees (the vertical angle).
    pub tilt_deg: f64,
}

impl PlanMic {
    /// Where the mic points, as the engine reads it: yaw 0 looks along `-y`.
    #[must_use]
    pub fn yaw(&self) -> f64 {
        facing(self.x_m, self.y_m) + self.aim_deg.to_radians()
    }
}

/// The yaw that looks from `(x, y)` at the bell.
#[must_use]
pub fn facing(x: f64, y: f64) -> f64 {
    (-x).atan2(y)
}

/// Everything the mic window shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    /// Room width (`x`), depth (`y`) and height, metres; the bell hangs at its centre.
    pub room_m: [f64; 3],
    /// Height of the bell's centre above the floor.
    pub bell_z_m: f64,
    pub lip_m: f64,
    pub waist_m: f64,
    pub crown_m: f64,
    pub height_m: f64,
    pub bell_rgb: [f64; 3],
    pub strike_az_deg: f64,
    pub mics: [PlanMic; 5],
    /// Whether the five mics are in use (the 5-mic rig); otherwise only the listener shows.
    pub array: bool,
    /// The listener: the binaural head, or the rig's own mic outside the 5-mic rig. `x, y, z`.
    pub listener_m: [f64; 3],
    pub listener_on: bool,
    /// The floor area framed, `[x0, y0, x1, y1]` metres, and the top height framed. Held still
    /// by the editor while a drag is held so the view does not rescale under the hand.
    pub frame_m: [f64; 4],
    pub top_z_m: f64,
    /// The mic the mixer's inspector edits, drawn ringed.
    pub selected: Option<PlanItem>,
    /// Whether each of [`LINKS`] moves as one.
    pub links: [bool; 2],
    /// The head's turn away from facing the bell, degrees (5-mic rig only).
    pub listener_turn_deg: f64,
}

/// Mic pairs that can be linked: main L/R and room L/R.
pub const LINKS: [(usize, usize); 2] = [(1, 2), (3, 4)];

/// A thing in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanItem {
    Mic(usize),
    Listener,
}

/// The part of it a press grabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanPart {
    /// The capsule in the top view: moves it across the floor.
    Body,
    /// The aim handle in the top view: turns it.
    Aim,
    /// The marker on the height rail: raises or lowers it.
    Height,
    /// The tilt handle on the height rail: its vertical angle.
    Tilt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanHit {
    pub item: PlanItem,
    pub part: PlanPart,
}

/// What a placement changes, in plain units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlanEdit {
    Move { item: PlanItem, x_m: f64, y_m: f64 },
    Aim { item: PlanItem, aim_deg: f64 },
    Height { item: PlanItem, z_m: f64 },
    Tilt { item: PlanItem, tilt_deg: f64 },
}

/// Height rail width and the gap to the plan; inner margin of both, px.
const RAIL_W: f32 = 120.0;
const GAP: f32 = 8.0;
const MARGIN: f32 = 14.0;
/// Rail side padding, and the strip under the floor line that holds the lane numbers, px.
const RAIL_PAD: f32 = 6.0;
const RAIL_FOOT: f32 = 26.0;
/// Capsule and aim-handle sizes, the aim arm, the tilt arm and the lobe size, px.
const CAPSULE_R: f32 = 6.0;
const AIM_ARM: f32 = 34.0;
const TILT_ARM: f32 = 12.0;
const LOBE_PX: f64 = 40.0;
const GRAB_R: f32 = 12.0;
/// Clearance kept from walls, floor and ceiling (the engine's own clamp).
const WALL_CLEAR: f64 = 0.3;

/// A metres-to-pixels map for one view: `px = o + (m - m0) * s`, with the vertical axis flipped
/// when `flip` (height grows upwards).
#[derive(Debug, Clone, Copy)]
struct Map {
    o: Point,
    m0: [f64; 2],
    s: f64,
    flip: bool,
}

impl Map {
    fn fit(r: Rect, lo: [f64; 2], hi: [f64; 2], flip: bool) -> Self {
        let (w, h) = ((hi[0] - lo[0]).max(1e-3), (hi[1] - lo[1]).max(1e-3));
        let s = (f64::from(r.w) / w).min(f64::from(r.h) / h);
        let (pw, ph) = ((w * s) as f32, (h * s) as f32);
        let o = Point::new(
            r.x + 0.5 * (r.w - pw),
            if flip {
                r.y + 0.5 * (r.h + ph)
            } else {
                r.y + 0.5 * (r.h - ph)
            },
        );
        Self { o, m0: lo, s, flip }
    }

    fn px(&self, a: f64, b: f64) -> Point {
        let v = (b - self.m0[1]) * self.s;
        Point::new(
            self.o.x + ((a - self.m0[0]) * self.s) as f32,
            if self.flip {
                self.o.y - v as f32
            } else {
                self.o.y + v as f32
            },
        )
    }

    fn metres(&self, p: Point) -> (f64, f64) {
        let v = if self.flip {
            f64::from(self.o.y - p.y)
        } else {
            f64::from(p.y - self.o.y)
        };
        (
            self.m0[0] + f64::from(p.x - self.o.x) / self.s,
            self.m0[1] + v / self.s,
        )
    }
}

impl Plan {
    /// The floor area and height that frame the bell and every shown mic with a metre to spare,
    /// at least 4 m across, never past the walls.
    #[must_use]
    pub fn natural_frame(&self) -> ([f64; 4], f64) {
        let [lx, ly, lz] = self.room_m;
        let mut f = [-self.lip_m, -self.lip_m, self.lip_m, self.lip_m];
        let mut top = self.bell_z_m + 0.5 * self.height_m;
        for p in self.shown().map(|(_, p, _)| p) {
            f = [
                f[0].min(p[0]),
                f[1].min(p[1]),
                f[2].max(p[0]),
                f[3].max(p[1]),
            ];
            top = top.max(p[2]);
        }
        let grow = |lo: f64, hi: f64, half_room: f64| {
            let (mut lo, mut hi) = (lo - 1.0, hi + 1.0);
            let short = 4.0 - (hi - lo);
            if short > 0.0 {
                lo -= 0.5 * short;
                hi += 0.5 * short;
            }
            (lo.max(-half_room - 0.2), hi.min(half_room + 0.2))
        };
        let (x0, x1) = grow(f[0], f[2], 0.5 * lx);
        let (y0, y1) = grow(f[1], f[3], 0.5 * ly);
        ([x0, y0, x1, y1], (top + 0.8).max(3.5).min(lz + 0.2))
    }

    /// Every shown item with its position and whether it is switched on.
    fn shown(&self) -> impl Iterator<Item = (PlanItem, [f64; 3], bool)> + '_ {
        let mics = self
            .mics
            .iter()
            .enumerate()
            .filter(move |_| self.array)
            .map(|(i, m)| (PlanItem::Mic(i), [m.x_m, m.y_m, m.z_m], m.on));
        std::iter::once((PlanItem::Listener, self.listener_m, self.listener_on)).chain(mics)
    }

    /// The plan's and the height rail's rects inside `r`.
    #[must_use]
    pub fn views(r: Rect) -> (Rect, Rect) {
        let rail = Rect {
            x: r.x + r.w - RAIL_W,
            w: RAIL_W,
            ..r
        };
        let top = Rect {
            w: (r.w - RAIL_W - GAP).max(40.0),
            ..r
        };
        (top, rail)
    }

    fn maps(&self, r: Rect) -> (Map, Map) {
        let (top, rail) = Self::views(r);
        let inset = |v: Rect| Rect {
            x: v.x + MARGIN,
            y: v.y + MARGIN,
            w: (v.w - 2.0 * MARGIN).max(10.0),
            h: (v.h - 2.0 * MARGIN).max(10.0),
        };
        let [x0, y0, x1, y1] = self.frame_m;
        let ti = inset(top);
        let ri = Rect {
            x: rail.x + RAIL_PAD,
            y: rail.y + MARGIN,
            w: (rail.w - 2.0 * RAIL_PAD).max(10.0),
            h: (rail.h - MARGIN - RAIL_FOOT).max(10.0),
        };
        let s = f64::from(ri.h) / self.top_z_m.max(0.5);
        (
            Map::fit(ti, [x0, y0], [x1, y1], false),
            Map {
                o: Point::new(ri.x, ri.y + ri.h),
                m0: [0.0, 0.0],
                s,
                flip: true,
            },
        )
    }

    /// A mic's spot on the height rail: its own lane, at its height.
    fn rail_px(rail: &Map, lanes_w: f32, item: PlanItem, z: f64) -> Point {
        let lane = match item {
            PlanItem::Mic(i) => i as f32,
            PlanItem::Listener => 2.0,
        };
        let y = rail.px(0.0, z).y;
        Point::new(rail.o.x + lanes_w * (lane + 0.3) / 5.0, y)
    }

    fn rail_lanes(r: Rect) -> f32 {
        (Self::views(r).1.w - 2.0 * RAIL_PAD).max(10.0)
    }

    fn mic(&self, item: PlanItem) -> PlanMic {
        match item {
            PlanItem::Mic(i) => self.mics[i.min(4)],
            PlanItem::Listener => {
                let [x, y, z] = self.listener_m;
                PlanMic {
                    on: self.listener_on,
                    x_m: x,
                    y_m: y,
                    z_m: z,
                    aim_deg: self.listener_turn_deg,
                    pattern: 2,
                    tilt_deg: 0.0,
                }
            }
        }
    }

    /// Unit aim on screen in the top view (y grows downwards, like plan `y`).
    fn aim_dir(m: &PlanMic) -> (f32, f32) {
        let yaw = m.yaw();
        (yaw.sin() as f32, (-yaw.cos()) as f32)
    }

    /// Unit tilt on the height rail: level points right, up tilts the arm up.
    fn tilt_dir(m: &PlanMic) -> (f32, f32) {
        let t = m.tilt_deg.to_radians();
        (t.cos() as f32, (-t.sin()) as f32)
    }

    /// Whether the head can be turned here (the 5-mic rig's head).
    fn head_turns(&self) -> bool {
        self.array && self.listener_on
    }

    /// Every grabbable part's place on screen inside `r`.
    #[must_use]
    pub fn handles(&self, r: Rect) -> Vec<(PlanHit, Point)> {
        let (top, rail) = self.maps(r);
        let lanes = Self::rail_lanes(r);
        let mut out = Vec::new();
        for (item, p, on) in self.shown() {
            let at = top.px(p[0], p[1]);
            out.push((
                PlanHit {
                    item,
                    part: PlanPart::Body,
                },
                at,
            ));
            let m = self.mic(item);
            if item == PlanItem::Listener && self.head_turns() {
                let (dx, dy) = Self::aim_dir(&m);
                out.push((
                    PlanHit {
                        item,
                        part: PlanPart::Aim,
                    },
                    Point::new(at.x + dx * AIM_ARM, at.y + dy * AIM_ARM),
                ));
            }
            if on && let PlanItem::Mic(_) = item {
                let (dx, dy) = Self::aim_dir(&m);
                out.push((
                    PlanHit {
                        item,
                        part: PlanPart::Aim,
                    },
                    Point::new(at.x + dx * AIM_ARM, at.y + dy * AIM_ARM),
                ));
                let sp = Self::rail_px(&rail, lanes, item, p[2]);
                out.push((
                    PlanHit {
                        item,
                        part: PlanPart::Height,
                    },
                    sp,
                ));
                let (tx, ty) = Self::tilt_dir(&m);
                out.push((
                    PlanHit {
                        item,
                        part: PlanPart::Tilt,
                    },
                    Point::new(sp.x + tx * TILT_ARM, sp.y + ty * TILT_ARM),
                ));
            }
        }
        out
    }

    /// The part a press at `at` grabs: the nearest within reach; aim handles win ties with
    /// capsules so a turn is always reachable.
    #[must_use]
    pub fn pick(&self, r: Rect, at: Point) -> Option<PlanHit> {
        self.handles(r)
            .into_iter()
            .map(|(h, p)| {
                let bias = if matches!(h.part, PlanPart::Aim | PlanPart::Tilt) {
                    2.0
                } else {
                    0.0
                };
                (h, (p.x - at.x).hypot(p.y - at.y) - bias)
            })
            .filter(|&(_, d)| d <= GRAB_R)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(h, _)| h)
    }

    /// What placing `hit` at the pointer `at` changes; positions stay inside the room.
    #[must_use]
    pub fn place(&self, r: Rect, hit: PlanHit, at: Point) -> PlanEdit {
        let (top, rail) = self.maps(r);
        let [lx, ly, lz] = self.room_m;
        let m = self.mic(hit.item);
        match hit.part {
            PlanPart::Body => {
                let (x, y) = top.metres(at);
                let hx = 0.5 * lx - WALL_CLEAR;
                let hy = 0.5 * ly - WALL_CLEAR;
                PlanEdit::Move {
                    item: hit.item,
                    x_m: x.clamp(-hx, hx),
                    y_m: y.clamp(-hy, hy),
                }
            }
            PlanPart::Aim => {
                let c = top.px(m.x_m, m.y_m);
                let (dx, dy) = (f64::from(at.x - c.x), f64::from(at.y - c.y));
                let yaw = dx.atan2(-dy);
                let rel = (yaw - facing(m.x_m, m.y_m) + PI).rem_euclid(TAU) - PI;
                PlanEdit::Aim {
                    item: hit.item,
                    aim_deg: rel.to_degrees(),
                }
            }
            PlanPart::Height => {
                let (_, z) = rail.metres(at);
                PlanEdit::Height {
                    item: hit.item,
                    z_m: z.clamp(WALL_CLEAR, lz - WALL_CLEAR),
                }
            }
            PlanPart::Tilt => {
                let c = Self::rail_px(&rail, Self::rail_lanes(r), hit.item, m.z_m);
                let (dx, up) = (f64::from(at.x - c.x).max(1.0), f64::from(c.y - at.y));
                PlanEdit::Tilt {
                    item: hit.item,
                    tilt_deg: up.atan2(dx).to_degrees().clamp(-90.0, 90.0),
                }
            }
        }
    }

    /// Each shown mic's number, placed beside its capsule in the plan and under its lane on the
    /// height rail.
    #[must_use]
    pub fn labels(&self, r: Rect, names: &[&str]) -> Vec<(String, Point)> {
        let (top, rail) = self.maps(r);
        let lanes = Self::rail_lanes(r);
        let foot = rail.px(0.0, 0.0).y + 6.0;
        let under: Vec<_> = self
            .shown()
            .filter(|&(item, _, on)| on && item != PlanItem::Listener)
            .map(|(item, _, _)| {
                let PlanItem::Mic(i) = item else {
                    unreachable!()
                };
                let x = Self::rail_px(&rail, lanes, item, 0.0).x;
                (
                    names.get(i).copied().unwrap_or("").to_owned(),
                    Point::new(x - 3.0, foot),
                )
            })
            .collect();
        self.shown()
            .filter(|&(item, _, on)| on || item == PlanItem::Listener)
            .map(|(item, p, _)| {
                let name = match item {
                    PlanItem::Mic(i) => names.get(i).copied().unwrap_or("Mic"),
                    PlanItem::Listener => names.get(5).copied().unwrap_or(""),
                };
                let at = top.px(p[0], p[1]);
                (name.to_owned(), Point::new(at.x + 9.0, at.y + 5.0))
            })
            .chain(under)
            .collect()
    }

    /// The room plan & side elevation drawn inside `r` in the unified light foundry palette;
    /// `held` is the currently grabbed part.
    #[must_use]
    pub fn draws(&self, r: Rect, held: Option<PlanHit>) -> Vec<Draw> {
        self.draws_with_palette(r, held, &DraftPalette::default())
    }

    /// Draw the plan and the height rail with an explicit [`DraftPalette`].
    #[must_use]
    pub fn draws_with_palette(
        &self,
        r: Rect,
        held: Option<PlanHit>,
        pal: &DraftPalette,
    ) -> Vec<Draw> {
        let (topr, railr) = Self::views(r);
        let (top, rail) = self.maps(r);
        let lanes = Self::rail_lanes(r);
        let mut top_ops = Vec::new();
        self.floor_top(&mut top_ops, &top, pal);
        self.bell_top(&mut top_ops, &top, pal);
        let mut rail_ops = Vec::new();
        self.rail_scale(&mut rail_ops, &rail, railr, pal);

        if self.array {
            for (k, &(a, b)) in LINKS.iter().enumerate() {
                let (ma, mb) = (self.mics[a], self.mics[b]);
                if self.links[k] && ma.on && mb.on {
                    link(
                        &mut top_ops,
                        top.px(ma.x_m, ma.y_m),
                        top.px(mb.x_m, mb.y_m),
                        pal,
                    );
                }
            }
        }

        // Unselected first so the chosen mic draws on top.
        let mut items: Vec<_> = self.shown().collect();
        items.sort_by_key(|&(item, _, _)| self.selected == Some(item));
        for (item, p, on) in items {
            let m = self.mic(item);
            let lit = held.is_some_and(|h| h.item == item) || self.selected == Some(item);
            let at = top.px(p[0], p[1]);
            let rp = Self::rail_px(&rail, lanes, item, p[2]);
            if item == PlanItem::Listener {
                head(
                    &mut top_ops,
                    at,
                    Self::aim_dir(&m),
                    on,
                    lit,
                    self.head_turns(),
                    pal,
                );
                continue;
            }
            capsule(&mut top_ops, at, Self::aim_dir(&m), m.pattern, on, lit, pal);
            if on {
                rail_dot(&mut rail_ops, rp, Self::tilt_dir(&m), lit, pal);
            }
        }

        let clip = |rect: Rect, ops: Vec<Draw>| Draw::Clip {
            rect: morf::geometry::Rect::new(rect.x, rect.y, rect.w, rect.h),
            ops,
        };
        let mut out = Vec::with_capacity(4);
        panel(&mut out, topr, pal);
        panel(&mut out, railr, pal);
        out.push(clip(topr, top_ops));
        out.push(clip(railr, rail_ops));
        out
    }

    /// The height scale: floor and ceiling lines, a tick per metre, the bell at its height.
    fn rail_scale(&self, ops: &mut Vec<Draw>, map: &Map, r: Rect, pal: &DraftPalette) {
        let (x0, x1) = (r.x + 6.0, r.x + r.w - 6.0);
        let lz = self.room_m[2];
        let mut z = 1.0;
        while z < self.top_z_m.min(lz) {
            let y = map.px(0.0, z).y;
            ops.push(Draw::stroke(
                segment(Point::new(x0, y), Point::new(x1, y)),
                paint(pal.grid()),
                stroke(weight::HAIR),
            ));
            z += 1.0;
        }
        let floor = map.px(0.0, 0.0).y;
        ops.push(Draw::stroke(
            segment(Point::new(x0, floor), Point::new(x1, floor)),
            paint(pal.ink_dim()),
            stroke(weight::HAIR),
        ));
        if lz <= self.top_z_m {
            let y = map.px(0.0, lz).y;
            ops.push(Draw::stroke(
                segment(Point::new(x0, y), Point::new(x1, y)),
                paint(pal.ink_dim()),
                dashed(weight::HAIR, &[3.0, 3.0]),
            ));
        }
        // The bell's span as a soft band across every lane: mics read against it at a glance.
        let (zl, zt) = (
            self.bell_z_m - 0.5 * self.height_m,
            self.bell_z_m + 0.5 * self.height_m,
        );
        let (yt, yl) = (map.px(0.0, zt).y, map.px(0.0, zl).y);
        let mut band = Path::new();
        band.rounded_rect(
            morf::geometry::Rect::new(x0, yt, x1 - x0, (yl - yt).max(2.0)),
            3.0,
        );
        ops.push(Draw::fill(band, srgb64_paint(self.bell_rgb, 0.28)));
    }

    fn floor_top(&self, ops: &mut Vec<Draw>, map: &Map, pal: &DraftPalette) {
        let [lx, ly, _] = self.room_m;
        grid(ops, map, self.frame_m, pal);
        let mut walls = Path::new();
        rect_path(
            &mut walls,
            map.px(-0.5 * lx, -0.5 * ly),
            map.px(0.5 * lx, 0.5 * ly),
        );
        ops.push(Draw::stroke(
            walls,
            paint(pal.ink_dim()),
            stroke(weight::LINE),
        ));
    }

    fn bell_top(&self, ops: &mut Vec<Draw>, map: &Map, pal: &DraftPalette) {
        let c = map.px(0.0, 0.0);
        let s = map.s as f32;
        let rr = (self.lip_m as f32 * s).max(4.0);
        let mut lip = Path::new();
        lip.circle(c, rr);
        ops.push(Draw::fill(lip.clone(), srgb64_paint(self.bell_rgb, 0.85)));
        ops.push(Draw::stroke(lip, paint(pal.ink()), stroke(weight::LINE)));
        let mut crown = Path::new();
        crown.circle(c, (self.crown_m as f32 * s).max(2.0));
        ops.push(Draw::stroke(
            crown,
            paint(pal.ink_alpha(0.45)),
            stroke(weight::HAIR),
        ));

        // Where the hammer strikes, on the lip.
        let az = self.strike_az_deg.to_radians();
        let (dx, dy) = ((-az.cos()) as f32, az.sin() as f32);
        let tip = Point::new(c.x + dx * rr, c.y + dy * rr);
        let out = Point::new(c.x + dx * (rr + 10.0), c.y + dy * (rr + 10.0));
        ops.push(Draw::stroke(
            segment(tip, out),
            paint(pal.brass()),
            stroke(weight::BOLD),
        ));
    }
}

fn panel(ops: &mut Vec<Draw>, r: Rect, pal: &DraftPalette) {
    let mut p = Path::new();
    p.rounded_rect(
        morf::geometry::Rect::new(r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0),
        8.0,
    );
    ops.push(Draw::fill(p.clone(), paint(pal.card())));
    ops.push(Draw::stroke(p, paint(pal.rule()), stroke(weight::HAIR)));
}

fn rect_path(p: &mut Path, a: Point, b: Point) {
    p.move_to(Point::new(a.x, a.y))
        .line_to(Point::new(b.x, a.y))
        .line_to(Point::new(b.x, b.y))
        .line_to(Point::new(a.x, b.y))
        .close();
}

/// Metre lines over the framed area in blueprint drafting ink.
fn grid(ops: &mut Vec<Draw>, map: &Map, f: [f64; 4], pal: &DraftPalette) {
    let (lo, hi) = ([f[0].floor(), f[1].floor()], [f[2].ceil(), f[3].ceil()]);
    let mut v = lo[0];
    while v <= hi[0] {
        let color = if v == 0.0 {
            pal.ink_alpha(0.14)
        } else {
            pal.grid()
        };
        ops.push(Draw::stroke(
            segment(map.px(v, lo[1]), map.px(v, hi[1])),
            paint(color),
            stroke(weight::HAIR),
        ));
        v += 1.0;
    }
    let mut v = lo[1];
    while v <= hi[1] {
        let color = if v == 0.0 {
            pal.ink_alpha(0.14)
        } else {
            pal.grid()
        };
        ops.push(Draw::stroke(
            segment(map.px(lo[0], v), map.px(hi[0], v)),
            paint(color),
            stroke(weight::HAIR),
        ));
        v += 1.0;
    }
}

/// The pickup lobe `|(1 - a) + a cos θ|` around `c`, facing `dir`, as a closed path.
fn lobe(c: Point, dir: (f32, f32), pattern: usize) -> Path {
    let a = POLAR_ALPHA[pattern.min(POLAR_ALPHA.len() - 1)];
    let (fx, fy) = (f64::from(dir.0), f64::from(dir.1));
    let mut p = Path::new();
    for k in 0..=72 {
        let th = f64::from(k) / 72.0 * TAU;
        let g = ((1.0 - a) + a * th.cos()).abs() * LOBE_PX;
        let (ct, st) = (th.cos(), th.sin());
        let (x, y) = (fx * ct - fy * st, fy * ct + fx * st);
        let q = Point::new(c.x + (x * g) as f32, c.y + (y * g) as f32);
        if k == 0 {
            p.move_to(q)
        } else {
            p.line_to(q)
        };
    }
    p.close();
    p
}

/// A mic from above: its pickup lobe facing where it listens, a short aim arm with a grab
/// handle, and the capsule dot. Flat: one accent, three stroke weights, no gloss.
fn capsule(
    ops: &mut Vec<Draw>,
    c: Point,
    dir: (f32, f32),
    pattern: usize,
    on: bool,
    lit: bool,
    pal: &DraftPalette,
) {
    let accent = pal.blueprint();
    let mut cap = Path::new();
    cap.circle(c, CAPSULE_R);
    if !on {
        ops.push(Draw::stroke(
            cap,
            paint(pal.ink_dim()),
            dashed(weight::HAIR, &[2.5, 2.5]),
        ));
        return;
    }
    let l = lobe(c, dir, pattern);
    ops.push(Draw::fill(
        l.clone(),
        paint(pal.blueprint_alpha(if lit { 0.22 } else { 0.10 })),
    ));
    ops.push(Draw::stroke(
        l,
        paint(pal.blueprint_alpha(if lit { 1.0 } else { 0.55 })),
        stroke(if lit { weight::LINE } else { weight::HAIR }),
    ));
    let tip = Point::new(c.x + dir.0 * AIM_ARM, c.y + dir.1 * AIM_ARM);
    ops.push(Draw::stroke(
        segment(c, tip),
        paint(if lit { pal.ink() } else { pal.ink_alpha(0.55) }),
        stroke(weight::LINE),
    ));
    let mut h = Path::new();
    h.circle(tip, 3.5);
    ops.push(Draw::fill(h.clone(), paint(pal.card())));
    ops.push(Draw::stroke(
        h,
        paint(if lit { pal.ink() } else { pal.ink_alpha(0.55) }),
        stroke(weight::LINE),
    ));
    ops.push(Draw::fill(cap.clone(), paint(accent)));
    if lit {
        let mut ring = Path::new();
        ring.circle(c, CAPSULE_R + 3.5);
        ops.push(Draw::stroke(ring, paint(pal.ink()), stroke(weight::BOLD)));
    }
}

/// Two mics that move as one: a straight line between them.
fn link(ops: &mut Vec<Draw>, a: Point, b: Point, pal: &DraftPalette) {
    ops.push(Draw::stroke(
        segment(a, b),
        paint(pal.blueprint_alpha(0.6)),
        dashed(weight::LINE, &[4.0, 3.0]),
    ));
}

/// The listening head from above: skull, ears across, nose where it faces; a turn handle when it
/// can be turned.
fn head(
    ops: &mut Vec<Draw>,
    c: Point,
    dir: (f32, f32),
    on: bool,
    lit: bool,
    turns: bool,
    pal: &DraftPalette,
) {
    let edge = if !on {
        pal.ink_dim()
    } else if lit {
        pal.ink()
    } else {
        pal.ink_alpha(0.75)
    };
    let w = if lit { weight::BOLD } else { weight::LINE };
    if turns && on {
        let tip = Point::new(c.x + dir.0 * AIM_ARM, c.y + dir.1 * AIM_ARM);
        ops.push(Draw::stroke(
            segment(c, tip),
            paint(edge),
            stroke(weight::LINE),
        ));
        let mut h = Path::new();
        h.circle(tip, 3.5);
        ops.push(Draw::fill(h.clone(), paint(pal.card())));
        ops.push(Draw::stroke(h, paint(edge), stroke(weight::LINE)));
    }
    let (px, py) = (-dir.1, dir.0);
    for side in [-1.0, 1.0] {
        let mut ear = Path::new();
        ear.circle(
            Point::new(c.x + px * 9.0 * side, c.y + py * 9.0 * side),
            2.6,
        );
        ops.push(Draw::fill(ear, paint(edge)));
    }
    let mut skull = Path::new();
    skull.circle(c, 8.0);
    ops.push(Draw::fill(skull.clone(), paint(pal.card())));
    ops.push(Draw::stroke(skull, paint(edge), stroke(w)));
    let mut nose = Path::new();
    nose.move_to(Point::new(c.x + dir.0 * 12.5, c.y + dir.1 * 12.5))
        .line_to(Point::new(
            c.x + dir.0 * 7.0 + px * 3.5,
            c.y + dir.1 * 7.0 + py * 3.5,
        ))
        .line_to(Point::new(
            c.x + dir.0 * 7.0 - px * 3.5,
            c.y + dir.1 * 7.0 - py * 3.5,
        ))
        .close();
    ops.push(Draw::fill(nose, paint(edge)));
}

/// A mic on the height rail: a dot at its height with its tilt arm.
fn rail_dot(ops: &mut Vec<Draw>, at: Point, (tx, ty): (f32, f32), lit: bool, pal: &DraftPalette) {
    let tip = Point::new(at.x + tx * TILT_ARM, at.y + ty * TILT_ARM);
    let ink = if lit { pal.ink() } else { pal.ink_alpha(0.55) };
    ops.push(Draw::stroke(
        segment(at, tip),
        paint(ink),
        stroke(weight::LINE),
    ));
    let mut h = Path::new();
    h.circle(tip, 3.0);
    ops.push(Draw::fill(h.clone(), paint(pal.card())));
    ops.push(Draw::stroke(h, paint(ink), stroke(weight::LINE)));
    let mut m = Path::new();
    m.circle(at, if lit { 5.0 } else { 4.0 });
    ops.push(Draw::fill(m.clone(), paint(pal.blueprint())));
    if lit {
        ops.push(Draw::stroke(m, paint(pal.ink()), stroke(weight::BOLD)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        let mics = [
            PlanMic {
                on: true,
                x_m: 0.0,
                y_m: 0.85,
                z_m: 1.6,
                aim_deg: 0.0,
                pattern: 2,
                tilt_deg: 0.0,
            },
            PlanMic {
                on: true,
                x_m: -0.65,
                y_m: 1.85,
                z_m: 2.0,
                aim_deg: 0.0,
                pattern: 2,
                tilt_deg: 0.0,
            },
            PlanMic {
                on: true,
                x_m: 0.65,
                y_m: 1.85,
                z_m: 2.0,
                aim_deg: 20.0,
                pattern: 3,
                tilt_deg: 10.0,
            },
            PlanMic {
                on: true,
                x_m: -2.4,
                y_m: 4.2,
                z_m: 2.6,
                aim_deg: -30.0,
                pattern: 0,
                tilt_deg: -20.0,
            },
            PlanMic {
                on: false,
                x_m: 2.4,
                y_m: -1.5,
                z_m: 2.6,
                aim_deg: 0.0,
                pattern: 5,
                tilt_deg: 0.0,
            },
        ];
        let mut p = Plan {
            room_m: [14.0, 10.5, 6.8],
            bell_z_m: 1.75,
            lip_m: 0.34,
            waist_m: 0.19,
            crown_m: 0.15,
            height_m: 0.54,
            bell_rgb: [0.8, 0.5, 0.3],
            strike_az_deg: 20.0,
            mics,
            array: true,
            listener_m: [0.0, 1.8, 1.65],
            listener_on: true,
            frame_m: [0.0; 4],
            top_z_m: 0.0,
            selected: Some(PlanItem::Mic(1)),
            links: [true, false],
            listener_turn_deg: 15.0,
        };
        (p.frame_m, p.top_z_m) = p.natural_frame();
        p
    }

    const RECTS: [Rect; 2] = [
        Rect {
            x: 0.0,
            y: 0.0,
            w: 720.0,
            h: 640.0,
        },
        Rect {
            x: 380.0,
            y: 30.0,
            w: 500.0,
            h: 420.0,
        },
    ];

    /// Every drawn part is grabbed where it is drawn.
    #[test]
    fn each_part_is_picked_where_it_is_drawn() {
        let p = plan();
        for r in RECTS {
            let hs = p.handles(r);
            for &(h, at) in &hs {
                let got = p.pick(r, at).expect("grabs something");
                let drawn = hs
                    .iter()
                    .find(|(k, _)| *k == got)
                    .expect("picked part is drawn")
                    .1;
                assert!(
                    (drawn.x - at.x).hypot(drawn.y - at.y) < 0.5,
                    "{h:?} at {at:?} in {r:?} grabbed {got:?} at {drawn:?}"
                );
            }
            assert_eq!(
                p.pick(r, Point::new(r.x + 2.0, r.y + 2.0)),
                None,
                "empty space grabs nothing"
            );
        }
    }

    /// Placing a part under the pointer and redrawing puts it back under the pointer, in both
    /// views, for moves, turns and heights.
    #[test]
    fn placing_a_part_draws_it_under_the_pointer() {
        for r in RECTS {
            let mut p = plan();
            let (topr, railr) = Plan::views(r);
            let targets = [
                (
                    PlanPart::Body,
                    Point::new(topr.x + topr.w * 0.3, topr.y + topr.h * 0.7),
                ),
                (
                    PlanPart::Aim,
                    Point::new(topr.x + topr.w * 0.8, topr.y + topr.h * 0.2),
                ),
                (PlanPart::Height, Point::new(0.0, railr.y + railr.h * 0.35)),
                (PlanPart::Tilt, Point::new(0.0, 0.0)),
            ];
            for (part, mut at) in targets {
                let hit = PlanHit {
                    item: PlanItem::Mic(1),
                    part,
                };
                if part == PlanPart::Height {
                    let now = p
                        .handles(r)
                        .into_iter()
                        .find(|(h, _)| *h == hit)
                        .expect("drawn")
                        .1;
                    at.x = now.x;
                }
                if part == PlanPart::Tilt {
                    let c = p
                        .handles(r)
                        .into_iter()
                        .find(|(h, _)| {
                            *h == PlanHit {
                                item: hit.item,
                                part: PlanPart::Height,
                            }
                        })
                        .expect("drawn")
                        .1;
                    let a = 35f32.to_radians();
                    at = Point::new(c.x + 30.0 * a.cos(), c.y - 30.0 * a.sin());
                }
                match p.place(r, hit, at) {
                    PlanEdit::Move { x_m, y_m, .. } => (p.mics[1].x_m, p.mics[1].y_m) = (x_m, y_m),
                    PlanEdit::Aim { aim_deg, .. } => p.mics[1].aim_deg = aim_deg,
                    PlanEdit::Height { z_m, .. } => p.mics[1].z_m = z_m,
                    PlanEdit::Tilt { tilt_deg, .. } => p.mics[1].tilt_deg = tilt_deg,
                }
                let back = p
                    .handles(r)
                    .into_iter()
                    .find(|(h, _)| *h == hit)
                    .expect("drawn")
                    .1;
                let tol = if matches!(part, PlanPart::Aim | PlanPart::Tilt) {
                    let base = if part == PlanPart::Aim {
                        PlanPart::Body
                    } else {
                        PlanPart::Height
                    };
                    let c = p
                        .handles(r)
                        .into_iter()
                        .find(|(h, _)| h.item == hit.item && h.part == base)
                        .expect("marker")
                        .1;
                    let (a, b) = (
                        (at.y - c.y).atan2(at.x - c.x),
                        (back.y - c.y).atan2(back.x - c.x),
                    );
                    assert!(
                        ((a - b + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                            - std::f32::consts::PI)
                            .abs()
                            < 0.02,
                        "{part:?}: {a} vs {b}"
                    );
                    continue;
                } else {
                    1.0
                };
                assert!(
                    (back.x - at.x).hypot(back.y - at.y) < tol,
                    "{part:?} in {r:?}: {at:?} -> {back:?}"
                );
            }
        }
    }

    /// A mic placed past a wall stays inside the room, clear of it, as the engine expects.
    #[test]
    fn placement_stays_inside_the_room() {
        let p = plan();
        let r = RECTS[0];
        let hit = PlanHit {
            item: PlanItem::Mic(0),
            part: PlanPart::Body,
        };
        let PlanEdit::Move { x_m, y_m, .. } = p.place(r, hit, Point::new(-5000.0, 5000.0)) else {
            panic!("a move")
        };
        assert!(
            x_m >= -0.5 * p.room_m[0] + WALL_CLEAR - 1e-9
                && y_m <= 0.5 * p.room_m[1] - WALL_CLEAR + 1e-9,
            "{x_m} {y_m}"
        );
        let hit = PlanHit {
            item: PlanItem::Mic(0),
            part: PlanPart::Height,
        };
        let PlanEdit::Height { z_m, .. } = p.place(r, hit, Point::new(0.0, -5000.0)) else {
            panic!("a height")
        };
        assert!(z_m <= p.room_m[2] - WALL_CLEAR + 1e-9, "{z_m}");
    }

    /// The aim handle points the way the engine aims the mic: at the bell when aim is 0.
    #[test]
    fn zero_aim_points_at_the_bell() {
        let mut p = plan();
        p.mics[3].aim_deg = 0.0;
        let r = RECTS[0];
        let hs = p.handles(r);
        let find = |part| {
            hs.iter()
                .find(|(h, _)| {
                    *h == PlanHit {
                        item: PlanItem::Mic(3),
                        part,
                    }
                })
                .expect("drawn")
                .1
        };
        let (c, tip) = (find(PlanPart::Body), find(PlanPart::Aim));
        let (top, _) = p.maps(r);
        let bell = top.px(0.0, 0.0);
        let (a, b) = (
            (tip.y - c.y).atan2(tip.x - c.x),
            (bell.y - c.y).atan2(bell.x - c.x),
        );
        assert!((a - b).abs() < 0.01, "aim {a} vs bell {b}");
    }

    /// Light-foundry draw emits non-empty operations for both array and stereo listener modes.
    #[test]
    fn draws_non_empty_in_foundry_palette() {
        let mut p = plan();
        let ops = p.draws(
            RECTS[0],
            Some(PlanHit {
                item: PlanItem::Mic(1),
                part: PlanPart::Aim,
            }),
        );
        assert!(ops.len() >= 4, "expected panels + clips, got {}", ops.len());
        p.array = false;
        let ops_stereo = p.draws(RECTS[1], None);
        assert!(ops_stereo.len() >= 4);
    }
}
