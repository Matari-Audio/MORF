#![forbid(unsafe_code)]

//! `morf-weld`: Multi-plate `WeldN` spatial clustering, isolation guards,
//! polynomial smooth-min SDF field + normal + material blending, and `weld_n.wgsl`.

use morf_geometry::{Point, Rect, RoundedRect, Vec2};

pub const MAX_WELD_PLATES: usize = 8;
pub const WELD_N_WGSL: &str = include_str!("../shaders/weld_n.wgsl");

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WeldPolicy {
    Off,
    All,
    Delta(f32),
}

/// Isolation guards preventing invalid welding on scrolled, shadowed, masked,
/// rotated, or CSG-carved children.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WeldIsolation {
    pub scroll: bool,
    pub shadow: bool,
    pub mask: bool,
    pub rotated: bool,
    pub carve: bool,
}

impl WeldIsolation {
    #[inline]
    pub const fn is_isolated(self) -> bool {
        self.scroll || self.shadow || self.mask || self.rotated || self.carve
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeldPlate {
    pub id: u32,
    pub shape: RoundedRect,
    pub color_linear: [f32; 4],
    pub policy: WeldPolicy,
    pub isolation: WeldIsolation,
}

impl WeldPlate {
    #[inline]
    pub fn can_weld(&self) -> bool {
        !matches!(self.policy, WeldPolicy::Off) && !self.isolation.is_isolated()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WeldGroup {
    pub plates: Vec<WeldPlate>,
    pub weld_k: f32,
    pub bounds: Rect,
}

/// Cluster adjacent or overlapping weldable sibling plates within `weld_radius`
/// into GPU-ready `WeldN` batches (max 8 plates per batch).
pub fn cluster_weld_groups(plates: &[WeldPlate], default_k: f32) -> Vec<WeldGroup> {
    let eligible: Vec<WeldPlate> = plates.iter().copied().filter(WeldPlate::can_weld).collect();
    let n = eligible.len();
    let mut visited = vec![false; n];
    let mut groups = Vec::new();

    for i in 0..n {
        if visited[i] {
            continue;
        }
        let mut stack = vec![i];
        visited[i] = true;
        let mut component = Vec::new();

        while let Some(cur) = stack.pop() {
            component.push(eligible[cur]);
            let k_cur = match eligible[cur].policy {
                WeldPolicy::Delta(d) => d.max(0.0),
                _ => default_k,
            };
            for j in 0..n {
                if visited[j] {
                    continue;
                }
                let k_j = match eligible[j].policy {
                    WeldPolicy::Delta(d) => d.max(0.0),
                    _ => default_k,
                };
                if eligible[cur]
                    .shape
                    .rect
                    .inflate(k_cur.max(k_j))
                    .intersects(eligible[j].shape.rect)
                {
                    visited[j] = true;
                    stack.push(j);
                }
            }
        }

        // Chunk into hardware `WeldN` batches (<= 8 plates each).
        for chunk in component.chunks(MAX_WELD_PLATES) {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            let mut k = default_k;
            for p in chunk {
                if let WeldPolicy::Delta(d) = p.policy {
                    k = k.max(d);
                }
                min_x = min_x.min(p.shape.rect.x);
                min_y = min_y.min(p.shape.rect.y);
                max_x = max_x.max(p.shape.rect.max_x());
                max_y = max_y.max(p.shape.rect.max_y());
            }
            groups.push(WeldGroup {
                plates: chunk.to_vec(),
                weld_k: k,
                bounds: Rect::from_min_max(min_x, min_y, max_x, max_y).inflate(k),
            });
        }
    }
    groups
}

/// Polynomial smooth-min matching `shaders/weld_n.wgsl` bit-for-bit within 1e-4.
#[inline]
pub fn smin_poly(a: f32, b: f32, k: f32) -> (f32, f32) {
    if k <= 1e-4 {
        return (a.min(b), if a <= b { 0.0 } else { 1.0 });
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    let d = a.min(b) - h * h * k * 0.25;
    let blend = if a <= b { h * 0.5 } else { 1.0 - h * 0.5 };
    (d, blend)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeldSample {
    pub distance: f32,
    pub normal: Vec2,
    pub color_linear: [f32; 4],
}

/// CPU reference evaluator for a [`WeldGroup`] (distance, gradient normal, blended linear color).
pub fn eval_weld_group(group: &WeldGroup, p: Point) -> WeldSample {
    let (d, col) = eval_field(group, p);
    let e = 0.5_f32;
    let dx = eval_distance(group, Point::new(p.x + e, p.y))
        - eval_distance(group, Point::new(p.x - e, p.y));
    let dy = eval_distance(group, Point::new(p.x, p.y + e))
        - eval_distance(group, Point::new(p.x, p.y - e));
    WeldSample {
        distance: d,
        normal: Vec2::new(dx, dy).normalize(),
        color_linear: col,
    }
}

fn eval_distance(group: &WeldGroup, p: Point) -> f32 {
    let Some(first) = group.plates.first() else {
        return f32::INFINITY;
    };
    let mut d = first.shape.sdf(p);
    for plate in &group.plates[1..] {
        d = smin_poly(d, plate.shape.sdf(p), group.weld_k).0;
    }
    d
}

fn eval_field(group: &WeldGroup, p: Point) -> (f32, [f32; 4]) {
    let Some(first) = group.plates.first() else {
        return (f32::INFINITY, [0.0; 4]);
    };
    let mut d = first.shape.sdf(p);
    let mut col = first.color_linear;
    for plate in &group.plates[1..] {
        let di = plate.shape.sdf(p);
        let (nd, t) = smin_poly(d, di, group.weld_k);
        d = nd;
        for c in 0..4 {
            col[c] = col[c] + (plate.color_linear[c] - col[c]) * t;
        }
    }
    (d, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_adjacent_plates_isolates_exceptions_and_blends_smoothly() {
        let p1 = WeldPlate {
            id: 1,
            shape: RoundedRect::uniform(Rect::new(0.0, 0.0, 50.0, 50.0), 6.0),
            color_linear: [1.0, 0.0, 0.0, 1.0],
            policy: WeldPolicy::All,
            isolation: WeldIsolation::default(),
        };
        let p2 = WeldPlate {
            id: 2,
            shape: RoundedRect::uniform(Rect::new(54.0, 0.0, 50.0, 50.0), 6.0),
            color_linear: [0.0, 0.0, 1.0, 1.0],
            policy: WeldPolicy::All,
            isolation: WeldIsolation::default(),
        };
        let isolated = WeldPlate {
            id: 3,
            shape: RoundedRect::uniform(Rect::new(20.0, 0.0, 50.0, 50.0), 6.0),
            color_linear: [0.0, 1.0, 0.0, 1.0],
            policy: WeldPolicy::All,
            isolation: WeldIsolation {
                scroll: true,
                ..WeldIsolation::default()
            },
        };

        let groups = cluster_weld_groups(&[p1, p2, isolated], 10.0);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].plates.len(), 2);

        // Midpoint between p1 (x=50) and p2 (x=54) is smoothly welded & 50/50 blended!
        let sample = eval_weld_group(&groups[0], Point::new(52.0, 25.0));
        assert!(sample.distance < 2.0);
        assert!((sample.color_linear[0] - 0.5).abs() < 0.02);
        assert!((sample.color_linear[2] - 0.5).abs() < 0.02);
        assert!(WELD_N_WGSL.contains("fn smin_poly"));
    }
}
