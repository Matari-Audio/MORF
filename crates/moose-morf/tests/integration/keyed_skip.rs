//! A scene's keyed drawings ([`morf::ResolvedScene::keyed`]) let the damage diff copy last frame's records and the
//! GPU encoder pass over drawings outside its cull. Oracle: the same scenes with `keyed` emptied, fed to a twin
//! renderer and a twin encoder, which hash and encode every command. On random frames (values changed, canvases
//! moved, hidden and shown again, the scale switched, random and damage-shaped culls) both must give the same
//! damage, scene hash, CPU pixels, primitives and styles; and the keyed side must copy exactly the records of the
//! drawings the frame before held at the same scale, and skip commands on culled frames.

use moose_morf::GpuSceneEncoder;
use morf::geometry::Point;
use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
use morf::prelude::{El, IntoEl, Rect, Ui, block, col, row};
use morf::raw::{CanvasKey, Pixmap, SoftwareRenderer, canvas_keyed};
use morf::{Input, ResolvedScene, Size};

const N: usize = 24;
const PER_ROW: usize = 6;
const W: f32 = 420.0;
const H: f32 = 200.0;

/// Five kinds of drawing: a round-capped arc (the encoder's arc path), a polyline stroke, a fill, a clipped arc
/// that overflows its canvas, and a column strip with a hit path.
fn draws(kind: usize, r: Rect, v: f32) -> Vec<Draw> {
    let c = Point {
        x: r.x + r.w / 2.0,
        y: r.y + r.h / 2.0,
    };
    let solid = Paint::Solid([0.3 + 0.5 * v, 0.7, 1.0 - v, 1.0]);
    let arc = |radius: f32| {
        let mut p = Path::new();
        p.arc(c, radius, -2.35, 4.7 * v.max(0.05));
        p
    };
    let round = StrokeStyle {
        width: 2.0,
        cap: Cap::Round,
        ..StrokeStyle::default()
    };
    match kind % 5 {
        0 => vec![Draw::stroke(arc(r.w.min(r.h) * 0.4), solid, round)],
        1 => {
            let pts: Vec<Point> = (0..8)
                .map(|k| Point {
                    x: r.x + r.w * k as f32 / 7.0,
                    y: r.y + r.h * (0.5 + 0.4 * (k as f32 * v * 3.0).sin()),
                })
                .collect();
            vec![Draw::stroke(
                Path::polyline(&pts),
                solid,
                StrokeStyle {
                    width: 1.0,
                    ..StrokeStyle::default()
                },
            )]
        }
        2 => {
            let mut p = Path::new();
            p.rect(morf::geometry::Rect {
                x: r.x + 2.0,
                y: r.y + 2.0,
                w: (r.w - 4.0) * v.max(0.1),
                h: r.h - 4.0,
            });
            vec![Draw::fill(p, solid)]
        }
        3 => {
            // Two draws far apart inside one clip, the second overflowing the canvas to the right.
            let mut small = Path::new();
            small.arc(
                Point {
                    x: r.x + 6.0,
                    y: r.y + 6.0,
                },
                4.0,
                -2.35,
                4.7 * v.max(0.05),
            );
            let wide = Path::polyline(&[
                Point {
                    x: r.x + r.w * 0.6,
                    y: r.y + r.h * 0.5,
                },
                Point {
                    x: r.x + r.w * 1.8,
                    y: r.y + r.h * (0.1 + 0.4 * v),
                },
            ]);
            vec![Draw::Clip {
                rect: morf::geometry::Rect {
                    x: r.x,
                    y: r.y,
                    w: r.w * 2.0,
                    h: r.h * 0.6,
                },
                ops: vec![
                    Draw::stroke(small, solid.clone(), round.clone()),
                    Draw::stroke(wide, solid, round),
                ],
            }]
        }
        _ => {
            let spans = (0..6)
                .map(|k| {
                    let a = 0.5 * (1.0 + (k as f32 + v * 9.0).sin());
                    [
                        r.h * (0.5 - 0.4 * a),
                        r.h * (0.5 + 0.4 * a),
                        r.h * 0.45,
                        r.h * 0.55,
                    ]
                })
                .collect();
            let mut hit = Path::new();
            hit.rect(morf::geometry::Rect {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            });
            vec![
                Draw::Columns {
                    rect: morf::geometry::Rect {
                        x: r.x,
                        y: r.y,
                        w: r.w,
                        h: r.h,
                    },
                    spans,
                    peak: [0.9, 0.6, 0.2, 1.0],
                    rms: [1.0, 0.9, 0.5, 1.0],
                },
                Draw::Hit {
                    path: hit,
                    tag: "cols".into(),
                },
            ]
        }
    }
}

/// Canvas `i` shows `values[i]`, or is a plain block when hidden. `gap` moves every canvas after the first in a
/// row; `tick` widens a block above the grid, so no two frames' scenes are equal.
fn tree(values: &[f32; N], shown: &[bool; N], gap: f32, tick: f32) -> El {
    let canvas = |i: usize| {
        let v = values[i];
        let el = if shown[i] {
            canvas_keyed(CanvasKey::new(3).u64(i as u64).f32(v).finish(), move |r| {
                draws(i, r, v)
            })
        } else {
            block(1.0, 1.0)
        };
        el.size(52.0, 40.0)
    };
    let rows = (0..N / PER_ROW).map(|r| {
        row((r * PER_ROW..(r + 1) * PER_ROW).map(canvas))
            .gap(gap)
            .into_el()
    });
    col(std::iter::once(block(tick, 4.0).fill(morf::Color::oklch(0.5, 0.1, 30.0))).chain(rows))
        .gap(4.0)
        .pad(6.0)
        .fill(morf::Color::oklch(0.15, 0.01, 260.0))
}

fn without_keyed(scene: &ResolvedScene) -> ResolvedScene {
    ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        ..scene.clone()
    }
}

fn area(ren: &SoftwareRenderer) -> f32 {
    ren.last_damage_rects().iter().map(|r| r.w * r.h).sum()
}

#[test]
fn keyed_drawings_diff_and_encode_as_if_every_command_were_new() {
    let mut ui = Ui::default();
    let (mut values, mut shown, mut gap, mut scale) = ([0.25f32; N], [true; N], 4.0f32, 2.0f32);
    for (i, v) in values.iter_mut().enumerate() {
        *v = 0.1 + 0.8 * (i as f32 * 0.37).fract();
    }
    let mut seed = 0x2545_f491_u32;
    let mut rnd = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    let (mut keyed_prep, mut twin_prep) =
        (SoftwareRenderer::new(1, 1), SoftwareRenderer::new(1, 1));
    let (mut keyed_cpu, mut twin_cpu) = (SoftwareRenderer::new(1, 1), SoftwareRenderer::new(1, 1));
    let (mut keyed_enc, mut twin_enc) = (GpuSceneEncoder::new(), GpuSceneEncoder::new());
    let mut seen: std::collections::HashMap<u64, u32> = std::collections::HashMap::new();
    let (mut copied, mut skipped, mut culled_frames) = (0usize, 0usize, 0usize);
    for f in 0..90u32 {
        match if f == 0 { 5 } else { rnd(6) } {
            0 => values[rnd(N as u32) as usize] = rnd(1000) as f32 / 1000.0,
            1 => {
                for _ in 0..4 {
                    values[rnd(N as u32) as usize] = rnd(1000) as f32 / 1000.0;
                }
            }
            2 => gap = 2.0 + rnd(4) as f32,
            3 => {
                let i = rnd(N as u32) as usize;
                shown[i] = !shown[i];
            }
            4 => scale = if scale == 2.0 { 1.0 } else { 2.0 },
            _ => {}
        }
        ui.frame(
            tree(&values, &shown, gap, 10.0 + f as f32 * 0.25),
            Some(Size::new(W, H)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("frame");
        let scene = ui.scene();
        let twin = without_keyed(scene);
        let (w, h) = ((W * scale) as u32, (H * scale) as u32);

        keyed_prep.prepare_scaled(scene, scale, w, h);
        twin_prep.prepare_scaled(&twin, scale, w, h);
        // A keyed canvas is diffed draw by draw, an anonymous one as a whole. The pixels below prove it enough.
        assert!(
            area(&keyed_prep) <= area(&twin_prep),
            "frame {f}: keyed canvases damaged more than anonymous ones"
        );
        assert_eq!(
            keyed_prep.last_scene_hash(),
            twin_prep.last_scene_hash(),
            "frame {f}: scene hash differs"
        );
        assert_eq!(
            twin_prep.copied_records(),
            0,
            "frame {f}: a scene without keyed drawings copied records"
        );
        // Every keyed `PaintCmd::Draws` whose drawing id was already recorded at this scale reuses its cached
        // local hash and bounds, even when moved (`gap`) or re-shown after hiding.
        let sb = scale.to_bits();
        let mut want = 0usize;
        for k in &scene.keyed {
            if seen.insert(k.drawing, sb) == Some(sb) {
                want += k.len;
            }
        }
        assert_eq!(
            keyed_prep.copied_records(),
            want,
            "frame {f}: copied records"
        );
        copied += want;

        let (mut kp, mut tp) = (Pixmap::new(w, h), Pixmap::new(w, h));
        keyed_cpu.render_scene_scaled(scene, scale, &mut kp);
        twin_cpu.render_scene_scaled(&twin, scale, &mut tp);
        assert!(kp.data() == tp.data(), "frame {f}: CPU pixels differ");
        assert!(
            area(&keyed_cpu) <= area(&twin_cpu),
            "frame {f}: keyed canvases repainted more than anonymous ones"
        );

        // Culls: none, the damage's bounds (what the editor passes), or a random rect.
        let damage = twin_prep
            .last_damage_rects()
            .iter()
            .map(|r| [r.x, r.y, r.w, r.h])
            .reduce(|a, b| {
                let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
                [
                    x0,
                    y0,
                    (a[0] + a[2]).max(b[0] + b[2]) - x0,
                    (a[1] + a[3]).max(b[1] + b[3]) - y0,
                ]
            });
        let cull = match f % 3 {
            0 => None,
            1 => damage,
            _ => Some([
                rnd(w) as f32,
                rnd(h) as f32,
                1.0 + rnd(w / 3) as f32,
                1.0 + rnd(h / 3) as f32,
            ]),
        };
        for enc in [&mut keyed_enc, &mut twin_enc] {
            enc.set_cull(cull);
        }
        keyed_enc.encode(scene, scale, [w, h], Some([0.0, 0.0, 0.0, 1.0]));
        twin_enc.encode(&twin, scale, [w, h], Some([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(
            keyed_enc.prims(),
            twin_enc.prims(),
            "frame {f}: primitives differ (cull {cull:?})"
        );
        assert_eq!(
            keyed_enc.styles(),
            twin_enc.styles(),
            "frame {f}: styles differ (cull {cull:?})"
        );
        assert_eq!(
            twin_enc.skipped_commands(),
            0,
            "frame {f}: a scene without keyed drawings skipped commands"
        );
        if cull.is_none() {
            assert_eq!(
                keyed_enc.skipped_commands(),
                0,
                "frame {f}: skipped commands with no cull"
            );
        } else {
            culled_frames += 1;
        }
        skipped += keyed_enc.skipped_commands();
    }
    assert!(
        copied > 0 && skipped > 0,
        "the run never exercised reuse: {copied} records copied, {skipped} commands skipped over {culled_frames} culled frames"
    );
}

/// Unkeyed stroked arcs outside the cull or clip must be rejected before `detect_circular_arc`, while every arc
/// overlapping the cull still emits the exact same primitive as an unculled encode.
#[test]
fn encode_draw_culls_before_detect_circular_arc() {
    use morf::PaintCmd;
    let mut cmds = Vec::new();
    let (cols, rows, step) = (20usize, 10usize, 30.0f32);
    for r in 0..rows {
        for c in 0..cols {
            let mut p = Path::new();
            let sweep = 0.6 + ((r * cols + c) % 5) as f32 * 1.1;
            p.arc(
                Point {
                    x: 15.0 + c as f32 * step,
                    y: 15.0 + r as f32 * step,
                },
                10.0,
                -2.35 + (c % 4) as f32 * 0.4,
                sweep,
            );
            let cap = if (r + c) % 2 == 0 {
                Cap::Round
            } else {
                Cap::Butt
            };
            cmds.push(PaintCmd::Draw(Draw::stroke(
                p,
                Paint::Solid([0.3, 0.7, 1.0, 1.0]),
                StrokeStyle {
                    width: 2.0,
                    cap,
                    ..StrokeStyle::default()
                },
            )));
        }
    }
    let scene = ResolvedScene {
        commands: cmds,
        node_count: cols * rows,
        keyed: Vec::new(),
        groups: Vec::new(),
    };
    let (scale, vp) = (
        2.0f32,
        [
            (cols as f32 * step * 2.0) as u32,
            (rows as f32 * step * 2.0) as u32,
        ],
    );
    // Cull to a single knob at (r=4, c=7) in device px.
    let cull = [
        (7.0 * step) * scale,
        (4.0 * step) * scale,
        step * scale,
        step * scale,
    ];
    let (mut culled, mut full) = (GpuSceneEncoder::new(), GpuSceneEncoder::new());
    culled.set_cull(Some(cull));
    culled.encode(&scene, scale, vp, None);
    full.encode(&scene, scale, vp, None);

    assert_eq!(
        full.arc_detect_calls(),
        cols * rows,
        "unculled encode must detect every visible arc"
    );
    assert!(
        culled.arc_detect_calls() <= 2,
        "culled encode called detect_circular_arc {} times on 1-knob cull",
        culled.arc_detect_calls()
    );
    assert!(
        !culled.prims().is_empty(),
        "target knob arc must still be emitted"
    );
    let target_idx = 4 * cols + 7;
    assert_eq!(
        culled.prims()[0].rect_px,
        full.prims()[target_idx].rect_px,
        "culled arc primitive must match unculled oracle"
    );
    assert_eq!(
        culled.prims()[0].kind_flags_radius,
        full.prims()[target_idx].kind_flags_radius
    );
}

/// Container-level AABB skip (`ResolvedScene::groups`, modeled on zgui `Pass::descends` `c41886b`):
/// skips whole unkeyed racks outside the cull while producing bit-identical primitives/styles, and
/// never falsely culls outer shadows, unclipped overflowing text, or overlay children of empty clips.
#[test]
fn container_group_skip_matches_unskipped_and_preserves_overflow_and_overlays() {
    use morf::prelude::text;
    use morf::raw::canvas_sized;
    let mut ui = Ui::default();
    let racks = (0..12).map(|r| {
        row((0..8).map(move |c| {
            let draw = move |b: morf::Rect| {
                let mut arc = Path::new();
                arc.arc(
                    Point {
                        x: b.x + b.w / 2.0,
                        y: b.y + b.h / 2.0,
                    },
                    b.h * 0.4,
                    -2.35,
                    3.0 + ((r + c) % 3) as f32 * 0.4,
                );
                vec![Draw::stroke(
                    arc,
                    Paint::Solid([0.3, 0.7, 1.0, 1.0]),
                    StrokeStyle {
                        width: 2.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                )]
            };
            canvas_sized(draw).size(20.0, 20.0)
        }))
        .gap(4.0)
        .pad(4.0)
        .fill(morf::Color::oklch(0.2, 0.01, 260.0))
        .shadow(0.0, 8.0, 12.0, 2.0, morf::Color::oklcha(0.0, 0.0, 0.0, 0.5))
    });
    // Row with unclipped text that may overhang its box, plus a 0-height clipped container with an overlay child.
    let text_row = row((0..5).map(|i| {
        text(format!("Label-{i}-overflow"))
            .text_size(14.0)
            .fill(morf::Color::oklch(0.9, 0.01, 260.0))
    }))
    .gap(4.0);
    let clipped_zero = col([
        block(40.0, 20.0).fill(morf::Color::oklch(0.8, 0.1, 20.0)),
        block(20.0, 20.0)
            .fill(morf::Color::oklch(0.9, 0.2, 120.0))
            .overlay(),
    ])
    .size(40.0, 0.0)
    .clip();
    let root = col(racks
        .map(IntoEl::into_el)
        .chain([text_row.into_el(), clipped_zero.into_el()]))
    .gap(4.0)
    .pad(4.0)
    .fill(morf::Color::oklch(0.1, 0.01, 260.0));
    let frame = ui
        .frame(root, Some(Size::new(320.0, 500.0)), Input::default(), 0.016)
        .expect("frame");
    let scene = frame.scene;
    assert!(
        scene.groups.iter().filter(|g| g.len >= 4).count() >= 12,
        "expected >= 12 rack groups, got {:?}",
        scene.groups.len()
    );

    let no_groups = ResolvedScene {
        groups: Vec::new(),
        ..scene.clone()
    };
    let (scale, vp) = (2.0f32, [640, 1000]);
    let (mut with_g, mut without_g) = (GpuSceneEncoder::new(), GpuSceneEncoder::new());
    // Cull to rack 3 only (including its drop shadow region).
    let cull = Some([0.0, 220.0, 640.0, 60.0]);
    with_g.set_cull(cull);
    without_g.set_cull(cull);
    with_g.encode(scene, scale, vp, Some([0.0, 0.0, 0.0, 1.0]));
    without_g.encode(&no_groups, scale, vp, Some([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(
        with_g.prims(),
        without_g.prims(),
        "grouped encode primitives diverged from ungrouped oracle"
    );
    assert_eq!(
        with_g.styles(),
        without_g.styles(),
        "grouped encode styles diverged from ungrouped oracle"
    );
    assert!(
        with_g.skipped_commands() >= 70,
        "expected >= 70 skipped commands from off-cull racks, got {}",
        with_g.skipped_commands()
    );
    assert_eq!(without_g.skipped_commands(), 0);
    // The 0-height clipped container must still have emitted its overlay quad while skipping its clipped-out non-overlay child.
    let overlay_found = scene.commands.iter().any(|c| matches!(c, morf::PaintCmd::Quad { rect, .. } if (rect.w - 20.0).abs() < 0.1 && (rect.h - 20.0).abs() < 0.1));
    let clipped_child_found = scene.commands.iter().any(|c| matches!(c, morf::PaintCmd::Quad { rect, .. } if (rect.w - 40.0).abs() < 0.1 && (rect.h - 20.0).abs() < 0.1));
    assert!(
        overlay_found,
        "overlay child inside 0-height clip must still emit"
    );
    assert!(
        !clipped_child_found,
        "non-overlay child inside 0-height clip must be skipped during emit"
    );
}
