//! Linux-runnable parity, DXC SM 5.0/6.0 shader permutation, and safe `MockContext`
//! `D3d11CmdSink` executor tests for `morf-hal-d3d11`.

#![cfg(feature = "d3d11-ffi")]
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command;

use morf_hal_core::StrokeDraw;
use morf_hal_core::atlas::{
    AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, AtlasUploadRect,
};
use morf_hal_core::ffi::{
    DrawCall, FfiError, FfiExecutor, PipelineId, RenderPassDesc, ScissorRect, SurfaceId,
};
use morf_hal_d3d11::*;

fn dxc_path() -> PathBuf {
    if let Some(p) = std::env::var_os("DXC").filter(|v| !v.is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return pb;
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in ["dxc", "dxc.exe"] {
                let cand = dir.join(name);
                if cand.is_file() {
                    return cand;
                }
            }
        }
    }
    PathBuf::from("dxc")
}

#[test]
fn dxc_validates_all_d3d11_shaders_and_specialization_permutations() {
    let dxc = dxc_path();
    assert!(dxc.is_file(), "DXC compiler missing at {}", dxc.display());
    assert!(QUAD_HLSL_SRC.contains("cbuffer Push : register(b0)"));
    assert!(STROKE_HLSL_SRC.contains("cbuffer StrokePush : register(b0)"));
    assert!(POST_HLSL_SRC.contains("cbuffer PostPush : register(b0)"));
    assert!(QUAD_HLSL_SRC.contains("[loop]"));
    assert!(STROKE_HLSL_SRC.contains("[loop]"));
    assert!(POST_HLSL_SRC.contains("[loop]"));

    let dir = std::env::temp_dir().join(format!("morf-d3d11-dxc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let quad = dir.join("quad.hlsl");
    let stroke = dir.join("stroke.hlsl");
    let post = dir.join("post.hlsl");
    std::fs::write(&quad, QUAD_HLSL_SRC).expect("write quad");
    std::fs::write(&stroke, STROKE_HLSL_SRC).expect("write stroke");
    std::fs::write(&post, POST_HLSL_SRC).expect("write post");

    let cases: [(&PathBuf, &str, &str, &[&str]); 10] = [
        (&quad, "VSMain", "vs_6_0", &[]),
        (&quad, "PSMain", "ps_6_0", &["-DHAS_CLIP=0"]),
        (&quad, "PSMain", "ps_6_0", &["-DHAS_CLIP=1"]),
        (&stroke, "StrokeVS", "vs_6_0", &[]),
        (
            &stroke,
            "StrokePS",
            "ps_6_0",
            &["-DHAS_CLIP=0", "-DSTROKE_GRAD=0"],
        ),
        (
            &stroke,
            "StrokePS",
            "ps_6_0",
            &["-DHAS_CLIP=0", "-DSTROKE_GRAD=1"],
        ),
        (
            &stroke,
            "StrokePS",
            "ps_6_0",
            &["-DHAS_CLIP=1", "-DSTROKE_GRAD=0"],
        ),
        (
            &stroke,
            "StrokePS",
            "ps_6_0",
            &["-DHAS_CLIP=1", "-DSTROKE_GRAD=1"],
        ),
        (&post, "PostVS", "vs_6_0", &[]),
        (&post, "PostPS", "ps_6_0", &[]),
    ];

    for (path, entry, profile, defines) in cases {
        let out_dxil = dir.join(format!(
            "{entry}-{}.dxil",
            defines.join("_").replace('-', "")
        ));
        let mut cmd = Command::new(&dxc);
        cmd.args(["-T", profile, "-E", entry, "-WX"]);
        for d in defines {
            cmd.arg(d);
        }
        cmd.arg(path).arg("-Fo").arg(&out_dxil);
        let output = cmd.output().expect("spawn dxc");
        assert!(
            output.status.success(),
            "DXC failed on {} {entry} ({profile} {defines:?}):\nstdout:\n{}\nstderr:\n{}",
            path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let dxil_len = std::fs::metadata(&out_dxil).expect("dxil metadata").len();
        assert!(
            dxil_len > 64,
            "DXC emitted empty DXIL for {entry} {defines:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Default)]
struct MockContext {
    log: RefCell<Vec<String>>,
}

impl MockContext {
    fn push(&self, line: String) {
        self.log.borrow_mut().push(line);
    }
}

impl D3d11CmdSink for MockContext {
    type Buffer = usize;
    type Texture = usize;
    type Rtv = usize;
    type Srv = usize;
    type Vs = usize;
    type Ps = usize;
    type Blend = usize;
    type Rasterizer = usize;
    type Sampler = usize;

    fn upload_and_bind_cb(&self, cb: &usize, words: [u32; 8]) -> Result<(), FfiError> {
        self.push(format!("map_discard({cb:#x})"));
        self.push(format!(
            "cb_words z={:.1} w4={}",
            f32::from_bits(words[2]),
            words[4]
        ));
        self.push(format!("vs_cb(0,1)={cb:#x}"));
        self.push(format!("ps_cb(0,1)={cb:#x}"));
        Ok(())
    }

    fn unbind_ps_srvs(&self, count: usize) {
        self.push(format!("ps_srv({count}) non_null=0"));
    }

    fn set_render_target(&self, rtv: Option<&usize>) {
        let h = rtv.copied().unwrap_or(0);
        self.push(format!("rtv={h:#x}"));
    }

    fn clear_render_target(&self, rtv: &usize, _color: [f32; 4]) {
        self.push(format!("clear={rtv:#x}"));
    }

    fn set_viewport(&self, _width: f32, _height: f32) {}

    fn set_scissor(&self, _rect: D3d11Rect) {}

    fn set_rasterizer_and_sampler(&self, _rasterizer: &usize, _sampler: &usize) {}

    fn set_quad_srvs(&self, srvs: &[Option<usize>; 9]) {
        let non_null = srvs.iter().filter(|s| s.is_some()).count();
        self.push(format!("ps_srv(9) non_null={non_null}"));
    }

    fn set_shaders_and_blend(&self, vs: &usize, ps: &usize, _blend: &usize) {
        self.push(format!("vs={vs:#x}"));
        self.push(format!("ps={ps:#x}"));
    }

    fn set_blend(&self, _blend: &usize) {}

    fn draw_instanced(
        &self,
        vertex_count: u32,
        instance_count: u32,
        _start_vertex: u32,
        _start_instance: u32,
    ) {
        self.push(format!("draw {vertex_count}x{instance_count}"));
    }

    fn update_texture_subresource(&self, dst: &usize, bx: D3d11Box, _bytes: &[u8], row_pitch: u32) {
        self.push(format!(
            "update({dst:#x}) {},{}..{},{} pitch={row_pitch}",
            bx.left, bx.top, bx.right, bx.bottom
        ));
    }
}

#[test]
fn executor_cb_ring_glyph_bake_union_stroke_and_atlas_upload_are_hazard_free() {
    let mock = MockContext::default();
    let mut cb_ring = D3d11CbRing {
        bufs: core::array::from_fn(|i| 0x9000 + i * 0x10),
        cursor: 0,
    };
    let pipes = [D3d11Pipe::<MockContext> {
        vs: 0x3001,
        ps: 0x3002,
        blend: 0x3003,
    }];
    let desc = AtlasTextureDesc {
        id: AtlasTextureId(1),
        format: AtlasFormat::R8Unorm,
        width: 32,
        height: 32,
        storage: false,
    };
    let atlases = [(0x2000usize, 0x2001usize, desc)];

    let mut exec = D3d11FfiExecutor::new(&mock, &pipes, 1024, &mut cb_ring, &atlases);
    let srvs = [Some(0x10usize); 9];
    exec.set_context(D3d11Context {
        target_tex: 0x4000,
        target_rtv: 0x4001,
        target_srv: 0x4002,
        target_extent: [320, 240],
        rasterizer: 0x5000,
        sampler: 0x5001,
        quad_srvs: srvs,
        stroke_cov_srvs: srvs,
        blur_rtv: Some(0x8001),
        stroke_direct: Some(D3d11Pipe {
            vs: 0x6001,
            ps: 0x6002,
            blend: 0x6003,
        }),
        stroke_cov: Some(D3d11Pipe {
            vs: 0x6001,
            ps: 0x6004,
            blend: 0x6005,
        }),
        ldr: false,
    });
    exec.set_glyph_bake(D3d11GlyphBake {
        atlas_rtv: 0x7001,
        bake_pipe: D3d11Pipe {
            vs: 0x3001,
            ps: 0x7002,
            blend: 0x7003,
        },
        bake_srvs: srvs,
        first: 12,
        count: 5,
        clear: true,
    });

    let px = vec![0x7fu8; 16];
    exec.upload_atlas_rect(AtlasUploadDesc {
        texture: desc.id,
        format: desc.format,
        rect: AtlasUploadRect {
            x: 2,
            y: 3,
            width: 4,
            height: 4,
        },
        bytes: &px,
        bytes_per_row: 4,
    })
    .expect("atlas upload");

    exec.begin_render_pass(RenderPassDesc {
        width: 320,
        height: 240,
        clear_color: Some([0.0; 4]),
    })
    .expect("begin");
    assert!(
        exec.set_scissor(ScissorRect {
            x: i32::MAX as u32,
            y: 0,
            width: 1,
            height: 1
        })
        .is_err()
    );
    exec.set_scissor(ScissorRect {
        x: 0,
        y: 0,
        width: 320,
        height: 240,
    })
    .expect("scissor");
    exec.bind_pipeline(PipelineId(0)).expect("bind");
    exec.draw_instanced(DrawCall {
        vertex_count: 6,
        instance_count: 3,
        first_vertex: 0,
        first_instance: 7,
    })
    .expect("draw");
    // Inverted union-stroke window must return InvalidDimensions without underflow.
    assert_eq!(
        exec.draw_stroke(StrokeDraw {
            prim: 0,
            end_prim: 1,
            target: 0,
            segs: 4,
            batch: false,
            union: true,
            window: [80, 60, 20, 10],
        }),
        Err(FfiError::InvalidDimensions {
            width: 0,
            height: 0
        })
    );
    exec.draw_stroke(StrokeDraw {
        prim: 3,
        end_prim: 4,
        target: 3,
        segs: 4,
        batch: false,
        union: true,
        window: [10, 20, 60, 70],
    })
    .expect("union stroke");
    exec.end_render_pass().expect("end");
    exec.present(SurfaceId(0)).expect("present");
    exec.finish().expect("finish");

    let log = mock.log.borrow().clone();
    assert!(
        log.contains(&"update(0x2000) 2,3..6,7 pitch=4".to_string()),
        "atlas UpdateSubresource logged"
    );
    assert!(
        log.contains(&"rtv=0x7001".to_string()),
        "glyph bake RTV bound"
    );
    assert!(
        log.contains(&"cb_words z=-1.0 w4=12".to_string()),
        "glyph bake CB uploaded"
    );
    assert!(
        log.contains(&"draw 6x5".to_string()),
        "glyph bake drew 5 instances"
    );
    assert!(
        log.contains(&"cb_words z=0.0 w4=7".to_string()),
        "first_instance=7 packed in dynamic CB"
    );
    assert!(log.contains(&"draw 6x3".to_string()), "quad draw executed");
    assert!(
        log.contains(&"rtv=0x8001".to_string()),
        "union stroke blur scratch RTV bound"
    );
    assert!(
        log.contains(&"draw 6x4".to_string()),
        "union stroke coverage pass drew 4 segs"
    );
    assert!(
        log.contains(&"draw 6x1".to_string()),
        "union stroke composite drew 1 quad"
    );
    // CB ring rotated across multiple slots.
    assert!(
        exec.cb_cursor() > 2,
        "dynamic CB ring must advance across draws"
    );
    // Final end_render_pass unbinds RTV (`rtv=0x0`) to prevent post-pass SRV/RTV hazard.
    assert_eq!(log.last().map(String::as_str), Some("rtv=0x0"));
}
