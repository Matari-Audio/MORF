#![forbid(unsafe_code)]

use std::f32::consts::PI;

use morf_geometry::{
    AnimatedSvg, BooleanOp, CanvasCache, ColorStop, Draw, Gradient, Join, Paint, Path, PathCmd,
    Point, Polygon, Rect, RoundedRect, SdfFastPath, SdfShape, StrokeStyle, SvgDocument, SvgError,
    boolean_op, classify_boolean_fast_path, classify_sdf_fast_path, expand_stroke, fillet_polygon,
    morph_paths, offset_polygon, parse_svg_color, parse_svg_path_data, resample_contour,
    signed_area, squircle_path,
};

fn pt_to_seg_dist(p: Point, a: Point, b: Point) -> f32 {
    let ab = b - a;
    let len_sq = ab.dot(ab);
    let t = if len_sq <= 1e-12 {
        0.0
    } else {
        ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0)
    };
    (p - a.lerp(b, t)).length()
}

fn collect_points(path: &Path) -> Vec<Point> {
    let mut pts = Vec::new();
    let _ = path.map_points(|p| {
        pts.push(p);
        p
    });
    pts
}

#[test]
fn csg_union_diff_intersect_xor_and_concentric_hole() {
    let (a, b) = (
        Rect::new(0.0, 0.0, 100.0, 100.0).to_polygon(),
        Rect::new(50.0, 0.0, 100.0, 100.0).to_polygon(),
    );
    let area_of = |op| {
        boolean_op(&a, &b, op)
            .iter()
            .map(Polygon::area)
            .sum::<f32>()
    };
    let (u, d, i, x) = (
        area_of(BooleanOp::Union),
        area_of(BooleanOp::Difference),
        area_of(BooleanOp::Intersection),
        area_of(BooleanOp::Xor),
    );
    assert!((u - 15000.0).abs() < 1.0, "union={u}");
    assert!((d - 5000.0).abs() < 1.0, "diff={d}");
    assert!((i - 5000.0).abs() < 1.0, "inter={i}");
    assert!((x - 10000.0).abs() < 1.0, "xor={x}");

    let frame = boolean_op(
        &a,
        &Rect::new(25.0, 25.0, 50.0, 50.0).to_polygon(),
        BooleanOp::Xor,
    );
    assert_eq!((frame.len(), frame[0].holes.len()), (1, 1));
    assert!((frame[0].area() - 7500.0).abs() < 1.0);
}

#[test]
fn fillet_offset_squircle_and_sdf_fast_path() {
    let rect = Rect::new(0.0, 0.0, 100.0, 60.0);
    let filleted = fillet_polygon(&rect.to_polygon().outer, 12.0, 6.0, 4);
    assert!(filleted.len() >= 16 && signed_area(&filleted) < rect.area());
    assert!((signed_area(&offset_polygon(&rect.to_polygon().outer, -5.0)) - 4500.0).abs() < 1.0);
    let sq = squircle_path(rect, 4.5, 32);
    assert!(sq.len() == 32 && signed_area(&sq) > 5000.0);

    let sr = SdfShape::RoundedRect(RoundedRect::uniform(rect, 8.0));
    assert_eq!(classify_sdf_fast_path(&sr), SdfFastPath::GpuPrimitive);
    assert_eq!(
        classify_boolean_fast_path(BooleanOp::Union, &sr, &sr, 8),
        SdfFastPath::GpuBoolean { primitive_count: 2 }
    );
    assert_eq!(
        classify_boolean_fast_path(BooleanOp::Xor, &sr, &sr, 8),
        SdfFastPath::CpuTessellation
    );
}

#[test]
fn cubic_bezier_flattening_accuracy() {
    let (p0, p1, p2, p3, tol) = (
        Point::new(0.0, 0.0),
        Point::new(30.0, 90.0),
        Point::new(70.0, -50.0),
        Point::new(100.0, 20.0),
        0.05,
    );
    let mut path = Path::new();
    path.move_to(p0).cubic_to(p1, p2, p3);
    let subpaths = path.flatten(tol);
    let (pts, closed) = &subpaths[0];
    assert!(subpaths.len() == 1 && !closed && pts.len() > 8);
    for i in 0..=200 {
        let (t, u) = (i as f32 / 200.0, 1.0 - i as f32 / 200.0);
        let exact = Point::new(
            u * u * u * p0.x + 3.0 * u * u * t * p1.x + 3.0 * u * t * t * p2.x + t * t * t * p3.x,
            u * u * u * p0.y + 3.0 * u * u * t * p1.y + 3.0 * u * t * t * p2.y + t * t * t * p3.y,
        );
        assert!(
            pts.windows(2)
                .map(|w| pt_to_seg_dist(exact, w[0], w[1]))
                .fold(f32::INFINITY, f32::min)
                <= tol + 1e-3
        );
    }
}

#[test]
fn dashed_stroke_joins_caps_gradients_and_canvas_cache() {
    let mut path = Path::new();
    path.move_to(Point::new(0.0, 0.0))
        .line_to(Point::new(100.0, 0.0));
    assert_eq!(
        expand_stroke(
            &path,
            &StrokeStyle {
                width: 4.0,
                dash: vec![10.0, 10.0],
                ..StrokeStyle::default()
            },
            0.25
        )
        .len(),
        5
    );

    let mut corner = Path::new();
    corner
        .move_to(Point::new(0.0, 0.0))
        .line_to(Point::new(10.0, 0.0))
        .line_to(Point::new(10.0, 10.0));
    let miter = expand_stroke(
        &corner,
        &StrokeStyle {
            width: 4.0,
            join: Join::Miter,
            ..Default::default()
        },
        0.1,
    );
    let bevel = expand_stroke(
        &corner,
        &StrokeStyle {
            width: 4.0,
            join: Join::Bevel,
            ..Default::default()
        },
        0.1,
    );
    let round = expand_stroke(
        &corner,
        &StrokeStyle {
            width: 4.0,
            join: Join::Round,
            ..Default::default()
        },
        0.1,
    );
    assert!(
        miter[0]
            .outer
            .iter()
            .any(|p| (p.x - 12.0).abs() < 1e-3 && (p.y + 2.0).abs() < 1e-3)
            && round[0].outer.len() > bevel[0].outer.len()
    );

    let stops = vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.0, 0.0, 0.0, 1.0],
        },
        ColorStop {
            offset: 1.0,
            rgba: [1.0, 0.5, 0.0, 1.0],
        },
    ];
    assert!(
        (Gradient::Linear {
            start: Point::new(0.0, 0.0),
            end: Point::new(10.0, 0.0),
            stops: stops.clone().into()
        }
        .sample(Point::new(5.0, 0.0))[0]
            - 0.125)
            .abs()
            < 1e-4
    );
    assert!(
        (Gradient::Radial {
            center: Point::new(0.0, 0.0),
            radius: 10.0,
            stops: stops.clone().into()
        }
        .sample(Point::new(0.0, 5.0))[0]
            - 0.125)
            .abs()
            < 1e-4
    );
    assert!(
        (Gradient::Conic {
            center: Point::new(0.0, 0.0),
            start_angle: 0.0,
            stops: stops.into()
        }
        .sample(Point::new(-1.0, 0.0))[0]
            - 0.125)
            .abs()
            < 1e-4
    );

    let (mut cache, mut builds) = (CanvasCache::<u32>::new(), 0usize);
    let _ = cache.get_or_build(7, || {
        builds += 1;
        vec![Draw::Hit {
            path: path.clone(),
            tag: "eq".into(),
        }]
    });
    let _ = cache.get_or_build(7, || {
        builds += 1;
        Vec::new()
    });
    assert_eq!(builds, 1);
    let _ = cache.get_or_build(8, || {
        builds += 1;
        Vec::new()
    });
    assert_eq!(builds, 2);
}

#[test]
fn relay_drawing_helpers() {
    let poly = Path::polyline(&[
        Point::new(0.0, 0.0),
        Point::new(10.0, 5.0),
        Point::new(20.0, 0.0),
    ]);
    assert_eq!(
        poly.cmds,
        vec![
            PathCmd::MoveTo(Point::new(0.0, 0.0)),
            PathCmd::LineTo(Point::new(10.0, 5.0)),
            PathCmd::LineTo(Point::new(20.0, 0.0))
        ]
    );
    let grad = Gradient::linear(
        Point::new(0.0, 0.0),
        Point::new(10.0, 0.0),
        [
            ColorStop {
                offset: 0.0,
                rgba: [0.0, 0.0, 0.0, 1.0],
            },
            ColorStop {
                offset: 1.0,
                rgba: [1.0, 1.0, 1.0, 1.0],
            },
        ],
    );
    assert!((grad.sample(Point::new(5.0, 0.0))[0] - 0.125).abs() < 1e-4);
    assert!(matches!(
        Draw::fill(poly.clone(), Paint::Gradient(grad)),
        Draw::Fill { .. }
    ));
    assert!(matches!(
        Draw::stroke(poly, Paint::Solid([1.0; 4]), StrokeStyle::default()),
        Draw::Stroke { .. }
    ));
}

#[test]
fn oklab_gradient_midpoint_is_perceptually_bright_not_muddy_rgb() {
    let mid = Gradient::sample_stops(
        &[
            ColorStop {
                offset: 0.0,
                rgba: [1.0, 0.0, 0.0, 1.0],
            },
            ColorStop {
                offset: 1.0,
                rgba: [0.0, 1.0, 0.0, 1.0],
            },
        ],
        0.5,
    );
    assert!(
        (mid[0] - 0.5).abs() > 0.05,
        "expected non-RGB-linear OKLab midpoint, got {mid:?}"
    );
    assert!(
        mid[0] > 0.60 && mid[1] > 0.35 && mid[2] < 0.05 && (mid[3] - 1.0).abs() < 1e-6,
        "expected bright yellow-olive midpoint, got {mid:?}"
    );
}

#[test]
fn rounded_rect_radii_squircle_and_hidpi_transform() {
    let rect = Rect {
        x: 10.0,
        y: 20.0,
        w: 100.0,
        h: 60.0,
    };
    let rr = Path::rounded_rect_radii(rect, [0.0, 12.0, 24.0, 6.0]);
    assert_eq!(
        rr.cmds
            .iter()
            .filter(|c| matches!(c, PathCmd::CubicTo(..)))
            .count(),
        3,
        "zero TL corner should omit cubic arc, leaving 3 arcs"
    );
    assert_eq!(
        (rr.cmds[0], rr.cmds[1]),
        (
            PathCmd::MoveTo(Point::new(10.0, 20.0)),
            PathCmd::LineTo(Point::new(98.0, 20.0))
        )
    );

    let (sq, circ) = (
        Path::squircle_rect(rect, 16.0, 4.0),
        Path::squircle_rect(rect, 16.0, 2.0),
    );
    let sq_bounds = sq.bounds();
    let max_corner_dist = |p: &Path| {
        p.flatten(0.25)[0]
            .0
            .iter()
            .map(|q| (*q - Point::new(94.0, 36.0)).length())
            .fold(0.0f32, f32::max)
    };
    assert!(
        (sq_bounds.x - 10.0).abs() < 1e-3
            && (sq_bounds.w - 100.0).abs() < 1e-3
            && sq.cmds.len() > 40
            && max_corner_dist(&sq) >= max_corner_dist(&circ)
    );

    let draw = Draw::Stroke {
        path: rr,
        paint: Paint::Gradient(Gradient::Radial {
            center: Point::new(10.0, 20.0),
            radius: 15.0,
            stops: [ColorStop {
                offset: 0.0,
                rgba: [1.0; 4],
            }]
            .into(),
        }),
        style: StrokeStyle {
            width: 2.5,
            dash: vec![4.0, 2.0],
            dash_offset: 1.0,
            ..Default::default()
        },
    };
    let Draw::Stroke {
        path,
        paint: Paint::Gradient(Gradient::Radial { center, radius, .. }),
        style,
    } = draw.transform(2.0, 2.0, 0.0, 0.0)
    else {
        panic!("expected Stroke with Radial gradient")
    };
    assert_eq!(
        (path.cmds[0], path.cmds[1], center),
        (
            PathCmd::MoveTo(Point::new(20.0, 40.0)),
            PathCmd::LineTo(Point::new(196.0, 40.0)),
            Point::new(20.0, 40.0)
        )
    );
    assert!(
        (style.width - 5.0).abs() < 1e-5
            && style.dash == vec![8.0, 4.0]
            && (style.dash_offset - 2.0).abs() < 1e-5
            && (radius - 30.0).abs() < 1e-5
    );
}

#[test]
fn non_finite_inputs_guarded_in_vector_transforms_paths_and_strokes() {
    let rr = Path::rounded_rect_radii(
        Rect {
            x: 10.0,
            y: 20.0,
            w: 40.0,
            h: 30.0,
        },
        [4.0; 4],
    );
    let draw = Draw::Stroke {
        path: rr.clone(),
        paint: Paint::Gradient(Gradient::Conic {
            center: Point::new(10.0, 20.0),
            start_angle: 0.5,
            stops: [ColorStop {
                offset: 0.0,
                rgba: [1.0; 4],
            }]
            .into(),
        }),
        style: StrokeStyle {
            width: 2.0,
            dash: vec![4.0, 2.0],
            dash_offset: 1.0,
            ..Default::default()
        },
    };
    for (sx, sy, tx, ty) in [
        (f32::NAN, 1.0, 0.0, 0.0),
        (1.0, f32::INFINITY, 0.0, 0.0),
        (1.0, 1.0, f32::NEG_INFINITY, 0.0),
        (1.0, 1.0, 0.0, f32::NAN),
    ] {
        assert_eq!(draw.transform(sx, sy, tx, ty), draw);
    }
    assert_eq!(rr.transform(f32::NAN, 2.0, 0.0, 0.0), rr);

    let conic = Gradient::Conic {
        center: Point::new(5.0, 5.0),
        start_angle: 0.75,
        stops: [ColorStop {
            offset: 0.0,
            rgba: [1.0; 4],
        }]
        .into(),
    };
    for (sx, sy, exp) in [
        (-1.0, -1.0, 0.75 + PI),
        (-1.0, 1.0, -0.75),
        (1.0, -1.0, -0.75),
    ] {
        let Gradient::Conic { start_angle, .. } = conic.transform(sx, sy, 0.0, 0.0) else {
            panic!("expected Conic")
        };
        assert!((start_angle - exp).abs() < 1e-6);
    }

    assert!(
        Path::rounded_rect_radii(
            Rect {
                x: f32::NAN,
                y: 0.0,
                w: 10.0,
                h: 10.0
            },
            [2.0; 4]
        )
        .is_empty()
    );
    assert!(
        Path::rounded_rect_radii(
            Rect {
                x: 0.0,
                y: 0.0,
                w: f32::INFINITY,
                h: 10.0
            },
            [2.0; 4]
        )
        .is_empty()
    );
    assert!(
        Path::rounded_rect_radii(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 10.0
            },
            [2.0; 4]
        )
        .is_empty()
    );
    assert!(
        Path::squircle_rect(
            Rect {
                x: 0.0,
                y: f32::NAN,
                w: 10.0,
                h: 10.0
            },
            4.0,
            4.0
        )
        .is_empty()
    );
    assert!(
        Path::squircle_rect(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 10.0,
                h: -5.0
            },
            4.0,
            4.0
        )
        .is_empty()
    );
    assert!(
        expand_stroke(
            &rr,
            &StrokeStyle {
                width: f32::NAN,
                ..Default::default()
            },
            0.25
        )
        .is_empty()
    );
    assert!(
        expand_stroke(
            &rr,
            &StrokeStyle {
                width: f32::INFINITY,
                ..Default::default()
            },
            0.25
        )
        .is_empty()
    );
}

#[test]
fn path_commands_and_reflections() {
    let p = parse_svg_path_data("M0 0 10-5 H20 v1e1 C20,10 30,20 40,20 S60,10 70,20 Q80,0 90,20 T110,20 A10,10 0 01 130,20 Z").expect("valid SVG path");
    let pts = collect_points(&p);
    assert!(pts.len() >= 14);
    assert_eq!(
        (pts[0], pts[1], pts[2], pts[3]),
        (
            Point::new(0.0, 0.0),
            Point::new(10.0, -5.0),
            Point::new(20.0, -5.0),
            Point::new(20.0, 5.0)
        )
    );
    assert_eq!(
        (pts[7], pts[12], *pts.last().expect("non-empty path points")),
        (
            Point::new(50.0, 20.0),
            Point::new(100.0, 40.0),
            Point::new(130.0, 20.0)
        )
    );
}

#[test]
fn hex_to_linear_and_named_colors() {
    let cur = [0.2, 0.4, 0.6, 1.0];
    assert_eq!(
        (
            parse_svg_color("none", cur),
            parse_svg_color("currentColor", cur)
        ),
        (None, Some(cur))
    );
    assert_eq!(
        (parse_svg_color("#fff", cur), parse_svg_color("black", cur)),
        (Some([1.0, 1.0, 1.0, 1.0]), Some([0.0, 0.0, 0.0, 1.0]))
    );
    let mid = parse_svg_color("#80808080", cur).expect("hex color with alpha");
    assert!((mid[0] - 0.215_860_5).abs() < 1e-4 && (mid[3] - (128.0 / 255.0)).abs() < 1e-4);
}

#[test]
fn svg_document_parse_and_target_scaling() {
    let xml = r##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M2 12 L22 12" /><circle cx="12" cy="12" r="6" fill="#ff0000" /><rect x="0" y="0" width="24" height="24" /></svg>"##;
    let doc = SvgDocument::parse(xml).expect("valid SVG");
    assert_eq!(
        (doc.view_box, doc.shapes.len()),
        (Rect::new(0.0, 0.0, 24.0, 24.0), 3)
    );
    let draws = doc.to_draw_list(Rect::new(10.0, 20.0, 48.0, 48.0), [1.0, 1.0, 1.0, 1.0]);
    assert_eq!(draws.len(), 4);
    match &draws[0] {
        Draw::Stroke { path, style, .. } => {
            assert!((style.width - 4.0).abs() < 1e-4);
            let pts = collect_points(path);
            assert_eq!(
                (pts[0], pts[1]),
                (Point::new(14.0, 44.0), Point::new(54.0, 44.0))
            );
        }
        _ => panic!("expected Draw::Stroke for first element"),
    }
}

#[test]
fn morph_play_triangle_to_pause_bars() {
    let (mut play, mut pause) = (Path::new(), Path::new());
    play.move_to(Point::new(4.0, 2.0))
        .line_to(Point::new(20.0, 12.0))
        .line_to(Point::new(4.0, 22.0))
        .close();
    pause
        .rect(Rect::new(4.0, 3.0, 5.0, 18.0))
        .rect(Rect::new(15.0, 3.0, 5.0, 18.0));

    let (m0, m5, m1) = (
        morph_paths(&play, &pause, 0.0, 32),
        morph_paths(&play, &pause, 0.5, 32),
        morph_paths(&play, &pause, 1.0, 32),
    );
    assert_eq!(
        (
            m0.flatten(0.25).len(),
            m5.flatten(0.25).len(),
            m1.flatten(0.25).len()
        ),
        (1, 2, 2)
    );
    for m in [&m0, &m5, &m1] {
        let b = m.bounds();
        assert!(
            b.x.is_finite()
                && b.y.is_finite()
                && b.w.is_finite()
                && b.h.is_finite()
                && b.w > 0.0
                && b.h > 0.0
        );
    }
    assert_eq!((&m0, &m1), (&play, &pause));
    assert!(matches!(
        AnimatedSvg::morph_between(play, pause, 0.4, [1.0, 0.5, 0.0, 1.0]).sample(0.2),
        Draw::Fill { .. }
    ));
}

#[test]
fn smil_animate_d_and_transform_sampling() {
    let xml = r##"<svg viewBox="0 0 20 20"><path d="M 0 0 L 10 0 L 10 10 Z" fill="#ffffff"><animate attributeName="d" values="M 0 0 L 10 0 L 10 10 Z; M 0 0 L 20 0 L 20 20 Z" dur="0.5s"/></path></svg>"##;
    let anim = AnimatedSvg::parse_smil(xml).expect("valid SMIL");
    assert!((anim.duration_s - 0.5).abs() < 1e-5 && anim.keyframes.len() == 2);
    let bounds_at = |t: f32| match anim.sample(t) {
        Draw::Fill { path, .. } => path.bounds(),
        _ => panic!("expected Fill"),
    };
    let (b0, b25, b50) = (bounds_at(0.0), bounds_at(0.25), bounds_at(0.5));
    assert!(
        (b0.w - 10.0).abs() < 1e-2
            && (b0.h - 10.0).abs() < 1e-2
            && (b25.w - 15.0).abs() < 0.5
            && (b25.h - 15.0).abs() < 0.5
            && (b50.w - 20.0).abs() < 1e-2
            && (b50.h - 20.0).abs() < 1e-2
    );

    let tx_xml = r##"<svg width="20" height="20"><path d="M 10 0 L 20 10 L 10 20 L 0 10 Z"><animateTransform type="translate" from="0 0" to="10 4" dur="1s"/></path></svg>"##;
    let Draw::Fill { path, .. } = AnimatedSvg::parse_smil(tx_xml)
        .expect("valid transform SMIL")
        .sample(0.5)
    else {
        panic!("expected Fill")
    };
    let c = path.bounds().center();
    assert!((c.x - 15.0).abs() < 1e-2 && (c.y - 12.0).abs() < 1e-2);
}

#[test]
fn regression_morph_paths_nan_and_resample_nan() {
    let (mut a, mut b) = (Path::new(), Path::new());
    a.rect(Rect::new(0.0, 0.0, 10.0, 10.0));
    b.rect(Rect::new(5.0, 5.0, 20.0, 20.0));
    for bad_t in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(morph_paths(&a, &b, bad_t, 16), a);
    }
    let resampled = resample_contour(
        &[
            Point::new(f32::NAN, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
        ],
        8,
    );
    assert!(resampled.len() == 8 && resampled.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
}

#[test]
fn regression_parse_smil_rejects_bad_dur_and_unclosed_comment() {
    let inf_dur = r##"<svg viewBox="0 0 20 20"><path d="M 0 0 L 10 0 L 10 10 Z"><animate attributeName="opacity" from="0" to="1" dur="inf"/></path></svg>"##;
    let neg_dur = r##"<svg viewBox="0 0 20 20"><path d="M 0 0 L 10 0 L 10 10 Z"><animate attributeName="opacity" from="0" to="1" dur="-1s"/></path></svg>"##;
    let unclosed_comment =
        r##"<svg viewBox="0 0 20 20"><!-- unclosed comment <path d="M 0 0 L 10 0 Z"/></svg>"##;
    for bad in [inf_dur, neg_dur, unclosed_comment] {
        assert!(matches!(
            AnimatedSvg::parse_smil(bad),
            Err(SvgError::InvalidDocument(_))
        ));
    }

    let quoted_gt = r##"<svg data-expr="x > 0" viewBox="0 0 20 20"><path d="M 0 0 L 10 0 L 10 10 Z" opacity="NaN"><animate attributeName="opacity" values="NaN; inf" dur="1s"/><animateTransform type="scale" values="NaN; inf" dur="1s"/><animateTransform type="rotate" values="NaN; inf" dur="1s"/><animateTransform type="translate" values="NaN inf; 1 2" dur="1s"/></path></svg>"##;
    let parsed = AnimatedSvg::parse_smil(quoted_gt).expect("quoted '>' should parse");
    assert!((parsed.width - 20.0).abs() < 1e-5);
    for kf in &parsed.keyframes {
        assert!(
            kf.opacity.is_finite()
                && (0.0..=1.0).contains(&kf.opacity)
                && kf.scale.is_finite()
                && kf.rotate_rad.is_finite()
                && kf.translate.x.is_finite()
                && kf.translate.y.is_finite()
        );
    }
}

#[test]
fn regression_animated_svg_sample_nan() {
    let (mut a, mut b) = (Path::new(), Path::new());
    a.rect(Rect::new(0.0, 0.0, 10.0, 10.0));
    b.rect(Rect::new(0.0, 0.0, 20.0, 20.0));
    let mut anim = AnimatedSvg::morph_between(a, b, 1.0, [1.0, 0.5, 0.25, 1.0]);
    anim.keyframes[0].opacity = f32::NAN;
    let Draw::Fill {
        path,
        paint: Paint::Solid(rgba),
        ..
    } = anim.sample(f32::NAN)
    else {
        panic!("expected Fill with Solid paint")
    };
    let bounds = path.bounds();
    assert!(
        bounds.x.is_finite()
            && bounds.y.is_finite()
            && bounds.w.is_finite()
            && bounds.h.is_finite()
            && rgba.iter().all(|c| c.is_finite())
    );
}

#[test]
fn path_bounds_match_dense_f64_sampling_of_every_segment() {
    use morf_geometry::vector::{Path, PathCmd};
    // Independent oracle: sample every segment in f64; the bounds must hold every sample and lie within the
    // largest step between consecutive samples of the sampled extremes.
    fn sampled(path: &Path) -> ([f64; 2], [f64; 2], f64) {
        let (mut lo, mut hi, mut step, mut pen) = (
            [f64::INFINITY; 2],
            [f64::NEG_INFINITY; 2],
            0.0f64,
            [0.0f64; 2],
        );
        let f = |p: Point| [f64::from(p.x), f64::from(p.y)];
        for &cmd in &path.cmds {
            let curve: Box<dyn Fn(f64) -> [f64; 2]> = match cmd {
                PathCmd::MoveTo(p) => {
                    pen = f(p);
                    continue;
                }
                PathCmd::Close => continue,
                PathCmd::LineTo(p) => {
                    let (a, b) = (pen, f(p));
                    Box::new(move |t| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t])
                }
                PathCmd::QuadTo(c, p) => {
                    let (a, c, b) = (pen, f(c), f(p));
                    Box::new(move |t| {
                        let u = 1.0 - t;
                        [0, 1].map(|i| u * u * a[i] + 2.0 * u * t * c[i] + t * t * b[i])
                    })
                }
                PathCmd::CubicTo(c1, c2, p) => {
                    let (a, c1, c2, b) = (pen, f(c1), f(c2), f(p));
                    Box::new(move |t| {
                        let u = 1.0 - t;
                        [0, 1].map(|i| {
                            u * u * u * a[i]
                                + 3.0 * u * u * t * c1[i]
                                + 3.0 * u * t * t * c2[i]
                                + t * t * t * b[i]
                        })
                    })
                }
            };
            let n = 20_000;
            let mut prev = curve(0.0);
            for k in 0..=n {
                let q = curve(f64::from(k) / f64::from(n));
                step = step.max((q[0] - prev[0]).hypot(q[1] - prev[1]));
                for i in 0..2 {
                    lo[i] = lo[i].min(q[i]);
                    hi[i] = hi[i].max(q[i]);
                }
                prev = q;
            }
            pen = prev;
        }
        (lo, hi, step)
    }
    let p = |x: f32, y: f32| Point { x, y };
    let mut arc = Path::new();
    arc.arc(p(40.0, 30.0), 25.0, -2.35, 4.7);
    let mut quads = Path::new();
    quads
        .move_to(p(0.0, 0.0))
        .quad_to(p(50.0, 80.0), p(100.0, 0.0))
        .quad_to(p(130.0, -40.0), p(90.0, -60.0));
    let mut lp = Path::new();
    lp.move_to(p(10.0, 10.0))
        .cubic_to(p(120.0, -40.0), p(-60.0, -40.0), p(50.0, 10.0))
        .line_to(p(55.0, 12.0))
        .close();
    let mut flat = Path::new();
    flat.move_to(p(3.0, 4.0))
        .cubic_to(p(4.0, 4.0), p(5.0, 4.0), p(6.0, 4.0));
    for path in [arc, quads, lp, flat] {
        let (lo, hi, step) = sampled(&path);
        let b = path.bounds();
        let got = [
            [f64::from(b.x), f64::from(b.y)],
            [f64::from(b.x + b.w), f64::from(b.y + b.h)],
        ];
        let slack = 1e-4 * (hi[0] - lo[0]).abs().max(hi[1] - lo[1]).max(1.0);
        for i in 0..2 {
            assert!(
                got[0][i] <= lo[i] + slack && got[1][i] >= hi[i] - slack,
                "{path:?}: bounds {got:?} miss samples [{lo:?}, {hi:?}]"
            );
            assert!(
                lo[i] - got[0][i] <= step + slack && got[1][i] - hi[i] <= step + slack,
                "{path:?}: bounds {got:?} looser than samples [{lo:?}, {hi:?}] by more than {step}"
            );
        }
    }
}

#[test]
fn fill_rule_defaults_transform_and_svg_parsing() {
    use morf_geometry::vector::FillRule;
    let mut p = Path::new();
    p.rect(Rect::new(0.0, 0.0, 10.0, 10.0));
    let nz = Draw::fill(p.clone(), Paint::Solid([1.0; 4]));
    let eo = Draw::fill_even_odd(p.clone(), Paint::Solid([1.0; 4]));
    assert!(matches!(
        nz,
        Draw::Fill {
            rule: FillRule::NonZero,
            ..
        }
    ));
    assert!(matches!(
        eo,
        Draw::Fill {
            rule: FillRule::EvenOdd,
            ..
        }
    ));
    assert!(matches!(
        eo.transform(2.0, 2.0, 1.0, 1.0),
        Draw::Fill {
            rule: FillRule::EvenOdd,
            ..
        }
    ));
    assert!(matches!(
        Draw::fill_with_rule(p, Paint::Solid([1.0; 4]), FillRule::EvenOdd),
        Draw::Fill {
            rule: FillRule::EvenOdd,
            ..
        }
    ));

    let svg = r#"<svg viewBox="0 0 24 24" fill-rule="evenodd">
        <path d="M0 0 H24 V24 H0 Z M6 6 H18 V18 H6 Z" fill="white"/>
        <path d="M0 0 H10 V10 H0 Z" fill="white" fill-rule="nonzero"/>
    </svg>"#;
    let doc = SvgDocument::parse(svg).expect("svg with fill-rule");
    let draws = doc.to_draw_list(Rect::new(0.0, 0.0, 24.0, 24.0), [1.0; 4]);
    assert_eq!(draws.len(), 2);
    assert!(matches!(
        draws[0],
        Draw::Fill {
            rule: FillRule::EvenOdd,
            ..
        }
    ));
    assert!(matches!(
        draws[1],
        Draw::Fill {
            rule: FillRule::NonZero,
            ..
        }
    ));
}

#[test]
fn union_rects_filleted_l_shape_concave_corner_oracle() {
    use morf_geometry::vector::FillRule;
    // Equal-height touching rects merge into a single rectangle.
    let single = Path::rects_cover_single_rect(&[
        Rect::new(0.0, 0.0, 50.0, 40.0),
        Rect::new(50.0, 0.0, 50.0, 40.0),
    ]);
    assert_eq!(single, Some(Rect::new(0.0, 0.0, 100.0, 40.0)));

    // Stepped L-shape (card body + shorter right '+' tab) is NOT a single rect.
    let body = Rect::new(0.0, 0.0, 100.0, 80.0);
    let tab = Rect::new(100.0, 0.0, 30.0, 32.0);
    assert_eq!(Path::rects_cover_single_rect(&[body, tab]), None);

    let (convex, concave) = (4.0_f32, 10.0_f32);
    let path = Path::union_rects_filleted(&[body, tab], convex, concave);
    assert!(!path.cmds.is_empty());

    // Interior of body and tab must be inside.
    assert!(path.contains_point(Point::new(50.0, 40.0), FillRule::NonZero));
    assert!(path.contains_point(Point::new(115.0, 16.0), FillRule::NonZero));
    // Deep cutout outside both body and tab must be outside.
    assert!(!path.contains_point(Point::new(120.0, 60.0), FillRule::NonZero));

    // Independent circle-distance oracle for the concave quarter-arc at corner (100, 32):
    // Arc center sits at (100 + concave, 32 + concave) = (110, 42), radius = 10.
    // A point in [100..110] x [32..42] is INSIDE the concave fillet iff dist(p, (110, 42)) > 10.
    let p_in_fillet = Point::new(101.5, 33.5);
    let d_in = (p_in_fillet.x - 110.0).hypot(p_in_fillet.y - 42.0);
    assert!(d_in > concave + 1.0, "sanity: {d_in} > {concave}");
    assert!(
        path.contains_point(p_in_fillet, FillRule::NonZero),
        "concave fillet shoulder {p_in_fillet:?} must be inside welded outline (not square)"
    );

    let p_out_fillet = Point::new(108.0, 40.0);
    let d_out = (p_out_fillet.x - 110.0).hypot(p_out_fillet.y - 42.0);
    assert!(d_out < concave - 1.0, "sanity: {d_out} < {concave}");
    assert!(
        !path.contains_point(p_out_fillet, FillRule::NonZero),
        "point inside concave cutout circle {p_out_fillet:?} must be outside welded outline"
    );
}

#[test]
fn box_gradients_resolve_in_rect_and_rotate_oracle() {
    use morf_geometry::vector::{ColorStop, Gradient};
    let stops = [
        ColorStop {
            offset: 0.0,
            rgba: [1.0, 0.2, 0.3, 1.0],
        },
        ColorStop {
            offset: 1.0,
            rgba: [0.1, 0.4, 0.9, 0.2],
        },
    ];
    // 180 deg = exact top-to-bottom edge-to-edge linear gradient.
    let g180 = Gradient::box_linear(180.0, stops).resolve_in_rect(10.0, 20.0, 100.0, 50.0);
    match g180 {
        Gradient::Linear { start, end, .. } => {
            assert_eq!(start, Point::new(60.0, 20.0));
            assert_eq!(end, Point::new(60.0, 70.0));
        }
        other => panic!("expected Linear, got {other:?}"),
    }
    // 90 deg = exact left-to-right edge-to-edge linear gradient.
    let g90 = Gradient::box_linear(90.0, stops).resolve_in_rect(10.0, 20.0, 100.0, 50.0);
    match g90 {
        Gradient::Linear { start, end, .. } => {
            assert_eq!(start, Point::new(10.0, 45.0));
            assert_eq!(end, Point::new(110.0, 45.0));
        }
        other => panic!("expected Linear, got {other:?}"),
    }
    // BoxRadial center + radius relative to max(w, h).
    let gr = Gradient::box_radial(Point::new(0.25, 0.5), 0.6, stops)
        .resolve_in_rect(10.0, 20.0, 100.0, 50.0);
    match gr {
        Gradient::Radial { center, radius, .. } => {
            assert!((center.x - 35.0).abs() < 1e-4 && (center.y - 45.0).abs() < 1e-4);
            assert!((radius - 60.0).abs() < 1e-4);
        }
        other => panic!("expected Radial, got {other:?}"),
    }
    // Alpha scaling preserves RGB and scales alpha exactly.
    let faded = Gradient::box_linear(180.0, stops).with_alpha(0.5);
    if let Gradient::BoxLinear { stops: fs, .. } = faded {
        assert!((fs[0].rgba[3] - 0.5).abs() < 1e-6);
        assert!((fs[1].rgba[3] - 0.1).abs() < 1e-6);
        assert_eq!(fs[0].rgba[0..3], stops[0].rgba[0..3]);
    } else {
        panic!("expected BoxLinear");
    }
    // Path rotation by +90 deg clockwise around (10, 20): (20, 20) -> (10, 30).
    let mut p = Path::new();
    p.move_to(Point::new(20.0, 20.0))
        .line_to(Point::new(20.0, 20.0));
    let rp = p.rotate_around(10.0, 20.0, std::f32::consts::FRAC_PI_2);
    let b = rp.bounds();
    assert!(
        (b.x - 10.0).abs() < 1e-4 && (b.y - 30.0).abs() < 1e-4,
        "rotated bounds: {b:?}"
    );
}

#[test]
fn arc_and_dash_polyline_guard_non_finite_and_precision_stalls() {
    use morf_geometry::vector::dash_polyline;

    // Path::arc must ignore non-finite parameters and clamp huge sweeps to one full turn.
    let mut bad = Path::new();
    bad.arc(Point::new(0.0, 0.0), 10.0, 0.0, f32::NAN);
    bad.arc(Point::new(0.0, 0.0), 10.0, 0.0, f32::INFINITY);
    bad.arc(Point::new(0.0, 0.0), 10.0, 0.0, f32::NEG_INFINITY);
    bad.arc(Point::new(f32::NAN, 0.0), 10.0, 0.0, 1.0);
    bad.arc(Point::new(0.0, 0.0), f32::INFINITY, 0.0, 1.0);
    assert!(bad.cmds.is_empty(), "non-finite arcs must emit no commands");

    // Legitimate finite multi-turn arcs (e.g. 2 full turns) emit 1 Move + 8 Cubics = 9 commands.
    let mut multi = Path::new();
    multi.arc(
        Point::new(50.0, 50.0),
        20.0,
        0.0,
        2.0 * std::f32::consts::TAU,
    );
    assert_eq!(
        multi.cmds.len(),
        9,
        "2-turn arc must emit 1 Move + 8 Cubics"
    );

    // Pathological huge finite sweeps clamp cleanly to <= 16 turns (1 Move + 64 Cubics).
    let mut huge = Path::new();
    huge.arc(Point::new(50.0, 50.0), 20.0, 0.0, 1.0e12);
    assert!(
        huge.cmds.len() <= 65,
        "clamped arc should emit <= 1 Move + 64 Cubics, got {}",
        huge.cmds.len()
    );

    // dash_polyline must guard sub-resolution dash cycles on huge segments in O(1),
    // cap pathological dense polylines cleanly, and handle non-finite/zero dash entries.
    let huge_line = [Point::new(0.0, 0.0), Point::new(1.0e9, 0.0)];
    let sub_res = dash_polyline(&huge_line, false, &[1.0, 1.0], 0.0);
    assert_eq!(
        sub_res.len(),
        1,
        "sub-resolution dash on 1e9 segment must collapse to 1 solid span without millions of allocs"
    );

    let dense_poly = [
        Point::new(0.0, 0.0),
        Point::new(12_000.0, 0.0),
        Point::new(12_000.0, 12_000.0),
    ];
    let capped = dash_polyline(&dense_poly, false, &[0.5, 0.5], 0.0);
    assert!(
        !capped.is_empty() && capped.len() <= 16_384,
        "dense dashed polyline must obey MAX_DASH_SEGMENTS cap, got {}",
        capped.len()
    );

    for (dash, offset) in [
        (&[f32::NAN, 4.0][..], 0.0),
        (&[4.0, f32::INFINITY][..], f32::NAN),
        (&[0.0, 0.0][..], 0.0),
        (&[0.0, 5.0][..], 0.0),
        (&[5.0, 0.0][..], 0.0),
    ] {
        let segs = dash_polyline(
            &[Point::new(0.0, 0.0), Point::new(40.0, 0.0)],
            false,
            dash,
            offset,
        );
        assert!(
            segs.len() <= 64,
            "unexpected segment explosion: {}",
            segs.len()
        );
    }
}
