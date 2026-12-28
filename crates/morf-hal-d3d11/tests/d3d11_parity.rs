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
        self.push(format!(
            "cb_raw {},{},{},{},{},{},{},{}",
            words[0], words[1], words[2], words[3], words[4], words[5], words[6], words[7]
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

    fn update_texture_subresource(
        &self,
        dst: &usize,
        bx: D3d11Box,
        _bytes: &[u8],
        row_pitch: u32,
    ) -> Result<(), FfiError> {
        self.push(format!(
            "update({dst:#x}) {},{}..{},{} pitch={row_pitch}",
            bx.left, bx.top, bx.right, bx.bottom
        ));
        Ok(())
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
        blur_extent: [128, 128],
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

struct MockFx {
    layers: Vec<morf_hal_core::effects::GpuLayer>,
}

impl D3d11FxHooks<MockContext> for MockFx {
    fn push_layer(&mut self, layer_id: u32) -> Result<PushedLayer<MockContext>, FfiError> {
        let layer = self.layers[layer_id as usize];
        let id = 0xA000 + layer_id as usize * 0x10;
        Ok(PushedLayer {
            pool_idx: layer_id as usize,
            layer,
            tex: id,
            rtv: id + 1,
            srv: id + 2,
            extent: [layer.rect[2], layer.rect[3]],
        })
    }

    fn pop_layer(
        &mut self,
        _layer_idx: usize,
        _layer: morf_hal_core::effects::GpuLayer,
        _parent: &D3d11SavedTarget<MockContext>,
        _cb_ring: &mut D3d11CbRing<usize>,
    ) -> Result<(), FfiError> {
        Ok(())
    }

    fn backdrop_effect(
        &mut self,
        _prim: u32,
        _parent: &D3d11SavedTarget<MockContext>,
        _cb_ring: &mut D3d11CbRing<usize>,
    ) -> Result<(), FfiError> {
        Ok(())
    }
}

#[test]
fn offset_nested_and_negative_origin_strokes_validate_against_root_and_scratch() {
    use morf_hal_core::BlendMode;
    use morf_hal_core::effects::GpuLayer;
    use morf_hal_core::ffi::{LayerOrigin, PassPx, RootPx, validate_stroke_window};

    let origin = LayerOrigin::new(40, 30);
    assert_eq!(
        origin.to_root(PassPx { x: 4, y: 5 }),
        RootPx { x: 44, y: 35 }
    );
    assert_eq!(
        origin.to_pass(RootPx { x: 44, y: 35 }),
        Some(PassPx { x: 4, y: 5 })
    );
    assert_eq!(origin.to_pass(RootPx { x: 39, y: 35 }), None);
    assert_eq!(
        validate_stroke_window([42, 32, 47, 39], [80, 64], [5, 7]),
        Ok(morf_hal_core::ffi::ValidatedStrokeWindow {
            origin: RootPx { x: 42, y: 32 },
            width: 5,
            height: 7,
        })
    );
    assert_eq!(
        validate_stroke_window([42, 32, 47, 39], [80, 64], [4, 7]),
        Err(FfiError::InvalidDimensions {
            width: 5,
            height: 7
        })
    );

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
    let mut fx = MockFx {
        layers: vec![
            GpuLayer {
                rect: [20, 12, 40, 40],
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                tail_matrix_vec4: None,
                mask_vec4: None,
                effects_start: 0,
                effects_len: 0,
                clip: None,
            },
            GpuLayer {
                rect: [40, 30, 16, 16],
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                tail_matrix_vec4: None,
                mask_vec4: None,
                effects_start: 0,
                effects_len: 0,
                clip: None,
            },
        ],
    };
    let mut exec = D3d11FfiExecutor::new(&mock, &pipes, 1024, &mut cb_ring, &[]);
    let srvs = [Some(0x10usize); 9];
    exec.set_context(D3d11Context {
        target_tex: 0x4000,
        target_rtv: 0x4001,
        target_srv: 0x4002,
        target_extent: [80, 64],
        rasterizer: 0x5000,
        sampler: 0x5001,
        quad_srvs: srvs,
        stroke_cov_srvs: srvs,
        blur_rtv: Some(0x8001),
        blur_extent: [12, 12],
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
        ldr: true,
    });
    exec.set_fx(&mut fx);

    exec.begin_render_pass(RenderPassDesc {
        width: 80,
        height: 64,
        clear_color: Some([0.0; 4]),
    })
    .expect("begin");
    exec.bind_pipeline(PipelineId(0)).expect("bind");
    // Root-layer negative-origin clipped union stroke uses clamped win.xy = [0, 0] and sets LDR bit 31.
    exec.draw_stroke(StrokeDraw {
        prim: 0,
        end_prim: 1,
        target: 0,
        segs: 1,
        union: true,
        batch: false,
        window: [0, 0, 8, 8],
    })
    .expect("root clipped union stroke");
    // Exceeding blur_extent [12, 12] must fail explicitly instead of silently clamping.
    assert_eq!(
        exec.draw_stroke(StrokeDraw {
            prim: 0,
            end_prim: 1,
            target: 0,
            segs: 1,
            union: true,
            batch: false,
            window: [0, 0, 13, 8],
        }),
        Err(FfiError::InvalidDimensions {
            width: 13,
            height: 8
        })
    );
    // Push outer then nested inner offset layer (`16x16` target at root `[40, 30]`).
    exec.push_layer(0).expect("push outer");
    exec.push_layer(1).expect("push inner");
    exec.draw_stroke(StrokeDraw {
        prim: 1,
        end_prim: 2,
        target: 1,
        segs: 1,
        union: false,
        batch: false,
        window: [0; 4],
    })
    .expect("nested direct stroke");
    exec.draw_stroke(StrokeDraw {
        prim: 1,
        end_prim: 2,
        target: 1,
        segs: 1,
        union: true,
        batch: false,
        window: [42, 32, 47, 39],
    })
    .expect("nested 5x7 union stroke");
    // Exceeding root_extent `[80, 64]` must still be rejected inside the nested layer.
    assert_eq!(
        exec.draw_stroke(StrokeDraw {
            prim: 1,
            end_prim: 2,
            target: 1,
            segs: 1,
            union: true,
            batch: false,
            window: [75, 32, 81, 39],
        }),
        Err(FfiError::InvalidDimensions {
            width: 6,
            height: 7
        })
    );
    exec.pop_layer(1).expect("pop inner");
    exec.pop_layer(0).expect("pop outer");
    exec.end_render_pass().expect("end");

    let log = mock.log.borrow().clone();
    let expected_root_cov = format!(
        "cb_raw {},{},0,1,0,0,0,0",
        8.0f32.to_bits(),
        8.0f32.to_bits()
    );
    let expected_root_comp = format!(
        "cb_raw {},{},0,{},0,0,0,0",
        80.0f32.to_bits(),
        64.0f32.to_bits(),
        2u32 | 0x8000_0000u32
    );
    let expected_nested_direct = format!(
        "cb_raw {},{},1,0,40,30,0,0",
        16.0f32.to_bits(),
        16.0f32.to_bits()
    );
    let expected_nested_cov = format!(
        "cb_raw {},{},1,1,0,0,42,32",
        5.0f32.to_bits(),
        7.0f32.to_bits()
    );
    let expected_nested_comp = format!(
        "cb_raw {},{},1,2,40,30,42,32",
        16.0f32.to_bits(),
        16.0f32.to_bits()
    );
    assert!(
        log.contains(&expected_root_cov),
        "missing root cov: {log:?}"
    );
    assert!(
        log.contains(&expected_root_comp),
        "missing root comp (with LDR bit): {log:?}"
    );
    assert!(
        log.contains(&expected_nested_direct),
        "missing nested direct: {log:?}"
    );
    assert!(
        log.contains(&expected_nested_cov),
        "missing nested cov: {log:?}"
    );
    assert!(
        log.contains(&expected_nested_comp),
        "missing nested comp (LDR cleared): {log:?}"
    );
}
