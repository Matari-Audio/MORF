//! The GPU frame's CPU side (damage diff plus encode, text included) allocates nothing on a steady frame: every buffer it
//! needs was grown by earlier frames. Counted by a global allocator scoped to this thread.

use morf::raw::Focus as _;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use moose_morf::GpuSceneEncoder;
use morf::geometry::Point;
use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
use morf::{Color, Font, PaintCmd, Rect, ResolvedScene, SoftwareRenderer, TextAlign};

struct Counting;
// Both per thread: the test harness runs tests on parallel threads, and one test's allocations must not
// count against another's.
thread_local! { static COUNT: Cell<bool> = const { Cell::new(false) }; static ALLOCS: Cell<u64> = const { Cell::new(0) }; }
// SAFETY: forwards every call to `System` unchanged; the counters are const-initialised thread-locals, so
// touching them never allocates.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if COUNT.with(Cell::get) {
            ALLOCS.with(|a| a.set(a.get() + 1));
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if COUNT.with(Cell::get) {
            ALLOCS.with(|a| a.set(a.get() + 1));
        }
        unsafe { System.realloc(p, l, n) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

/// Cards with a bordered panel, a knob arc (a GPU arc), a polyline (path tiles), a gradient strip and a
/// meter quad; `meter` moves card 0's meter.
fn scene(cards: usize, meter: f32) -> ResolvedScene {
    let mut c = vec![PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 640.0,
            h: 400.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.02, 0.02, 0.03, 1.0])),
        stroke: None,
    }];
    for i in 0..cards {
        let (x, y) = (10.0 + (i % 5) as f32 * 125.0, 10.0 + (i / 5) as f32 * 130.0);
        c.push(PaintCmd::Quad {
            rect: Rect {
                x,
                y,
                w: 115.0,
                h: 120.0,
            },
            radius: [8.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.06, 0.06, 0.08, 1.0])),
            stroke: Some(morf::geometry::Border::solid(
                Color::oklch(0.4, 0.02, 260.0).to_linear_rgba().to_array(),
                1.0,
            )),
        });
        let mut arc = Path::new();
        arc.arc(
            Point {
                x: x + 50.0,
                y: y + 45.0,
            },
            30.0,
            -2.35,
            4.7,
        );
        c.push(PaintCmd::Draw(Draw::stroke(
            arc,
            Paint::Solid([0.3, 0.7, 1.0, 1.0]),
            StrokeStyle {
                width: 4.0,
                cap: Cap::Round,
                ..StrokeStyle::default()
            },
        )));
        let mut curve = Path::new();
        curve.move_to(Point {
            x: x + 6.0,
            y: y + 105.0,
        });
        for k in 1..16 {
            curve.line_to(Point {
                x: x + 6.0 + k as f32 * 6.0,
                y: y + 105.0 - (k as f32 * 0.7).sin().abs() * 15.0,
            });
        }
        c.push(PaintCmd::Draw(Draw::stroke(
            curve,
            Paint::Solid([0.9, 0.6, 0.2, 1.0]),
            StrokeStyle {
                width: 2.0,
                ..StrokeStyle::default()
            },
        )));
        let lvl = if i == 0 { meter } else { 0.5 };
        c.push(PaintCmd::Quad {
            rect: Rect {
                x: x + 104.0,
                y: y + 8.0 + 90.0 * (1.0 - lvl),
                w: 5.0,
                h: 90.0 * lvl,
            },
            radius: [2.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.2, 0.9, 0.4, 1.0])),
            stroke: None,
        });
    }
    ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: c.len(),
        commands: c,
    }
}

#[test]
fn steady_gpu_frames_do_not_allocate_on_the_cpu_side() {
    let (w, h, s) = (1280u32, 800u32, 2.0f32);
    let scenes = [scene(15, 0.2), scene(15, 0.8)];
    let (mut renderer, mut encoder) = (SoftwareRenderer::new(w, h), GpuSceneEncoder::new());
    let mut frame = |i: usize, count: bool| {
        let sc = &scenes[i % 2];
        COUNT.with(|c| c.set(count));
        renderer.prepare_scaled(sc, s, w, h);
        let dmg = renderer
            .last_damage_rects()
            .iter()
            .fold(None::<[f32; 4]>, |b, r| {
                Some(b.map_or([r.x, r.y, r.w, r.h], |b| {
                    let (x0, y0) = (b[0].min(r.x), b[1].min(r.y));
                    [
                        x0,
                        y0,
                        (b[0] + b[2]).max(r.x + r.w) - x0,
                        (b[1] + b[3]).max(r.y + r.h) - y0,
                    ]
                }))
            });
        encoder.set_cull(dmg);
        encoder.encode(sc, s, [w, h], Some([0.0; 4]));
        COUNT.with(|c| c.set(false));
        (
            renderer.last_damage_rects().len(),
            encoder.prims().len(),
            encoder.ramp_atlas_mut().take_dirty_rows().len(),
        )
    };
    // Warm-up: the first frames grow every buffer and bake the ramps.
    for i in 0..4 {
        frame(i, false);
    }
    let before = ALLOCS.with(Cell::get);
    let mut seen = Vec::new();
    for i in 4..24 {
        seen.push(frame(i, true));
    }
    let allocs = ALLOCS.with(Cell::get) - before;
    // The frames did work: partial damage each time, a culled encode, no ramp baked again.
    assert!(
        seen.iter().all(|&(d, p, u)| d > 0 && p > 0 && u == 0),
        "{seen:?}"
    );
    assert_eq!(
        allocs, 0,
        "steady meter frames allocated {allocs} times on the CPU side"
    );
}

/// A two-glyph TrueType font: `A` shapes to glyph 1 (600 units wide, with an outline), `1` and space to glyph 0
/// (500 wide, empty), so equal-length strings still shape differently.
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

/// One text line: text, size in px, variation axes.
type Line<'a> = (&'a str, f32, &'a [([u8; 4], f32)]);

fn text_scene(font: &Font, lines: &[Line<'_>]) -> ResolvedScene {
    let face = font.face.clone().expect("synth face");
    let commands: Vec<PaintCmd> = lines
        .iter()
        .enumerate()
        .map(|(i, &(t, size, axes))| PaintCmd::Text {
            rect: Rect {
                x: 4.0,
                y: 4.0 + i as f32 * 30.0,
                w: 300.0,
                h: 28.0,
            },
            text: t.into(),
            size_px: size,
            color: Color::oklch(0.9, 0.0, 0.0),
            font: Some(face.clone()),
            weight: 400,
            axes: axes.to_vec(),
            features: Vec::new(),
            align: TextAlign::Start,
            max_lines: None,
            wrap: false,
        })
        .collect();
    ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: commands.len(),
        commands,
    }
}

/// The encoder keeps shaped lines across frames. Oracle: a fresh encoder per frame, which has no cache. Every
/// frame changes one input a stale shape would hide: text of the same length, size, axes, or a line dropped.
#[test]
fn cached_text_shapes_encode_exactly_like_a_fresh_encoder() {
    let font = Font::from_bytes("Synth", &synth_ttf()).expect("synth ttf");
    let wdth: &[([u8; 4], f32)] = &[(*b"wdth", 80.0)];
    let frames: [&[Line<'_>]; 6] = [
        &[("AA1A", 16.0, &[]), ("AA", 12.0, &[])],
        &[("A1AA", 16.0, &[]), ("AA", 12.0, &[])],
        &[("A1AA", 17.0, &[]), ("AA", 12.0, &[])],
        &[("A1AA", 17.0, wdth), ("AA", 12.0, &[])],
        &[("AA", 12.0, &[])],
        &[("AA1A", 16.0, &[]), ("AA", 12.0, &[])],
    ];
    let mut kept = GpuSceneEncoder::new();
    for (i, lines) in frames.iter().enumerate() {
        let sc = text_scene(&font, lines);
        kept.encode(&sc, 2.0, [640, 400], None);
        let mut fresh = GpuSceneEncoder::new();
        fresh.encode(&sc, 2.0, [640, 400], None);
        assert!(!fresh.prims().is_empty(), "frame {i} drew no glyphs");
        // A glyph's payload is its slot in the curve atlas, which a long-lived atlas fills in another order:
        // compare the glyph the slot holds (its bounding-box header texel), not the slot number.
        let glyphs = |e: &GpuSceneEncoder| {
            e.prims()
                .iter()
                .map(|p| {
                    (
                        p.rect_px,
                        p.kind_flags_radius,
                        p.style_id,
                        p.clip_id,
                        e.glyph_curves().texels()[p.payload.to_bits() as usize],
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            glyphs(&kept),
            glyphs(&fresh),
            "frame {i}: glyphs differ from a fresh encode"
        );
        assert_eq!(
            kept.styles(),
            fresh.styles(),
            "frame {i}: styles differ from a fresh encode"
        );
    }
}

/// Steady text frames shape nothing again, so the encode allocates nothing.
#[test]
fn steady_text_frames_do_not_allocate_in_the_encoder() {
    let font = Font::from_bytes("Synth", &synth_ttf()).expect("synth ttf");
    let sc = text_scene(
        &font,
        &[("AA11A1", 16.0, &[]), ("1A", 12.0, &[]), ("A A", 20.0, &[])],
    );
    let mut encoder = GpuSceneEncoder::new();
    for _ in 0..4 {
        encoder.encode(&sc, 2.0, [640, 400], None);
    }
    let before = ALLOCS.with(Cell::get);
    COUNT.with(|c| c.set(true));
    for _ in 0..20 {
        encoder.encode(&sc, 2.0, [640, 400], None);
    }
    COUNT.with(|c| c.set(false));
    let allocs = ALLOCS.with(Cell::get) - before;
    assert!(
        !encoder.prims().is_empty(),
        "the text frames drew no glyphs"
    );
    assert_eq!(
        allocs, 0,
        "steady text frames allocated {allocs} times in the encoder"
    );
}

/// A steady `Ui` frame (build included) of named, focusable keyed canvases in nested containers allocates
/// nothing: ids are interned copies (rects, hits, focus order and ancestry hold no strings), a key built again
/// takes its kept closure, and a container takes a child list an earlier frame's paint gave back. Oracle: the same
/// tree of plain blocks, which build no closure, allocates the same, and that is nothing.
#[test]
fn steady_ui_frames_of_keyed_canvases_allocate_nothing() {
    use morf::prelude::{IntoEl, block, col, row};
    use morf::raw::{CanvasKey, canvas_keyed};
    use morf::{Id, Input, Size, Ui};
    let ids: Vec<Id> = (0..64).map(|i| Id::from(format!("c{i}"))).collect();
    let ids = &ids;
    let cell = move |i: usize, keyed: bool| {
        let el = if keyed {
            canvas_keyed(CanvasKey::new(5).u64(i as u64).finish(), move |r| {
                let mut p = Path::new();
                p.move_to(Point { x: r.x, y: r.y }).line_to(Point {
                    x: r.x + r.w,
                    y: r.y + r.h,
                });
                vec![Draw::fill(p, Paint::Solid([0.5, 0.5, 0.5, 1.0]))]
            })
        } else {
            block(0.0, 0.0)
        };
        el.size(8.0, 8.0).focusable().id(ids[i])
    };
    // Rows of 1, 2, 3, ... cells (child lists of many sizes), built from iterators so the test makes no list.
    let tree = |keyed: bool| {
        let rows = (1..12).map(move |n| {
            row((n * (n - 1) / 2..n * (n + 1) / 2)
                .filter(move |&i| i < ids.len())
                .map(move |i| cell(i, keyed)))
            .gap(2.0)
        });
        col(rows).into_el()
    };
    let steady = |keyed: bool| {
        let mut ui = Ui::default();
        let mut frame = |count: bool| {
            COUNT.with(|c| c.set(count));
            let before = ALLOCS.with(Cell::get);
            ui.frame(
                tree(keyed),
                Some(Size::new(800.0, 40.0)),
                Input::default(),
                1.0 / 60.0,
            )
            .expect("frame");
            COUNT.with(|c| c.set(false));
            ALLOCS.with(Cell::get) - before
        };
        for _ in 0..3 {
            frame(false);
        }
        frame(true)
    };
    let (keyed, plain) = (steady(true), steady(false));
    assert_eq!(keyed, plain, "keyed canvases allocate beyond plain blocks");
    assert_eq!(plain, 0, "a steady frame of plain blocks allocates");
    // Closing a `Ui` frees the lists kept on its thread: a container built after it takes a new one.
    let counted = |f: &dyn Fn()| {
        COUNT.with(|c| c.set(true));
        let b = ALLOCS.with(Cell::get);
        f();
        COUNT.with(|c| c.set(false));
        ALLOCS.with(Cell::get) - b
    };
    let one = || drop(row([block(1.0, 1.0)]));
    let mut ui = Ui::default();
    for _ in 0..3 {
        ui.frame(
            tree(false),
            Some(Size::new(800.0, 400.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("frame");
    }
    assert_eq!(counted(&one), 0, "a kept list serves a container");
    drop(ui);
    assert_eq!(counted(&one), 1, "the closed Ui's lists are freed");
}

/// Resizing and preparing across shrinking/growing viewports within the warmed max size reuses `TileGrid`'s
/// bitmask with zero heap allocations and reports the exact same damage as a fresh-grid oracle.
#[test]
fn resize_and_prepare_reuse_tile_grid_without_allocating() {
    let sc0 = scene(12, 0.25);
    let sc1 = scene(12, 0.75);
    let mut r = SoftwareRenderer::new(1600, 912);
    // Warm up diff scratch, dirty/span buffers and tile grid at the largest viewport.
    r.prepare_scaled(&sc0, 1.0, 1600, 912);
    r.prepare_scaled(&sc1, 1.0, 1600, 912);
    let sizes = [
        (1400u32, 820u32),
        (1220, 680),
        (1560, 900),
        (1300, 740),
        (1600, 912),
    ];
    let (mut prev_w, mut prev_h) = (1600u32, 912u32);
    let before = ALLOCS.with(Cell::get);
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let sc = if i % 2 == 0 { &sc0 } else { &sc1 };
        COUNT.with(|c| c.set(true));
        r.resize(w, h);
        r.prepare_scaled(sc, 1.0, w, h);
        COUNT.with(|c| c.set(false));
        let got: Vec<[u32; 4]> = r.damage_px(w, h).collect();

        // Independent oracle: fresh renderer that steps directly from (prev_w, prev_h) to (w, h).
        let mut oracle = SoftwareRenderer::new(prev_w, prev_h);
        oracle.prepare_scaled(if i % 2 == 0 { &sc1 } else { &sc0 }, 1.0, prev_w, prev_h);
        oracle.prepare_scaled(sc, 1.0, w, h);
        let want: Vec<[u32; 4]> = oracle.damage_px(w, h).collect();
        assert_eq!(
            got, want,
            "resize {prev_w}x{prev_h} -> {w}x{h} damage mismatch"
        );
        (prev_w, prev_h) = (w, h);
    }
    let allocs = ALLOCS.with(Cell::get) - before;
    assert_eq!(
        allocs,
        0,
        "resize + prepare_scaled allocated {allocs} times across {} resizes",
        sizes.len()
    );
}
