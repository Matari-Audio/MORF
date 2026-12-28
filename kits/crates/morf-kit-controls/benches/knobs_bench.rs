//! The zgui-comparison knobs scene (`morf-next/crates/moose-morf/tests/frame_bench.rs`, "knobs one") built from
//! kit knobs: 77 racks of 29 knobs at 10x8 px plus pads (2,319 elements, 1280x800), one knob turning per frame.
//! Here, not in `frame_bench`, because core crates may not depend on a kit. Reports medians over `N` frames of
//! wall ms (the whole `tick`), GPU ms, allocations (all, and those inside `View::build`).
//!
//! ```text
//! MORF_REQUIRE_GPU=1 build-slot cargo bench --profile perf -p morf-kit-controls --bench knobs_bench
//! ```

#[cfg(target_os = "linux")]
mod linux {
    use std::time::Instant;

    use moose_morf::editor::GpuActiveBackend;
    use moose_morf::{MorfEditor, ParentWindow, PresentConfig};
    use morf::Ui;
    use morf::host::View;
    use morf::prelude::{Color, Font, col, row, text};
    use morf_kit_controls::{KnobStyle, Tokens, Value, knob};

    // Counts this thread's allocations inside an `RtSection` while `audit` runs (moose's rt-paranoid checker).
    #[global_allocator]
    static GLOBAL: moose_core::RtCheckAlloc = moose_core::RtCheckAlloc::new();

    /// Runs `f` in a counted section: its result and the allocations it made on this thread.
    fn counted<R>(f: impl FnOnce() -> R) -> (R, u64) {
        let (r, n) = moose_core::rt::audit(|| {
            let _s = moose_core::RtSection::enter();
            f()
        });
        (r, u64::from(n))
    }

    const WARM: usize = 10;
    const N: usize = 60;

    /// One knob's value: the bench sets it, the knob reads it.
    struct Param {
        id: morf::Id,
        norm: f64,
    }
    impl Value for Param {
        fn id(&self) -> String {
            self.id.into()
        }
        fn name(&self) -> String {
            String::new()
        }
        fn hit_id(&self) -> morf::Id {
            self.id
        }
        fn label(&self) -> std::borrow::Cow<'static, str> {
            "".into()
        }
        fn norm(&self) -> f64 {
            self.norm
        }
        fn text(&self) -> String {
            String::new()
        }
        fn begin(&mut self) {}
        fn set(&mut self, norm: f64) {
            self.norm = norm;
        }
        fn end(&mut self) {}
    }

    /// `count_build`: count `View::build` on its own (sections do not nest: an inner count reads 0).
    struct Knobs {
        t: Tokens,
        params: Vec<Param>,
        font: Font,
        build_allocs: u64,
        changed: bool,
        count_build: bool,
    }
    impl View for Knobs {
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.changed)
        }
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if !self.count_build {
                return self.tree(ui);
            }
            let (el, n) = counted(|| self.tree(ui));
            self.build_allocs += n;
            el
        }
    }

    impl Knobs {
        fn tree(&mut self, ui: &mut Ui) -> morf::El {
            let (t, style) = (
                &self.t,
                KnobStyle {
                    captions: false,
                    ..KnobStyle::graphite()
                },
            );
            let mut params = self.params.iter_mut();
            let racks = (0..77).map(|_| {
                row((0..29).map(|_| {
                    knob(ui, t, params.next().expect("2,233 params"))
                        .style(style)
                        .fill()
                        .el()
                        .size(10.0, 8.0)
                }))
                .gap(2.0)
                .pad(2.0)
                .fill(t.tone(morf_kit_controls::Tone::Raised))
                .radius(3.0)
            });
            let ink = Color::oklch(0.9, 0.02, 260.0);
            let pads = (1 + 77 + 77 * 29..2319).map(|_| {
                text("B")
                    .font(self.font.clone())
                    .text_size(9.0)
                    .fill(ink)
                    .pad((4.0, 1.0))
            });
            col(racks.chain(pads))
                .gap(2.0)
                .pad(4.0)
                .fill(t.tone(morf_kit_controls::Tone::Canvas))
        }
    }

    fn percentiles(v: &mut [f64]) -> (f64, f64, f64) {
        assert!(!v.is_empty(), "percentile sample slice must not be empty");
        v.sort_by(f64::total_cmp);
        let at = |pct: f64| -> f64 {
            let idx = ((v.len() - 1) as f64 * pct).round() as usize;
            v[idx.min(v.len() - 1)]
        };
        (at(0.50), at(0.95), at(0.99))
    }

    pub(super) fn run() {
        let bench_mode =
            std::env::args().skip(1).any(|a| a == "--bench") && !cfg!(debug_assertions);
        let (warm, n) = if bench_mode { (WARM, N) } else { (0, 1) };

        let Ok(bytes) = std::fs::read("/usr/share/fonts/liberation/LiberationSans-Regular.ttf")
        else {
            // silent-skip-ok: the pads need Liberation Sans.
            eprintln!(
                "no /usr/share/fonts/liberation/LiberationSans-Regular.ttf: kit knobs bench skipped"
            );
            return;
        };
        let font = Font::from_bytes("Liberation Sans", &bytes).expect("font");
        let scale = std::env::var("FRAME_SCALE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(2.0);
        let params = (0..77 * 29)
            .map(|i| Param {
                id: morf::Id::from(format!("k{i}")),
                norm: 0.25,
            })
            .collect();
        let view = Knobs {
            t: Tokens::default(),
            params,
            font,
            build_allocs: 0,
            changed: true,
            count_build: false,
        };
        let mut ed = MorfEditor::open(ParentWindow::Headless, 1280, 800, scale, "KitKnobs", view)
            .expect("open");
        if ed.gpu_backend() != GpuActiveBackend::Vulkan {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
            );
            // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
            eprintln!("no Vulkan 1.3 hardware adapter: kit knobs bench skipped");
            return;
        }
        ed.set_present_config(Some(PresentConfig::default()));
        for _ in 0..3 {
            ed.tick(1.0 / 60.0).expect("open frames");
        }
        let load = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
        let (mut wall, mut gpu, mut all, mut build) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let turn = |ed: &mut MorfEditor<Knobs>, i: usize| {
            let v = ed.driver_mut().view_mut();
            v.params[10 * 29 + 5].norm = 0.51 + 0.26 * (i % 2) as f64;
            v.changed = true;
            ed.tick(1.0 / 60.0).expect("tick");
        };
        // Pass 1: the whole frame, counted and timed.
        for i in 0..warm + n {
            let before = ed.last_gpu_receipt().map(|r| r.frame_index);
            let t = Instant::now();
            let ((), allocs) = counted(|| turn(&mut ed, i));
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let r = ed
                .last_gpu_receipt()
                .filter(|r| Some(r.frame_index) != before);
            if i < warm {
                continue;
            }
            let r =
                r.expect("kit knobs bench requires a fresh GPU receipt on every measured frame");
            let gpu_ns = r.gpu_ns.expect(
                "kit knobs bench requires hardware GPU timestamps (gpu_ns); refusing to report 0.0 ms",
            );
            wall.push(ms);
            gpu.push(gpu_ns as f64 / 1e6);
            all.push(allocs as f64);
        }
        // Pass 2: the same frames, only `View::build` counted.
        ed.driver_mut().view_mut().count_build = true;
        for i in 0..n {
            let b0 = ed.driver().view().build_allocs;
            turn(&mut ed, i);
            build.push((ed.driver().view().build_allocs - b0) as f64);
        }
        assert!(
            ed.gpu_encoder().is_complete(),
            "the kit knob scene must stay on the GPU path"
        );
        let (wall_p50, wall_p95, wall_p99) = percentiles(&mut wall);
        let (gpu_p50, gpu_p95, gpu_p99) = percentiles(&mut gpu);
        let (all_p50, all_p95, all_p99) = percentiles(&mut all);
        let (build_p50, build_p95, build_p99) = percentiles(&mut build);
        eprintln!(
            "FRAME kit knobs one   wall p50/p95/p99 {wall_p50:.3}/{wall_p95:.3}/{wall_p99:.3} ms  gpu p50/p95/p99 {gpu_p50:.3}/{gpu_p95:.3}/{gpu_p99:.3} ms  allocs p50/p95/p99 {all_p50:.0}/{all_p95:.0}/{all_p99:.0}  in build p50/p95/p99 {build_p50:.0}/{build_p95:.0}/{build_p99:.0}  ({scale}x, load {})",
            load.split_whitespace().next().unwrap_or("?")
        );
    }
}

#[cfg(target_os = "linux")]
fn main() {
    linux::run();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("knobs_bench is Linux-only");
}
