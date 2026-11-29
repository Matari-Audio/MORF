//! What a frame costs, printed rather than asserted: a wall-clock budget is
//! noise on a shared CI runner. Run it with `--nocapture` to read it. Real
//! numbers, and the cpu/GPU comparison, live in BENCHMARKS.md and
//! `cargo run -p morf-vello --profile perf --features cpu --example bench`.
//!
//! ```text
//! cargo test -p morf-preview --test frame_cost -- --nocapture
//! ```
use std::hint::black_box;
use std::time::Instant;

use morf::prelude::*;

/// A canvas that draws nothing, so the number below is MORF's half of painting
/// -- the paint-list walk and the arc-to-cubic conversion -- with Vello's
/// rasteriser left out. A real `Classic` canvas needs a scene on a device, and this test runs
/// without one.
struct Sink;
impl morf::vello::Canvas for Sink {
    fn set_transform(&mut self, _: morf::vello::kurbo::Affine) {}
    fn set_paint(&mut self, _: morf::vello::PaintType) {}
    fn set_stroke(&mut self, _: morf::vello::kurbo::Stroke) {}
    fn fill_path(&mut self, p: &morf::vello::kurbo::BezPath) {
        black_box(p);
    }
    fn stroke_path(&mut self, p: &morf::vello::kurbo::BezPath) {
        black_box(p);
    }
    fn fill_blurred_rounded_rect(&mut self, _: &morf::vello::kurbo::Rect, _: f32, _: f32, _: bool) {
    }
    fn push_clip(&mut self, _: &morf::vello::kurbo::BezPath) {}
    fn pop_clip(&mut self) {}
    fn push_layer(&mut self, _: morf::vello::peniko::BlendMode, _: f32) {}
    fn pop_layer(&mut self) {}
    fn glyphs(&mut self, _: &morf::scene::Text) {}
}

fn ms(mut f: impl FnMut()) -> f64 {
    let n = 50;
    let t = Instant::now();
    for _ in 0..n {
        f();
    }
    t.elapsed().as_secs_f64() * 1000. / n as f64
}

fn pill() -> El {
    let control = |id: &str| block(28.0, 28.0).pill().fill(Role::Primary).id(id);
    let tab = col([control("plus"), control("phase"), control("warp")])
        .gap(10.0)
        .pad(22.0)
        .min_w(92.0)
        .id("tab")
        .shell(12.0, Role::Raised);
    col([
        tab,
        row([text("welded")]).size(520.0, 230.0).pad(L).id("panel"),
    ])
    .align(Align::Start)
    .weld()
    .fill(Role::Surface)
}

#[test]
fn what_a_frame_costs() {
    let font = epaint_default_fonts::HACK_REGULAR;
    let spec = SceneSpec::new(pill()).font(Font::new(font).unwrap());
    let resolve_ms = ms(|| {
        black_box(resolve(black_box(&spec)).unwrap());
    });
    println!("pill resolve (union + shell + text) {resolve_ms:8.3} ms");
    let mut ui = Ui::default().font(Font::new(font).unwrap());
    let mut v = 0.3;
    let frame = ms(|| {
        let root = col([
            slider(&mut ui, "a", "A", &mut v, 0.0..=1.0).el.into_el(),
            knob(&mut ui, "k", "K", &mut v, 0.0..=1.0).el.into_el(),
        ])
        .pad(M);
        black_box(
            ui.frame(
                root,
                Some(Size::new(300.0, 300.0)),
                PointerInput::default(),
                0.016,
            )
            .unwrap()
            .scene
            .paint
            .len(),
        );
    });
    println!("Ui::frame, sliders + knob         {frame:8.3} ms");
    let resolved = resolve(&spec).unwrap();
    // `paint` is what morf-preview calls, so it is what is timed.
    let walk = ms(|| {
        morf::vello::paint(&mut Sink, &resolved, morf::vello::kurbo::Affine::IDENTITY).unwrap();
    });
    println!("morf paint walk                    {walk:8.3} ms");
}
