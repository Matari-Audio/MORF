//! Hardware benchmark for MORF 2 straight-down micro-camera physical controls and procedural matte paint.
//!
//! Run on a hardware GPU (Vulkan on Linux, Metal on macOS, D3D11 on Windows):
//! ```text
//! MORF_REQUIRE_GPU=1 cargo bench --manifest-path frameworks/morf-shade/Cargo.toml \
//!     -p morf-shade --features vulkan-ffi --bench tactile_bench
//! ```

use morf::{ShaderFill, ShaderInput, ShaderParams};

#[derive(Clone, Copy, morf_shade::Params)]
#[repr(C)]
struct TactileKnobParams {
    rel_height: [f32; 4],
    rig: [f32; 4],
    light_xy: [f32; 4],
    arc_col: [f32; 4],
    body_col: [f32; 4],
}

#[derive(Clone, Copy, morf_shade::Params)]
#[repr(C)]
struct TactileChassisParams {
    base_col: [f32; 4],
    rig: [f32; 4],
    light_xy: [f32; 4],
}

static TACTILE_KNOB: ShaderFill<TactileKnobParams> = morf_shade::shader! {
    name: "tactile-knob",
    params: TactileKnobParams,
    file: "benches/shaders/tactile_knob.wgsl",
};

static TACTILE_CHASSIS: ShaderFill<TactileChassisParams> = morf_shade::shader! {
    name: "tactile-chassis",
    params: TactileChassisParams,
    file: "benches/shaders/tactile_chassis.wgsl",
};

static TACTILE_CHASSIS_TILED: ShaderFill<TactileChassisParams> = morf_shade::shader! {
    name: "tactile-chassis-tiled",
    params: TactileChassisParams,
    file: "benches/shaders/tactile_chassis_tiled.wgsl",
};

fn verify_shaders() {
    for (name, desc) in [
        ("tactile-knob", &TACTILE_KNOB.desc),
        ("tactile-chassis", &TACTILE_CHASSIS.desc),
        ("tactile-chassis-tiled", &TACTILE_CHASSIS_TILED.desc),
    ] {
        assert!(!desc.spirv.is_empty(), "{name}: missing SPIR-V");
        assert!(!desc.msl.is_empty(), "{name}: missing MSL");
        assert!(!desc.hlsl.is_empty(), "{name}: missing HLSL");
        assert!(!desc.reads_time, "{name}: should not read time");
    }

    let mut knob_params = Vec::new();
    TactileKnobParams {
        rel_height: [180.0, -90.0, 26.0, 42.0],
        rig: [2600.0, 950.0, 90.0, 0.09],
        light_xy: [0.0, -80.0, 0.65, 0.0],
        arc_col: [0.25, 1.2, 1.4, 1.0],
        body_col: [0.025, 0.027, 0.032, 0.85],
    }
    .pack(&mut knob_params);
    let knob_inp = ShaderInput {
        local: [60.0, 60.0],
        size: [120.0, 120.0],
        uv: [0.5, 0.5],
        sdf: -40.0,
        coverage: 1.0,
        time: 0.0,
        scale: 2.0,
        ..ShaderInput::default()
    };
    let knob_out = (TACTILE_KNOB.desc.cpu)(&knob_inp, &knob_params);
    assert!(
        knob_out.iter().all(|v| v.is_finite()),
        "non-finite knob output: {knob_out:?}"
    );
    assert!(
        knob_out[3] > 0.99,
        "knob center should be opaque, got alpha {}",
        knob_out[3]
    );

    let mut chassis_params = Vec::new();
    TactileChassisParams {
        base_col: [0.022, 0.024, 0.028, 0.88],
        rig: [2600.0, 950.0, 0.42, 0.35],
        light_xy: [0.0, -80.0, 0.32, 0.85],
    }
    .pack(&mut chassis_params);
    let chassis_out = (TACTILE_CHASSIS.desc.cpu)(&knob_inp, &chassis_params);
    assert!(
        chassis_out.iter().all(|v| v.is_finite()),
        "non-finite chassis output: {chassis_out:?}"
    );
    assert!(
        chassis_out[3] > 0.99,
        "chassis should be opaque, got alpha {}",
        chassis_out[3]
    );
}

#[cfg(any(
    all(target_os = "linux", feature = "vulkan-ffi"),
    all(target_os = "macos", feature = "metal-ffi"),
    all(target_os = "windows", feature = "d3d11-ffi")
))]
mod gpu_bench {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
    use std::time::Instant;

    use moose_morf::editor::GpuActiveBackend;
    use moose_morf::{MorfEditor, ParentWindow, PresentConfig};
    use morf::host::View;
    use morf::prelude::{Font, block, col, grid, image, stack, text};
    use morf::{Color, El, ShaderInput, ShaderParams, Ui};

    use super::{
        TACTILE_CHASSIS, TACTILE_CHASSIS_TILED, TACTILE_KNOB, TactileChassisParams,
        TactileKnobParams,
    };

    const W: u32 = 1600;
    const H: u32 = 912;
    const COLS: usize = 8;
    const ROWS: usize = 5;
    const WARM: usize = 12;
    const N: usize = 60;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LayoutMode {
        BatchedAlu,
        BatchedTiled,
        BatchedBaked,
        InterleavedAlu,
    }

    #[derive(Default)]
    struct State {
        knob0: AtomicU32,
        all: AtomicU32,
        changed: AtomicBool,
    }
    impl State {
        fn set(&self, k0: f32, all: f32) {
            self.knob0.store(k0.to_bits(), Relaxed);
            self.all.store(all.to_bits(), Relaxed);
            self.changed.store(true, Relaxed);
        }
    }

    struct TactileScene {
        state: Arc<State>,
        mode: LayoutMode,
        tile: morf::Image,
        baked: morf::Image,
        font: Option<Font>,
    }

    impl TactileScene {
        fn chassis_params() -> TactileChassisParams {
            TactileChassisParams {
                base_col: [0.022, 0.024, 0.028, 0.88],
                rig: [2600.0, 950.0, 0.42, 0.35],
                light_xy: [0.0, -80.0, 0.32, 0.85],
            }
        }
        fn tiled_params() -> TactileChassisParams {
            TactileChassisParams {
                base_col: [0.022, 0.024, 0.028, 0.88],
                rig: [2600.0, 950.0, 0.42, 0.35],
                light_xy: [0.0, -80.0, 0.35, 1.0 / 256.0],
            }
        }
        fn knob_params(i: usize, val: f32) -> TactileKnobParams {
            let cx = (i % COLS) as f32 * 185.0 + 135.0 - W as f32 * 0.5;
            let cy = (i / COLS) as f32 * 165.0 + 120.0 - H as f32 * 0.5;
            TactileKnobParams {
                rel_height: [cx, cy, 26.0, 42.0],
                rig: [2600.0, 950.0, 90.0, 0.09],
                light_xy: [0.0, -80.0, val, 0.0],
                arc_col: [0.22, 0.95, 1.15, 1.0],
                body_col: [0.025, 0.027, 0.032, 0.85],
            }
        }
        fn label(&self, s: &'static str) -> El {
            let t = text(s)
                .text_size(11.0)
                .fill(Color::oklch(0.75, 0.02, 250.0));
            if let Some(f) = &self.font {
                t.font(f.clone())
            } else {
                t
            }
        }
    }

    impl View for TactileScene {
        fn changed(&mut self) -> bool {
            self.state.changed.swap(false, Relaxed)
        }
        fn build(&mut self, _ui: &mut Ui) -> El {
            let k0 = f32::from_bits(self.state.knob0.load(Relaxed));
            let all = f32::from_bits(self.state.all.load(Relaxed));
            let val = |i: usize| {
                if i == 0 {
                    k0
                } else {
                    (0.25 + all + i as f32 * 0.021).fract()
                }
            };

            let bg = match self.mode {
                LayoutMode::BatchedAlu | LayoutMode::InterleavedAlu => {
                    block(W as f32, H as f32).shader(&TACTILE_CHASSIS, Self::chassis_params())
                }
                LayoutMode::BatchedTiled => block(W as f32, H as f32)
                    .shader(&TACTILE_CHASSIS_TILED, Self::tiled_params())
                    .shader_image(self.tile.clone()),
                LayoutMode::BatchedBaked => image(self.baked.clone()).size(W as f32, H as f32),
            };

            if self.mode == LayoutMode::InterleavedAlu {
                let cells = (0..COLS * ROWS).map(|i| {
                    col([
                        block(128.0, 128.0).shader(&TACTILE_KNOB, Self::knob_params(i, val(i))),
                        self.label("DRIVE"),
                    ])
                    .gap(4.0)
                    .size(175.0, 155.0)
                });
                return stack([bg, grid(COLS, cells).gap(10.0).pad(40.0)]);
            }

            // Contiguous batching: all 40 knobs in one layer -> single BindShader + DrawInstanced(6, 40),
            // followed by all 40 labels in a single Quad/Glyph batch.
            let knob_cells = (0..COLS * ROWS).map(|i| {
                col([block(128.0, 128.0).shader(&TACTILE_KNOB, Self::knob_params(i, val(i)))])
                    .size(175.0, 155.0)
            });
            let label_cells = (0..COLS * ROWS)
                .map(|_| col([block(128.0, 132.0), self.label("DRIVE")]).size(175.0, 155.0));
            stack([
                bg,
                grid(COLS, knob_cells).gap(10.0).pad(40.0),
                grid(COLS, label_cells).gap(10.0).pad(40.0),
            ])
        }
    }

    /// Generates a seamless 256x256 tileable powder-coat material map
    /// (R: height/AO, GB: normal xy, A: roughness delta).
    fn bake_powder_coat_tile(side: u32) -> morf::Image {
        let n = side as usize;
        let hash = |x: i32, y: i32, p: i32| -> f32 {
            let wx = x.rem_euclid(p) as f32;
            let wy = y.rem_euclid(p) as f32;
            let qx = (wx * 0.1031).fract();
            let qy = (wy * 0.1030).fract();
            let d = qx * (qy + 33.33) + qy * (qx + 33.33);
            ((qx + qy) * d).fract()
        };
        let periodic_noise = |u: f32, v: f32, period: i32| -> (f32, f32, f32) {
            let x = u * period as f32;
            let y = v * period as f32;
            let ix = x.floor() as i32;
            let iy = y.floor() as i32;
            let fx = x - x.floor();
            let fy = y - y.floor();
            let ux = fx * fx * (3.0 - 2.0 * fx);
            let uy = fy * fy * (3.0 - 2.0 * fy);
            let dux = 6.0 * fx * (1.0 - fx);
            let duy = 6.0 * fy * (1.0 - fy);
            let a = hash(ix, iy, period);
            let b = hash(ix + 1, iy, period);
            let c = hash(ix, iy + 1, period);
            let d = hash(ix + 1, iy + 1, period);
            let k1 = b - a;
            let k2 = c - a;
            let k3 = a - b - c + d;
            (
                a + k1 * ux + k2 * uy + k3 * ux * uy,
                dux * (k1 + k3 * uy),
                duy * (k2 + k3 * ux),
            )
        };
        let mut rgba = vec![0u8; n * n * 4];
        for y in 0..n {
            let v = (y as f32 + 0.5) / n as f32;
            for x in 0..n {
                let u = (x as f32 + 0.5) / n as f32;
                let (m_val, m_dx, m_dy) = periodic_noise(u, v, 24);
                let (f_val, f_dx, f_dy) = periodic_noise(u, v, 96);
                let (s_val, s_dx, s_dy) = periodic_noise(u, v, 192);
                let h = (m_val * 0.35 + f_val * 0.45 + s_val * 0.20).clamp(0.0, 1.0);
                let nx = (-(m_dx * 0.35 + f_dx * 0.50 + s_dx * 0.25)).clamp(-1.0, 1.0);
                let ny = (-(m_dy * 0.35 + f_dy * 0.50 + s_dy * 0.25)).clamp(-1.0, 1.0);
                let rough = (0.5 + (f_val - 0.5) * 0.6 + (s_val - 0.5) * 0.4).clamp(0.0, 1.0);
                let idx = (y * n + x) * 4;
                rgba[idx] = (h * 255.0).round() as u8;
                rgba[idx + 1] = ((nx * 0.5 + 0.5) * 255.0).round() as u8;
                rgba[idx + 2] = ((ny * 0.5 + 0.5) * 255.0).round() as u8;
                rgba[idx + 3] = (rough * 255.0).round() as u8;
            }
        }
        morf::Image::from_rgba(side, side, rgba).expect("tile image")
    }

    fn bake_static_chassis(w: u32, h: u32) -> morf::Image {
        let mut params = Vec::new();
        TactileScene::chassis_params().pack(&mut params);
        // Bake at 1/2 linear resolution (800x456) — fine matte grain stays crisp via bilinear sampling.
        let (bw, bh) = (w / 2, h / 2);
        let mut rgba = vec![0u8; (bw * bh * 4) as usize];
        for y in 0..bh {
            for x in 0..bw {
                let inp = ShaderInput {
                    local: [x as f32 * 2.0, y as f32 * 2.0],
                    size: [w as f32, h as f32],
                    uv: [(x as f32 + 0.5) / bw as f32, (y as f32 + 0.5) / bh as f32],
                    sdf: -100.0,
                    coverage: 1.0,
                    time: 0.0,
                    scale: 1.0,
                    ..ShaderInput::default()
                };
                let c = (TACTILE_CHASSIS.desc.cpu)(&inp, &params);
                let idx = ((y * bw + x) * 4) as usize;
                for ch in 0..3 {
                    let srgb = if c[ch] <= 0.003_130_8 {
                        c[ch] * 12.92
                    } else {
                        1.055 * c[ch].clamp(0.0, 1.0).powf(1.0 / 2.4) - 0.055
                    };
                    rgba[idx + ch] = (srgb.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
                rgba[idx + 3] = 255;
            }
        }
        morf::Image::from_rgba(bw, bh, rgba).expect("baked chassis")
    }

    fn median(v: &mut [f64]) -> f64 {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
    }

    fn run_case(
        ed: &mut MorfEditor<TactileScene>,
        label: &str,
        mut step: impl FnMut(&mut MorfEditor<TactileScene>, usize),
    ) {
        let (mut walls, mut gpus, mut draws, mut uploads) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for i in 0..WARM + N {
            let before = ed.last_gpu_receipt().map(|r| r.frame_index);
            let t0 = Instant::now();
            step(ed, i);
            ed.tick(1.0 / 60.0).expect("tick");
            let wall = t0.elapsed().as_secs_f64() * 1e3;
            let r = ed
                .last_gpu_receipt()
                .filter(|r| Some(r.frame_index) != before);
            if i < WARM {
                continue;
            }
            walls.push(wall);
            gpus.push(r.and_then(|r| r.gpu_ns).map_or(0.0, |ns| ns as f64 / 1e6));
            draws.push(r.map_or(0.0, |r| r.draw_calls as f64));
            uploads.push(r.map_or(0.0, |r| (r.uploaded_bytes + r.atlas_bytes) as f64 / 1024.0));
        }
        let w_med = median(&mut walls);
        let p95 = walls[(walls.len() * 95).div_ceil(100).max(1) - 1];
        let g_med = median(&mut gpus);
        let d_med = median(&mut draws);
        let u_med = median(&mut uploads);
        eprintln!(
            "TACTILE {label:<24} wall={w_med:>6.3} ms (p95={p95:>6.3})  gpu={g_med:>6.3} ms  draws={d_med:>4.0}  up={u_med:>6.1} KiB"
        );
    }

    fn open_mode(
        mode: LayoutMode,
        tile: &morf::Image,
        baked: &morf::Image,
        font: Option<&Font>,
    ) -> Option<(Box<MorfEditor<TactileScene>>, Arc<State>)> {
        let state = Arc::new(State::default());
        state.set(0.5, 0.0);
        let scene = TactileScene {
            state: state.clone(),
            mode,
            tile: tile.clone(),
            baked: baked.clone(),
            font: font.cloned(),
        };
        let mut ed = Box::new(
            MorfEditor::open(ParentWindow::Headless, W, H, 2.0, "TactileBench", scene)
                .expect("open"),
        );
        if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but no hardware GPU adapter"
            );
            eprintln!("TACTILE skipped: no hardware GPU adapter");
            return None;
        }
        ed.set_present_config(Some(PresentConfig::default()));
        for _ in 0..3 {
            ed.tick(1.0 / 60.0).expect("warm");
        }
        Some((ed, state))
    }

    pub(super) fn run() {
        let t_tile = Instant::now();
        let tile = bake_powder_coat_tile(256);
        let tile_ms = t_tile.elapsed().as_secs_f64() * 1e3;
        let t_bake = Instant::now();
        let baked = bake_static_chassis(W, H);
        let bake_ms = t_bake.elapsed().as_secs_f64() * 1e3;
        let font = std::fs::read("/usr/share/fonts/liberation/LiberationSans-Regular.ttf")
            .ok()
            .and_then(|b| Font::from_bytes("Liberation Sans", &b).ok());
        eprintln!(
            "TACTILE startup bake: 256x256 tile={tile_ms:.2} ms, static 800x456 chassis={bake_ms:.2} ms"
        );
        eprintln!(
            "TACTILE viewport: {}x{} px (2x scale), 40 physical knobs + matte paint chassis",
            W * 2,
            H * 2
        );

        let Some((mut ed, st)) = open_mode(LayoutMode::BatchedAlu, &tile, &baked, font.as_ref())
        else {
            return;
        };
        eprintln!("TACTILE backend: {:?}", ed.gpu_backend());
        run_case(&mut ed, "idle (0 Hz)", |_, _| {});
        run_case(&mut ed, "1 knob  (ALU matte)", |_, i| {
            st.set(0.15 + 0.7 * (i % 2) as f32, 0.0);
        });
        run_case(&mut ed, "40 knobs (batched ALU)", |_, i| {
            st.set(0.3, (i as f32 * 0.037).fract());
        });
        run_case(&mut ed, "resize  (ALU matte)", |e, i| {
            if i % 2 == 0 {
                e.resize(W - 64, H - 36, 2.0);
            } else {
                e.resize(W, H, 2.0);
            }
        });

        let Some((mut ed, st)) = open_mode(LayoutMode::BatchedTiled, &tile, &baked, font.as_ref())
        else {
            return;
        };
        run_case(&mut ed, "1 knob  (tiled 256)", |_, i| {
            st.set(0.15 + 0.7 * (i % 2) as f32, 0.0);
        });
        run_case(&mut ed, "40 knobs (batched tiled)", |_, i| {
            st.set(0.3, (i as f32 * 0.037).fract());
        });
        run_case(&mut ed, "resize  (tiled 256)", |e, i| {
            if i % 2 == 0 {
                e.resize(W - 64, H - 36, 2.0);
            } else {
                e.resize(W, H, 2.0);
            }
        });

        let Some((mut ed, st)) = open_mode(LayoutMode::BatchedBaked, &tile, &baked, font.as_ref())
        else {
            return;
        };
        run_case(&mut ed, "1 knob  (baked img)", |_, i| {
            st.set(0.15 + 0.7 * (i % 2) as f32, 0.0);
        });
        run_case(&mut ed, "40 knobs (batched baked)", |_, i| {
            st.set(0.3, (i as f32 * 0.037).fract());
        });

        let Some((mut ed, st)) =
            open_mode(LayoutMode::InterleavedAlu, &tile, &baked, font.as_ref())
        else {
            return;
        };
        run_case(&mut ed, "40 knobs (INTERLEAVED)", |_, i| {
            st.set(0.3, (i as f32 * 0.037).fract());
        });
    }
}

fn main() {
    verify_shaders();
    #[cfg(any(
        all(target_os = "linux", feature = "vulkan-ffi"),
        all(target_os = "macos", feature = "metal-ffi"),
        all(target_os = "windows", feature = "d3d11-ffi")
    ))]
    gpu_bench::run();
    #[cfg(not(any(
        all(target_os = "linux", feature = "vulkan-ffi"),
        all(target_os = "macos", feature = "metal-ffi"),
        all(target_os = "windows", feature = "d3d11-ffi")
    )))]
    eprintln!(
        "TACTILE shader codegen + CPU smoke passed (enable vulkan-ffi / metal-ffi / d3d11-ffi to run GPU benchmark)"
    );
}
