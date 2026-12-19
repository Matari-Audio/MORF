//! `canvas_keyed` keeps a canvas's draws across frames at a local `(0, 0)` origin while its key and size `(w, h)`
//! stay the same, shifting to `(rect.x, rect.y)` when drawn. Oracle: the same tree built with `canvas_sized`,
//! which draws every frame. Every frame must produce the same CPU pixels, and a keyed closure must run exactly
//! when its `(value, w, h)` tuple was never drawn before: moving `(x, y)` or repeating a `(value, w, h)` reuses
//! the cached draws.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use morf::geometry::Point;
use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
use morf::host::{Driver, View};
use morf::prelude::{
    CanvasKey, El, IntoEl, Pixmap, Rect, SoftwareRenderer, Ui, block, canvas_keyed, canvas_sized,
    col, row, stack,
};
use morf::{Input, Size};

const N: usize = 9;
/// Canvases from this index on sit in an overlay layer, whose commands follow the base layer's.
const OVERLAY_FROM: usize = 7;

fn draws(r: Rect, v: f32) -> Vec<Draw> {
    let mut arc = Path::new();
    arc.arc(
        Point {
            x: r.x + r.w / 2.0,
            y: r.y + r.h / 2.0,
        },
        r.w.min(r.h) * 0.4,
        -2.35,
        4.7 * v,
    );
    let pts: Vec<Point> = (0..8)
        .map(|k| Point {
            x: r.x + r.w * k as f32 / 7.0,
            y: r.y + r.h * (0.5 + 0.4 * (k as f32 * v * 3.0).sin()),
        })
        .collect();
    vec![
        Draw::stroke(
            arc,
            Paint::Solid([0.3, 0.7, 1.0, 1.0]),
            StrokeStyle {
                width: 2.0,
                cap: Cap::Round,
                ..StrokeStyle::default()
            },
        ),
        Draw::stroke(
            Path::polyline(&pts),
            Paint::Solid([v, 0.5, 0.2, 1.0]),
            StrokeStyle {
                width: 1.0,
                ..StrokeStyle::default()
            },
        ),
    ]
}

/// Each canvas is a fifth of the viewport width `w` wide and `h` tall: a resize changes only the widths (and the
/// x of all but the first in a row), a height change only the heights (and the y of the rows below).
fn tree(values: &[f32; N], (w, h): (f32, f32), keyed: Option<&Arc<[AtomicUsize; N]>>) -> El {
    let canvas = |i: usize| {
        let v = values[i];
        let el = match keyed {
            Some(calls) => {
                let calls = Arc::clone(calls);
                // The closure reads `i` (whose counter it bumps) as well as `v`, so both are in the key.
                canvas_keyed(CanvasKey::new(7).u64(i as u64).f32(v).finish(), move |r| {
                    calls[i].fetch_add(1, Relaxed);
                    draws(r, v)
                })
            }
            None => canvas_sized(move |r| draws(r, v)),
        };
        el.size((w - 40.0) / 5.0, h).id(format!("k{i}"))
    };
    let base = col([
        row((0..4).map(canvas)).gap(4.0),
        row((4..OVERLAY_FROM).map(canvas)).gap(4.0),
    ])
    .gap(4.0)
    .pad(8.0);
    let overlay = row((OVERLAY_FROM..N).map(canvas))
        .gap(4.0)
        .pad(20.0)
        .overlay();
    stack([block(10.0, 10.0), base, overlay]).into_el()
}

fn pixels(ui: &Ui, w: u32, h: u32) -> Vec<u8> {
    let mut pm = Pixmap::new(w, h);
    SoftwareRenderer::new(w, h).render_scene(ui.scene(), &mut pm);
    pm.data().to_vec()
}

#[test]
fn keyed_canvases_match_sized_ones_and_draw_only_a_value_and_size_never_drawn() {
    let calls: Arc<[AtomicUsize; N]> = Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));
    let (mut keyed_ui, mut sized_ui) = (Ui::default(), Ui::default());
    let (mut values, mut w, mut h, mut gap) = ([0.25f32; N], 480.0f32, 40.0f32, 4.0f32);
    let mut drawn = HashSet::new();
    let mut seed = 0x9e37_79b9_u32;
    let mut rnd = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    let (mut reused, mut moved_reused, mut redrawn, mut resized, mut heightened) = (0, 0, 0, 0, 0);
    for f in 0..70 {
        let mut moved = false;
        match if f == 0 { 0 } else { rnd(6) } {
            1 => values[rnd(N as u32) as usize] = rnd(1000) as f32 / 1000.0,
            2 => {
                w = 320.0 + rnd(320) as f32;
                resized += 1;
            }
            3 => {
                h = 20.0 + rnd(30) as f32;
                heightened += 1;
            }
            4 => {
                gap = 2.0 + rnd(10) as f32;
                moved = true;
            }
            _ => {}
        }
        let vp = Some(Size::new(w, 240.0));
        let before: [usize; N] = std::array::from_fn(|i| calls[i].load(Relaxed));
        let make = |k: Option<&Arc<[AtomicUsize; N]>>| {
            let canvas = |i: usize| {
                let v = values[i];
                let el = match k {
                    Some(calls) => {
                        let calls = Arc::clone(calls);
                        canvas_keyed(CanvasKey::new(7).u64(i as u64).f32(v).finish(), move |r| {
                            calls[i].fetch_add(1, Relaxed);
                            draws(r, v)
                        })
                    }
                    None => canvas_sized(move |r| draws(r, v)),
                };
                el.size((w - 40.0) / 5.0, h).id(format!("k{i}"))
            };
            let base = col([
                row((0..4).map(canvas)).gap(gap),
                row((4..OVERLAY_FROM).map(canvas)).gap(gap),
            ])
            .gap(gap)
            .pad(8.0);
            let overlay = row((OVERLAY_FROM..N).map(canvas))
                .gap(gap)
                .pad(20.0)
                .overlay();
            stack([block(10.0, 10.0), base, overlay]).into_el()
        };
        keyed_ui
            .frame(make(Some(&calls)), vp, Input::default(), 1.0 / 60.0)
            .expect("keyed frame");
        sized_ui
            .frame(make(None), vp, Input::default(), 1.0 / 60.0)
            .expect("sized frame");

        let (kp, sp) = (
            pixels(&keyed_ui, w as u32, 240),
            pixels(&sized_ui, w as u32, 240),
        );
        let (mut differ, mut max_diff) = (0usize, 0u8);
        for (&a, &b) in kp.iter().zip(&sp) {
            let d = a.abs_diff(b);
            if d > 0 {
                differ += 1;
                max_diff = max_diff.max(d);
            }
        }
        assert!(
            max_diff <= 1,
            "frame {f}: CPU pixels differ at {differ} channels, max diff {max_diff}"
        );
        for i in 0..N {
            let rect = sized_ui.rect(format!("k{i}"));
            let r = rect.expect("canvas laid out");
            // Keyed on (i, value, w, h) only — moving (r.x, r.y) via `gap` must NOT redraw.
            let want = usize::from(drawn.insert([i as f32, values[i], r.w, r.h].map(f32::to_bits)));
            let got = calls[i].load(Relaxed) - before[i];
            assert_eq!(
                got, want,
                "frame {f}, canvas {i}: drawn {got} times, value {}, rect {r:?}",
                values[i]
            );
            assert!(
                rect.is_some_and(|r| r.w > 10.0 && r.h > 10.0),
                "frame {f}, canvas {i}: degenerate rect {rect:?}"
            );
            if want == 0 {
                reused += 1;
                if moved {
                    moved_reused += 1;
                }
            } else {
                redrawn += 1;
            }
        }
    }
    // The sequence exercised every path: reuse, move-only reuse, a key change, a width change and a height change.
    assert!(
        reused > 0 && moved_reused > 0 && redrawn > N && resized > 0 && heightened > 0,
        "reused {reused}, moved_reused {moved_reused}, redrawn {redrawn}, resized {resized}, heightened {heightened}"
    );
}

/// Lays out at a min size larger than the window, so the host clips the scene (a command put in front of the
/// keyed draws).
struct Wide {
    values: [f32; N],
    calls: Option<Arc<[AtomicUsize; N]>>,
}
impl View for Wide {
    fn build(&mut self, _ui: &mut Ui) -> El {
        tree(&self.values, (1540.0, 30.0), self.calls.as_ref())
    }
    fn min_size(&self) -> Size {
        Size::new(1600.0, 200.0)
    }
}

#[test]
fn keyed_canvases_stay_right_when_the_host_clips_the_scene() {
    let calls: Arc<[AtomicUsize; N]> = Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));
    let window = Size::new(200.0, 120.0);
    let mut keyed = Driver::new(
        Wide {
            values: [0.25; N],
            calls: Some(Arc::clone(&calls)),
        },
        Ui::default(),
        window,
        1.0,
    );
    let mut sized = Driver::new(
        Wide {
            values: [0.25; N],
            calls: None,
        },
        Ui::default(),
        window,
        1.0,
    );
    for f in 0..6 {
        let v = [0.25, 0.25, 0.6, 0.6, 0.9, 0.9][f];
        for d in [&mut keyed.view_mut().values, &mut sized.view_mut().values] {
            d[3] = v;
        }
        keyed.mark_dirty();
        sized.mark_dirty();
        let (kf, sf) = (
            keyed.advance(1.0 / 60.0).expect("keyed frame"),
            sized.advance(1.0 / 60.0).expect("sized frame"),
        );
        assert!(
            matches!(kf.scene.commands.first(), Some(morf::PaintCmd::PushClip(_))),
            "frame {f}: the host did not clip the scene"
        );
        let (mut kp, mut sp) = (Pixmap::new(200, 120), Pixmap::new(200, 120));
        SoftwareRenderer::new(200, 120).render_scene(kf.scene, &mut kp);
        SoftwareRenderer::new(200, 120).render_scene(sf.scene, &mut sp);
        assert_eq!(
            kp.data(),
            sp.data(),
            "frame {f}: keyed pixels differ from drawing afresh under the host's clip"
        );
    }
    // Reuse happened: frames 1, 3 and 5 repeat the frame before, so only frames 0, 2 and 4 draw canvas 3.
    assert_eq!(calls[3].load(Relaxed), 3, "canvas 3 draws");
}

/// Equal keys draw the same, so `canvas_keyed` keeps the first closure built for a key and drops later ones: the
/// closure's captures show which closures are alive (an `Arc` token's strong count). A kept closure outlives a
/// frame that does not build it, goes once frames pass without it, and goes when its `Ui` is dropped.
#[test]
fn a_key_built_again_keeps_its_first_closure_until_frames_pass_without_it() {
    let token = Arc::new(());
    let build = |key: u64| {
        let t = Arc::clone(&token);
        canvas_keyed(key, move |_| {
            let _ = &t;
            Vec::new()
        })
    };
    let mut ui = Ui::default();
    let first = build(1);
    assert_eq!(
        Arc::strong_count(&token),
        2,
        "one closure for the first key"
    );
    drop(Ui::default());
    let again = build(1);
    assert_eq!(
        Arc::strong_count(&token),
        2,
        "the same key again keeps the first closure, drops the new one"
    );
    let other = build(2);
    assert_eq!(Arc::strong_count(&token), 3, "another key boxes its own");
    drop((first, again, other));
    ui.frame(
        block(10.0, 10.0),
        Some(Size::new(20.0, 20.0)),
        Input::default(),
        1.0 / 60.0,
    )
    .expect("frame");
    assert_eq!(
        Arc::strong_count(&token),
        3,
        "kept across a frame that does not build them"
    );
    let frames = (1..256).find(|_| {
        ui.frame(
            block(10.0, 10.0),
            Some(Size::new(20.0, 20.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("frame");
        Arc::strong_count(&token) == 1
    });
    assert!(
        frames.is_some(),
        "closures unbuilt for many frames are dropped"
    );
    // Built every frame, a key keeps the closure of its first build: each build captures its own marker, and only
    // the first marker stays held.
    let first = Arc::new(());
    for f in 0..64 {
        let (marker, mine) = (Arc::new(()), Arc::clone(&first));
        let held = if f == 0 {
            mine
        } else {
            drop(mine);
            marker
        };
        let el = canvas_keyed(9, move |_| {
            let _ = &held;
            Vec::new()
        })
        .size(4.0, 4.0);
        ui.frame(
            el,
            Some(Size::new(20.0, 20.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("frame");
        assert_eq!(
            Arc::strong_count(&first),
            2,
            "frame {f}: the first closure was dropped while its key was built"
        );
    }
    let kept = build(3);
    drop(kept);
    assert_eq!(Arc::strong_count(&token), 2);
    drop(ui);
    assert_eq!(
        Arc::strong_count(&token),
        1,
        "dropping the Ui drops the kept closures"
    );
}
