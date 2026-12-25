//! Debug shader hot reload (`moose-morf/hot-reload`): watching `.wgsl` mtimes on frame, swapping both the GPU
//! pipeline (new SPIR-V + id) and the CPU route (the `morf-shade-compiler` interpreter), and keeping the last good
//! shader when an edit fails to compile or breaks `struct Params`.
#![cfg(feature = "hot-reload")]

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use moose_morf::{GpuSceneEncoder, ShaderHotReloader};
use morf::{
    Color, PaintCmd, ParamField, Pixmap, Rect, ResolvedScene, ShaderDesc, ShaderInput,
    SoftwareRenderer,
};

const GAIN_FIELDS: &[ParamField] = &[ParamField {
    name: "gain",
    offset: 0,
    len: 1,
}];

const WGSL_V1_RED: &str = r#"
struct Params { gain: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    return vec4<f32>(0.8 * p.gain, 0.0, 0.0, 1.0);
}
"#;

const WGSL_V2_GREEN: &str = r#"
struct Params { gain: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    let g = (0.35 + 0.55 * in.uv.x) * p.gain;
    return vec4<f32>(0.0, g, 0.0, 1.0);
}
"#;

const WGSL_BROKEN_SYNTAX: &str = r#"
struct Params { gain: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    return vec4<f32>(???);
}
"#;

const WGSL_BAD_PARAMS: &str = r#"
struct Params { wrong_name: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    return vec4<f32>(0.0, 0.0, p.wrong_name, 1.0);
}
"#;

const WGSL_V3_BLUE: &str = r#"
struct Params { gain: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.75 * p.gain, 1.0);
}
"#;

fn v1_cpu(_: &ShaderInput<'_>, p: &[f32]) -> [f32; 4] {
    [0.8 * p[0], 0.0, 0.0, 1.0]
}

struct TempWgsl {
    path: PathBuf,
    tick: u64,
}
impl TempWgsl {
    fn new(tag: &str, contents: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "morf_shader_reload_{tag}_{}_{n}.wgsl",
            std::process::id()
        ));
        let mut t = Self { path, tick: 1 };
        t.write(contents);
        t
    }

    fn write(&mut self, contents: &str) {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)
            .expect("open wgsl");
        f.write_all(contents.as_bytes()).expect("write wgsl");
        // Advance mtime explicitly so back-to-back edits in one millisecond always register with zero sleep.
        let mtime = SystemTime::now() + Duration::from_secs(self.tick * 2);
        f.set_modified(mtime).expect("set_modified");
        self.tick += 1;
    }

    fn leaked_path(&self) -> &'static str {
        Box::leak(self.path.to_string_lossy().into_owned().into_boxed_str())
    }
}

impl Drop for TempWgsl {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn make_desc(base_id: u64, path: &'static str, v1_spirv: &'static [u32]) -> &'static ShaderDesc {
    Box::leak(Box::new(ShaderDesc {
        name: "reload_test",
        id: base_id,
        spirv: v1_spirv,
        msl: "",
        hlsl: "",
        cpu: v1_cpu,
        params: GAIN_FIELDS,
        reads_time: false,
        reads_pointer: false,
        extended: false,
        source_path: Some(path),
    }))
}

fn compile_spirv(src: &str) -> &'static [u32] {
    let m = morf_shade_compiler::compile(src).expect("compile v1");
    Box::leak(morf_shade_compiler::spirv(&m).into_boxed_slice())
}

fn scene_for(desc: &'static ShaderDesc) -> ResolvedScene {
    ResolvedScene {
        node_count: 1,
        keyed: Vec::new(),
        groups: Vec::new(),
        commands: vec![PaintCmd::Shader {
            rect: Rect {
                x: 8.0,
                y: 8.0,
                w: 64.0,
                h: 48.0,
            },
            radii: [0.0; 4],
            shader: desc,
            params: vec![1.0],
            time: 0.0,
            pointer: [0.0, 0.0],
            hovered: false,
            data: None,
            image: None,
            ramp: None,
        }],
    }
}

fn center_rgba8(pm: &Pixmap) -> [u8; 4] {
    let (x, y) = (40usize, 32usize);
    let i = (y * pm.width() as usize + x) * 4;
    let d = pm.data();
    [d[i], d[i + 1], d[i + 2], d[i + 3]]
}

#[test]
fn hot_reload_swaps_cpu_route_and_keeps_last_good_on_error() {
    let mut file = TempWgsl::new("cpu", WGSL_V1_RED);
    let v1_spv = compile_spirv(WGSL_V1_RED);
    let desc = make_desc(0x1111_2222_3333_4444, file.leaked_path(), v1_spv);
    let scene = scene_for(desc);

    let mut reloader = ShaderHotReloader::new();
    let mut renderer = SoftwareRenderer::new(80, 64);
    renderer.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 1.0));
    let mut pm = Pixmap::new(80, 64);

    // Frame 1: records baseline mtime, draws compiled v1 (red).
    assert!(
        !reloader.poll_scene(&scene, &mut renderer),
        "initial frame records baseline without recompiling"
    );
    assert_eq!(reloader.generation(desc.id), 0);
    renderer.render_scene_scaled(&scene, 1.0, &mut pm);
    let px1 = center_rgba8(&pm);
    assert!(
        px1[0] > 200 && px1[1] < 10 && px1[2] < 10,
        "v1 should be red, got {px1:?}"
    );

    // Frame 2: edit file to v2 (green gradient) -> swaps CPU to interpreter and GPU SPIR-V/id.
    file.write(WGSL_V2_GREEN);
    assert!(
        reloader.poll_scene(&scene, &mut renderer),
        "mtime change triggers reload"
    );
    assert_eq!(reloader.generation(desc.id), 1);
    assert!(reloader.last_error(desc.id).is_none());
    let base = morf_hal_native::GpuShader {
        id: desc.id,
        spirv: desc.spirv,
        msl: desc.msl,
        hlsl: desc.hlsl,
    };
    let sh2 = reloader.resolve_gpu(base);
    let (id2, spv2) = (sh2.id, sh2.spirv);
    assert_ne!(
        id2, desc.id,
        "GPU shader id must change to trigger pipeline swap"
    );
    assert_ne!(spv2, desc.spirv, "GPU SPIR-V words must update");
    renderer.render_scene_scaled(&scene, 1.0, &mut pm);
    let px2 = center_rgba8(&pm);
    assert!(
        px2[1] > 180 && px2[0] < 10 && px2[2] < 10,
        "v2 should be green via interpreter, got {px2:?}"
    );

    // Frame 3: unchanged file -> no recompile.
    assert!(
        !reloader.poll_scene(&scene, &mut renderer),
        "unchanged mtime must not recompile"
    );
    assert_eq!(reloader.generation(desc.id), 1);

    // Frame 4: broken syntax edit -> logs error with line info, keeps v2 (green) on both GPU and CPU.
    file.write(WGSL_BROKEN_SYNTAX);
    assert!(
        !reloader.poll_scene(&scene, &mut renderer),
        "broken edit must not swap"
    );
    assert_eq!(reloader.generation(desc.id), 1);
    let err = reloader
        .last_error(desc.id)
        .expect("broken edit records error");
    assert!(
        err.contains(':'),
        "error should include source location: {err}"
    );
    assert_eq!(reloader.resolve_gpu(base).id, id2, "GPU keeps last good id");
    renderer.render_scene_scaled(&scene, 1.0, &mut pm);
    assert_eq!(
        center_rgba8(&pm),
        px2,
        "CPU keeps last good shader after broken syntax"
    );

    // Frame 5: params layout mismatch -> rejected, keeps v2 (green).
    file.write(WGSL_BAD_PARAMS);
    assert!(
        !reloader.poll_scene(&scene, &mut renderer),
        "mismatched Params must not swap"
    );
    assert_eq!(reloader.generation(desc.id), 1);
    assert!(
        reloader
            .last_error(desc.id)
            .is_some_and(|e| e.contains("Params"))
    );
    renderer.render_scene_scaled(&scene, 1.0, &mut pm);
    assert_eq!(
        center_rgba8(&pm),
        px2,
        "CPU keeps last good shader after Params mismatch"
    );

    // Frame 6: valid edit v3 (blue) -> swaps again and clears error.
    file.write(WGSL_V3_BLUE);
    assert!(
        reloader.poll_scene(&scene, &mut renderer),
        "valid edit after error swaps"
    );
    assert_eq!(reloader.generation(desc.id), 2);
    assert!(reloader.last_error(desc.id).is_none());
    let id3 = reloader.resolve_gpu(base).id;
    assert_ne!(id3, id2);
    renderer.render_scene_scaled(&scene, 1.0, &mut pm);
    let px3 = center_rgba8(&pm);
    assert!(
        px3[2] > 200 && px3[0] < 10 && px3[1] < 10,
        "v3 should be blue, got {px3:?}"
    );
    let _ = Path::new(desc.source_path.unwrap());
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn hot_reload_swaps_vulkan_pipeline_matching_cpu_oracle() {
    use morf_hal_native::{FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter};

    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return;
    }

    let mut file = TempWgsl::new("vk", WGSL_V1_RED);
    let v1_spv = compile_spirv(WGSL_V1_RED);
    let desc = make_desc(0x5555_6666_7777_8888, file.leaked_path(), v1_spv);
    let scene = scene_for(desc);

    let mut reloader = ShaderHotReloader::new();
    let mut renderer = SoftwareRenderer::new(80, 64);
    renderer.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 1.0));
    let mut pm = Pixmap::new(80, 64);
    let mut enc = GpuSceneEncoder::new();

    let srgb_to_lin = |c: u8| -> f32 {
        let u = f32::from(c) / 255.0;
        if u <= 0.04045 {
            u / 12.92
        } else {
            ((u + 0.055) / 1.055).powf(2.4)
        }
    };

    let mut check_frame = |stage: &str,
                           reloader: &ShaderHotReloader,
                           renderer: &mut SoftwareRenderer,
                           want_rgb: [f32; 3]| {
        enc.encode(&scene, 1.0, [80, 64], Some([0.0, 0.0, 0.0, 1.0]));
        assert!(enc.is_complete(), "{stage}: GPU encodes shader");
        let shaders = reloader.resolve_gpu_list(enc.shaders());
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [80, 64],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &shaders,
        };
        let receipt = presenter.submit_frame(&frame).expect("submit");
        assert!(receipt.hardware_dispatched, "{stage}: dispatched");
        let gpu = presenter
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback");

        renderer.render_scene_scaled(&scene, 1.0, &mut pm);
        let center_gpu = gpu[32 * 80 + 40];
        let center_cpu = center_rgba8(&pm);
        for ch in 0..3 {
            let cpu_lin = srgb_to_lin(center_cpu[ch]);
            assert!(
                (center_gpu[ch] - cpu_lin).abs() < 0.015,
                "{stage} ch{ch}: GPU {} vs CPU {}",
                center_gpu[ch],
                cpu_lin
            );
            assert!(
                (center_gpu[ch] - want_rgb[ch]).abs() < 0.06,
                "{stage} ch{ch}: GPU {} vs expected {}",
                center_gpu[ch],
                want_rgb[ch]
            );
        }
    };

    // v1: red
    assert!(!reloader.poll_scene(&scene, &mut renderer));
    check_frame("v1 red", &reloader, &mut renderer, [0.8, 0.0, 0.0]);

    // v2: green gradient (center uv.x = 0.5 -> g = 0.35 + 0.55 * 0.5 = 0.625)
    file.write(WGSL_V2_GREEN);
    assert!(reloader.poll_scene(&scene, &mut renderer));
    check_frame("v2 green", &reloader, &mut renderer, [0.0, 0.625, 0.0]);

    // broken edit: keeps v2 green on both Vulkan and CPU
    file.write(WGSL_BROKEN_SYNTAX);
    assert!(!reloader.poll_scene(&scene, &mut renderer));
    check_frame(
        "broken keeps v2 green",
        &reloader,
        &mut renderer,
        [0.0, 0.625, 0.0],
    );

    // v3: blue
    file.write(WGSL_V3_BLUE);
    assert!(reloader.poll_scene(&scene, &mut renderer));
    check_frame("v3 blue", &reloader, &mut renderer, [0.0, 0.0, 0.75]);
}
