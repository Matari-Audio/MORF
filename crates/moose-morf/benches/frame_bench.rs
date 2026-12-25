//! Frame-time harness for the GPU-presented editor path (spec `docs/specs/render-perf.md`).
//!
//! Editors run through `MorfEditor::tick` with the offscreen present image as their frame, exactly the
//! swapchain path minus `vkQueuePresentKHR`, frame after frame as a host drives them. Scenes:
//! - Grid72: 1600x912 logical at 2x, 72 cards, each a bordered panel, a knob arc, a 20-point curve and
//!   a meter;
//! - relay-shaped: 616x218 at 2x (relay's default size), title, two text fields, a status line, four mic rows
//!   with stereo meters and four main meter rails; every meter moves each frame, as when audio plays;
//! - stress: 1600x912 at 2x, 480 cells (30x16; old MORF's layout budget refuses 800), each a rounded panel, a text label and a meter;
//! - zgui comparison scenes (`zgui_comparison_frame_costs`), the same scenes the local zgui harness renders:
//!   knobs (77 racks x 29 canvas knobs plus pads, 2,319 elements, 1280x800; again with `canvas_keyed` knobs), text (60 two-column rows,
//!   800x912), fx (96 gradient tiles with drop shadows, 1600x912) and a resize storm over the 72-card scene.
//!
//! `FRAME_SCALE` (default 2) sets the device scale.
//!
//! Text uses Liberation Sans from `/usr/share/fonts` (the scenes without text run when it is missing).
//! Per scenario it reports medians over `N` frames of:
//! - `wall`: the change (a resize's reallocation) plus the whole `tick` (input pump, build, layout, damage
//!   diff, encode, upload, submit). Frames run in flight, so a GPU-bound stream shows up here as the wait
//!   for an earlier frame's slot;
//! - `gpu`: the timestamp span of the newest frame the GPU has finished (0 when no frame ran);
//! - `allocs`/`alloc KiB`: Rust heap allocations made by the frame thread inside `tick`;
//! - `upload KiB`: primitive/style bytes plus atlas bytes the frame sent to the GPU.
//!
//! ```text
//! MORF_REQUIRE_GPU=1 build-slot cargo bench --profile perf -p moose-morf --features vulkan-ffi \
//!     --bench frame_bench
//! ```

#[cfg(target_os = "linux")]
mod linux_bench {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    use moose_morf::editor::GpuActiveBackend;
    use moose_morf::{MorfEditor, ParentWindow, PresentConfig};
    use morf::geometry::Point;
    use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
    use morf::host::View;
    use morf::prelude::{Font, block, col, grid, row, stack, text};
    use morf::raw::{CanvasKey, canvas_keyed, canvas_sized};
    use morf::{Color, Ui};

    struct Counting;
    static ALLOCS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    /// Allocations made inside `View::build` (the element tree), so the rest of a frame can be told apart.
    static BUILD_ALLOCS: AtomicU64 = AtomicU64::new(0);
    /// Nanoseconds spent in `View::build`.
    static BUILD_NS: AtomicU64 = AtomicU64::new(0);
    thread_local! { static COUNT: Cell<bool> = const { Cell::new(false) }; }
    fn note(size: usize) {
        if COUNT.with(Cell::get) {
            ALLOCS.fetch_add(1, Relaxed);
            BYTES.fetch_add(size as u64, Relaxed);
        }
    }
    // SAFETY: forwards every call to `System` unchanged; the counters are lock-free atomics.
    #[allow(unsafe_code)]
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            note(l.size());
            unsafe { System.alloc(l) }
        }
        unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
            note(l.size());
            unsafe { System.alloc_zeroed(l) }
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            note(n);
            unsafe { System.realloc(p, l, n) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            unsafe { System.dealloc(p, l) }
        }
    }
    #[global_allocator]
    static GLOBAL: Counting = Counting;

    const COLS: usize = 12;
    const ROWS: usize = 6;
    const W: u32 = 1600;
    const H: u32 = 912;
    fn scale() -> f64 {
        std::env::var("FRAME_SCALE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(2.0)
    }
    const WARM: usize = 10;
    const N: usize = 60;

    pub(super) fn bench_mode() -> bool {
        std::env::args().skip(1).any(|a| a == "--bench") && !cfg!(debug_assertions)
    }

    fn sample_counts() -> (usize, usize) {
        if bench_mode() { (WARM, N) } else { (1, 1) }
    }

    /// What the harness changes between frames: one meter, or every card's meter and curve phase.
    #[derive(Default)]
    struct Knobs {
        meter0: AtomicU32,
        all: AtomicU32,
        changed: AtomicBool,
    }
    impl Knobs {
        fn set(&self, meter0: f32, all: f32) {
            self.meter0.store(meter0.to_bits(), Relaxed);
            self.all.store(all.to_bits(), Relaxed);
            self.changed.store(true, Relaxed);
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Grid72,
        Relay,
        Stress,
        Knobs,
        KnobsKeyed,
        Text,
        Fx,
    }

    struct BenchScene(Arc<Knobs>, Kind, Option<Font>);
    impl View for BenchScene {
        fn changed(&mut self) -> bool {
            self.0.changed.swap(false, Relaxed)
        }
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            let (a, t0) = (ALLOCS.load(Relaxed), Instant::now());
            let el = match (self.1, &self.2) {
                (Kind::Relay, Some(f)) => self.relay(f),
                (Kind::Stress, Some(f)) => self.stress(f),
                (Kind::Knobs, Some(f)) => self.knobs(ui, f, false),
                (Kind::KnobsKeyed, Some(f)) => self.knobs(ui, f, true),
                (Kind::Text, Some(f)) => self.text_list(ui, f),
                (Kind::Fx, _) => self.fx(),
                _ => self.tree(ui),
            };
            BUILD_ALLOCS.fetch_add(ALLOCS.load(Relaxed) - a, Relaxed);
            BUILD_NS.fetch_add(t0.elapsed().as_nanos() as u64, Relaxed);
            el
        }
    }

    const INK: Color = Color::oklch(0.9, 0.02, 260.0);
    const LIME: Color = Color::oklch(0.85, 0.2, 135.0);
    const BG: Color = Color::oklch(0.12, 0.01, 260.0);
    const PANEL: Color = Color::oklch(0.2, 0.01, 260.0);

    impl BenchScene {
        fn levels(&self) -> (f32, f32) {
            (
                f32::from_bits(self.0.meter0.load(Relaxed)),
                f32::from_bits(self.0.all.load(Relaxed)),
            )
        }

        fn relay(&self, f: &Font) -> morf::El {
            let (m0, all) = self.levels();
            let lvl = |i: usize| {
                if i == 0 {
                    m0
                } else {
                    (0.4 + all * (1.0 + i as f32 * 0.37) + i as f32 * 0.13).fract()
                }
            };
            let t = |s: &str, size: f32| text(s).font(f.clone()).text_size(size).fill(INK);
            let field = |label: &str, value: &str| {
                row([t(label, 10.0), t(value, 12.0)])
                    .gap(8.0)
                    .pad(6.0)
                    .fill(PANEL)
                    .radius(4.0)
            };
            let rail =
                |l: f32, w: f32, h: f32| col([block(w, h * (1.0 - l)), block(w, h * l).fill(LIME)]);
            let left = col([
                t("RELAY", 20.0),
                field("ROOM", "studio-a-late-session"),
                field("PASSWORD", "hunter2-but-longer"),
                t("LINKED  48 kHz  opus 256k  12 ms", 10.0),
            ])
            .gap(8.0);
            let mics = col((0..4).map(|m| {
                row([
                    t(["Vocal", "Guitar", "Room L", "Room R"][m], 11.0),
                    rail(lvl(4 + 2 * m), 5.0, 22.0),
                    rail(lvl(5 + 2 * m), 5.0, 22.0),
                ])
                .gap(5.0)
            }))
            .gap(6.0);
            let rails = row((0..4).map(|i| rail(lvl(i), 9.0, 160.0))).gap(5.0);
            row([left, mics, rails]).gap(18.0).pad(14.0).fill(BG)
        }

        fn stress(&self, f: &Font) -> morf::El {
            let (m0, all) = self.levels();
            grid(
                30,
                (0..480).map(|i| {
                    let l = if i == 0 {
                        m0
                    } else {
                        (0.5 + all + i as f32 * 0.0011).fract()
                    };
                    stack([
                        block(46.0, 50.0)
                            .fill(PANEL)
                            .stroke(Color::oklch(0.4, 0.02, 260.0), 1.0)
                            .radius(5.0),
                        row([
                            text(["Kick", "Snr", "Hat", "Tom"][i % 4])
                                .font(f.clone())
                                .text_size(9.0)
                                .fill(INK),
                            col([
                                block(4.0, 42.0 * (1.0 - l)),
                                block(4.0, 42.0 * l).fill(LIME),
                            ]),
                        ])
                        .gap(2.0)
                        .pad(3.0),
                    ])
                }),
            )
            .gap(4.0)
            .pad(8.0)
            .fill(BG)
        }

        /// 77 racks of 29 canvas knobs, then pads up to 2,319 elements (the scene zgui's harness renders too). `keyed`:
        /// each rack is memoized with `ui.memo` on its knob values and each knob is a `canvas_keyed`, so unchanged racks
        /// skip build, layout, and emit and unchanged knobs in a dirty rack still reuse last frame's draws.
        fn knobs(&self, ui: &mut Ui, f: &Font, keyed: bool) -> morf::El {
            let (one, _) = self.levels();
            let make_rack = |r: usize| {
                row((0..29).map(move |c| {
                    let v = if r == 10 && c == 5 { one } else { 0.25 };
                    let draw = move |b: morf::Rect| {
                        let mut arc = Path::new();
                        arc.arc(
                            Point {
                                x: b.x + b.w / 2.0,
                                y: b.y + b.h / 2.0,
                            },
                            b.h * 0.4,
                            -2.35,
                            4.7 * v,
                        );
                        vec![Draw::stroke(
                            arc,
                            Paint::Solid([0.3, 0.7, 1.0, 1.0]),
                            StrokeStyle {
                                width: 1.5,
                                cap: Cap::Round,
                                ..StrokeStyle::default()
                            },
                        )]
                    };
                    if keyed {
                        canvas_keyed(CanvasKey::new(0).f32(v).finish(), draw)
                    } else {
                        canvas_sized(draw)
                    }
                    .size(10.0, 8.0)
                }))
                .gap(2.0)
                .pad(2.0)
                .fill(PANEL)
                .radius(3.0)
            };
            let racks = (0..77).map(|r| {
                if keyed {
                    let rk = CanvasKey::new(r as u64)
                        .f32(if r == 10 { one } else { 0.25 })
                        .finish();
                    ui.memo(r as u64, rk, |_| make_rack(r))
                } else {
                    make_rack(r)
                }
            });
            let pads = (1 + 77 + 77 * 29..2319).map(|_| {
                text("B")
                    .font(f.clone())
                    .text_size(9.0)
                    .fill(INK)
                    .pad((4.0, 1.0))
            });
            col(racks.chain(pads)).gap(2.0).pad(4.0).fill(BG)
        }

        /// 60 rows of a fixed name and a value that every phase change rewrites; each row is memoized on its value.
        fn text_list(&self, ui: &mut Ui, f: &Font) -> morf::El {
            let (one, all) = self.levels();
            col((0..60).map(|i| {
                let v = if i == 0 {
                    one
                } else {
                    (all + i as f32 * 0.017).fract()
                };
                let key = CanvasKey::new(i as u64).f32(v).finish();
                ui.memo(i as u64, key, |_| {
                    let name =
                        morf::text_fmt(format_args!("Track {i:02} - Lead synth layer {}", i % 7))
                            .font(f.clone())
                            .text_size(12.0)
                            .fill(INK);
                    let val = morf::text_fmt(format_args!(
                        "{:+.2} dB  {:>5.1}%  peak {:.3}",
                        v * 24.0 - 12.0,
                        v * 100.0,
                        v
                    ))
                    .font(f.clone())
                    .text_size(12.0)
                    .fill(INK);
                    row([name, val])
                        .gap(12.0)
                        .pad((6.0, 1.0))
                        .fill(Color::oklch(0.16, 0.01, 260.0))
                })
            }))
            .gap(1.0)
            .pad(8.0)
            .fill(BG)
        }

        /// 96 tiles, each a rounded rect with a two-stop vertical gradient and a soft drop shadow.
        fn fx(&self) -> morf::El {
            use morf::geometry::vector::{ColorStop, Gradient};
            let (one, all) = self.levels();
            grid(
                12,
                (0..96).map(|i| {
                    let hue = std::f32::consts::TAU
                        * if i == 0 {
                            one
                        } else {
                            (0.5 + all + i as f32 * 0.01).fract()
                        };
                    let rgb = |l: f32| {
                        [0, 1, 2].map(|k| l * (0.6 + 0.4 * (hue - k as f32 * 2.094).cos()))
                    };
                    let [a, b] = [rgb(0.9), rgb(0.35)].map(|[r, g, b]| [r, g, b, 1.0]);
                    block(110.0, 72.0)
                        .radius(12.0)
                        .shadow(0.0, 6.0, 14.0, 0.0, Color::oklcha(0.0, 0.0, 0.0, 0.55))
                        .fill_gradient(Gradient::linear(
                            Point { x: 0.0, y: 0.0 },
                            Point { x: 0.0, y: 72.0 },
                            [
                                ColorStop {
                                    offset: 0.0,
                                    rgba: a,
                                },
                                ColorStop {
                                    offset: 1.0,
                                    rgba: b,
                                },
                            ],
                        ))
                }),
            )
            .gap(18.0)
            .pad(24.0)
            .fill(BG)
        }

        fn tree(&self, _ui: &mut Ui) -> morf::El {
            let (m0, all) = self.levels();
            let cards = (0..COLS * ROWS).map(|i| {
                let lvl = if i == 0 {
                    m0
                } else {
                    (0.5 + all + i as f32 * 0.003).fract()
                };
                let phase = all * 10.0;
                let art = canvas_keyed(CanvasKey::new(2).f32(phase).finish(), move |r| {
                    let mut arc = Path::new();
                    arc.arc(
                        Point {
                            x: r.x + 50.0,
                            y: r.y + 45.0,
                        },
                        35.0,
                        -2.35,
                        4.7,
                    );
                    let mut curve = Path::new();
                    curve.move_to(Point {
                        x: r.x,
                        y: r.y + 115.0,
                    });
                    for k in 1..20 {
                        curve.line_to(Point {
                            x: r.x + k as f32 * 5.2,
                            y: r.y + 115.0 - (k as f32 * 0.7 + phase).sin().abs() * 18.0,
                        });
                    }
                    vec![
                        Draw::stroke(
                            arc,
                            Paint::Solid([0.3, 0.7, 1.0, 1.0]),
                            StrokeStyle {
                                width: 5.0,
                                cap: Cap::Round,
                                ..StrokeStyle::default()
                            },
                        ),
                        Draw::stroke(
                            curve,
                            Paint::Solid([0.9, 0.6, 0.2, 1.0]),
                            StrokeStyle {
                                width: 2.0,
                                ..StrokeStyle::default()
                            },
                        ),
                    ]
                })
                .size(100.0, 125.0);
                let meter = col([
                    block(5.0, 100.0 * (1.0 - lvl)),
                    block(5.0, 100.0 * lvl)
                        .fill(Color::oklch(0.8, 0.2, 145.0))
                        .radius(2.0),
                ]);
                stack([
                    block(120.0, 135.0)
                        .fill(Color::oklch(0.2, 0.01, 260.0))
                        .stroke(Color::oklch(0.4, 0.02, 260.0), 1.0)
                        .radius(10.0),
                    row([art, meter]).gap(5.0).pad(5.0),
                ])
            });
            grid(COLS, cards)
                .gap(10.0)
                .pad(20.0)
                .fill(Color::oklch(0.12, 0.01, 260.0))
        }
    }

    #[derive(Default)]
    struct Samples {
        wall: Vec<f64>,
        gpu: Vec<f64>,
        allocs: Vec<f64>,
        build: Vec<f64>,
        alloc_kib: Vec<f64>,
        upload_kib: Vec<f64>,
    }
    fn median(v: &mut [f64]) -> f64 {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
    }

    fn run(
        ed: &mut MorfEditor<BenchScene>,
        name: &str,
        mut step: impl FnMut(&mut MorfEditor<BenchScene>, usize),
    ) -> [f64; 5] {
        let (warm, n) = sample_counts();
        let mut s = Samples::default();
        for i in 0..warm + n {
            let before = ed.last_gpu_receipt().map(|r| r.frame_index);
            let (a0, b0, c0) = (
                ALLOCS.load(Relaxed),
                BYTES.load(Relaxed),
                BUILD_ALLOCS.load(Relaxed),
            );
            COUNT.with(|c| c.set(true));
            let t = Instant::now();
            // The change itself is timed: a resize reallocates what the new size needs.
            step(ed, i);
            ed.tick(1.0 / 60.0).expect("tick");
            let wall = t.elapsed().as_secs_f64() * 1e3;
            COUNT.with(|c| c.set(false));
            let r = ed
                .last_gpu_receipt()
                .filter(|r| Some(r.frame_index) != before);
            if i < warm {
                continue;
            }
            s.wall.push(wall);
            s.gpu
                .push(r.and_then(|r| r.gpu_ns).map_or(0.0, |ns| ns as f64 / 1e6));
            s.allocs.push((ALLOCS.load(Relaxed) - a0) as f64);
            s.build.push((BUILD_ALLOCS.load(Relaxed) - c0) as f64);
            s.alloc_kib.push((BYTES.load(Relaxed) - b0) as f64 / 1024.0);
            s.upload_kib
                .push(r.map_or(0.0, |r| (r.uploaded_bytes + r.atlas_bytes) as f64 / 1024.0));
        }
        let build = median(&mut s.build);
        let row = [
            &mut s.wall,
            &mut s.gpu,
            &mut s.allocs,
            &mut s.alloc_kib,
            &mut s.upload_kib,
        ]
        .map(|v| median(v));
        let (p95, max) = (
            s.wall[(s.wall.len() * 95).div_ceil(100).max(1) - 1],
            s.wall.last().copied().unwrap_or(f64::NAN),
        );
        eprintln!(
            "FRAME {name:<16} {:>8.3} {:>8.3} {:>8.3} {:>8.3} {:>8.0} {:>8.0} {:>10.1} {:>10.1}",
            row[0], p95, max, row[1], row[2], build, row[3], row[4]
        );
        row
    }

    fn open(
        kind: Kind,
        w: u32,
        h: u32,
        font: Option<Font>,
    ) -> Option<(Box<MorfEditor<BenchScene>>, Arc<Knobs>)> {
        let knobs = Arc::new(Knobs::default());
        knobs.set(0.3, 0.0);
        let t = Instant::now();
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                w,
                h,
                scale(),
                "FrameBench",
                BenchScene(knobs.clone(), kind, font),
            )
            .expect("open"),
        );
        if ed.gpu_backend() != GpuActiveBackend::Vulkan {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
            );
            // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
            eprintln!("no Vulkan 1.3 hardware adapter: frame bench skipped");
            return None;
        }
        ed.set_present_config(Some(PresentConfig::default()));
        ed.tick(1.0 / 60.0).expect("first frame");
        let first = t.elapsed().as_secs_f64() * 1e3;
        for _ in 0..2 {
            ed.tick(1.0 / 60.0).expect("open frames");
        }
        let load = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
        let rss = std::fs::read_to_string("/proc/self/status")
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:").map(|v| v.trim().to_owned()))
            .unwrap_or_default();
        eprintln!(
            "FRAME {}x{} px, {} GPU primitives, first frame {first:.1} ms, RSS {rss}, load {}",
            ed.pixmap().width(),
            ed.pixmap().height(),
            ed.gpu_encoder().prims().len(),
            load.trim()
        );
        eprintln!(
            "FRAME {:<16} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>10} {:>10}",
            "scenario",
            "wall ms",
            "p95",
            "max",
            "gpu ms",
            "allocs",
            "in build",
            "alloc KiB",
            "upload KiB"
        );
        Some((ed, knobs))
    }

    /// Liberation Sans from the system font directory, when installed.
    fn system_font() -> Option<Font> {
        let bytes = std::fs::read("/usr/share/fonts/liberation/LiberationSans-Regular.ttf").ok()?;
        Font::from_bytes("Liberation Sans", &bytes).ok()
    }

    pub(super) fn grid72_frame_costs() {
        let Some((mut ed, knobs)) = open(Kind::Grid72, W, H, None) else {
            return;
        };
        let idle = run(&mut ed, "idle", |_, _| {});
        let meter = run(&mut ed, "one meter", |_, i| {
            knobs.set(0.2 + 0.6 * (i % 2) as f32, 0.0)
        });
        let all = run(&mut ed, "all cards change", |_, i| {
            knobs.set(0.3, i as f32 * 0.013)
        });
        let resize = run(&mut ed, "resize", |ed, i| {
            ed.resize(W - 40 * (i % 2) as u32, H, scale())
        });
        assert!(
            ed.gpu_encoder().is_complete(),
            "the bench scene must stay on the GPU path"
        );
        // A frame that changed nothing submits nothing; a one-meter frame uploads less than an every-card frame.
        assert!(
            idle[1] == 0.0 && idle[4] == 0.0,
            "idle frames did GPU work: {idle:?}"
        );
        assert!(
            meter[4] < all[4],
            "one meter uploaded {} KiB, every card {} KiB",
            meter[4],
            all[4]
        );
        let _ = resize;
        if !bench_mode() {
            return;
        }
        stages(&mut ed, &knobs);
        let Some(font) = system_font() else {
            // silent-skip-ok: the text scenes need Liberation Sans; the 72-card rows above still ran.
            eprintln!(
                "no /usr/share/fonts/liberation/LiberationSans-Regular.ttf: relay and stress scenes skipped"
            );
            return;
        };
        let Some((mut ed, knobs)) = open(Kind::Relay, 616, 218, Some(font.clone())) else {
            return;
        };
        run(&mut ed, "relay idle", |_, _| {});
        run(&mut ed, "relay meters", |_, i| {
            knobs.set(0.3, i as f32 * 0.021)
        });
        run(&mut ed, "relay resize", |ed, i| {
            ed.resize(616 - 40 * (i % 2) as u32, 218, scale())
        });
        assert!(
            ed.gpu_encoder().is_complete(),
            "the relay scene must stay on the GPU path"
        );
        let Some((mut ed, knobs)) = open(Kind::Stress, W, H, Some(font)) else {
            return;
        };
        run(&mut ed, "stress one", |_, i| {
            knobs.set(0.2 + 0.6 * (i % 2) as f32, 0.0)
        });
        run(&mut ed, "stress all", |_, i| {
            knobs.set(0.3, i as f32 * 0.013)
        });
        assert!(
            ed.gpu_encoder().is_complete(),
            "the stress scene must stay on the GPU path"
        );
    }

    /// One-value frames split by stage: the editor's whole `tick` and the `View::build` inside it, then on the
    /// editor's own scenes CPU ms and allocations of the damage diff (`SoftwareRenderer::prepare_scaled`), the
    /// encode culled to the damage as the editor does it and unculled (`GpuSceneEncoder::encode`), and the submit
    /// (`GpuPresenter::submit_frame`; frames run in flight, so no fence wait), plus the allocations of `View::build` inside `tick`.
    fn stages(ed: &mut MorfEditor<BenchScene>, knobs: &Knobs) {
        use morf_hal_native::{FrameDamage, GpuFrame};
        let mut scenes = Vec::new();
        for lvl in [0.2f32, 0.8] {
            knobs.set(lvl, 0.0);
            BUILD_ALLOCS.store(0, Relaxed);
            COUNT.with(|c| c.set(true));
            ed.tick(1.0 / 60.0).expect("tick");
            COUNT.with(|c| c.set(false));
            eprintln!(
                "FRAME stage build: {} allocs in View::build",
                BUILD_ALLOCS.load(Relaxed)
            );
            scenes.push(ed.driver().ui().scene().clone());
        }
        let (warm, n) = sample_counts();
        let mut t: [Vec<f64>; 5] = Default::default();
        for i in 0..warm + n {
            knobs.set([0.2, 0.8][i % 2], 0.0);
            let (t0, b0) = (Instant::now(), BUILD_NS.load(Relaxed));
            ed.tick(1.0 / 60.0).expect("tick");
            let whole = t0.elapsed().as_secs_f64() * 1e3;
            let st = ed.driver().ui().stages();
            let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
            if i >= warm {
                for (v, x) in t.iter_mut().zip([
                    whole,
                    (BUILD_NS.load(Relaxed) - b0) as f64 * 1e-6,
                    ms(st.scroll_keys),
                    ms(st.layout),
                    ms(st.emit),
                ]) {
                    v.push(x);
                }
            }
        }
        let [tick, build, scroll, layout, emit] = t.map(|mut v| median(&mut v));
        eprintln!(
            "FRAME stage tick {tick:.3} ms: View::build {build:.3}, scroll keys {scroll:.3}, layout {layout:.3}, emit {emit:.3}, the rest {:.3}",
            tick - build - scroll - layout - emit
        );
        let [w, h] = [ed.pixmap().width(), ed.pixmap().height()];
        let (mut renderer, mut encoder) = (
            morf::SoftwareRenderer::new(w, h),
            moose_morf::GpuSceneEncoder::new(),
        );
        encoder.set_persistent_records(true);
        let s = scale() as f32;
        renderer.prepare_scaled(&scenes[0], s, w, h);
        encoder.encode(&scenes[0], s, [w, h], None);
        let measure = |f: &mut dyn FnMut()| {
            let a = ALLOCS.load(Relaxed);
            COUNT.with(|c| c.set(true));
            let t0 = Instant::now();
            f();
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            COUNT.with(|c| c.set(false));
            (ms, (ALLOCS.load(Relaxed) - a) as f64)
        };
        let mut rows: [Vec<(f64, f64)>; 4] = Default::default();
        for i in 0..warm + n {
            let scene = &scenes[i % 2];
            let p = measure(&mut || renderer.prepare_scaled(scene, s, w, h));
            encoder.set_cull(None);
            let e = measure(&mut || encoder.encode(scene, s, [w, h], Some([0.0; 4])));
            let bound =
                renderer
                    .last_damage_rects()
                    .iter()
                    .fold([u32::MAX, u32::MAX, 0, 0], |b, r| {
                        [
                            b[0].min(r.x as u32),
                            b[1].min(r.y as u32),
                            b[2].max((r.x + r.w).ceil() as u32),
                            b[3].max((r.y + r.h).ceil() as u32),
                        ]
                    });
            let tile = [
                bound[0],
                bound[1],
                bound[2].saturating_sub(bound[0]).max(1),
                bound[3].saturating_sub(bound[1]).max(1),
            ];
            let damage = FrameDamage::from_tiles(&[tile]).expect("tile");
            encoder.set_cull(Some(tile.map(|v| v as f32)));
            let c = measure(&mut || encoder.encode(scene, s, [w, h], Some([0.0; 4])));
            let gpu = ed.gpu_presenter_mut();
            let sub = measure(&mut || {
                let recs: Vec<_> = if encoder.record_arena().has_pending() {
                    encoder.record_arena().pending_uploads().collect()
                } else {
                    Vec::new()
                };
                gpu.submit_frame_records(
                    &GpuFrame {
                        damage,
                        prims: encoder.prims(),
                        styles: encoder.styles(),
                        atlas_uploads: &[],
                        viewport: [w, h],
                        clear_color: None,
                        shaders: &[],
                    },
                    &recs,
                )
                .expect("submit");
                drop(recs);
                if encoder.record_arena().has_pending() {
                    encoder.records_sent();
                }
            });
            if i >= warm {
                for (r, v) in rows.iter_mut().zip([p, e, c, sub]) {
                    r.push(v);
                }
            }
        }
        for (name, r) in [
            "prepare (damage diff)",
            "encode (full)",
            "encode (culled)",
            "submit",
        ]
        .iter()
        .zip(&mut rows)
        {
            let (mut ms, mut al): (Vec<f64>, Vec<f64>) = r.iter().copied().unzip();
            eprintln!(
                "FRAME stage {name:<22} {:>8.3} ms {:>6.0} allocs",
                median(&mut ms),
                median(&mut al)
            );
        }
    }

    /// The scenes the local zgui harness (`ref-src/zgui/spikes/morf-compare`) renders, for the zgui column of
    /// `docs/specs/render-perf.md`.
    pub(super) fn zgui_comparison_frame_costs() {
        let Some(font) = system_font() else {
            // silent-skip-ok: the knob pads and the text list need Liberation Sans.
            eprintln!(
                "no /usr/share/fonts/liberation/LiberationSans-Regular.ttf: zgui comparison skipped"
            );
            return;
        };
        let Some((mut ed, knobs)) = open(Kind::Knobs, 1280, 800, Some(font.clone())) else {
            return;
        };
        run(&mut ed, "knobs steady", |_, _| {});
        run(&mut ed, "knobs one", |_, i| {
            knobs.set(0.51 + 0.26 * (i % 2) as f32, 0.0)
        });
        run(&mut ed, "knobs resize", |ed, i| {
            if i % 2 == 0 {
                ed.resize(1440, 900, scale())
            } else {
                ed.resize(1280, 800, scale())
            }
        });
        assert!(
            ed.gpu_encoder().is_complete(),
            "the knob scene must stay on the GPU path"
        );
        let Some((mut ed, knobs)) = open(Kind::KnobsKeyed, 1280, 800, Some(font.clone())) else {
            return;
        };
        run(&mut ed, "knobs one keyed", |_, i| {
            knobs.set(0.51 + 0.26 * (i % 2) as f32, 0.0)
        });
        stages(&mut ed, &knobs);
        let Some((mut ed, knobs)) = open(Kind::Text, 800, 912, Some(font)) else {
            return;
        };
        run(&mut ed, "text one", |_, i| {
            knobs.set(0.2 + 0.6 * (i % 2) as f32, 0.0)
        });
        run(&mut ed, "text all", |_, i| knobs.set(0.3, i as f32 * 0.013));
        assert!(
            ed.gpu_encoder().is_complete(),
            "the text scene must stay on the GPU path"
        );
        let Some((mut ed, knobs)) = open(Kind::Fx, W, H, None) else {
            return;
        };
        run(&mut ed, "fx one", |_, i| {
            knobs.set(0.2 + 0.6 * (i % 2) as f32, 0.0)
        });
        run(&mut ed, "fx all", |_, i| knobs.set(0.3, i as f32 * 0.013));
        assert!(
            ed.gpu_encoder().is_complete(),
            "the fx scene must stay on the GPU path"
        );
        let Some((mut ed, _)) = open(Kind::Grid72, W, H, None) else {
            return;
        };
        run(&mut ed, "resize storm", |ed, i| {
            ed.resize(
                W - (i * 37 % 400) as u32,
                H - (i * 23 % 300) as u32,
                scale(),
            )
        });
    }
}

#[cfg(target_os = "linux")]
fn main() {
    let filter = std::env::args().skip(1).find(|a| a != "--bench");
    match filter.as_deref() {
        Some("grid72") => linux_bench::grid72_frame_costs(),
        Some("zgui") => linux_bench::zgui_comparison_frame_costs(),
        _ => {
            linux_bench::grid72_frame_costs();
            if linux_bench::bench_mode() {
                linux_bench::zgui_comparison_frame_costs();
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("frame_bench requires Linux + vulkan-ffi");
}
