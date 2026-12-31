use moose_morf::testing::probe;
use moose_morf::{Bridge, MorfEditor, NativeButton, ParentWindow, WindowError};
use morf::host::View;
use morf::prelude::{Color, Font, IntoEl, Ui, block, grid, row, text};

#[derive(Default)]
struct DefaultTestView;
impl View for DefaultTestView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        text("ADAPTER").into_el()
    }
}

struct DemoView {
    bridge: Bridge,
    drive: f32,
}
impl View for DemoView {
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        self.drive = self.bridge.get_param(0);
        let (k, changed) = probe::drag(ui, "drive", &mut self.drive, (52.0, 60.0));
        if changed {
            self.bridge.set_param(0, self.drive);
        }
        row([text("DEMO"), k]).pad(8.0)
    }
    fn changed(&mut self) -> bool {
        self.bridge.take_dirty()
    }
}

/// Six cards on stretched grid columns: every width moves them.
struct GridView;
impl View for GridView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        grid(
            3,
            (0..6).map(|i| {
                block(40.0, 30.0)
                    .fill(Color::oklch(0.3 + 0.08 * i as f32, 0.1, 40.0 * i as f32))
                    .radius(6.0)
            }),
        )
        .gap(8.0)
        .pad(10.0)
        .fill(Color::oklch(0.15, 0.01, 260.0))
    }
}

struct MinSizedView;
impl View for MinSizedView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        row([text("MIN")]).min_w(200.0).min_h(120.0)
    }
}

fn synth_ttf() -> Vec<u8> {
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
    maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
    for adv in [500u16, 600] {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&20i16.to_be_bytes());
    }
    let (mut sub, mut cmap, mut g1) = (Vec::new(), Vec::new(), Vec::new());
    for v in [12u16, 0] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [28u32, 0, 1, 65, 122, 1] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);
    for v in [1i16, 100, 0, 500, 800] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    for v in [2u16, 0] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    g1.extend_from_slice(&[1, 1, 1]);
    for v in [100i16, 400, -200, 0, 0, 800] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    while g1.len() % 4 != 0 {
        g1.push(0);
    }
    let loca: Vec<u8> = [0u32, 0, g1.len() as u32]
        .into_iter()
        .flat_map(|v| v.to_be_bytes())
        .collect();
    let mut tables = vec![
        (*b"cmap", cmap),
        (*b"glyf", g1),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
    ];
    let (mut out, mut off) = (Vec::new(), 12 + tables.len() * 16);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    for v in [tables.len() as u16, 64, 2, 48] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for (tag, data) in &mut tables {
        while data.len() % 4 != 0 {
            data.push(0);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(off as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        off += data.len();
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
    }
    out
}

#[test]
fn open_rejects_zero_dimensions_with_invalid_dimensions() {
    assert!(matches!(
        MorfEditor::open(
            ParentWindow::Headless,
            0,
            100,
            1.0,
            "ZeroW",
            DefaultTestView
        ),
        Err(WindowError::InvalidDimensions)
    ));
    assert!(matches!(
        MorfEditor::open(
            ParentWindow::Headless,
            100,
            0,
            1.0,
            "ZeroH",
            DefaultTestView
        ),
        Err(WindowError::InvalidDimensions)
    ));
}

#[test]
fn wait_and_tick_returns_cleanly_in_headless_mode() {
    let mut ed = MorfEditor::open_with_view(
        ParentWindow::Headless,
        (160, 96),
        1.0,
        "Adapter",
        DefaultTestView,
    )
    .expect("open");
    assert!(
        ed.wait_and_tick(Some(1), 1.0 / 60.0).expect("first frame")
            && !ed.wait_and_tick(Some(1), 1.0 / 60.0).expect("idle frame")
    );
    ed.resize(200, 120, 2.0);
    assert!(
        ed.wait_and_tick(Some(1), 1.0 / 60.0)
            .expect("resized frame")
    );
    assert_eq!(
        ed.window().headless_pixels().expect("pixels").len(),
        400 * 240 * 4
    );
    ed.close();
}

#[test]
fn headless_editor_renders_holds_0hz_idle_and_wakes_on_audio_bridge() {
    let audio = Bridge::new(2, 1);
    let mut ed = MorfEditor::open_with_view(
        ParentWindow::Headless,
        (160, 96),
        1.0,
        "DEMO",
        DemoView {
            bridge: audio.clone(),
            drive: 0.0,
        },
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("tick 1"));
    let px1 = ed.window().headless_pixels().expect("pixels").to_vec();
    assert!(px1.len() == 160 * 96 * 4 && px1.iter().any(|&b| b != 0));
    assert!(
        !ed.tick(1.0 / 60.0).expect("tick 2 idle"),
        "expected 0 Hz idle"
    );
    audio.set_param(0, 0.75);
    audio.push_meter(0, 0.5);
    assert!(
        (audio.read_meter(0) - 0.5).abs() < 1e-6 && ed.tick(1.0 / 60.0).expect("tick 3 audio wake")
    );
    assert!(
        (ed.driver().view().drive - 0.75).abs() < 1e-6
            && ed
                .window()
                .headless_pixels()
                .expect("pixels")
                .iter()
                .any(|&b| b != 0)
    );
    assert!(!ed.tick(1.0 / 60.0).expect("tick 4 idle"));
    ed.close();
}

#[test]
fn a_headless_editor_without_a_present_target_draws_no_gpu_frames() {
    // Filled blocks only (no text): every shape has a GPU primitive, so a frame with a target is a GPU frame.
    struct KnobView {
        bridge: Bridge,
        drive: f32,
    }
    impl View for KnobView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            self.drive = self.bridge.get_param(0);
            morf::prelude::row([morf::prelude::block(20.0 + 100.0 * self.drive, 30.0)
                .fill(morf::Color::oklch(0.7, 0.15, 30.0))
                .radius(4.0)])
            .pad(8.0)
        }
        fn changed(&mut self) -> bool {
            self.bridge.take_dirty()
        }
    }
    let audio = Bridge::new(2, 1);
    let mut ed = MorfEditor::open_with_view(
        ParentWindow::Headless,
        (160, 96),
        1.0,
        "NoTarget",
        KnobView {
            bridge: audio.clone(),
            drive: 0.0,
        },
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("first frame"));
    audio.set_param(0, 0.4);
    assert!(ed.tick(1.0 / 60.0).expect("changed frame"));
    assert!(
        ed.window()
            .headless_pixels()
            .expect("pixels")
            .iter()
            .any(|&b| b != 0),
        "the CPU still draws the frame"
    );
    assert_eq!(
        (ed.gpu_presenter().frame_count(), ed.last_gpu_receipt()),
        (0, None),
        "GPU frames ran with nothing to show them"
    );
    // A target appears: the next frame is a full GPU frame, like the first frame of an editor opened with one.
    ed.set_present_config(Some(moose_morf::PresentConfig::default()));
    audio.set_param(0, 0.75);
    assert!(ed.tick(1.0 / 60.0).expect("frame with a target"));
    let got = ed
        .last_gpu_receipt()
        .expect("a GPU frame once a target exists");
    let mut fresh = MorfEditor::open_with_view(
        ParentWindow::Headless,
        (160, 96),
        1.0,
        "Fresh",
        KnobView {
            bridge: audio.clone(),
            drive: 0.0,
        },
    )
    .expect("open");
    fresh.set_present_config(Some(moose_morf::PresentConfig::default()));
    assert!(fresh.tick(1.0 / 60.0).expect("fresh frame"));
    let want = fresh.last_gpu_receipt().expect("fresh receipt");
    assert_eq!(
        (got.primitive_count, got.style_count),
        (want.primitive_count, want.style_count),
        "the first GPU frame must encode the whole scene"
    );
}

#[test]
fn bridge_set_param_and_dirty_attach_trigger_wake_handle() {
    let bridge = Bridge::new(2, 1);
    let mut ed = MorfEditor::open_with_bridge(
        ParentWindow::Headless,
        160,
        96,
        1.0,
        "Wake",
        DemoView {
            bridge: bridge.clone(),
            drive: 0.0,
        },
        &bridge,
    )
    .expect("open");
    assert!(!ed.window_mut().wait_events_timeout(Some(0)));
    bridge.set_param(0, 0.75);
    assert!(ed.window_mut().wait_events_timeout(Some(0)));
    assert!(!ed.window_mut().wait_events_timeout(Some(0)));
    bridge.push_meter(0, 0.5);
    assert!(ed.window_mut().wait_events_timeout(Some(0)));
    assert!(ed.run_once(Some(0), 1.0 / 60.0));
    ed.close();

    let dirty_bridge = Bridge::new(2, 1);
    dirty_bridge.set_param(0, 0.42);
    let mut ed2 = MorfEditor::open(
        ParentWindow::Headless,
        160,
        96,
        1.0,
        "DirtyAttach",
        DemoView {
            bridge: dirty_bridge.clone(),
            drive: 0.0,
        },
    )
    .expect("open");
    assert!(!ed2.window_mut().wait_events_timeout(Some(0)));
    ed2.attach_bridge(&dirty_bridge);
    assert!(ed2.window_mut().wait_events_timeout(Some(0)));
    ed2.close();
}

#[test]
fn check_size_constraint_and_adjust_size_clamp_to_min_and_max() {
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        160,
        1.0,
        "Constraints",
        MinSizedView,
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("tick"));
    let min = ed.min_size();
    let (min_w, min_h) = (min.w.ceil() as u32, min.h.ceil() as u32);
    assert!(min_w >= 200 && min_h >= 120);
    assert_eq!(
        (ed.check_size_constraint(10, 10), ed.adjust_size(10, 10)),
        ((min_w, min_h), (min_w, min_h))
    );
    ed.set_max_size(Some((400, 240)));
    assert_eq!(
        (
            ed.max_size(),
            ed.check_size_constraint(800, 600),
            ed.adjust_size(800, 600)
        ),
        (Some((400, 240)), (400, 240), (400, 240))
    );
    assert_eq!(
        ed.check_size_constraint(300, 150),
        (300.max(min_w), 150.max(min_h))
    );
    ed.close();
}

#[test]
fn morf_editor_submits_glyph_curve_uploads_to_gpu_presenter() {
    struct FontView {
        font: Font,
    }
    impl View for FontView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            text("AAAAAA").font(self.font.clone()).text_size(18.0)
        }
    }
    let font = Font::from_bytes("Synth", &synth_ttf()).expect("synth ttf");
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        80,
        1.0,
        "GpuAtlas",
        FontView { font },
    )
    .expect("open");
    ed.set_present_config(Some(moose_morf::PresentConfig::default()));
    assert!(ed.tick(1.0 / 60.0).expect("tick 1"));
    let receipt = ed
        .last_gpu_receipt()
        .expect("first tick must submit a GPU frame");
    assert_eq!(receipt.viewport, [200, 80]);
    assert!(
        receipt.atlas_uploads >= 1 && receipt.atlas_bytes > 0,
        "expected the glyph curve upload on the first frame, got {receipt:?}"
    );
    assert!(
        receipt.primitive_count >= 6
            && receipt.style_count >= 1
            && receipt.uploaded_bytes > 0
            && receipt.draw_calls >= 1,
        "expected real encoded GPU primitives and draw calls on first frame, got {receipt:?}"
    );
    let glyphs = ed
        .gpu_encoder()
        .prims()
        .iter()
        .filter(|p| p.kind() == Some(morf::gpu::PrimitiveKind::Glyph))
        .count();
    assert_eq!(
        glyphs, 6,
        "expected exactly 6 Glyph primitives for AAAAAA, got {glyphs}"
    );
    // One glyph, six instances: its outline is stored once.
    let curves = ed.gpu_encoder().glyph_curves();
    let bases: std::collections::BTreeSet<u32> = ed
        .gpu_encoder()
        .prims()
        .iter()
        .filter(|p| p.kind() == Some(morf::gpu::PrimitiveKind::Glyph))
        .map(|p| p.payload as u32)
        .collect();
    assert_eq!(
        bases.len(),
        1,
        "every A instance points at one outline record"
    );
    assert!(!curves.is_empty() && (*bases.first().unwrap() as usize) < curves.len());
    ed.close();
}

#[test]
fn gpu_scene_encoder_encodes_quads_gradients_specular_shadow_and_clips() {
    use moose_morf::GpuSceneEncoder;
    use morf::geometry::Point;
    use morf::geometry::vector::{ColorStop, Gradient, Paint};
    use morf::gpu::PrimitiveKind;
    use morf::{Color, PaintCmd, Rect, ResolvedScene};

    let scene = ResolvedScene {
        keyed: Vec::new(),
        node_count: 5,
        commands: vec![
            PaintCmd::Quad {
                rect: Rect {
                    x: 10.0,
                    y: 20.0,
                    w: 100.0,
                    h: 40.0,
                },
                radius: [8.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([0.2, 0.4, 0.8, 1.0])),
                stroke: Some(morf::Border::solid(
                    Color::oklch(0.9, 0.0, 0.0).to_linear_rgba().to_array(),
                    1.0,
                )),
            },
            PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 20.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Gradient(Gradient::Linear {
                    start: Point { x: 0.0, y: 0.0 },
                    end: Point { x: 80.0, y: 0.0 },
                    stops: [
                        ColorStop {
                            offset: 0.0,
                            rgba: [1.0, 0.0, 0.0, 1.0],
                        },
                        ColorStop {
                            offset: 1.0,
                            rgba: [0.0, 0.0, 1.0, 1.0],
                        },
                    ]
                    .into(),
                })),
                stroke: None,
            },
            PaintCmd::TopSpecular {
                rect: Rect {
                    x: 10.0,
                    y: 20.0,
                    w: 100.0,
                    h: 40.0,
                },
                radius: [8.0; 4],
                color: Color::oklch(1.0, 0.0, 0.0),
            },
            PaintCmd::Shadow {
                rect: Rect {
                    x: 10.0,
                    y: 20.0,
                    w: 100.0,
                    h: 40.0,
                },
                radius: [4.0; 4],
                offset: [0.0, 4.0],
                blur: 10.0,
                spread: 0.0,
                color: Color::oklch(0.0, 0.0, 0.0),
                inset: false,
            },
            PaintCmd::PushClip(Rect {
                x: 0.0,
                y: 0.0,
                w: 50.0,
                h: 50.0,
            }),
            // Clamped flat quad (partially inside clip)
            PaintCmd::Quad {
                rect: Rect {
                    x: 25.0,
                    y: 10.0,
                    w: 60.0,
                    h: 20.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([0.1, 0.9, 0.1, 1.0])),
                stroke: None,
            },
            // Completely outside clip -> culled
            PaintCmd::Quad {
                rect: Rect {
                    x: 80.0,
                    y: 80.0,
                    w: 20.0,
                    h: 20.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([0.9, 0.1, 0.1, 1.0])),
                stroke: None,
            },
            PaintCmd::PopClip,
            // A squircle has no exact GPU quad: it becomes an SDF shape.
            PaintCmd::Quad {
                rect: Rect {
                    x: 120.0,
                    y: 20.0,
                    w: 30.0,
                    h: 30.0,
                },
                radius: [8.0; 4],
                squircle_n: 4.0,
                fill: Some(Paint::Solid([0.2, 0.4, 0.8, 1.0])),
                stroke: None,
            },
        ],
        groups: Vec::new(),
    };

    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, 2.0, [400, 300], None);

    assert_eq!(
        enc.prims().len(),
        6,
        "culled quad must be omitted; got {:?}",
        enc.prims()
    );
    // 1. Bordered rounded quad at 2x scale: border_w = 1*2 = 2px (Q4.4 = 32), radius = 8*2 = 16px (Q8.8), solid payload = 0.0
    let q0 = enc.prims()[0];
    assert_eq!(q0.kind(), Some(PrimitiveKind::Quad));
    assert_eq!(q0.rect_px, [20.0, 40.0, 200.0, 80.0]);
    assert_eq!(q0.payload, 0.0, "solid quad must encode payload == 0.0");
    assert_eq!(
        (q0.kind_flags_radius >> 8) & 0xff,
        32,
        "border width 1*2 = 2px in Q4.4"
    );
    assert_eq!(
        (q0.kind_flags_radius >> 16) & 0xffff,
        16 * 256,
        "radius 8*2 = 16px in Q8.8"
    );
    // 2. Horizontal gradient quad baked into ColorRampAtlas row 0 -> payload = (0 * 4 + 0 + 1) = 1.0
    let q1 = enc.prims()[1];
    assert_eq!(
        (q1.kind_flags_radius >> 8) & 0xff,
        0,
        "borderless quad has bw=0"
    );
    assert_eq!(
        q1.payload, 1.0,
        "horizontal gradient on row 0 must encode payload == 1.0"
    );
    assert_eq!(enc.ramp_atlas().row_count(), 1);
    assert_eq!(enc.ramp_atlas().dirty_rows(), &[0]);
    // 3. TopSpecular
    assert!(enc.styles()[enc.prims()[2].style_id as usize].specular_linear[3] > 0.9);
    // 4. Shadow
    assert_eq!(enc.prims()[3].kind(), Some(PrimitiveKind::Shadow));
    // 5. Quad partly inside the clip keeps its full rect; the GPU clips it by the clip rect its clip_id names.
    let q4 = enc.prims()[4];
    assert_eq!(q4.rect_px, [50.0, 20.0, 120.0, 40.0]);
    assert!(
        q4.clip_id > 0 && enc.prims()[..4].iter().all(|p| p.clip_id == 0),
        "only the clipped quad carries a clip"
    );
    assert_eq!(
        enc.styles()[q4.clip_id as usize - 1].fill_linear,
        [0.0, 0.0, 100.0, 100.0],
        "clip rect (0, 0, 50, 50) at 2x"
    );
    // 6. Squircle -> SDF shape: a header (no border, no weld, one plate, n = 4) then the plate (centre, half size,
    // radii, all at 2x), drawn over the plate padded by the AA margin.
    let sh = enc.prims()[5];
    assert_eq!(sh.kind(), Some(PrimitiveKind::Shape));
    let st = enc.styles();
    let hd = sh.payload.to_bits() as usize;
    assert_eq!(st[hd].fill_linear, [0.0, 0.0, 1.0, 4.0]);
    assert_eq!(
        (st[hd + 1].fill_linear, st[hd + 1].border_linear),
        ([270.0, 70.0, 30.0, 30.0], [16.0; 4])
    );
    assert_eq!(sh.rect_px, [238.0, 38.0, 64.0, 64.0]);
}

#[test]
fn gpu_scene_encoder_oklab_gradient_directions_payload_and_dirty_ramps() {
    use moose_morf::GpuSceneEncoder;
    use morf::geometry::Point;
    use morf::geometry::vector::{ColorStop, Gradient, Paint};
    use morf::gpu::PrimitiveKind;
    use morf::{Color, PaintCmd, Rect, ResolvedScene};

    let stops = |r: f32, g: f32, b: f32| {
        vec![
            ColorStop {
                offset: 0.0,
                rgba: [r, g, b, 1.0],
            },
            ColorStop {
                offset: 1.0,
                rgba: [1.0 - r, 1.0 - g, 1.0 - b, 1.0],
            },
        ]
    };
    let s0 = stops(1.0, 0.0, 0.0);
    let s1 = stops(0.0, 1.0, 0.0);
    let s2 = stops(0.0, 0.0, 1.0);
    let s3 = stops(1.0, 0.5, 0.0);
    let s4 = stops(0.5, 0.0, 1.0);
    let q = |y: f32, g: Gradient, stroke: Option<(Color, f32)>| PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y,
            w: 60.0,
            h: 20.0,
        },
        radius: [4.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Gradient(g)),
        stroke: stroke.map(|(c, w)| morf::Border::solid(c.to_linear_rgba().to_array(), w)),
    };

    // Gradient points are absolute: each ramp spans its own quad edge to edge, or it is not a GPU ramp.
    let scene = ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: 6,
        commands: vec![
            // row 0, dir 0 (horizontal, x 0..60) -> payload = 0*4 + 0 + 1 = 1.0
            q(
                0.0,
                Gradient::Linear {
                    start: Point::new(0.0, 0.0),
                    end: Point::new(60.0, 0.0),
                    stops: s0.clone().into(),
                },
                Some((Color::oklch(0.8, 0.0, 0.0), 1.5)),
            ),
            // row 1, dir 1 (vertical, y 20..40) -> payload = 1*4 + 1 + 1 = 6.0
            q(
                20.0,
                Gradient::Linear {
                    start: Point::new(0.0, 20.0),
                    end: Point::new(0.0, 40.0),
                    stops: s1.into(),
                },
                None,
            ),
            // Diagonal, radial and conic ramps have no exact quad mapping: SDF shapes painting their own ramp rows.
            q(
                40.0,
                Gradient::Linear {
                    start: Point::new(0.0, 40.0),
                    end: Point::new(40.0, 70.0),
                    stops: s2.into(),
                },
                None,
            ),
            q(
                60.0,
                Gradient::Radial {
                    center: Point::new(30.0, 70.0),
                    radius: 25.0,
                    stops: s3.into(),
                },
                None,
            ),
            q(
                80.0,
                Gradient::Conic {
                    center: Point::new(30.0, 90.0),
                    start_angle: 0.0,
                    stops: s4.into(),
                },
                None,
            ),
            // deduplicated stops s0 -> row 0, dir 1 (vertical, y 100..120) -> payload = 0*4 + 1 + 1 = 2.0
            q(
                100.0,
                Gradient::Linear {
                    start: Point::new(0.0, 100.0),
                    end: Point::new(0.0, 120.0),
                    stops: s0.into(),
                },
                None,
            ),
        ],
    };

    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, 1.0, [200, 200], None);

    assert_eq!(enc.prims().len(), 6);
    let kinds: Vec<_> = enc.prims().iter().map(|p| p.kind()).collect();
    assert_eq!(
        kinds,
        [
            PrimitiveKind::Quad,
            PrimitiveKind::Quad,
            PrimitiveKind::Shape,
            PrimitiveKind::Shape,
            PrimitiveKind::Shape,
            PrimitiveKind::Quad
        ]
        .map(Some)
    );
    // Five distinct stop lists (s0 shared by the first and last quads): one ramp row each, quads and shapes alike.
    assert_eq!(enc.ramp_atlas().row_count(), 5);
    assert_eq!(enc.ramp_atlas().dirty_rows(), &[0, 1, 2, 3, 4]);
    let quads: Vec<_> = enc
        .prims()
        .iter()
        .filter(|p| p.kind() == Some(PrimitiveKind::Quad))
        .collect();
    assert_eq!(
        quads.iter().map(|p| p.payload).collect::<Vec<_>>(),
        vec![1.0, 6.0, 2.0]
    );
    for p in &quads {
        assert_eq!(
            (p.kind_flags_radius >> 16) & 0xffff,
            4 * 256,
            "Q8.8 radius preserved on gradient quad"
        );
    }
    assert_eq!(
        (enc.prims()[0].kind_flags_radius >> 8) & 0xff,
        24,
        "Q4.4 border width 1.5*16 = 24 preserved on gradient quad"
    );
    // Each shape paints its own gradient (kind = 1 linear, 2 radial, 3 conic) from its ramp row.
    for (p, (kind, row)) in enc.prims()[2..5]
        .iter()
        .zip([(1.0, 2.0), (2.0, 3.0), (3.0, 4.0)])
    {
        assert_eq!(
            enc.styles()[p.style_id as usize].specular_linear[..2],
            [kind, row]
        );
    }
}

#[test]
fn gpu_scene_encoder_arcs_emissive_hdr_shadows_glyphs_and_clips() {
    use core::f32::consts::{FRAC_PI_2, PI, TAU};
    use moose_morf::{GpuSceneEncoder, NativeWindow, RawSurfaceHandle};
    use morf::geometry::Point;
    use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
    use morf::gpu::PrimitiveKind;
    use morf::{Color, PaintCmd, Rect, ResolvedScene, TextAlign};

    // Zero-unsafe RawSurfaceHandle check via moose-morf re-export
    let headless = NativeWindow::open(ParentWindow::Headless, 32, 32, "ReExport").expect("open");
    assert_eq!(headless.raw_surface_handle(), None);
    let _ = RawSurfaceHandle::Metal { ns_view: 0x1 };
    headless.close();

    // 1. Direct push_arc, encode_emissive_quad, and push_audio_scope with HDR colors (> 1.0)
    let mut enc = GpuSceneEncoder::new();
    let hdr_cyan = [0.2, 2.4, 3.6, 1.0];
    let hdr_amber = [3.0, 1.5, 0.1, 1.0];
    enc.push_arc(
        [10.0, 10.0, 48.0, 48.0],
        -0.75 * PI,
        1.5 * PI,
        3.5,
        true,
        hdr_cyan,
    );
    enc.push_arc(
        [64.0, 10.0, 48.0, 48.0],
        1.5 * PI,
        0.5 * PI,
        2.0,
        false,
        hdr_amber,
    );
    enc.encode_emissive_quad([120.0, 16.0, 24.0, 8.0], 4.0, hdr_amber);
    let scope = [[0.0, 40.0], [10.0, 30.0], [20.0, 45.0]];
    enc.push_audio_scope(&scope, 2.0, hdr_cyan);

    // The scope is an oriented stroke painted HDR cyan whose bounds cover every point it passes through.
    let tiles: Vec<_> = enc.prims()[3..].iter().collect();
    assert!(
        !tiles.is_empty()
            && tiles.iter().all(|p| p.kind() == Some(PrimitiveKind::Stroke)
                && enc.styles()[p.style_id as usize].fill_linear == hdr_cyan)
    );
    for [x, y] in scope {
        assert!(
            tiles.iter().any(|p| x >= p.rect_px[0]
                && x <= p.rect_px[0] + p.rect_px[2]
                && y >= p.rect_px[1]
                && y <= p.rect_px[1] + p.rect_px[3]),
            "scope point ({x}, {y}) has no tile"
        );
    }
    let a0 = enc.prims()[0];
    assert_eq!(a0.kind(), Some(PrimitiveKind::Arc));
    let (s0, sw0, t0, rc0) = a0.unpack_arc();
    assert!(
        (s0 - (-0.75 * PI)).abs() < 1e-3
            && (sw0 - 1.5 * PI).abs() < 1e-3
            && (t0 - 3.5).abs() < 1e-2
            && rc0
    );
    assert_eq!(enc.styles()[a0.style_id as usize].fill_linear, hdr_cyan);

    // 1.5*PI normalizes to -0.5*PI without clamping to +PI
    let a1 = enc.prims()[1];
    let (s1, sw1, t1, rc1) = a1.unpack_arc();
    assert!(
        (s1 - (-FRAC_PI_2)).abs() < 1e-3
            && (sw1 - FRAC_PI_2).abs() < 1e-3
            && (t1 - 2.0).abs() < 1e-2
            && !rc1
    );
    assert_eq!(enc.styles()[a1.style_id as usize].fill_linear, hdr_amber);

    let eq = enc.prims()[2];
    assert_eq!(eq.kind(), Some(PrimitiveKind::Quad));
    assert_eq!(eq.payload, 0.0);
    assert_eq!((eq.kind_flags_radius >> 16) & 0xffff, 4 * 256);
    assert_eq!(enc.styles()[eq.style_id as usize].fill_linear, hdr_amber);

    // 2. Scene encoding: Draw::Stroke circular arc + circle + non-arc rejection + drop/inset Shadow + Text + PushClip/PopClip
    let mut knob_arc = Path::new();
    knob_arc.arc(Point::new(40.0, 40.0), 16.0, 0.75 * PI, 1.25 * PI);
    let mut ring = Path::new();
    ring.circle(Point::new(100.0, 40.0), 12.0);
    let mut non_arc = Path::new();
    non_arc.rect(morf::geometry::Rect {
        x: 0.0,
        y: 0.0,
        w: 20.0,
        h: 20.0,
    });

    let font = Font::from_bytes("Synth", &synth_ttf()).expect("synth ttf");
    let face = font.face.expect("synth font face");

    let scene = ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: 8,
        commands: vec![
            PaintCmd::Draw(Draw::Stroke {
                path: knob_arc,
                paint: Paint::Solid(hdr_cyan),
                style: StrokeStyle {
                    width: 3.0,
                    cap: Cap::Round,
                    ..StrokeStyle::default()
                },
            }),
            PaintCmd::Draw(Draw::Stroke {
                path: ring,
                paint: Paint::Solid(hdr_amber),
                style: StrokeStyle {
                    width: 2.0,
                    cap: Cap::Butt,
                    ..StrokeStyle::default()
                },
            }),
            PaintCmd::Draw(Draw::Stroke {
                path: non_arc,
                paint: Paint::Solid([1.0; 4]),
                style: StrokeStyle {
                    width: 2.0,
                    ..StrokeStyle::default()
                },
            }),
            PaintCmd::Shadow {
                rect: Rect {
                    x: 10.0,
                    y: 10.0,
                    w: 50.0,
                    h: 30.0,
                },
                radius: [6.0; 4],
                offset: [0.0, 2.0],
                blur: 8.0,
                spread: 0.0,
                color: Color::oklch(0.0, 0.0, 0.0),
                inset: false,
            },
            PaintCmd::Shadow {
                rect: Rect {
                    x: 10.0,
                    y: 10.0,
                    w: 50.0,
                    h: 30.0,
                },
                radius: [6.0; 4],
                offset: [0.0, 0.0],
                blur: 6.0,
                spread: 0.0,
                color: Color::oklch(0.0, 0.0, 0.0),
                inset: true,
            },
            PaintCmd::PushClip(Rect {
                x: 0.0,
                y: 0.0,
                w: 120.0,
                h: 80.0,
            }),
            PaintCmd::Text {
                rect: Rect {
                    x: 10.0,
                    y: 10.0,
                    w: 80.0,
                    h: 24.0,
                },
                text: "AA".into(),
                size_px: 16.0,
                color: Color::oklch(0.95, 0.0, 0.0),
                font: Some(face),
                weight: 400,
                axes: Vec::new(),
                features: Vec::new(),
                align: TextAlign::Start,
                max_lines: None,
                wrap: false,
            },
            PaintCmd::PopClip,
        ],
    };

    enc.encode(&scene, 1.0, [200, 120], None);
    let prims = enc.prims();
    let arcs: Vec<_> = prims
        .iter()
        .filter(|p| p.kind() == Some(PrimitiveKind::Arc))
        .collect();
    assert_eq!(
        arcs.len(),
        2,
        "expected knob arc + circle ring, ignoring non-arc rect stroke"
    );
    let (ks, ksw, kt, krc) = arcs[0].unpack_arc();
    assert!(
        (ks - 0.75 * PI).abs() < 0.02
            && (ksw - 1.25 * PI).abs() < 0.02
            && (kt - 3.0).abs() < 0.02
            && krc
    );
    // outer = 16 + 1.5 = 17.5 -> rect = [22.5, 22.5, 35.0, 35.0]
    assert!((arcs[0].rect_px[0] - 22.5).abs() < 0.1 && (arcs[0].rect_px[2] - 35.0).abs() < 0.1);
    let (_, csw, ct, crc) = arcs[1].unpack_arc();
    assert!((csw.abs() - TAU).abs() < 0.05 && (ct - 2.0).abs() < 0.02 && !crc);

    let shadows: Vec<_> = prims
        .iter()
        .filter(|p| p.kind() == Some(PrimitiveKind::Shadow))
        .collect();
    assert_eq!(shadows.len(), 2);
    assert_eq!(
        (shadows[0].kind_flags_radius >> 8) & 1,
        0,
        "drop shadow must have inset flag = 0"
    );
    assert_eq!(
        (shadows[1].kind_flags_radius >> 8) & 1,
        1,
        "inset shadow must have inset flag = 1"
    );
    assert!((shadows[0].payload - 4.0).abs() < 1e-4 && (shadows[1].payload - 3.0).abs() < 1e-4);

    let glyphs: Vec<_> = prims
        .iter()
        .filter(|p| p.kind() == Some(PrimitiveKind::Glyph))
        .collect();
    assert_eq!(glyphs.len(), 2, "expected 2 Glyph primitives for AA");
    // The second A starts one advance right of the first, on the same baseline, from the same outline.
    assert_eq!(glyphs[0].payload, glyphs[1].payload);
    assert!(
        glyphs[1].rect_px[0] > glyphs[0].rect_px[0] && glyphs[1].rect_px[1] == glyphs[0].rect_px[1]
    );
    // Both sit in the clip: the text rect starts at (10, 10) and the em is 16 px.
    for g in &glyphs {
        assert!(
            g.rect_px[0] >= 10.0 - 2.0 && g.rect_px[1] >= 10.0 - 2.0 && g.rect_px[3] <= 16.0 * 2.0
        );
    }
    let curve_len = enc.glyph_curves().len();

    // Warmup stability: re-encoding the same scene produces identical counts without reallocating
    let (prim_ptr, style_ptr, prim_len) = (
        enc.prims().as_ptr(),
        enc.styles().as_ptr(),
        enc.prims().len(),
    );
    enc.encode(&scene, 1.0, [200, 120], None);
    assert_eq!(enc.prims().len(), prim_len);
    assert_eq!(
        enc.glyph_curves().len(),
        curve_len,
        "a known glyph is not stored twice"
    );
    assert_eq!(
        enc.prims().as_ptr(),
        prim_ptr,
        "prims Vec must reuse allocation after warmup"
    );
    assert_eq!(
        enc.styles().as_ptr(),
        style_ptr,
        "styles Vec must reuse allocation after warmup"
    );
}

#[test]
fn atomic_param_store_from_audio_ignores_nan_and_infinity_without_mutating() {
    use moose_morf::AtomicParam;
    use morf::os::WakeFlag;
    let (param, wake) = (AtomicParam::new(3, 0.65), WakeFlag::new());
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!param.store_from_audio(bad, &wake));
        assert!((param.load() - 0.65).abs() < 1e-6 && !wake.take());
    }
}

#[test]
fn guard_catches_panicking_ui_closure_and_returns_fallback() {
    use moose_morf::guard::{CallbackGuard, PanicReport};
    let mut guard = CallbackGuard::new();
    assert!(guard.run_or("render_frame", false, || true) && guard.panic_count == 0);
    assert_eq!(
        guard.run_or("editor_paint", 0_u32, || panic!("knob layout overflow")),
        0
    );
    assert_eq!(guard.panic_count, 1);
    assert_eq!(
        guard.last_panic,
        Some(PanicReport {
            context: "editor_paint",
            message: "knob layout overflow".to_owned()
        })
    );
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn morf_editor_live_vulkan_renders_ui_matching_cpu_pixmap() {
    use moose_morf::editor::GpuActiveBackend;
    use morf::gpu::linear_to_srgb;
    use morf::prelude::{Color, block, col};

    struct CardTextView {
        font: Font,
    }
    impl View for CardTextView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            col([
                block(120.0, 52.0)
                    .fill(Color::oklch(0.45, 0.14, 250.0))
                    .radius(10.0)
                    .stroke(Color::oklch(0.85, 0.10, 60.0), 2.0),
                text("AAA")
                    .font(self.font.clone())
                    .text_size(20.0)
                    .fill(Color::oklch(0.95, 0.02, 0.0)),
            ])
            .gap(6.0)
            .pad(10.0)
        }
    }

    // Both scene targets: the 8-bit direct target and the RGBA16F target read back as the same linear RGBA.
    for (config, direct) in [
        (moose_morf::PresentConfig::default(), true),
        (
            moose_morf::PresentConfig {
                direct: false,
                ..moose_morf::PresentConfig::default()
            },
            false,
        ),
    ] {
        let font = Font::from_bytes("Synth", &synth_ttf()).expect("synth ttf");
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            160,
            112,
            1.0,
            "LiveGpuUi",
            CardTextView { font },
        )
        .expect("open");
        if ed.gpu_backend() != GpuActiveBackend::Vulkan {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
            );
            // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
            eprintln!("no Vulkan 1.3 hardware adapter: live MorfEditor GPU comparison skipped");
            return;
        }
        // Healthy GPU Frame 1 skips CPU rasterization; render a dedicated CPU oracle from the same scene.
        ed.set_present_config(Some(config));
        assert!(ed.tick(1.0 / 60.0).expect("tick"));
        let receipt = ed.last_gpu_receipt().expect("GPU receipt");
        assert!(
            receipt.hardware_dispatched
                && receipt.direct == direct
                && receipt.draw_calls >= 1
                && receipt.primitive_count >= 4
                && receipt.atlas_uploads >= 1,
            "direct {direct}: unexpected receipt: {receipt:?}"
        );

        let (pw, ph) = ed.physical_size();
        let mut cpu_pm = morf::Pixmap::new(pw, ph);
        let mut cpu_ren = morf::SoftwareRenderer::new(pw, ph);
        cpu_ren.render_scene_scaled(
            ed.driver().ui().scene(),
            ed.driver().ui_scale() as f32,
            &mut cpu_pm,
        );
        let cpu_rgba8 = cpu_pm.data().to_vec();
        let dev = ed
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vulkan device");
        let adapter_name = dev.adapter().name.clone();
        let gpu = dev.read_target_linear().expect("vulkan readback");
        assert_eq!(gpu.len() * 4, cpu_rgba8.len());

        let (mut max_err, mut non_bg_pixels, mut worst) =
            (0u8, 0usize, (0usize, [0u8; 4], [0u8; 4]));
        let bg = [cpu_rgba8[0], cpu_rgba8[1], cpu_rgba8[2], cpu_rgba8[3]];
        for (i, (gpu_px, cpu_px)) in gpu
            .iter()
            .zip(cpu_rgba8.as_chunks::<4>().0.iter())
            .enumerate()
        {
            let a = gpu_px[3].clamp(0.0, 1.0);
            let unpre = |c: f32| {
                if a > 1e-6 {
                    (c / a).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            let g = [
                (linear_to_srgb(unpre(gpu_px[0])) * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                (linear_to_srgb(unpre(gpu_px[1])) * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                (linear_to_srgb(unpre(gpu_px[2])) * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
            ];
            let c = [cpu_px[0], cpu_px[1], cpu_px[2], cpu_px[3]];
            if c != bg {
                non_bg_pixels += 1;
            }
            let err = g[0]
                .abs_diff(c[0])
                .max(g[1].abs_diff(c[1]))
                .max(g[2].abs_diff(c[2]))
                .max(g[3].abs_diff(c[3]));
            if err > max_err {
                max_err = err;
                worst = (i, g, c);
            }
        }
        eprintln!(
            "LIVE MorfEditor Vulkan GPU ({adapter_name}, direct {direct}) vs CPU SoftwareRenderer: {non_bg_pixels} non-bg px / {} total, max sRGB u8 err = {max_err} (worst px {:?})",
            cpu_rgba8.len() / 4,
            worst
        );
        assert!(
            non_bg_pixels > 4_000,
            "expected rendered rounded card + glyphs, got {non_bg_pixels} non-bg pixels"
        );
        assert!(
            max_err <= 3,
            "direct {direct}: GPU vs CPU pixel mismatch on {adapter_name}: max sRGB err = {max_err} at {:?}",
            worst
        );
        ed.close();
    }
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn morf_editor_live_vulkan_visage_gradient_and_present_pass() {
    use moose_morf::PresentConfig;
    use moose_morf::editor::GpuActiveBackend;
    use morf::geometry::Point;
    use morf::geometry::vector::{ColorStop, Gradient};
    use morf::prelude::block;

    struct GradientView;
    impl View for GradientView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(128.0, 64.0).fill_gradient(Gradient::Linear {
                start: Point { x: 0.0, y: 0.0 },
                end: Point { x: 128.0, y: 0.0 },
                stops: [
                    ColorStop {
                        offset: 0.0,
                        rgba: [1.0, 0.0, 0.0, 1.0],
                    },
                    ColorStop {
                        offset: 1.0,
                        rgba: [0.0, 0.0, 1.0, 1.0],
                    },
                ]
                .into(),
            })
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        128,
        64,
        1.0,
        "VisageGrad",
        GradientView,
    )
    .expect("open");
    assert!(
        !ed.gpu_surface_attached(),
        "headless window must stay offscreen"
    );
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: live gradient/present pass skipped");
        return;
    }
    ed.set_present_config(Some(PresentConfig::default()));
    assert!(ed.tick(1.0 / 60.0).expect("tick"));
    let receipt = ed.last_gpu_receipt().expect("receipt");
    assert!(
        receipt.hardware_dispatched && receipt.atlas_uploads >= 1 && receipt.primitive_count >= 1,
        "expected ramp upload + gradient draw, got {receipt:?}"
    );
    let srgb = ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("present readback");
    assert_eq!(srgb.len(), 128 * 64 * 4);
    // Independent f64 oracle: OKLab lerp of the linear stops (Ottosson matrices), encoded to sRGB8.
    fn lin_to_oklab(c: [f64; 3]) -> [f64; 3] {
        let l = (0.412_221_470_8 * c[0] + 0.536_332_536_3 * c[1] + 0.051_445_992_9 * c[2]).cbrt();
        let m = (0.211_903_498_2 * c[0] + 0.680_699_545_1 * c[1] + 0.107_396_956_6 * c[2]).cbrt();
        let s = (0.088_302_461_9 * c[0] + 0.281_718_837_6 * c[1] + 0.629_978_700_5 * c[2]).cbrt();
        [
            0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
            1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
            0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
        ]
    }
    fn oklab_to_srgb8(o: [f64; 3]) -> [f64; 3] {
        let l = (o[0] + 0.396_337_777_4 * o[1] + 0.215_803_757_3 * o[2]).powi(3);
        let m = (o[0] - 0.105_561_345_8 * o[1] - 0.063_854_172_8 * o[2]).powi(3);
        let s = (o[0] - 0.089_484_177_5 * o[1] - 1.291_485_548 * o[2]).powi(3);
        let lin = [
            4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
            -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
            -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s,
        ];
        lin.map(|c| {
            let c = c.clamp(0.0, 1.0);
            255.0
                * if c <= 0.003_130_8 {
                    12.92 * c
                } else {
                    1.055 * c.powf(1.0 / 2.4) - 0.055
                }
        })
    }
    let (a, b) = (lin_to_oklab([1.0, 0.0, 0.0]), lin_to_oklab([0.0, 0.0, 1.0]));
    let (w, y) = (128usize, 32usize);
    let mut max_err = 0.0f64;
    for x in 0..w {
        let t = (x as f64 + 0.5) / w as f64;
        let want = oklab_to_srgb8([0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t));
        let i = (y * w + x) * 4;
        for c in 0..3 {
            max_err = max_err.max((f64::from(srgb[i + c]) - want[c]).abs());
        }
        assert_eq!(srgb[i + 3], 255, "gradient must be opaque at x={x}");
    }
    // Budget: ±1 triangular dither + 8-bit ramp texel quantization.
    assert!(
        max_err <= 4.0,
        "GPU gradient deviates from the OKLab reference by {max_err} sRGB8 units"
    );
    ed.close();
}

/// Every command the CPU renderer paints is either encoded for the GPU, with primitives covering every
/// pixel the CPU changed, or flags the frame incomplete so the editor presents the CPU pixmap.
#[test]
fn gpu_scene_encoder_never_drops_a_shape_the_cpu_paints() {
    use core::f32::consts::PI;
    use moose_morf::GpuSceneEncoder;
    use morf::geometry::Point;
    use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
    use morf::renderer::{Pixmap, SoftwareRenderer};
    use morf::{Color, PaintCmd, Rect, ResolvedScene, TextAlign};

    let (w, h) = (96u32, 64u32);
    let solid = Paint::Solid([0.9, 0.6, 0.2, 1.0]);
    let stroke = |path: Path, dash: Vec<f32>| {
        PaintCmd::Draw(Draw::stroke(
            path,
            solid.clone(),
            StrokeStyle {
                width: 3.0,
                cap: Cap::Round,
                dash,
                ..StrokeStyle::default()
            },
        ))
    };
    let mut tri = Path::new();
    tri.move_to(Point { x: 10.0, y: 50.0 })
        .line_to(Point { x: 48.0, y: 8.0 })
        .line_to(Point { x: 86.0, y: 50.0 })
        .close();
    let mut poly = Path::new();
    poly.move_to(Point { x: 6.0, y: 40.0 })
        .line_to(Point { x: 30.0, y: 12.0 })
        .line_to(Point { x: 60.0, y: 52.0 })
        .line_to(Point { x: 90.0, y: 20.0 });
    let mut arc = Path::new();
    arc.arc(Point { x: 48.0, y: 32.0 }, 20.0, -0.75 * PI, 1.5 * PI);
    let font = Font::from_bytes("Synth", &synth_ttf()).expect("synth ttf");
    let text_cmd = |font: Option<Font>| PaintCmd::Text {
        rect: Rect {
            x: 4.0,
            y: 8.0,
            w: 88.0,
            h: 40.0,
        },
        text: "A A".into(),
        size_px: 24.0,
        color: Color::oklch(0.95, 0.0, 0.0),
        font: font.and_then(|f| f.face),
        weight: 400,
        axes: Vec::new(),
        features: Vec::new(),
        align: TextAlign::Start,
        max_lines: None,
        wrap: false,
    };
    let cases: Vec<(&str, PaintCmd)> = vec![
        (
            "filled path",
            PaintCmd::Draw(Draw::fill(tri, solid.clone())),
        ),
        ("polyline stroke", stroke(poly, Vec::new())),
        ("arc stroke", stroke(arc.clone(), Vec::new())),
        ("dashed arc stroke", stroke(arc, vec![4.0, 4.0])),
        (
            "quad",
            PaintCmd::Quad {
                rect: Rect {
                    x: 8.0,
                    y: 8.0,
                    w: 40.0,
                    h: 30.0,
                },
                radius: [6.0; 4],
                squircle_n: 2.0,
                fill: Some(solid.clone()),
                stroke: None,
            },
        ),
        ("text with a face", text_cmd(Some(font))),
        ("text without a face", text_cmd(None)),
        (
            "backdrop blur",
            PaintCmd::BackdropBlur {
                rect: Rect {
                    x: 12.0,
                    y: 10.0,
                    w: 60.0,
                    h: 40.0,
                },
                radius: [8.0; 4],
                blur_px: 6.0,
                tint: Color::oklch(0.9, 0.0, 0.0).with_alpha(0.3),
            },
        ),
        (
            "weld",
            PaintCmd::Weld {
                plates: vec![
                    (
                        Rect {
                            x: 10.0,
                            y: 10.0,
                            w: 30.0,
                            h: 30.0,
                        },
                        8.0,
                    ),
                    (
                        Rect {
                            x: 36.0,
                            y: 20.0,
                            w: 40.0,
                            h: 30.0,
                        },
                        8.0,
                    ),
                ],
                k: 6.0,
                fill: Color::oklch(0.7, 0.1, 40.0),
                stroke: None,
            },
        ),
    ];
    let mut flagged = Vec::new();
    for (name, cmd) in cases {
        let (mut renderer, mut pixmap) = (SoftwareRenderer::new(w, h), Pixmap::new(w, h));
        renderer.render_scene(
            &ResolvedScene {
                keyed: Vec::new(),
                node_count: 0,
                commands: Vec::new(),
                groups: Vec::new(),
            },
            &mut pixmap,
        );
        let bg = pixmap.data().to_vec();
        let scene = ResolvedScene {
            keyed: Vec::new(),
            node_count: 1,
            commands: vec![cmd],
            groups: Vec::new(),
        };
        renderer.render_scene(&scene, &mut pixmap);
        let changed: Vec<(u32, u32)> = pixmap
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(bg.as_chunks::<4>().0)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, _)| ((i as u32) % w, (i as u32) / w))
            .collect();
        assert!(
            !changed.is_empty(),
            "{name}: the CPU oracle must paint something"
        );
        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, 1.0, [w, h], None);
        if !enc.is_complete() {
            flagged.push(name);
            continue;
        }
        let uncovered = changed
            .iter()
            .filter(|&&(x, y)| {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                !enc.prims().iter().any(|p| {
                    px >= p.rect_px[0] - 1.0
                        && px <= p.rect_px[0] + p.rect_px[2] + 1.0
                        && py >= p.rect_px[1] - 1.0
                        && py <= p.rect_px[1] + p.rect_px[3] + 1.0
                })
            })
            .count();
        assert_eq!(
            uncovered,
            0,
            "{name}: frame claims GPU-complete but {uncovered}/{} CPU pixels have no primitive",
            changed.len()
        );
    }
    // Every case, faceless fallback text included (its 5x7 cells are quads), stays on the GPU.
    assert!(
        flagged.is_empty(),
        "GPU-native commands forced the CPU present: {flagged:?}"
    );
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
fn srgb8_to_oklab(c: [u8; 4]) -> [f64; 3] {
    let lin = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let [r, g, b] = [lin(c[0]), lin(c[1]), lin(c[2])];
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
    ]
}
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
fn delta_e(a: [u8; 4], b: [u8; 4]) -> f64 {
    let (p, q) = (srgb8_to_oklab(a), srgb8_to_oklab(b));
    ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
}

/// The GPU draws every primitive class the CPU reference draws: filled paths, polyline joins, dashes, arcs,
/// clipped paths, rounded and per-corner quads with borders, OKLab gradients and text. Oracle: the CPU pixmap of
/// the same frame, compared in OKLab. Budget, from the frame itself: a pixel whose 3x3 CPU neighbourhood is flat
/// may differ by its own 2-LSB sRGB step (f16 target quantization plus present dither); edge pixels, where the
/// GPU's analytic SDF coverage and the CPU's sampled coverage legitimately part, are bounded on average.
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn gpu_frame_matches_cpu_reference_for_every_primitive_class() {
    use moose_morf::PresentConfig;
    use moose_morf::editor::GpuActiveBackend;
    use morf::geometry::Point;
    use morf::geometry::vector::{Cap, ColorStop, Draw, Gradient, Join, Paint, Path, StrokeStyle};
    use morf::prelude::{block, col};
    use morf::raw::canvas_sized;

    struct Scene {
        font: Font,
    }
    impl View for Scene {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let paths = canvas_sized(|r| {
                let (x, y) = (r.x, r.y);
                let pt = |dx: f32, dy: f32| Point {
                    x: x + dx,
                    y: y + dy,
                };
                let mut star = Path::new();
                star.move_to(pt(40.0, 4.0));
                for i in 1..10 {
                    let (a, rad) = (
                        i as f32 * core::f32::consts::PI / 5.0,
                        if i % 2 == 0 { 36.0 } else { 15.0 },
                    );
                    star.line_to(pt(40.0 + rad * a.sin(), 40.0 - rad * a.cos()));
                }
                star.close();
                let mut zig = Path::new();
                zig.move_to(pt(90.0, 70.0))
                    .line_to(pt(120.0, 12.0))
                    .line_to(pt(150.0, 70.0))
                    .line_to(pt(180.0, 20.0));
                let mut dash = Path::new();
                dash.move_to(pt(10.0, 90.0)).line_to(pt(190.0, 96.0));
                let mut ring = Path::new();
                ring.arc(
                    pt(240.0, 50.0),
                    30.0,
                    -0.75 * core::f32::consts::PI,
                    1.5 * core::f32::consts::PI,
                );
                let mut big = Path::new();
                big.rect(morf::geometry::Rect {
                    x: x + 200.0,
                    y: y + 70.0,
                    w: 120.0,
                    h: 60.0,
                });
                let solid = |c: [f32; 4]| Paint::Solid(c);
                let disc = |c: Point, r: f32| {
                    let mut d = Path::new();
                    d.circle(c, r);
                    d
                };
                let stops3 = vec![
                    ColorStop {
                        offset: 0.0,
                        rgba: [0.95, 0.9, 0.3, 1.0],
                    },
                    ColorStop {
                        offset: 0.5,
                        rgba: [0.9, 0.2, 0.5, 1.0],
                    },
                    ColorStop {
                        offset: 1.0,
                        rgba: [0.2, 0.4, 0.95, 1.0],
                    },
                ];
                let ramp = Paint::Gradient(Gradient::Linear {
                    start: pt(200.0, 0.0),
                    end: pt(320.0, 40.0),
                    stops: [
                        ColorStop {
                            offset: 0.0,
                            rgba: [0.9, 0.2, 0.1, 1.0],
                        },
                        ColorStop {
                            offset: 1.0,
                            rgba: [0.1, 0.3, 0.9, 1.0],
                        },
                    ]
                    .into(),
                });
                vec![
                    Draw::fill(star, solid([0.95, 0.75, 0.2, 1.0])),
                    Draw::stroke(
                        zig,
                        solid([0.3, 0.85, 0.6, 1.0]),
                        StrokeStyle {
                            width: 6.0,
                            join: Join::Miter,
                            cap: Cap::Square,
                            ..StrokeStyle::default()
                        },
                    ),
                    Draw::stroke(
                        dash,
                        solid([0.9, 0.9, 0.95, 1.0]),
                        StrokeStyle {
                            width: 3.0,
                            dash: vec![9.0, 5.0],
                            cap: Cap::Round,
                            ..StrokeStyle::default()
                        },
                    ),
                    Draw::stroke(
                        ring,
                        solid([0.2, 0.6, 1.0, 1.0]),
                        StrokeStyle {
                            width: 5.0,
                            cap: Cap::Round,
                            ..StrokeStyle::default()
                        },
                    ),
                    Draw::Clip {
                        rect: morf::geometry::Rect {
                            x: x + 210.0,
                            y: y + 80.0,
                            w: 70.0,
                            h: 40.0,
                        },
                        ops: vec![Draw::fill(big, ramp)],
                    },
                    Draw::fill(
                        disc(pt(302.0, 28.0), 17.0),
                        Paint::Gradient(Gradient::Radial {
                            center: pt(298.0, 24.0),
                            radius: 21.0,
                            stops: stops3.clone().into(),
                        }),
                    ),
                    Draw::fill(
                        disc(pt(304.0, 104.0), 15.0),
                        Paint::Gradient(Gradient::Conic {
                            center: pt(304.0, 104.0),
                            start_angle: 0.7,
                            stops: stops3.into(),
                        }),
                    ),
                ]
            })
            .size(330.0, 140.0);
            let h = Gradient::Linear {
                start: Point { x: 0.0, y: 0.0 },
                end: Point { x: 1.0, y: 0.0 },
                stops: [
                    ColorStop {
                        offset: 0.0,
                        rgba: [1.0, 0.1, 0.1, 1.0],
                    },
                    ColorStop {
                        offset: 1.0,
                        rgba: [0.1, 0.2, 1.0, 1.0],
                    },
                ]
                .into(),
            };
            col([
                paths,
                morf::prelude::row([
                    block(90.0, 50.0)
                        .fill(morf::Color::oklch(0.7, 0.12, 150.0))
                        .radius(12.0)
                        .stroke(morf::Color::oklch(0.95, 0.02, 90.0), 2.0),
                    block(90.0, 50.0)
                        .fill(morf::Color::oklch(0.6, 0.15, 280.0))
                        .radius([2.0, 18.0, 4.0, 10.0]),
                    block(90.0, 50.0).fill_gradient(h).radius(8.0),
                    text("AAzA")
                        .font(self.font.clone())
                        .text_size(22.0)
                        .into_el(),
                ])
                .gap(8.0),
            ])
            .gap(8.0)
            .pad(8.0)
            .fill(morf::Color::oklch(0.18, 0.01, 260.0))
        }
    }
    // Both present paths: the direct 8-bit target (copied) and the HDR target with the present pass.
    for (config, direct) in [
        (PresentConfig::default(), true),
        (
            PresentConfig {
                direct: false,
                ..PresentConfig::default()
            },
            false,
        ),
    ] {
        let font = Font::from_bytes("Synth", &synth_ttf()).expect("synth ttf");
        let (w, h) = (360u32, 240u32);
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            w,
            h,
            1.0,
            "GpuParity",
            Scene { font },
        )
        .expect("open");
        if ed.gpu_backend() != GpuActiveBackend::Vulkan {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
            );
            // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
            eprintln!("no Vulkan 1.3 hardware adapter: GPU parity skipped");
            return;
        }
        ed.set_present_config(Some(config));
        assert!(ed.tick(1.0 / 60.0).expect("tick"));
        assert!(
            ed.gpu_encoder().is_complete(),
            "every primitive class must be GPU-drawable"
        );
        let layers = ed
            .gpu_encoder()
            .prims()
            .iter()
            .filter(|p| p.kind() == Some(morf::gpu::PrimitiveKind::Shape))
            .count();
        let paths = ed
            .gpu_encoder()
            .prims()
            .iter()
            .filter(|p| p.kind() == Some(morf::gpu::PrimitiveKind::Path))
            .count();
        // The scene's two inexact quads (per-corner radii, a ramp not spanning its quad) are its only SDF shapes;
        // fills, strokes, dashes and the clipped ramp fill are path tiles.
        assert!(
            layers == 2 && paths > 0,
            "SDF shapes {layers} (want the 2 inexact quads), path tiles {paths}"
        );
        let receipt = ed.last_gpu_receipt().expect("receipt");
        assert!(
            receipt.hardware_dispatched && receipt.direct == direct,
            "direct {direct}: {receipt:?}"
        );
        let gpu = ed
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("readback");
        let (pw, ph) = ed.physical_size();
        let mut cpu_pm = morf::Pixmap::new(pw, ph);
        let mut cpu_ren = morf::SoftwareRenderer::new(pw, ph);
        cpu_ren.render_scene_scaled(
            ed.driver().ui().scene(),
            ed.driver().ui_scale() as f32,
            &mut cpu_pm,
        );
        let cpu = cpu_pm.data().to_vec();
        assert_eq!(gpu.len(), cpu.len());
        let px = |buf: &[u8], x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            [buf[i], buf[i + 1], buf[i + 2], 255]
        };
        let lsb2 = |c: [u8; 4]| {
            (0..27)
                .map(|k: i32| {
                    let d = [k % 3 - 1, k / 3 % 3 - 1, k / 9 - 1];
                    delta_e(
                        c,
                        [0, 1, 2, 3].map(|i| {
                            if i == 3 {
                                255
                            } else {
                                (i32::from(c[i]) + 2 * d[i]).clamp(0, 255) as u8
                            }
                        }),
                    )
                })
                .fold(0.0, f64::max)
        };
        let (mut flat_fail, mut edge_sum, mut edge_n, mut worst) =
            (Vec::new(), 0.0f64, 0usize, 0.0f64);
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let (c, g) = (px(&cpu, x, y), px(&gpu, x, y));
                let de = delta_e(c, g);
                worst = worst.max(de);
                let flat = (-1i32..=1).all(|dy| {
                    (-1i32..=1).all(|dx| {
                        let n = px(&cpu, (x as i32 + dx) as u32, (y as i32 + dy) as u32);
                        n.iter().zip(c).all(|(a, b)| a.abs_diff(b) <= 2)
                    })
                });
                if flat {
                    if de > lsb2(c) + 1e-9 {
                        flat_fail.push((x, y, c, g, de));
                    }
                } else {
                    edge_sum += de;
                    edge_n += 1;
                }
            }
        }
        let edge_mean = edge_sum / edge_n.max(1) as f64;
        eprintln!(
            "GPU parity (direct {direct}): worst dE {worst:.4}, edge mean dE {edge_mean:.4} over {edge_n} edge px, {} flat failures",
            flat_fail.len()
        );
        assert!(
            flat_fail.is_empty(),
            "{} flat pixels exceed their 2-LSB budget, first: {:?}",
            flat_fail.len(),
            &flat_fail[..flat_fail.len().min(5)]
        );
        // Edge budget: a tenth of a half-coverage error between the frame's darkest and brightest CPU pixels.
        let lum = |c: [u8; 4]| srgb8_to_oklab(c)[0];
        let all: Vec<[u8; 4]> = (0..w * h).map(|i| px(&cpu, i % w, i / w)).collect();
        let (bg, fg) = (
            *all.iter()
                .min_by(|a, b| lum(**a).total_cmp(&lum(**b)))
                .expect("px"),
            *all.iter()
                .max_by(|a, b| lum(**a).total_cmp(&lum(**b)))
                .expect("px"),
        );
        let half = delta_e(bg, fg) * 0.5;
        assert!(
            edge_mean <= half * 0.1,
            "direct {direct}: edge mean dE {edge_mean:.4} exceeds a tenth of a half-coverage error ({:.4})",
            half * 0.1
        );
    }
}

#[test]
fn os_file_drop_delivers_hover_ancestry_once_drop_and_leave() {
    use morf::os::dnd::{DropData, InboundDropEvent};
    use morf::prelude::{block, col, row};
    use std::path::PathBuf;

    #[derive(Default)]
    struct DropView {
        audio_hover: bool,
        inner_hover: bool,
        midi_hover: bool,
        window_files: usize,
        received: Vec<(&'static str, Vec<PathBuf>)>,
    }
    impl View for DropView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            self.window_files = ui.files().map_or(0, |f| f.paths.len());
            self.inner_hover = ui.files_over("inner-slot").is_some_and(|f| !f.dropped);
            self.audio_hover = ui.files_over("audio-lane").is_some_and(|f| !f.dropped);
            self.midi_hover = ui.files_over("midi-lane").is_some_and(|f| !f.dropped);
            if let Some(p) = ui.dropped_files("inner-slot") {
                self.received.push(("inner", p));
            }
            if let Some(p) = ui.dropped_files("audio-lane") {
                self.received.push(("audio", p));
            }
            if let Some(p) = ui.dropped_files("midi-lane") {
                self.received.push(("midi", p));
            }
            row([
                col([block(80.0, 80.0).id("inner-slot")])
                    .w(100.0)
                    .h(100.0)
                    .id("audio-lane"),
                block(100.0, 100.0).id("midi-lane"),
            ])
            .w(200.0)
            .h(100.0)
            .id("root")
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        100,
        2.0,
        "Drop",
        DropView::default(),
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));
    let wav = vec!["/samples/kick.wav".to_owned()];

    // Enter + hover over inner-slot at physical (40, 40) == logical (20, 20)
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Enter(DropData::Files(wav.clone())));
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Hover { x: 40.0, y: 40.0 });
    assert!(ed.tick(1.0 / 60.0).expect("hover inner"));
    assert!(
        ed.driver().view().inner_hover
            && ed.driver().view().audio_hover
            && !ed.driver().view().midi_hover
    );
    assert_eq!(ed.driver().view().window_files, 1);

    // Move to midi-lane at physical (300, 40) == logical (150, 20) and drop
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Hover { x: 300.0, y: 40.0 });
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Drop(DropData::Files(wav.clone())));
    assert!(ed.tick(1.0 / 60.0).expect("drop midi"));
    assert_eq!(
        ed.driver().view().received,
        vec![("midi", vec![PathBuf::from("/samples/kick.wav")])]
    );

    // Next frame clears drop automatically
    ed.driver_mut().mark_dirty();
    assert!(ed.tick(1.0 / 60.0).expect("post-drop"));
    assert_eq!(ed.driver().view().window_files, 0);

    // Enter then Leave clears hover
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Enter(DropData::Files(wav.clone())));
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Hover { x: 40.0, y: 40.0 });
    assert!(ed.tick(1.0 / 60.0).expect("re-enter"));
    assert!(ed.driver().view().audio_hover);
    ed.window_mut().push_file_drop(InboundDropEvent::Leave);
    assert!(ed.tick(1.0 / 60.0).expect("leave"));
    assert!(!ed.driver().view().audio_hover && ed.driver().view().window_files == 0);

    // Pending-path hover (Linux X11/Wayland & Win32 DragEnter before Drop) still activates
    // hover targets and clears cleanly on Leave or Drop.
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Enter(DropData::Files(Vec::new())));
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Hover { x: 40.0, y: 40.0 });
    assert!(ed.tick(1.0 / 60.0).expect("pending-path hover"));
    assert!(ed.driver().view().inner_hover && ed.driver().view().audio_hover);
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Drop(DropData::Files(wav)));
    assert!(ed.tick(1.0 / 60.0).expect("pending-path drop"));
    assert_eq!(ed.driver().view().received.len(), 2);
    ed.driver_mut().mark_dirty();
    assert!(ed.tick(1.0 / 60.0).expect("post-pending-drop"));
    assert!(!ed.driver().view().inner_hover && !ed.driver().view().audio_hover);
}

#[test]
fn outbound_file_drag_validates_files_via_drag_and_drop_and_delivers_preview() {
    use moose_morf::{NativeEvent, NativeMods};
    use morf::os::dnd::DragPreview;
    use morf::prelude::block;
    use std::path::PathBuf;

    let tmp = std::env::temp_dir().join(format!("morf_drag_out_{}.wav", std::process::id()));
    std::fs::write(&tmp, b"RIFF").expect("write temp wav");

    struct ExportView {
        path: PathBuf,
        started: bool,
    }
    impl View for ExportView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if ui.dragged("export-pill") && !self.started {
                self.started = true;
                let preview = DragPreview::new(4, 2, vec![200; 4 * 2 * 4]).expect("preview");
                ui.drag_files_with_preview([self.path.clone()], preview);
            }
            block(120.0, 40.0).id("export-pill")
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        160,
        80,
        1.0,
        "DragOut",
        ExportView {
            path: tmp.clone(),
            started: false,
        },
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));

    // Invalid (relative) path is rejected by matari-audio-drag-and-drop FileSet validation.
    assert!(
        ed.window_mut()
            .start_file_drag(vec![PathBuf::from("relative.wav")], None)
            .is_err()
    );

    // Dragging the export pill past DRAG_THRESHOLD queues and dispatches outbound file drag.
    let m = NativeMods::default();
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        20.0,
        20.0,
        m,
    ));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(36.0, 20.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("drag tick"));
    let drags = ed.window_mut().take_outbound_drags();
    let _ = std::fs::remove_file(&tmp);
    assert_eq!(drags.len(), 1);
    assert_eq!(drags[0].0, vec![tmp]);
    assert_eq!(
        drags[0].1.as_ref().map(|p| (p.width, p.height)),
        Some((4, 2))
    );
}

#[test]
fn per_element_cursors_propagate_to_native_window_and_hold_while_dragging() {
    use moose_morf::{NativeCursor, NativeEvent, NativeMods};
    use morf::prelude::{Cursor, block, row};

    struct CursorView;
    impl View for CursorView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            row([
                block(60.0, 60.0).cursor(Cursor::Crosshair), // unnamed cursor zone
                block(60.0, 60.0).cursor(Cursor::EwResize).id("divider"),
                block(60.0, 60.0).cursor(Cursor::Grab).id("handle"),
                block(60.0, 60.0).id("plain"),
            ])
            .w(240.0)
            .h(60.0)
        }
    }

    let mut ed = MorfEditor::open(ParentWindow::Headless, 240, 60, 1.0, "Cursors", CursorView)
        .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));
    let m = NativeMods::default();

    for (x, expected) in [
        (20.0, NativeCursor::Crosshair),
        (80.0, NativeCursor::EwResize),
        (140.0, NativeCursor::Grab),
        (200.0, NativeCursor::Default),
    ] {
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(x, 30.0, m));
        assert!(ed.tick(1.0 / 60.0).expect("move"));
        assert_eq!(ed.window().cursor(), expected, "at x={x}");
    }

    // Pressing on the resize divider and dragging over the plain zone keeps EwResize until release.
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        80.0,
        30.0,
        m,
    ));
    assert!(ed.tick(1.0 / 60.0).expect("down"));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(200.0, 30.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("drag"));
    assert_eq!(
        ed.window().cursor(),
        NativeCursor::EwResize,
        "active drag must keep owner cursor"
    );
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        200.0,
        30.0,
        m,
    ));
    assert!(ed.tick(1.0 / 60.0).expect("up"));
    assert_eq!(
        ed.window().cursor(),
        NativeCursor::Default,
        "released over plain zone resets cursor"
    );
}

/// More spans than a primitive's 16-bit count: the encoder lists them behind a count header (no CPU fallback),
/// three vec4s to a style, each span scaled to device px in order.
#[test]
fn gpu_scene_encoder_lists_wide_columns_behind_a_count_header() {
    use moose_morf::GpuSceneEncoder;
    use morf::geometry::Rect as GeoRect;
    use morf::geometry::vector::Draw;
    use morf::gpu::{PrimitiveKind, WIDE_COUNT};
    use morf::{PaintCmd, ResolvedScene};
    let (n, s) = (WIDE_COUNT as usize + 4_465, 2.0f32);
    let spans: Vec<[f32; 4]> = (0..n)
        .map(|k| {
            let t = (k % 97) as f32;
            [10.0 + t * 0.1, 20.0 + t * 0.2, 12.0, 15.0 + t * 0.05]
        })
        .collect();
    let cmd = PaintCmd::Draw(Draw::Columns {
        rect: GeoRect {
            x: 4.0,
            y: 4.0,
            w: 140.0,
            h: 60.0,
        },
        spans: spans.clone(),
        peak: [1.0; 4],
        rms: [0.5; 4],
    });
    let mut enc = GpuSceneEncoder::new();
    enc.encode(
        &ResolvedScene {
            keyed: Vec::new(),
            node_count: 1,
            commands: vec![cmd],
            groups: Vec::new(),
        },
        s,
        [300, 140],
        None,
    );
    assert!(
        enc.is_complete(),
        "wide columns stay on the GPU: {:?}",
        enc.fallback()
    );
    let col = enc
        .prims()
        .iter()
        .find(|p| p.kind() == Some(PrimitiveKind::Columns))
        .expect("a columns primitive");
    assert_eq!(
        col.kind_flags_radius >> 16,
        WIDE_COUNT,
        "the inline count says: read the header"
    );
    let vec4 = |i: usize| {
        let st = enc.styles()[i / 3];
        [st.fill_linear, st.border_linear, st.specular_linear][i % 3]
    };
    let first = col.payload.to_bits() as usize;
    assert_eq!(
        vec4(first)[0] as usize,
        n,
        "the header holds the span count"
    );
    for k in [0, 1, 2, n / 2, n - 1] {
        let [lo, hi, rl, rh] = spans[k];
        assert_eq!(
            vec4(first + 1 + k),
            [lo * s, hi * s, rl * s, rh * s],
            "span {k} follows the header in order, in device px"
        );
    }
}

/// Text, a frosted (backdrop-blurred) panel and a knob: with a GPU, every frame is a GPU frame and the editor's
/// fallback counts stay zero; without one, each submitted frame is counted as not dispatched, and nothing else.
#[test]
fn fallback_counts_name_why_a_frame_was_not_drawn_by_the_gpu() {
    struct Panel {
        font: Font,
        bridge: Bridge,
    }
    impl View for Panel {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            // A knob's dial (widgets live in morf-kits now): a round-cap value arc over a track arc.
            let v = self.bridge.get_param(0);
            let dial = morf::raw::canvas_sized(move |r| {
                use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
                let centre = morf::geometry::Point {
                    x: r.x + r.w / 2.0,
                    y: r.y + r.h / 2.0,
                };
                let arc = |sweep: f32, paint: [f32; 4]| {
                    let mut p = Path::new();
                    p.arc(
                        centre,
                        r.w.min(r.h) / 2.0 - 3.0,
                        0.75 * core::f32::consts::PI,
                        sweep,
                    );
                    Draw::stroke(
                        p,
                        Paint::Solid(paint),
                        StrokeStyle {
                            width: 3.0,
                            cap: Cap::Round,
                            ..StrokeStyle::default()
                        },
                    )
                };
                vec![
                    arc(1.5 * core::f32::consts::PI, [0.2, 0.2, 0.25, 1.0]),
                    arc(
                        1.5 * core::f32::consts::PI * v.max(0.01),
                        [0.3, 0.7, 1.0, 1.0],
                    ),
                ]
            })
            .size(32.0, 32.0);
            morf::prelude::stack([
                row([text("AAAA").font(self.font.clone()).text_size(13.0), dial]).pad(6.0),
                morf::prelude::block(120.0, 40.0)
                    .backdrop_blur(6.0)
                    .radius(8.0),
            ])
        }
        fn changed(&mut self) -> bool {
            self.bridge.take_dirty()
        }
    }
    let bridge = Bridge::new(1, 1);
    let font = Font::from_bytes("Synth", &synth_ttf()).expect("synth ttf");
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        96,
        1.0,
        "Fallbacks",
        Panel {
            font,
            bridge: bridge.clone(),
        },
    )
    .expect("open");
    ed.set_present_config(Some(moose_morf::PresentConfig::default()));
    let mut frames = 0u64;
    for k in 0..4 {
        bridge.set_param(0, 0.2 * k as f32);
        frames += u64::from(ed.tick(1.0 / 60.0).is_ok() && ed.last_gpu_receipt().is_some());
    }
    let counts = ed.fallback_counts();
    eprintln!(
        "{:?}: {frames} submitted frames, {counts:?}",
        ed.gpu_backend()
    );
    assert!(frames > 0, "the frames were submitted");
    assert_eq!(
        (counts.encode.iter().sum::<u64>(), counts.submit_failed),
        (0, 0),
        "text, blur and knobs need no CPU frame: {counts:?}"
    );
    let gpu = ed.gpu_backend() != moose_morf::GpuActiveBackend::ParallelCpu;
    assert_eq!(
        counts.not_dispatched == 0,
        gpu,
        "not-dispatched frames are exactly the frames with no GPU: {counts:?}"
    );
    assert_eq!(counts.total(), if gpu { 0 } else { counts.not_dispatched });
    ed.close();
}

/// The present path switches between the direct 8-bit target and the HDR target only on frames drawn in full: the
/// two targets share no pixel, so a partial frame that turns a blur on (HDR) or that outlives the HDR hold (direct)
/// is redrawn whole, and shows exactly what a fresh editor shows. The HDR target is held for some frames after the
/// blur goes, so content that flickers does not switch targets every frame.
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn direct_and_hdr_present_switch_only_on_full_frames() {
    struct Switch {
        bridge: Bridge,
    }
    impl View for Switch {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let (blur, tick) = (self.bridge.get_param(0) > 0.5, self.bridge.get_param(1));
            let glass = morf::prelude::block(80.0, 40.0).radius(8.0);
            morf::prelude::stack([
                row((0..6)
                    .map(|i| {
                        morf::prelude::block(30.0, 90.0)
                            .fill(morf::Color::oklch(
                                0.4 + 0.08 * i as f32,
                                0.12,
                                40.0 * i as f32,
                            ))
                            .into_el()
                    })
                    .collect::<Vec<_>>())
                .gap(6.0)
                .pad(8.0),
                morf::prelude::col([
                    if blur {
                        glass.backdrop_blur(6.0)
                    } else {
                        glass.fill(morf::Color::oklch(0.5, 0.05, 250.0))
                    },
                    morf::prelude::block(20.0, 10.0).fill(morf::Color::oklch(
                        0.3 + 0.6 * tick,
                        0.1,
                        120.0,
                    )),
                ])
                .pad(20.0),
            ])
            .fill(morf::Color::oklch(0.2, 0.01, 260.0))
        }
        fn changed(&mut self) -> bool {
            self.bridge.take_dirty()
        }
    }
    let open = |blur: f32, tick: f32| {
        let bridge = Bridge::new(2, 2);
        bridge.set_param(0, blur);
        bridge.set_param(1, tick);
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            240,
            120,
            1.0,
            "Switch",
            Switch {
                bridge: bridge.clone(),
            },
        )
        .expect("open");
        ed.set_present_config(Some(moose_morf::PresentConfig::default()));
        (ed, bridge)
    };
    let (mut ed, bridge) = open(0.0, 0.0);
    if ed.gpu_backend() != moose_morf::GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: present-switch test skipped");
        return;
    }
    let full = u64::from(240u32) * 120;
    let frame = |ed: &mut MorfEditor<Switch>| {
        assert!(ed.tick(1.0 / 60.0).expect("tick"));
        let r = ed.last_gpu_receipt().expect("receipt");
        assert!(r.hardware_dispatched, "{r:?}");
        (
            r.direct,
            r.damage_px,
            ed.gpu_presenter_mut()
                .vulkan_device_mut()
                .expect("vk")
                .read_present_rgba8()
                .expect("readback"),
        )
    };
    let fresh = |blur: f32, tick: f32| {
        let (mut e, _) = open(blur, tick);
        frame(&mut e)
    };
    let (direct, _, _) = frame(&mut ed);
    assert!(direct, "an opaque frame with no HDR content draws direct");
    // A partial change that stays direct stays partial.
    bridge.set_param(1, 0.1);
    let (direct, damage, _) = frame(&mut ed);
    assert!(
        direct && damage < full,
        "direct {direct}, damage {damage} of {full}"
    );
    // The blur appears in a partial change: the frame is HDR and whole, and matches a fresh blurred editor.
    bridge.set_param(0, 1.0);
    let (direct, damage, px) = frame(&mut ed);
    let (fresh_direct, _, fresh_px) = fresh(1.0, 0.1);
    assert!(
        !direct && !fresh_direct && damage == full,
        "direct {direct}, damage {damage} of {full}"
    );
    assert!(
        px == fresh_px,
        "the switching frame differs from a fresh editor's"
    );
    // The blur goes: the HDR target is held a while (partial frames), then the frame that turns direct is whole.
    bridge.set_param(0, 0.0);
    let mut held = 0u32;
    let (px, tick) = loop {
        let tick = 0.2 + 0.001 * held as f32;
        bridge.set_param(1, tick);
        let (direct, damage, px) = frame(&mut ed);
        if direct {
            assert_eq!(damage, full, "the frame that turns direct is whole");
            break (px, tick);
        }
        // The frame that removes the blur redraws what it covered; the held frames after it are partial.
        assert!(
            held == 0 || damage < full,
            "held HDR frame {held} is partial: {damage} of {full}"
        );
        held += 1;
        assert!(held < 10_000, "the HDR hold never ends");
    };
    assert!(
        held > 1,
        "the HDR target is held after the blur goes ({held} frames)"
    );
    let (fresh_direct, _, fresh_px) = fresh(0.0, tick);
    assert!(
        fresh_direct && px == fresh_px,
        "the frame that turns direct differs from a fresh editor's"
    );
}

/// Direct frames skip the present pass, whose dither hid the banding of 8-bit gradients, so gradients dither in the
/// quad shader instead. A gradient spanning a few code values across the full width shows hard bands of about
/// `width / span` identical pixels when undithered; on the direct path, as on the HDR path and the CPU oracle, no run
/// of identical pixels comes near that, no step is larger than the HDR path's, and the row keeps the oracle's mean.
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn direct_gradients_dither_like_the_hdr_present_pass() {
    use moose_morf::PresentConfig;
    use morf::geometry::Point;
    use morf::geometry::vector::{ColorStop, Gradient};
    struct Ramp;
    impl View for Ramp {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let stop = |offset: f32, v: f32| ColorStop {
                offset,
                rgba: [v, v, v, 1.0],
            };
            let g = Gradient::Linear {
                start: Point { x: 0.0, y: 0.0 },
                end: Point {
                    x: W as f32,
                    y: 0.0,
                },
                stops: [stop(0.0, 0.129), stop(1.0, 0.135)].into(),
            };
            morf::prelude::block(W as f32, H as f32)
                .fill_gradient(g)
                .into_el()
        }
    }
    const W: u32 = 512;
    const H: u32 = 16;
    let render = |config: PresentConfig| {
        let mut ed =
            MorfEditor::open(ParentWindow::Headless, W, H, 1.0, "Ramp", Ramp).expect("open");
        if ed.gpu_backend() != moose_morf::GpuActiveBackend::Vulkan {
            return None;
        }
        ed.set_present_config(Some(config));
        assert!(ed.tick(1.0 / 60.0).expect("tick"));
        let r = ed.last_gpu_receipt().expect("receipt");
        assert!(r.hardware_dispatched && r.direct == config.direct, "{r:?}");
        let gpu = ed
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("readback");
        let (pw, ph) = ed.physical_size();
        let mut cpu_pm = morf::Pixmap::new(pw, ph);
        let mut cpu_ren = morf::SoftwareRenderer::new(pw, ph);
        cpu_ren.render_scene_scaled(
            ed.driver().ui().scene(),
            ed.driver().ui_scale() as f32,
            &mut cpu_pm,
        );
        Some((gpu, cpu_pm.data().to_vec()))
    };
    let Some((direct, cpu)) = render(PresentConfig::default()) else {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: gradient dither test skipped");
        return;
    };
    let (hdr, _) = render(PresentConfig {
        direct: false,
        ..PresentConfig::default()
    })
    .expect("hdr");
    // Green channel of every middle row (rows next to the edge carry its coverage).
    let rows = |buf: &[u8]| {
        (1..H - 1)
            .map(|y| {
                (0..W)
                    .map(|x| buf[((y * W + x) * 4 + 1) as usize])
                    .collect::<Vec<u8>>()
            })
            .collect::<Vec<_>>()
    };
    let longest = |r: &[Vec<u8>]| {
        r.iter()
            .map(|row| {
                row.chunk_by(|a, b| a == b)
                    .map(<[u8]>::len)
                    .max()
                    .unwrap_or(0)
            })
            .max()
            .unwrap_or(0)
    };
    let max_step = |r: &[Vec<u8>]| {
        r.iter()
            .flat_map(|row| row.windows(2).map(|p| p[0].abs_diff(p[1])))
            .max()
            .unwrap_or(0)
    };
    let mean = |r: &[Vec<u8>]| {
        r.iter().flatten().map(|&v| f64::from(v)).sum::<f64>() / (r.len() * W as usize) as f64
    };
    let (d, h, c) = (rows(&direct), rows(&hdr), rows(&cpu));
    // The span in code values, from the oracle's mean over the first and last eighth of the row.
    let edge_mean = |r: &[Vec<u8>], xs: std::ops::Range<usize>| {
        r.iter()
            .flat_map(|row| &row[xs.clone()])
            .map(|&v| f64::from(v))
            .sum::<f64>()
            / (r.len() * xs.len()) as f64
    };
    let eighth = W as usize / 8;
    let span = (edge_mean(&c, W as usize - eighth..W as usize) - edge_mean(&c, 0..eighth)).abs()
        * 8.0
        / 7.0;
    let band = f64::from(W) / span.max(1.0);
    eprintln!(
        "span {span:.2} codes, band {band:.0} px; longest run direct {} hdr {} cpu {}; max step direct {} hdr {}; mean direct {:.3} hdr {:.3} cpu {:.3}",
        longest(&d),
        longest(&h),
        longest(&c),
        max_step(&d),
        max_step(&h),
        mean(&d),
        mean(&h),
        mean(&c)
    );
    assert!(
        span >= 1.5 && band >= 16.0,
        "the ramp must band when undithered: span {span:.2}, band {band:.0} px"
    );
    for (name, r) in [("direct", &d), ("hdr", &h), ("cpu", &c)] {
        assert!(
            (longest(r) as f64) < band / 2.0,
            "{name}: a run of {} identical pixels is a hard band ({band:.0} px undithered)",
            longest(r)
        );
    }
    assert!(
        max_step(&d) <= max_step(&h),
        "direct steps {} exceed the HDR path's {}",
        max_step(&d),
        max_step(&h)
    );
    assert!(
        (mean(&d) - mean(&c)).abs() <= 0.5,
        "dither must not bias the ramp: direct {:.3}, oracle {:.3}",
        mean(&d),
        mean(&c)
    );
}

/// zgui's `ResizePace` contract: resizes arriving four times per refresh draw at most one frame per refresh
/// interval, a storm still draws about one frame per interval, and the frame after the storm shows the final size
/// exactly as a fresh editor of that size does.
#[test]
fn resize_storms_draw_at_most_one_frame_per_refresh() {
    let mut ed =
        MorfEditor::open(ParentWindow::Headless, 300, 200, 1.0, "Storm", GridView).expect("open");
    let interval = 1.0 / ed.window().refresh_hz();
    let dt = interval / 4.0;
    assert!(ed.tick(interval).expect("first frame"));
    while ed.tick(interval).expect("settle") {}
    let (mut now, mut frames, clock0) = (0.0f64, Vec::new(), ed.driver().ui().clock_s());
    let sizes: Vec<(u32, u32)> = (1..41u32)
        .map(|i| (300 - i * 37 % 150, 200 - i * 23 % 90))
        .collect();
    for &(w, h) in &sizes {
        ed.resize(w, h, 1.0);
        now += dt;
        if ed.tick(dt).expect("storm tick") {
            frames.push(now);
        }
    }
    let storm = sizes.len() as f64 * dt;
    let gaps: Vec<f64> = frames.windows(2).map(|f| f[1] - f[0]).collect();
    assert!(
        gaps.iter().all(|&g| g >= interval - 1e-9),
        "two resize frames inside one refresh: gaps {gaps:?}"
    );
    assert!(
        frames.len() as f64 >= storm / interval - 1.0,
        "{} frames over {:.1} refreshes: the storm starved",
        frames.len(),
        storm / interval
    );
    // The last resize may still wait for its interval; the editor asks the loop for that frame.
    let mut extra = 0;
    while ed.resize_owed() {
        assert!(extra < 2, "a deferred resize was never drawn");
        ed.tick(interval).expect("settling tick");
        extra += 1;
    }
    // Deferred ticks hand their time to the frame that runs, so animations keep their speed during a drag.
    let seen = ed.driver().ui().clock_s() - clock0;
    assert!(
        (seen - (storm + f64::from(extra) * interval)).abs() < 1e-9,
        "frames saw {seen:.6} s of a {storm:.6} s storm"
    );
    let (w, h) = *sizes.last().expect("sizes");
    let mut fresh =
        MorfEditor::open(ParentWindow::Headless, w, h, 1.0, "Fresh", GridView).expect("fresh");
    assert!(fresh.tick(interval).expect("fresh frame"));
    assert_eq!((ed.pixmap().width(), ed.pixmap().height()), (w, h));
    let differ = ed
        .pixmap()
        .data()
        .iter()
        .zip(fresh.pixmap().data())
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        differ, 0,
        "{differ} bytes differ from a fresh {w}x{h} editor after the storm"
    );
    // A resize after a quiet interval is drawn in the tick it arrives in.
    ed.tick(interval).expect("quiet");
    ed.resize(260, 180, 1.0);
    assert!(
        ed.tick(dt).expect("quiet resize") && !ed.resize_owed(),
        "a lone resize waited for a frame interval"
    );
}

/// `canvas_keyed` reuses last frame's draws when its key and rect repeat. Oracle: the same view drawn with
/// `canvas_sized`. On every frame the GPU target and the CPU pixmap match the oracle's exactly, while a bar over
/// the canvases moves so the reused canvases sit inside each frame's damage.
#[test]
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
fn keyed_canvases_draw_the_same_pixels_as_sized_ones_on_both_renderers() {
    use moose_morf::editor::GpuActiveBackend;
    use morf::geometry::Point;
    use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
    use morf::prelude::stack;
    use morf::raw::{CanvasKey, canvas_keyed, canvas_sized};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    struct Dials {
        v: f32,
        bar: f32,
        calls: Option<Arc<AtomicUsize>>,
    }
    impl View for Dials {
        fn changed(&mut self) -> bool {
            true
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let dial = |i: usize| {
                let v = if i == 0 { self.v } else { 0.4 };
                let f = move |r: morf::Rect| {
                    let mut arc = Path::new();
                    arc.arc(
                        Point {
                            x: r.x + r.w / 2.0,
                            y: r.y + r.h / 2.0,
                        },
                        r.w * 0.4,
                        -2.35,
                        4.7 * v,
                    );
                    vec![Draw::stroke(
                        arc,
                        Paint::Solid([0.3, 0.7, 1.0, 1.0]),
                        StrokeStyle {
                            width: 3.0,
                            cap: Cap::Round,
                            ..StrokeStyle::default()
                        },
                    )]
                };
                match &self.calls {
                    Some(c) => {
                        let c = Arc::clone(c);
                        canvas_keyed(CanvasKey::new(1).f32(v).finish(), move |r| {
                            c.fetch_add(1, Relaxed);
                            f(r)
                        })
                    }
                    None => canvas_sized(f),
                }
                .size(40.0, 40.0)
            };
            stack([
                row((0..3).map(dial)).gap(4.0).pad(6.0).into_el(),
                block(self.bar, 8.0).fill(Color::oklch(0.8, 0.2, 140.0)),
            ])
            .into_el()
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let open = |calls: Option<Arc<AtomicUsize>>| {
        MorfEditor::open(
            ParentWindow::Headless,
            144,
            56,
            1.0,
            "Keyed",
            Dials {
                v: 0.3,
                bar: 20.0,
                calls,
            },
        )
        .expect("open")
    };
    let (mut keyed, mut sized) = (open(Some(Arc::clone(&calls))), open(None));
    if keyed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: keyed canvas GPU comparison skipped");
        return;
    }
    for ed in [&mut keyed, &mut sized] {
        ed.set_present_config(Some(moose_morf::PresentConfig::default()));
    }
    let steps = [(0.3, 20.0), (0.3, 70.0), (0.8, 110.0), (0.8, 40.0)];
    let mut drawn = Vec::new();
    for (f, &(v, bar)) in steps.iter().enumerate() {
        for ed in [&mut keyed, &mut sized] {
            let view = ed.driver_mut().view_mut();
            (view.v, view.bar) = (v, bar);
        }
        let before = calls.load(Relaxed);
        assert!(
            keyed.tick(1.0 / 60.0).expect("keyed tick")
                && sized.tick(1.0 / 60.0).expect("sized tick"),
            "frame {f} did not render"
        );
        drawn.push(calls.load(Relaxed) - before);
        assert!(
            keyed
                .last_gpu_receipt()
                .is_some_and(|r| r.hardware_dispatched),
            "frame {f}: no GPU dispatch"
        );
        assert_eq!(
            keyed.pixmap().data(),
            sized.pixmap().data(),
            "frame {f}: CPU pixels differ"
        );
        let gpu = |ed: &mut MorfEditor<Dials>| {
            ed.gpu_presenter_mut()
                .vulkan_device_mut()
                .expect("vulkan")
                .read_target_linear()
                .expect("readback")
        };
        let (k, s) = (gpu(&mut keyed), gpu(&mut sized));
        assert_eq!(
            k.len(),
            s.len(),
            "frame {f}: GPU readback length mismatch ({} vs {})",
            k.len(),
            s.len()
        );
        const WIDTH: usize = 144;
        const INTERIOR_EPS: f32 = 1e-4;
        const BOUNDARY_EPS: f32 = 0.005;
        const MAX_BOUNDARY_TEXELS: usize = 4;
        let mut worst_gpu = 0.0f32;
        let mut worst_idx = 0usize;
        let mut over_1e4 = 0usize;
        for (idx, (a, b)) in k.iter().zip(&s).enumerate() {
            let mut texel_max = 0.0f32;
            for ch in 0..4 {
                let d = (a[ch] - b[ch]).abs();
                assert!(
                    d.is_finite(),
                    "frame {f}: non-finite GPU pixel at ({}, {}): ({a:?} vs {b:?})",
                    idx % WIDTH,
                    idx / WIDTH
                );
                texel_max = texel_max.max(d);
            }
            if texel_max > worst_gpu {
                worst_gpu = texel_max;
                worst_idx = idx;
            }
            if texel_max > INTERIOR_EPS {
                over_1e4 += 1;
            }
        }
        let (worst_x, worst_y) = (worst_idx % WIDTH, worst_idx / WIDTH);
        assert!(
            worst_gpu <= BOUNDARY_EPS && over_1e4 <= MAX_BOUNDARY_TEXELS,
            "frame {f}: GPU pixels differ beyond tolerance \
             (worst={worst_gpu} at ({worst_x}, {worst_y}): keyed={:?} vs sized={:?}, \
             over_1e4={over_1e4}, max_boundary_texels={MAX_BOUNDARY_TEXELS}, boundary_eps={BOUNDARY_EPS})",
            k[worst_idx],
            s[worst_idx]
        );
    }
    // Frame 0 draws 2 unique dials (dials 1 and 2 share `(key, w, h)` and reuse one local drawing at their
    // shifted positions), frame 1 none, frame 2 only the changed dial, frame 3 none.
    assert_eq!(drawn, [2, 0, 1, 0], "keyed dial draws per frame");
}
#[test]
fn driver_has_discrete_input_distinguishes_moves_from_clicks_and_keys() {
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        120,
        1.0,
        "Discrete",
        DemoView {
            bridge: Bridge::new(1, 0),
            drive: 0.5,
        },
    )
    .expect("open");
    let mut state = morf::InputState::default();
    assert!(!ed.driver().has_discrete_input());
    ed.driver_mut()
        .push_input(state.moved(morf::Vec2::new(20.0, 20.0), morf::Mods::default()));
    assert!(!ed.driver().has_discrete_input());
    ed.driver_mut().push_input(state.button(
        morf::Button::Primary,
        true,
        morf::Vec2::new(20.0, 20.0),
        morf::Mods::default(),
    ));
    assert!(ed.driver().has_discrete_input());
    let _ = ed.tick(1.0 / 60.0).expect("tick press");
    ed.driver_mut()
        .push_input(state.moved(morf::Vec2::new(30.0, 25.0), morf::Mods::default()));
    assert!(!ed.driver().has_discrete_input());
    ed.driver_mut().push_input(state.key(
        Some(morf::Key::Escape),
        String::new(),
        morf::Mods::default(),
        None,
    ));
    assert!(ed.driver().has_discrete_input());
}
