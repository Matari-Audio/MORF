//! Damage on a large instrument face: one edit must repaint about the area of the edit, not the face.
//!
//! Every case is measured against two oracles. Pixels: the incremental frame equals a fresh full render bit for
//! bit. Area: the damage stays inside the footprint of the elements that changed, which each case names.

use morf::geometry::Point;
use morf::geometry::vector::{Draw, Paint, Path, StrokeStyle};
use morf::gpu::compositor::TileGrid;
use morf::prelude::*;
use morf::raw::{CanvasKey, Pixmap, SoftwareRenderer, canvas_keyed};
use morf::{Effect, EffectChain, Input, ResolvedScene, Size};

const W: f32 = 1200.0;
const H: f32 = 720.0;
const COLS: usize = 12;
const KEYS: usize = 88;

/// What one frame of the face shows. Every edit below changes one field.
#[derive(Clone)]
struct Face {
    /// `(name, value, x, y)` in paint order.
    knobs: Vec<(usize, f32, f32, f32)>,
    /// The pressed key of the keyboard, which is one canvas.
    pressed: Option<usize>,
    /// A note dot moving over the mapping, drawn inside a clip of that canvas.
    dot: f32,
    help: &'static str,
    /// A bypassed (half-opacity) section and the value of its one meter.
    dimmed: f32,
    glowing: f32,
    list_h: f32,
}

impl Face {
    fn new() -> Self {
        Self {
            knobs: (0..COLS * 5)
                .map(|i| {
                    let (c, r) = (i % COLS, i / COLS);
                    let (x, y) = (16.0 + c as f32 * 72.0, 16.0 + r as f32 * 80.0);
                    (i, (i as f32 * 0.37).fract(), x, y)
                })
                .collect(),
            pressed: None,
            dot: 0.2,
            help: "Attack sets how fast the note starts.\nShort is hard.",
            dimmed: 0.3,
            glowing: 0.3,
            list_h: 120.0,
        }
    }

    fn build(&self) -> El {
        let mut parts = vec![block(W, H).fill(Color::from_rgb8(34, 30, 28))];
        for i in 0..9 {
            parts.push(
                block(W, 2.0)
                    .fill(Color::from_rgb8(60, 52, 46))
                    .nudge(0.0, i as f32 * 80.0),
            );
        }
        parts.extend(self.knobs.iter().map(|&(name, v, x, y)| {
            stack([
                block(56.0, 64.0)
                    .fill(Color::from_rgb8(24, 24, 26))
                    .radius(6.0),
                canvas_keyed(CanvasKey::new(1).f32(v).finish(), move |r| dial(r, v))
                    .w(56.0)
                    .h(44.0),
                text(format!("K{name}")).text_size(10.0).nudge(4.0, 48.0),
            ])
            .w(56.0)
            .h(64.0)
            .id(knob(name as u64))
            .nudge(x, y)
        }));
        let (pressed, dot) = (self.pressed, self.dot);
        let key = CanvasKey::new(2)
            .u64(pressed.map_or(0, |p| p as u64 + 1))
            .f32(dot)
            .finish();
        parts.push(
            canvas_keyed(key, move |r| keyboard(r, pressed, dot))
                .w(1160.0)
                .h(200.0)
                .id("keys")
                .nudge(20.0, 500.0),
        );
        parts.push(
            text(self.help)
                .wrap_text()
                .text_size(12.0)
                .w(200.0)
                .id("help")
                .nudge(900.0, 20.0),
        );
        let meter = |v: f32| {
            stack([
                block(260.0, 150.0).fill(Color::from_rgb8(50, 60, 70)),
                block(10.0, 100.0 * v)
                    .fill(Color::from_rgb8(120, 220, 140))
                    .nudge(20.0, 20.0),
            ])
        };
        parts.push(
            meter(self.dimmed)
                .opacity(0.5)
                .id("dimmed")
                .nudge(900.0, 120.0),
        );
        parts.push(
            meter(self.glowing)
                .effects(EffectChain::default().push(Effect::Blur { radius: 2.0 }))
                .id("glowing")
                .nudge(900.0, 300.0),
        );
        parts.push(
            col((0..20).map(|i| {
                block(80.0, 16.0)
                    .shrink(0.0)
                    .fill(Color::oklch(0.5, 0.08, i as f32 * 17.0))
            }))
            .w(80.0)
            .h(self.list_h)
            .clip()
            .id("list")
            .nudge(1110.0, 20.0),
        );
        stack(parts).w(W).h(H)
    }
}

fn dial(r: Rect, v: f32) -> Vec<Draw> {
    let mut arc = Path::new();
    let center = Point {
        x: r.x + r.w / 2.0,
        y: r.y + r.h / 2.0,
    };
    arc.arc(center, 17.0, 2.4, 0.1 + 4.6 * v);
    let style = StrokeStyle {
        width: 3.0,
        ..StrokeStyle::default()
    };
    vec![Draw::stroke(arc, Paint::Solid([0.9, 0.5, 0.2, 1.0]), style)]
}

fn bar(x: f32, y: f32, w: f32, h: f32, c: [f32; 4]) -> Draw {
    let p = |x, y| Point { x, y };
    let mut path = Path::polyline(&[p(x, y), p(x + w, y), p(x + w, y + h), p(x, y + h)]);
    path.close();
    Draw::fill(path, Paint::Solid(c))
}

/// A mapping with its keyboard as one drawing list, the way a scripted or vector face draws.
fn keyboard(r: Rect, pressed: Option<usize>, dot: f32) -> Vec<Draw> {
    let key_w = r.w / KEYS as f32;
    let mut out = vec![bar(r.x, r.y, r.w, r.h, [0.01, 0.01, 0.012, 1.0])];
    if let Some(k) = pressed {
        // Inserted before the keys: every later draw moves one place along the list.
        out.push(bar(
            r.x + k as f32 * key_w,
            r.y + 90.0,
            key_w,
            8.0,
            [1.0, 0.3, 0.1, 1.0],
        ));
    }
    out.extend((0..KEYS).map(|k| {
        let c = if pressed == Some(k) { 0.25 } else { 0.8 };
        bar(
            r.x + k as f32 * key_w,
            r.y + 100.0,
            key_w - 1.0,
            100.0,
            [c, c, c, 1.0],
        )
    }));
    let area = morf::geometry::Rect {
        x: r.x + 10.0,
        y: r.y + 10.0,
        w: r.w - 20.0,
        h: 70.0,
    };
    out.push(Draw::Clip {
        rect: area,
        ops: vec![
            bar(area.x, area.y, area.w, area.h, [0.05, 0.06, 0.09, 1.0]),
            bar(
                area.x + area.w * dot,
                area.y + 60.0,
                9.0,
                30.0,
                [0.2, 0.9, 0.9, 1.0],
            ),
        ],
    });
    out
}

/// One `Ui` and one renderer, as an editor holds them.
struct Window {
    ui: Ui,
    ren: SoftwareRenderer,
    px: Pixmap,
    scale: f32,
}

impl Window {
    fn open(face: &Face, scale: f32) -> Self {
        let (w, h) = ((W * scale) as u32, (H * scale) as u32);
        let mut win = Self {
            ui: Ui::new(Look::StudioDark),
            ren: SoftwareRenderer::new(w, h),
            px: Pixmap::new(w, h),
            scale,
        };
        win.show(face);
        win.show(face);
        win
    }
    fn show(&mut self, face: &Face) {
        self.ui
            .begin_frame(Input::default(), Size::new(W, H), 1.0 / 60.0);
        self.ui.end_frame(face.build());
        self.ren
            .render_scene_scaled(self.ui.scene(), self.scale, &mut self.px);
    }
    fn fresh(&self) -> Pixmap {
        fresh(self.ui.scene(), self.scale)
    }
    fn rect(&self, id: impl Into<Id>) -> Rect {
        self.ui.rect(id).expect("the face lays out every id")
    }
}

fn fresh(scene: &ResolvedScene, scale: f32) -> Pixmap {
    let (w, h) = ((W * scale) as u32, (H * scale) as u32);
    let mut px = Pixmap::new(w, h);
    SoftwareRenderer::new(w, h).render_scene_scaled(scene, scale, &mut px);
    px
}

fn changed_px(a: &Pixmap, b: &Pixmap) -> usize {
    let px = |p: &Pixmap| p.data().as_chunks::<4>().0.to_vec();
    px(a).iter().zip(px(b)).filter(|(x, y)| *x != y).count()
}

/// Applies `edit`, checks pixels, and holds the damage inside `footprint` (logical rects, from before and after).
fn check(name: &str, edit: impl Fn(&mut Face), footprint: impl Fn(&Window) -> Vec<Rect>) {
    for scale in [1.0f32, 1.5] {
        let mut face = Face::new();
        let mut win = Window::open(&face, scale);
        let (before, mut allowed) = (win.fresh(), footprint(&win));
        edit(&mut face);
        win.show(&face);
        allowed.extend(footprint(&win));

        let after = win.fresh();
        assert_eq!(
            changed_px(&win.px, &after),
            0,
            "{name} @{scale}: the incremental frame has stale pixels"
        );
        let rects = win.ren.last_damage_rects();
        let area: f32 = rects.iter().map(|r| r.w * r.h).sum();
        let real = changed_px(&before, &after);
        assert!(real > 0, "{name}: the edit must be visible");
        println!(
            "{name:<22} @{scale}: damage {area:>8.0} px, {:>5.1}% of the face, {:>6.1}x the changed px, {} rects",
            100.0 * area / (W * H * scale * scale),
            area / real as f32,
            rects.len(),
        );

        if std::env::var_os("MORF_DAMAGE_MEASURE").is_some() {
            continue;
        }
        // The grid joins what shares a tile, so a footprint may grow by one tile on each side.
        let pad = TileGrid::TILE_SIZE as f32;
        let bound: f32 = allowed
            .iter()
            .map(|r| (r.w * scale + 2.0 * pad) * (r.h * scale + 2.0 * pad))
            .sum();
        assert!(
            area <= bound,
            "{name} @{scale}: damaged {area} px for a {bound} px footprint: {rects:?}"
        );
    }
}

fn knob(n: u64) -> Id {
    Id::from(format!("knob-{n}"))
}

#[test]
fn one_value_repaints_one_control() {
    check(
        "value",
        |f| f.knobs[17].1 = 0.93,
        |w| vec![w.rect(knob(17))],
    );
}

#[test]
fn a_moved_control_repaints_where_it_was_and_is() {
    check(
        "move",
        |f| (f.knobs[3].2, f.knobs[3].3) = (700.0, 430.0),
        |w| vec![w.rect(knob(3))],
    );
}

#[test]
fn a_removed_control_repaints_only_its_place() {
    check(
        "remove",
        |f| {
            f.knobs.remove(4);
        },
        |w| w.ui.rect(knob(4)).into_iter().collect(),
    );
}

#[test]
fn replacing_a_control_leaves_the_ones_between_alone() {
    check(
        "remove one, add one",
        |f| {
            f.knobs.remove(2);
            f.knobs.push((99, 0.5, 800.0, 420.0));
        },
        |w| [2, 99].iter().filter_map(|&n| w.ui.rect(knob(n))).collect(),
    );
}

#[test]
fn raising_a_control_leaves_the_others_alone() {
    check(
        "raise",
        |f| {
            let k = f.knobs.remove(5);
            f.knobs.push((k.0, k.1, k.2 + 20.0, k.3));
        },
        |w| vec![w.rect(knob(5))],
    );
}

#[test]
fn one_shape_of_a_big_canvas_repaints_that_shape() {
    let key = |w: &Window, k: usize| {
        let r = w.rect("keys");
        let kw = r.w / KEYS as f32;
        Rect {
            x: r.x + k as f32 * kw,
            y: r.y + 90.0,
            w: kw,
            h: 110.0,
        }
    };
    check("canvas key", |f| f.pressed = Some(40), |w| vec![key(w, 40)]);
    check(
        "canvas clip",
        |f| f.dot = 0.6,
        |w| {
            let r = w.rect("keys");
            [0.2, 0.6]
                .map(|d| Rect {
                    x: r.x + 10.0 + (r.w - 20.0) * d,
                    y: r.y + 70.0,
                    w: 9.0,
                    h: 10.0,
                })
                .to_vec()
        },
    );
}

#[test]
fn wrapped_text_repaints_its_own_block() {
    check(
        "wrapped text",
        |f| {
            f.help =
                "Release sets how long the note rings after you let go of the key.\nLong is soft."
        },
        |w| vec![w.rect("help")],
    );
}

#[test]
fn a_meter_in_a_dimmed_section_repaints_the_meter() {
    let meter = |w: &Window, id: &'static str, reach: f32| {
        let r = w.rect(id);
        vec![Rect {
            x: r.x + 20.0 - reach,
            y: r.y + 20.0 - reach,
            w: 10.0 + 2.0 * reach,
            h: 100.0 + 2.0 * reach,
        }]
    };
    check(
        "in opacity",
        |f| f.dimmed = 0.8,
        |w| meter(w, "dimmed", 0.0),
    );
    check("in blur", |f| f.glowing = 0.8, |w| meter(w, "glowing", 6.0));
}

#[test]
fn a_resized_clip_repaints_the_strip_it_gained() {
    check(
        "clip grows",
        |f| f.list_h = 136.0,
        |w| {
            let r = w.rect("list");
            vec![Rect {
                y: r.y + 120.0,
                h: 16.0,
                ..r
            }]
        },
    );
}

/// Median time of the diff alone and of a whole CPU frame, for each edit and for frames where everything changes.
/// `cargo test --release -p morf --test integration surgical_damage::timings -- --ignored --nocapture`
#[test]
#[ignore = "prints timings"]
fn timings() {
    type Edit = fn(&mut Face);
    let edits: [(&str, Edit); 8] = [
        ("one value", |f| f.knobs[17].1 = 0.93),
        ("remove one, add one", |f| {
            f.knobs.remove(2);
            f.knobs.push((99, 0.5, 800.0, 420.0));
        }),
        ("canvas key", |f| f.pressed = Some(40)),
        ("meter in opacity", |f| f.dimmed = 0.8),
        ("meter in blur", |f| f.glowing = 0.8),
        ("wrapped text", |f| f.help = "Short now\nand wrapped."),
        ("every value", |f| {
            f.knobs.iter_mut().for_each(|k| k.1 = 1.0 - k.1);
        }),
        ("everything moves", |f| {
            f.knobs.iter_mut().for_each(|k| k.2 += 3.0);
            (f.pressed, f.dot) = (Some(9), 0.9);
        }),
    ];
    let (w, h) = (W as u32, H as u32);
    let scene = |face: &Face| {
        let mut ui = Ui::new(Look::StudioDark);
        ui.begin_frame(Input::default(), Size::new(W, H), 1.0 / 60.0);
        ui.end_frame(face.build());
        ui.scene().clone()
    };
    let median = |mut frame: Box<dyn FnMut(usize)>| {
        let mut t: Vec<f64> = (0..120)
            .map(|i| {
                let at = std::time::Instant::now();
                frame(i);
                at.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        t.sort_by(f64::total_cmp);
        t[t.len() / 2]
    };
    for (name, edit) in edits {
        let mut face = Face::new();
        let before = scene(&face);
        edit(&mut face);
        let scenes = [before, scene(&face)];
        let (mut ren, of) = (SoftwareRenderer::new(w, h), scenes.clone());
        let diff = median(Box::new(move |i| ren.prepare_scaled(&of[i % 2], 1.0, w, h)));
        let (mut ren, mut px) = (SoftwareRenderer::new(w, h), Pixmap::new(w, h));
        let frame = median(Box::new(move |i| {
            ren.render_scene_scaled(&scenes[i % 2], 1.0, &mut px);
        }));
        println!("{name:<20} diff {diff:>7.3} ms, CPU frame {frame:>7.3} ms");
    }
}

/// Random command lists: every pairing of clips, layers, effects, blends, canvases and text that the diff steps
/// through, edited by inserting, removing, moving and changing nodes.
mod random {
    use std::collections::HashMap;
    use std::sync::Arc;

    use morf::geometry::Point;
    use morf::geometry::vector::{Draw, FillRule, Paint, Path};
    use morf::gpu::effects::EffectShaderDesc;
    use morf::prelude::*;
    use morf::raw::{Pixmap, SoftwareRenderer};
    use morf::{BlendMode, Effect, EffectChain, GroupSpan, KeyedSpan, PaintCmd, ResolvedScene};

    const W: u32 = 240;
    const H: u32 = 160;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn unit(&mut self) -> f32 {
            (self.next() % 1000) as f32 / 1000.0
        }
        fn rect(&mut self) -> Rect {
            Rect {
                x: self.unit() * 200.0 - 10.0,
                y: self.unit() * 130.0 - 10.0,
                w: 6.0 + self.unit() * 90.0,
                h: 6.0 + self.unit() * 60.0,
            }
        }
        fn color(&mut self) -> [f32; 4] {
            [
                self.unit(),
                self.unit(),
                self.unit(),
                0.4 + 0.6 * self.unit(),
            ]
        }
    }

    #[derive(Clone, Debug)]
    enum Node {
        Quad(Rect, [f32; 4], f32, bool),
        Canvas([f32; 2], Vec<(Rect, [f32; 4], bool)>),
        Words(Rect, usize, [f32; 4]),
        Glass(Rect, f32),
        Clip(Rect, usize, Vec<Node>),
        Layer(Rect, usize, f32, Vec<Node>),
        Blend(usize, Vec<Node>),
    }

    fn node(r: &mut Rng, depth: usize) -> Node {
        let inner = |r: &mut Rng| (0..1 + r.below(4)).map(|_| node(r, depth + 1)).collect();
        match r.below(if depth < 3 { 12 } else { 8 }) {
            0..=2 => Node::Quad(r.rect(), r.color(), r.unit() * 40.0, r.below(2) == 0),
            3..=4 => {
                let n = 1 + r.below(6);
                let draws = (0..n).map(|_| (r.rect(), r.color(), r.below(3) == 0));
                Node::Canvas([0.0, 0.0], draws.collect())
            }
            5..=6 => Node::Words(r.rect(), r.below(3), r.color()),
            7 => Node::Glass(r.rect(), 1.0 + r.unit() * 4.0),
            8..=9 => Node::Clip(r.rect(), r.below(3), inner(r)),
            10 => Node::Layer(r.rect(), r.below(21), 0.3 + 0.7 * r.unit(), inner(r)),
            _ => Node::Blend(r.below(3), inner(r)),
        }
    }

    /// Changes one place of the tree.
    fn edit(r: &mut Rng, nodes: &mut Vec<Node>, depth: usize) {
        if nodes.is_empty() || r.below(6) == 0 {
            let at = r.below(nodes.len() + 1);
            nodes.insert(at, node(r, depth));
            return;
        }
        let at = r.below(nodes.len());
        match r.below(7) {
            0 => drop(nodes.remove(at)),
            1 => {
                let n = nodes.remove(at);
                let to = r.below(nodes.len() + 1);
                nodes.insert(to, n);
            }
            _ => match &mut nodes[at] {
                Node::Quad(q, c, _, _) | Node::Words(q, _, c) => match r.below(3) {
                    0 => *c = r.color(),
                    1 if r.below(2) == 0 => q.h = 4.0 + 60.0 * r.unit(),
                    1 => q.w += 7.0 * r.unit(),
                    _ => *q = r.rect(),
                },
                Node::Canvas(offset, draws) => match r.below(4) {
                    0 => offset[0] += 5.0 * r.unit(),
                    1 => draws.insert(0, (r.rect(), r.color(), r.below(2) == 0)),
                    2 if draws.len() > 1 => drop(draws.remove(0)),
                    _ => {
                        let i = r.below(draws.len());
                        draws[i].1 = r.color();
                    }
                },
                Node::Glass(q, _) => q.x += 4.0,
                Node::Clip(q, _, inner) | Node::Layer(q, _, _, inner) => {
                    if r.below(4) == 0 {
                        q.h += 9.0 * r.unit() - 4.0;
                    } else {
                        edit(r, inner, depth + 1);
                    }
                }
                Node::Blend(mode, inner) => {
                    if r.below(2) == 0 {
                        *mode = r.below(3);
                    } else {
                        edit(r, inner, depth + 1);
                    }
                }
            },
        }
    }

    fn tint(c: [f32; 4]) -> Color {
        let [r, g, b, a] = c.map(|v| (v * 255.0) as u8);
        Color::from_rgba8(r, g, b, a)
    }

    fn path(r: Rect) -> Path {
        let p = |x, y| Point { x, y };
        let mut path = Path::polyline(&[
            p(r.x, r.y),
            p(r.x + r.w, r.y + r.h * 0.2),
            p(r.x + r.w * 0.7, r.y + r.h),
        ]);
        path.close();
        path
    }

    fn canvas(draws: &[(Rect, [f32; 4], bool)]) -> Arc<[Draw]> {
        draws
            .iter()
            .map(|&(r, c, clipped)| {
                let fill = Draw::fill(path(r), Paint::Solid(c));
                if clipped {
                    let rect = morf::geometry::Rect {
                        x: r.x + 4.0,
                        y: r.y,
                        w: r.w * 0.5,
                        h: r.h,
                    };
                    Draw::Clip {
                        rect,
                        ops: vec![fill],
                    }
                } else {
                    fill
                }
            })
            .collect()
    }

    #[derive(Default)]
    struct Scene {
        commands: Vec<PaintCmd>,
        keyed: Vec<KeyedSpan>,
        groups: Vec<GroupSpan>,
    }

    fn emit(nodes: &[Node], names: &mut HashMap<String, u64>, out: &mut Scene) {
        for n in nodes {
            let (start, group) = (out.commands.len(), out.groups.len());
            let keyed = out.keyed.len();
            out.groups.push(GroupSpan {
                start,
                len: 0,
                bounds: Rect {
                    x: -1e4,
                    y: -1e4,
                    w: 2e4,
                    h: 2e4,
                },
                hash: 0,
            });
            match n {
                Node::Quad(rect, c, radius, stroked) => out.commands.push(PaintCmd::Quad {
                    rect: *rect,
                    radius: [*radius; 4],
                    squircle_n: 2.0,
                    fill: Some(Paint::Solid(*c)),
                    stroke: stroked
                        .then(|| morf::geometry::vector::Border::solid([1.0, 1.0, 1.0, 0.8], 1.5)),
                }),
                Node::Canvas(offset, draws) => {
                    // A drawing id names one list of draws for good.
                    let drawing = *names
                        .entry(format!("{draws:?}"))
                        .or_insert_with(KeyedSpan::fresh_drawing);
                    out.keyed.push(KeyedSpan {
                        drawing,
                        start: out.commands.len(),
                        len: 1,
                    });
                    out.commands.push(PaintCmd::Draws {
                        draws: canvas(draws),
                        offset: *offset,
                    });
                }
                Node::Words(rect, kind, c) => out.commands.push(PaintCmd::Text {
                    rect: *rect,
                    text: ["Wraps over a few lines", "Two\nlines", "One"][*kind].into(),
                    size_px: 9.0,
                    color: tint(*c),
                    font: None,
                    weight: 400,
                    axes: Vec::new(),
                    features: Vec::new(),
                    align: TextAlign::Start,
                    max_lines: None,
                    wrap: *kind == 0,
                }),
                Node::Glass(rect, blur_px) => out.commands.push(PaintCmd::BackdropBlur {
                    rect: *rect,
                    radius: [3.0; 4],
                    blur_px: *blur_px,
                    tint: tint([1.0, 1.0, 1.0, 0.1]),
                }),
                Node::Clip(rect, kind, inner) => {
                    out.commands.push(match kind {
                        0 => PaintCmd::PushClip(*rect),
                        1 => PaintCmd::PushRoundedClip {
                            rect: *rect,
                            radius: [24.0; 4],
                            squircle_n: 2.0,
                        },
                        _ => PaintCmd::PushPathClip {
                            path: path(*rect),
                            rule: FillRule::NonZero,
                        },
                    });
                    emit(inner, names, out);
                    out.commands.push(PaintCmd::PopClip);
                }
                Node::Layer(bounds, kind, opacity, inner) => {
                    let chain = EffectChain::default();
                    out.commands.push(PaintCmd::PushLayer {
                        bounds: *bounds,
                        opacity: *opacity,
                        blend: BlendMode::SrcOver,
                        mask: None,
                        effects: match kind % 7 {
                            0 | 1 => chain,
                            2 => chain.push(Effect::Blur { radius: 2.5 }),
                            3 => chain.push(Effect::Blur { radius: 12.0 }),
                            4 => chain.bloom(0.0, 5.0, 4.0),
                            5 => chain.glow(tint([0.2, 0.9, 0.4, 1.0]), 4.0, 3.0),
                            _ => chain.shadow([6.0, 4.0], 2.0, tint([0.0, 0.0, 0.0, 0.7])),
                        },
                    });
                    if kind / 7 == 1 {
                        let (x, y) = (bounds.x + 5.0, bounds.y + 5.0);
                        out.commands
                            .push(PaintCmd::PushClip(Rect { x, y, ..*bounds }));
                    }
                    emit(inner, names, out);
                    if kind / 7 == 2 {
                        out.commands.push(PaintCmd::PopClip);
                    }
                    out.commands.push(PaintCmd::PopLayer);
                }
                Node::Blend(mode, inner) => {
                    let mode = [BlendMode::Add, BlendMode::Multiply, BlendMode::Screen][*mode];
                    out.commands.push(PaintCmd::SetBlend(mode));
                    emit(inner, names, out);
                    out.commands.push(PaintCmd::SetBlend(BlendMode::SrcOver));
                }
            }
            let name = format!("{n:?}");
            let len = out.commands.len() - start;
            out.groups[group].len = len;
            out.groups[group].hash = {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut h = DefaultHasher::new();
                name.hash(&mut h);
                h.finish() | 1
            };
            // A memo publishes one span and none of those inside it.
            if matches!(n, Node::Clip(_, 0, _)) {
                out.keyed.truncate(keyed);
                out.keyed.push(KeyedSpan {
                    drawing: *names.entry(name).or_insert_with(KeyedSpan::fresh_drawing),
                    start,
                    len,
                });
            }
        }
    }

    fn run(seed: u64, scale: f32) -> Result<(usize, f32), String> {
        let mut r = Rng(seed);
        let mut names = HashMap::new();
        let mut nodes: Vec<Node> = (0..8).map(|_| node(&mut r, 0)).collect();
        let (w, h) = ((W as f32 * scale) as u32, (H as f32 * scale) as u32);
        let (mut ren, mut px) = (SoftwareRenderer::new(w, h), Pixmap::new(w, h));
        let (mut partial, mut share) = (0usize, 0.0f32);
        for step in 0..40 {
            for _ in 0..r.below(3) {
                edit(&mut r, &mut nodes, 0);
            }
            nodes.truncate(14);
            let mut out = Scene::default();
            emit(&nodes, &mut names, &mut out);
            let scene = ResolvedScene {
                node_count: out.commands.len(),
                commands: out.commands,
                keyed: out.keyed,
                groups: out.groups,
            };
            ren.render_scene_scaled(&scene, scale, &mut px);
            let mut full = Pixmap::new(w, h);
            SoftwareRenderer::new(w, h).render_scene_scaled(&scene, scale, &mut full);
            let off = px.data().iter().zip(full.data());
            let worst = off.map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            // A partial replay may round a blended channel the other way by one level; stale content is far off.
            if worst > 1 {
                let stale = super::changed_px(&px, &full);
                return Err(format!(
                    "seed {seed} step {step} @{scale}: {stale} stale px, off by up to {worst}"
                ));
            }
            let area: f32 = ren.last_damage_rects().iter().map(|d| d.w * d.h).sum();
            share += area / (w * h) as f32;
            partial += usize::from(area < (w * h) as f32);
        }
        Ok((partial, share))
    }

    #[test]
    fn edits_of_random_scenes_leave_no_stale_pixel() {
        const WORKERS: u64 = 4;
        let seeds = std::env::var("MORF_DAMAGE_SEEDS").map_or(4, |v| v.parse().unwrap_or(4));
        let results: Vec<_> = std::thread::scope(|scope| {
            let lanes: Vec<_> = (0..WORKERS)
                .map(|lane| {
                    scope.spawn(move || {
                        (1..=seeds)
                            .filter(|seed| seed % WORKERS == lane)
                            .flat_map(|seed| [1.0, 1.5].map(|scale| run(seed * 0x9e37_79b9, scale)))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            lanes.into_iter().flat_map(|l| l.join().unwrap()).collect()
        });
        let bad: Vec<_> = results.iter().filter_map(|r| r.as_ref().err()).collect();
        assert!(bad.is_empty(), "{bad:#?}");
        let frames = results.len() * 40;
        let (partial, share) = results
            .iter()
            .flatten()
            .fold((0, 0.0), |(p, s), r| (p + r.0, s + r.1));
        println!(
            "{partial}/{frames} frames partial, mean damage {:.1}% of the view",
            100.0 * share / frames as f32
        );
        assert!(partial * 2 > frames, "most edits are smaller than the view");
    }

    /// A blur carries what a clip inside its layer shows past that clip, and reads past the damage.
    #[test]
    fn a_blur_spreads_a_change_past_the_clip_inside_it() {
        let at = |x, y, w, h| Rect { x, y, w, h };
        let scene = |v: f32| {
            let blurred = PaintCmd::PushLayer {
                bounds: at(20.0, 20.0, 160.0, 100.0),
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::default().push(Effect::Blur { radius: 6.0 }),
            };
            let quad = |rect, c| PaintCmd::Quad {
                rect,
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(c)),
                stroke: None,
            };
            let commands = vec![
                quad(at(0.0, 0.0, 240.0, 160.0), [0.02, 0.02, 0.02, 1.0]),
                PaintCmd::PushClip(at(0.0, 0.0, 240.0, 160.0)),
                blurred,
                PaintCmd::PushClip(at(64.0, 64.0, 32.0, 32.0)),
                quad(at(20.0, 20.0, 160.0, 100.0), [v, 0.5, 0.1, 1.0]),
                PaintCmd::PopClip,
                PaintCmd::PopLayer,
                PaintCmd::PopClip,
            ];
            ResolvedScene {
                node_count: commands.len(),
                commands,
                ..ResolvedScene::default()
            }
        };
        let (mut ren, mut px) = (SoftwareRenderer::new(W, H), Pixmap::new(W, H));
        ren.render_scene_scaled(&scene(0.1), 1.0, &mut px);
        ren.render_scene_scaled(&scene(0.9), 1.0, &mut px);
        let mut full = Pixmap::new(W, H);
        SoftwareRenderer::new(W, H).render_scene_scaled(&scene(0.9), 1.0, &mut full);
        assert_eq!(super::changed_px(&px, &full), 0);
    }

    /// Reads the far side of its layer, so no reach bounds it.
    static MIRROR: EffectShaderDesc = EffectShaderDesc {
        name: "mirror",
        id: 0x6d69_7272_6f72,
        spirv: &[],
        msl: "",
        hlsl: "",
        cpu: |at, _, sample| sample([1.0 - at.uv[0], at.uv[1]]),
        reach: f32::INFINITY,
        reads_time: false,
    };

    fn list(commands: Vec<PaintCmd>) -> ResolvedScene {
        ResolvedScene {
            node_count: commands.len(),
            commands,
            ..ResolvedScene::default()
        }
    }
    fn quad(x: f32, y: f32, w: f32, h: f32, radius: f32, c: [f32; 4]) -> PaintCmd {
        PaintCmd::Quad {
            rect: Rect { x, y, w, h },
            radius: [radius; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid(c)),
            stroke: None,
        }
    }
    /// Goes from `a` to `b`, checks the pixels against a fresh frame, and returns the repainted share of the view.
    fn share(name: &str, a: &ResolvedScene, b: &ResolvedScene) -> f32 {
        let (mut ren, mut px) = (SoftwareRenderer::new(W, H), Pixmap::new(W, H));
        let mut full = Pixmap::new(W, H);
        ren.render_scene_scaled(a, 1.0, &mut px);
        ren.render_scene_scaled(b, 1.0, &mut px);
        SoftwareRenderer::new(W, H).render_scene_scaled(b, 1.0, &mut full);
        let off = px.data().iter().zip(full.data());
        let worst = off.map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        let damage = ren.last_damage_rects();
        assert!(worst <= 1, "{name}: off by {worst}, damage {damage:?}");
        let area: f32 = damage.iter().map(|d| d.w * d.h).sum();
        area / (W * H) as f32
    }

    #[test]
    fn a_state_change_before_a_shared_tail_repaints_the_tail() {
        let back = || quad(0.0, 0.0, 240.0, 160.0, 0.0, [0.3, 0.2, 0.5, 1.0]);
        let top = || quad(20.0, 20.0, 50.0, 50.0, 0.0, [0.5, 0.6, 0.1, 1.0]);
        let blend = |m| {
            list(vec![
                back(),
                PaintCmd::SetBlend(m),
                top(),
                PaintCmd::SetBlend(BlendMode::SrcOver),
            ])
        };
        share("blend", &blend(BlendMode::Add), &blend(BlendMode::Multiply));
        let clip = PaintCmd::PushClip(Rect {
            x: 30.0,
            y: 30.0,
            w: 9.0,
            h: 9.0,
        });
        let open = list(vec![back(), clip, top()]);
        share("open clip", &open, &list(vec![back(), top()]));
    }

    #[test]
    fn a_resize_that_changes_a_clamped_radius_repaints_the_corners() {
        for radius in [20.0, 999.0] {
            let at = |h: f32| {
                let rect = Rect {
                    x: 10.0,
                    y: 10.0,
                    w: 100.0,
                    h,
                };
                let clip = PaintCmd::PushRoundedClip {
                    rect: Rect { x: 120.0, ..rect },
                    radius: [radius; 4],
                    squircle_n: 2.0,
                };
                list(vec![
                    quad(0.0, 0.0, 240.0, 160.0, 0.0, [0.1, 0.1, 0.1, 1.0]),
                    quad(rect.x, rect.y, rect.w, rect.h, radius, [0.9; 4]),
                    clip,
                    quad(0.0, 0.0, 240.0, 160.0, 0.0, [0.9, 0.5, 0.1, 1.0]),
                    PaintCmd::PopClip,
                ])
            };
            share("taller", &at(10.0), &at(80.0));
            share("shorter", &at(80.0), &at(10.0));
        }
        let pill = |w| list(vec![quad(10.0, 10.0, w, 12.0, 999.0, [0.9; 4])]);
        let moved = share("pill", &pill(100.0), &pill(104.0));
        assert!(moved < 0.05, "one end of a pill moved, {moved} repainted");
    }

    #[test]
    fn a_glow_or_wide_blur_repaints_all_it_reaches() {
        let chain = EffectChain::default;
        for effects in [
            chain().bloom(0.0, 20.0, 4.0),
            chain().glow(tint([0.3, 1.0, 0.5, 1.0]), 12.0, 8.0),
            chain().push(Effect::Blur { radius: 30.0 }),
            chain().shadow([9.0, 9.0], 9.0, tint([1.0, 0.0, 0.0, 1.0])),
            chain().shadow([f32::NAN; 2], 2.0, tint([1.0, 0.0, 0.0, 1.0])),
            chain().push(Effect::Custom {
                effect: &MIRROR,
                params: Vec::new(),
                time: 0.0,
            }),
        ] {
            let at = |c: [f32; 4]| {
                list(vec![
                    PaintCmd::PushLayer {
                        bounds: Rect {
                            x: 0.0,
                            y: 0.0,
                            w: 240.0,
                            h: 160.0,
                        },
                        opacity: 1.0,
                        blend: BlendMode::SrcOver,
                        mask: None,
                        effects: effects.clone(),
                    },
                    quad(10.0, 10.0, 20.0, 20.0, 0.0, c),
                    PaintCmd::PopLayer,
                ])
            };
            share(
                "effect",
                &at([0.1, 0.1, 0.1, 1.0]),
                &at([4.0, 4.0, 4.0, 1.0]),
            );
        }
    }

    #[test]
    fn a_long_run_removed_from_a_canvas_leaves_the_rest_alone() {
        let cell = |i: usize| {
            let rect = Rect {
                x: (i % 48) as f32 * 5.0,
                y: (i / 48) as f32 * 4.0,
                w: 4.0,
                h: 3.0,
            };
            (rect, [(i as f32 * 0.37).fract(), 0.5, 0.5, 1.0], false)
        };
        let of = |from: usize| {
            let cells: Vec<_> = (from..1800).map(cell).collect();
            let draws = canvas(&cells);
            list(vec![PaintCmd::Draws {
                draws,
                offset: [0.0, 0.0],
            }])
        };
        // 300 of 1800 cells: 6.25 of 37.5 rows.
        for (a, b) in [(0, 300), (300, 0)] {
            let part = share("run", &of(a), &of(b));
            assert!(
                part < 0.25,
                "one sixth of the canvas changed, {part} repainted"
            );
        }
    }

    #[test]
    fn a_canvas_inside_a_memo_repaints_the_draw_that_changed() {
        let scene = |pressed: usize| {
            let keys: Vec<_> = (0..40)
                .map(|k| {
                    let rect = Rect {
                        x: k as f32 * 6.0,
                        y: 40.0,
                        w: 5.0,
                        h: 80.0,
                    };
                    (rect, [if k == pressed { 1.0 } else { 0.2 }; 4], false)
                })
                .collect();
            let mut scene = list(vec![
                quad(0.0, 0.0, 240.0, 160.0, 0.0, [0.1, 0.1, 0.1, 1.0]),
                PaintCmd::Draws {
                    draws: canvas(&keys),
                    offset: [0.0, 0.0],
                },
            ]);
            scene.keyed.push(KeyedSpan {
                drawing: KeyedSpan::fresh_drawing(),
                start: 0,
                len: 2,
            });
            scene
        };
        let part = share("memo", &scene(3), &scene(30));
        assert!(part < 0.1, "two keys changed, {part} repainted");
    }

    const WHOLE: [f32; 4] = [0.0, 0.0, 240.0, 160.0];
    fn back() -> PaintCmd {
        quad(0.0, 0.0, 240.0, 160.0, 0.0, [0.3, 0.2, 0.5, 1.0])
    }
    fn clip([x, y, w, h]: [f32; 4]) -> PaintCmd {
        PaintCmd::PushClip(Rect { x, y, w, h })
    }
    fn layer([x, y, w, h]: [f32; 4], effects: EffectChain) -> PaintCmd {
        PaintCmd::PushLayer {
            bounds: Rect { x, y, w, h },
            opacity: 0.8,
            blend: BlendMode::SrcOver,
            mask: None,
            effects,
        }
    }

    #[test]
    fn a_blend_set_in_a_layer_off_the_damage_still_applies_after_it() {
        let scene = |v: f32| {
            list(vec![
                back(),
                PaintCmd::SetBlend(BlendMode::Add),
                layer([150.0, 100.0, 40.0, 40.0], EffectChain::default()),
                PaintCmd::SetBlend(BlendMode::Multiply),
                quad(150.0, 100.0, 40.0, 40.0, 0.0, [0.5; 4]),
                PaintCmd::PopLayer,
                quad(10.0, 10.0, 30.0, 30.0, 0.0, [v, 0.4, 0.4, 1.0]),
            ])
        };
        let part = share("blend", &scene(0.1), &scene(0.6));
        assert!(part < 0.2, "the layer was not skipped: {part}");
    }

    #[test]
    fn a_clip_left_open_or_closed_twice_in_a_layer_stays_in_it() {
        let small = [30.0, 30.0, 20.0, 20.0];
        let half = [0.0, 0.0, 120.0, 160.0];
        // `v` changes inside the layer, `w` after it; `more` gives the lists different lengths.
        let scenes = |v: f32, w: f32, more: bool| {
            let wide = |y: f32, c: f32| quad(0.0, y, 240.0, 40.0, 0.0, [c, 0.6, 0.1, 1.0]);
            let plain = || layer([0.0, 0.0, 200.0, 160.0], EffectChain::default());
            let tail = || more.then(|| quad(200.0, 140.0, 9.0, 9.0, 0.0, [1.0; 4]));
            let left_open = vec![
                back(),
                plain(),
                clip(small),
                wide(20.0, v),
                PaintCmd::PopLayer,
                wide(90.0, w),
            ];
            let closed_twice = vec![
                back(),
                clip(half),
                plain(),
                PaintCmd::PopClip,
                wide(20.0, v),
                PaintCmd::PopLayer,
                wide(90.0, w),
            ];
            [left_open, closed_twice].map(|mut c| {
                c.extend(tail());
                list(c)
            })
        };
        let from = scenes(0.1, 0.1, false);
        for (v, w, more) in [
            (0.9, 0.1, false),
            (0.1, 0.9, false),
            (0.9, 0.9, false),
            (0.1, 0.9, true),
            (0.1, 0.1, true),
        ] {
            for (a, b) in from.iter().zip(&scenes(v, w, more)) {
                share("there", a, b);
                share("back", b, a);
            }
        }
    }

    #[test]
    fn a_radius_that_is_not_finite_is_a_sharp_corner() {
        let at = |radius| {
            list(vec![
                back(),
                quad(20.0, 20.0, 60.0, 40.0, radius, [0.9; 4]),
                PaintCmd::PushRoundedClip {
                    rect: Rect {
                        x: 120.0,
                        y: 20.0,
                        w: 60.0,
                        h: 40.0,
                    },
                    radius: [radius; 4],
                    squircle_n: 2.0,
                },
                quad(0.0, 0.0, 240.0, 160.0, 0.0, [0.9, 0.5, 0.1, 1.0]),
                PaintCmd::PopClip,
            ])
        };
        for odd in [f32::INFINITY, f32::NAN] {
            share("round", &at(odd), &at(20.0));
            share("sharp", &at(20.0), &at(odd));
        }
    }

    /// The records repeat, so only the group can be found again, and its parent starts at the same record.
    #[test]
    fn a_group_found_inside_a_changed_parent_repaints_nothing() {
        let scene = |v: f32, added: bool| {
            let mut commands = vec![back()];
            commands.extend(added.then(|| quad(0.0, 0.0, 8.0, 8.0, 0.0, [1.0; 4])));
            let start = commands.len();
            for _ in 0..3 {
                commands.push(quad(20.0, 20.0, 180.0, 100.0, 0.0, [0.1, 0.5, 0.5, 0.5]));
                commands.push(quad(30.0, 30.0, 170.0, 90.0, 0.0, [0.7, 0.1, 0.5, 0.5]));
            }
            let child = commands.len() - start;
            commands.push(quad(220.0, 140.0, 9.0, 9.0, 0.0, [v, 0.1, 0.1, 1.0]));
            let mut scene = list(commands);
            let [x, y, w, h] = WHOLE;
            let bounds = Rect { x, y, w, h };
            let span = |len, hash| GroupSpan {
                start,
                len,
                bounds,
                hash,
            };
            scene.groups = vec![span(child + 1, u64::from(v.to_bits())), span(child, 7)];
            scene
        };
        for (a, b) in [
            (scene(0.2, false), scene(0.9, true)),
            (scene(0.2, true), scene(0.9, false)),
        ] {
            let part = share("group", &a, &b);
            assert!(part < 0.1, "the group did not change, {part} repainted");
        }
    }

    #[test]
    fn glass_in_a_blurred_layer_repaints_what_it_carries_on() {
        let pane = Rect {
            x: 60.0,
            y: 40.0,
            w: 50.0,
            h: 50.0,
        };
        let glasses = [
            PaintCmd::BackdropBlur {
                rect: pane,
                radius: [4.0; 4],
                blur_px: 8.0,
                tint: tint([1.0, 1.0, 1.0, 0.1]),
            },
            PaintCmd::BackdropEffect {
                rect: pane,
                radius: [4.0; 4],
                effects: EffectChain::default().push(Effect::Blur { radius: 8.0 }),
                tint: tint([1.0, 1.0, 1.0, 0.1]),
            },
        ];
        for glass in glasses {
            let scene = |v: f32| {
                list(vec![
                    back(),
                    layer(
                        WHOLE,
                        EffectChain::default().push(Effect::Blur { radius: 9.0 }),
                    ),
                    quad(40.0, 40.0, 16.0, 50.0, 0.0, [v, v, 0.1, 1.0]),
                    glass.clone(),
                    PaintCmd::PopLayer,
                ])
            };
            share("glass", &scene(0.0), &scene(4.0));
        }
    }

    #[test]
    fn aligned_and_tiny_text_repaints_all_its_ink() {
        for align in [TextAlign::Start, TextAlign::Center, TextAlign::End] {
            for (size_px, wrap, max_lines) in [
                (2.0, false, None),
                (2.0, true, None),
                (5.0, true, Some(2)),
                (11.0, true, None),
                (11.0, false, None),
            ] {
                for h in [0.0, 3.0, 60.0] {
                    let scene = |text: &str| {
                        list(vec![
                            back(),
                            PaintCmd::Text {
                                rect: Rect {
                                    x: 90.0,
                                    y: 50.0,
                                    w: 70.0,
                                    h,
                                },
                                text: text.into(),
                                size_px,
                                color: tint([1.0; 4]),
                                font: None,
                                weight: 400,
                                axes: Vec::new(),
                                features: Vec::new(),
                                align,
                                max_lines,
                                wrap,
                            },
                        ])
                    };
                    let (a, b) = (scene("WWWW WWWW WWWW WWWW WWWW WWWW WWWW"), scene("Mg"));
                    share("shorter", &a, &b);
                    share("longer", &b, &a);
                }
            }
        }
    }
}
