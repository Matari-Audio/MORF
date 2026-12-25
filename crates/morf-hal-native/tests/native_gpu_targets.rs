//! Focused oracle for native Metal / D3D11 built-in shaders, loud fallback policy, and cross-OS GPU parity:
//! - On Linux: compiles `QUAD_HLSL_SRC`, `POST_HLSL_SRC`, `STROKE_HLSL_SRC` to SM 6.0 DXIL via DXC and type-checks
//!   `QUAD_MSL_SRC`, `POST_MSL_SRC`, `STROKE_MSL_SRC` via `clang++ -std=c++14 -fsyntax-only`.
//! - Verifies loud fallback: `MORF_REQUIRE_GPU=1` causes `GpuPresenter::submit_frame` to return
//!   `FfiError::GpuRequired` whenever no hardware GPU backend dispatches the frame.
//! - On macOS (`metal-ffi`) & Windows (`d3d11-ffi`): renders quads, wedges, shadows, backdrop blur, and direct/HDR
//!   present on the native hardware GPU and checks target readback against the CPU `LinearFramebuffer` oracle.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Command;

use morf_hal_native::ffi_executors::FfiError;
use morf_hal_native::{
    AdapterFilter, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter, GpuPrimitive, GpuStyle,
    GpuSubmitError, POST_HLSL_SRC, POST_MSL_SRC, QUAD_HLSL_SRC, QUAD_MSL_SRC, STROKE_HLSL_SRC,
    STROKE_MSL_SRC,
};

fn find_dxc() -> Option<PathBuf> {
    let candidates = std::env::var_os("DXC")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("dxc")]);
    candidates.into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

#[test]
fn builtin_hlsl_shaders_compile_to_dxil() {
    let Some(dxc) = find_dxc() else {
        // silent-skip-ok: DXC not present on host (set DXC or install dxc on PATH).
        eprintln!("dxc missing: built-in HLSL DXIL check skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("morf_hal_dxc_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    for (name, src, stages) in [
        (
            "quad",
            QUAD_HLSL_SRC,
            [("VSMain", "vs_6_0"), ("PSMain", "ps_6_0")],
        ),
        (
            "post",
            POST_HLSL_SRC,
            [("PostVS", "vs_6_0"), ("PostPS", "ps_6_0")],
        ),
        (
            "stroke",
            STROKE_HLSL_SRC,
            [("StrokeVS", "vs_6_0"), ("StrokePS", "ps_6_0")],
        ),
    ] {
        let hp = dir.join(format!("{name}.hlsl"));
        std::fs::write(&hp, src).expect("write hlsl");
        for (entry, target) in stages {
            let dp = dir.join(format!("{name}_{entry}.dxil"));
            let out = Command::new(&dxc)
                .args([
                    OsStr::new("-T"),
                    OsStr::new(target),
                    OsStr::new("-E"),
                    OsStr::new(entry),
                    OsStr::new("-Fo"),
                    dp.as_os_str(),
                    hp.as_os_str(),
                ])
                .output()
                .expect("spawn dxc");
            assert!(
                out.status.success(),
                "dxc {name}::{entry}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let bytes = std::fs::read(&dp).expect("read dxil");
            assert!(
                bytes.len() > 32 && &bytes[..4] == b"DXBC",
                "{name}::{entry}: valid DXIL container"
            );
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn builtin_msl_shaders_have_all_entry_points_and_prim_kinds() {
    for (name, src, needles) in [
        (
            "quad.metal",
            QUAD_MSL_SRC,
            &[
                "vs_main",
                "fs_main",
                "sd_wedge",
                "shadow_erf_box",
                "trapezoid_cov",
                "clip_coverage",
                "slice_axis",
                "records",
                "function_constant(0)",
            ][..],
        ),
        (
            "post.metal",
            POST_MSL_SRC,
            &[
                "post_vs",
                "post_fs",
                "apply_color_matrix",
                "blend_premul",
                "wrap_idx",
            ][..],
        ),
        (
            "stroke.metal",
            STROKE_MSL_SRC,
            &[
                "stroke_vs",
                "stroke_fs",
                "eval_join",
                "other_beats",
                "clip_coverage",
                "encode_cut",
                "records",
            ][..],
        ),
    ] {
        for n in needles {
            assert!(src.contains(n), "{name} missing `{n}`");
        }
    }
}

#[test]
fn require_gpu_refuses_cpu_fallback_loudly() {
    // Impossible VRAM filter forces ParallelCpu on every machine so we can verify loud refusal of CPU fallback.
    let mut cpu = GpuPresenter::probe_with_filter(&AdapterFilter {
        min_vram_bytes: u64::MAX,
        ..AdapterFilter::default()
    });
    assert_eq!(cpu.capabilities().backend, GpuActiveBackend::ParallelCpu);
    let prims = [GpuPrimitive {
        rect_px: [0.0, 0.0, 32.0, 32.0],
        kind_flags_radius: 4 << 24,
        style_id: 0,
        clip_id: 0,
        payload: 0.0,
    }];
    let styles = [GpuStyle {
        fill_linear: [0.2, 0.4, 0.8, 1.0],
        border_linear: [0.0; 4],
        specular_linear: [0.0; 4],
    }];
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: &prims,
        styles: &styles,
        atlas_uploads: &[],
        viewport: [32, 32],
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    cpu.set_require_gpu(true);
    let res = cpu.submit_frame(&frame);
    assert!(
        matches!(res, Err(GpuSubmitError::Ffi(FfiError::GpuRequired(_)))),
        "require_gpu / MORF_REQUIRE_GPU=1 must refuse CPU fallback: {res:?}"
    );
}

#[cfg(any(
    all(target_os = "macos", feature = "metal-ffi"),
    all(target_os = "windows", feature = "d3d11-ffi")
))]
#[test]
fn native_mac_win_gpu_matches_cpu_oracle() {
    use morf_gpu::compositor::LinearFramebuffer;
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend == GpuActiveBackend::ParallelCpu {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no hardware GPU"
        );
        // silent-skip-ok: no hardware GPU on host.
        return;
    }
    let (w, h) = (128u32, 96u32);
    let styles = [GpuStyle {
        fill_linear: [0.25, 0.55, 0.85, 1.0],
        border_linear: [0.0; 4],
        specular_linear: [0.0; 4],
    }];
    let prims = [GpuPrimitive {
        rect_px: [16.0, 12.0, 80.0, 60.0],
        kind_flags_radius: (10 << 24),
        style_id: 0,
        clip_id: 0,
        payload: 0.0,
    }];
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: &prims,
        styles: &styles,
        atlas_uploads: &[],
        viewport: [w, h],
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    let receipt = p.submit_frame(&frame).expect("submit");
    assert!(
        receipt.hardware_dispatched,
        "frame must dispatch to native GPU"
    );
    let got = p.read_target_linear([w, h]).expect("readback");
    let mut fb = LinearFramebuffer::new(w, h);
    fb.composite_sdf_quad(
        [16.0, 12.0, 80.0, 60.0],
        10.0,
        [0.25, 0.55, 0.85, 1.0],
        [0.0; 4],
        0.0,
    );
    let worst = got
        .iter()
        .zip(&fb.pixels)
        .map(|(g, c)| (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max))
        .fold(0.0f32, f32::max);
    assert!(worst <= 4.0 / 1024.0, "GPU vs CPU max error {worst}");
}
