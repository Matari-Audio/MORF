//! Linux-runnable parity, DXC SM 5.0/6.0 shader permutation, and mock `ID3D11DeviceContext`
//! executor tests for `morf-hal-d3d11`.

#![cfg(feature = "d3d11-ffi")]
#![allow(unsafe_code)]

use core::ffi::c_void;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use morf_hal_core::StrokeDraw;
use morf_hal_core::atlas::{AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, AtlasUploadRect};
use morf_hal_core::ffi::{DrawCall, FfiError, FfiExecutor, PipelineId, RenderPassDesc, ScissorRect, SurfaceId};
use morf_hal_d3d11::*;

fn dxc_path() -> PathBuf {
    if let Some(p) = std::env::var_os("DXC").filter(|v| !v.is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() { return pb; }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in ["dxc", "dxc.exe"] {
                let cand = dir.join(name);
                if cand.is_file() { return cand; }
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
        (&stroke, "StrokePS", "ps_6_0", &["-DHAS_CLIP=0", "-DSTROKE_GRAD=0"]),
        (&stroke, "StrokePS", "ps_6_0", &["-DHAS_CLIP=0", "-DSTROKE_GRAD=1"]),
        (&stroke, "StrokePS", "ps_6_0", &["-DHAS_CLIP=1", "-DSTROKE_GRAD=0"]),
        (&stroke, "StrokePS", "ps_6_0", &["-DHAS_CLIP=1", "-DSTROKE_GRAD=1"]),
        (&post, "PostVS", "vs_6_0", &[]),
        (&post, "PostPS", "ps_6_0", &[]),
    ];

    for (path, entry, profile, defines) in cases {
        let out_dxil = dir.join(format!("{entry}-{}.dxil", defines.join("_").replace('-', "")));
        let mut cmd = Command::new(&dxc);
        cmd.args(["-T", profile, "-E", entry, "-WX"]);
        for d in defines { cmd.arg(d); }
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
        assert!(dxil_len > 64, "DXC emitted empty DXIL for {entry} {defines:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn executor_cb_ring_glyph_bake_union_stroke_and_atlas_upload_are_hazard_free() {
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static CB_SCRATCH: Mutex<[u32; 8]> = Mutex::new([0; 8]);
    LOG.lock().expect("log").clear();

    unsafe extern "system" fn vs_cb(_: Dc, slot: u32, num: u32, p: *const *mut c_void) {
        let h = unsafe { *p } as usize;
        LOG.lock().expect("log").push(format!("vs_cb({slot},{num})={h:#x}"));
    }
    unsafe extern "system" fn ps_cb(_: Dc, slot: u32, num: u32, p: *const *mut c_void) {
        let h = unsafe { *p } as usize;
        LOG.lock().expect("log").push(format!("ps_cb({slot},{num})={h:#x}"));
    }
    unsafe extern "system" fn ps_srv(_: Dc, _: u32, num: u32, p: *const *mut c_void) {
        let s = unsafe { core::slice::from_raw_parts(p, num as usize) };
        let non_null = s.iter().filter(|q| !q.is_null()).count();
        LOG.lock().expect("log").push(format!("ps_srv({num}) non_null={non_null}"));
    }
    unsafe extern "system" fn vs_srv(_: Dc, _: u32, _: u32, _: *const *mut c_void) {}
    unsafe extern "system" fn ps_sh(_: Dc, p: *mut c_void, _: *const *mut c_void, _: u32) {
        LOG.lock().expect("log").push(format!("ps={:#x}", p as usize));
    }
    unsafe extern "system" fn vs_sh(_: Dc, p: *mut c_void, _: *const *mut c_void, _: u32) {
        LOG.lock().expect("log").push(format!("vs={:#x}", p as usize));
    }
    unsafe extern "system" fn ps_samp(_: Dc, _: u32, _: u32, _: *const *mut c_void) {}
    unsafe extern "system" fn map_cb(_: Dc, res: *mut c_void, _: u32, ty: u32, _: u32, out: *mut D3D11_MAPPED_SUBRESOURCE) -> HRESULT {
        assert_eq!(ty, D3D11_MAP_WRITE_DISCARD);
        let ptr = CB_SCRATCH.lock().expect("cb").as_mut_ptr().cast::<c_void>();
        unsafe { *out = D3D11_MAPPED_SUBRESOURCE { pData: ptr, RowPitch: PUSH_CB_BYTES, DepthPitch: PUSH_CB_BYTES }; }
        LOG.lock().expect("log").push(format!("map_discard({:#x})", res as usize));
        0
    }
    unsafe extern "system" fn unmap_cb(_: Dc, _: *mut c_void, _: u32) {
        let w = *CB_SCRATCH.lock().expect("cb");
        LOG.lock().expect("log").push(format!("cb_words z={:.1} w4={}", f32::from_bits(w[2]), w[4]));
    }
    unsafe extern "system" fn draw(_: Dc, v: u32, inst: u32, _: u32, _: u32) {
        LOG.lock().expect("log").push(format!("draw {v}x{inst}"));
    }
    unsafe extern "system" fn topo(_: Dc, _: u32) {}
    unsafe extern "system" fn om_rtv(_: Dc, _: u32, p: *const *mut c_void, _: *mut c_void) {
        let h = unsafe { *p } as usize;
        LOG.lock().expect("log").push(format!("rtv={h:#x}"));
    }
    unsafe extern "system" fn om_blend(_: Dc, _: *mut c_void, _: *const [f32; 4], _: u32) {}
    unsafe extern "system" fn rs_state(_: Dc, _: *mut c_void) {}
    unsafe extern "system" fn rs_vp(_: Dc, _: u32, _: *const D3D11_VIEWPORT) {}
    unsafe extern "system" fn rs_sc(_: Dc, _: u32, _: *const D3D11_RECT) {}
    unsafe extern "system" fn copy_sub(_: Dc, _: *mut c_void, _: u32, _: u32, _: u32, _: u32, _: *mut c_void, _: u32, _: *const D3D11_BOX) {}
    unsafe extern "system" fn copy_res(_: Dc, _: *mut c_void, _: *mut c_void) {}
    unsafe extern "system" fn update_sub(_: Dc, dst: *mut c_void, _: u32, bx: *const D3D11_BOX, _: *const c_void, pitch: u32, _: u32) {
        let b = unsafe { *bx };
        LOG.lock().expect("log").push(format!("update({:#x}) {},{}..{},{} pitch={pitch}", dst as usize, b.left, b.top, b.right, b.bottom));
    }
    unsafe extern "system" fn clear_rtv(_: Dc, rtv: *mut c_void, _: *const [f32; 4]) {
        LOG.lock().expect("log").push(format!("clear={:#x}", rtv as usize));
    }
    unsafe extern "system" fn dispatch(_: Dc, _: u32, _: u32, _: u32) {}
    unsafe extern "system" fn clear_uav_f(_: Dc, _: *mut c_void, _: *const [f32; 4]) {}
    unsafe extern "system" fn cs_srv(_: Dc, _: u32, _: u32, _: *const *mut c_void) {}
    unsafe extern "system" fn cs_uav(_: Dc, _: u32, _: u32, _: *const *mut c_void, _: *const u32) {}
    unsafe extern "system" fn cs_sh(_: Dc, _: *mut c_void, _: *const *mut c_void, _: u32) {}
    unsafe extern "system" fn cs_cb(_: Dc, _: u32, _: u32, _: *const *mut c_void) {}
    unsafe extern "system" fn clear_state(_: Dc) {}
    unsafe extern "system" fn flush(_: Dc) {}

    let vtbl = ID3D11DeviceContextVtbl {
        _base: [core::ptr::null(); 7],
        VSSetConstantBuffers: vs_cb, PSSetShaderResources: ps_srv, PSSetShader: ps_sh,
        PSSetSamplers: ps_samp, VSSetShader: vs_sh, _draw_indexed_draw: [core::ptr::null(); 2],
        Map: map_cb, Unmap: unmap_cb, PSSetConstantBuffers: ps_cb, _ia_buffers: [core::ptr::null(); 4],
        DrawInstanced: draw, _gs: [core::ptr::null(); 2], IASetPrimitiveTopology: topo,
        VSSetShaderResources: vs_srv, _vs_samp_pred: [core::ptr::null(); 7], OMSetRenderTargets: om_rtv,
        _om_uav: core::ptr::null(), OMSetBlendState: om_blend, _om_ds_so: [core::ptr::null(); 5],
        Dispatch: dispatch, _dispatch_indirect: core::ptr::null(),
        RSSetState: rs_state, RSSetViewports: rs_vp, RSSetScissorRects: rs_sc,
        CopySubresourceRegion: copy_sub, CopyResource: copy_res, UpdateSubresource: update_sub,
        _copy_struct_count: core::ptr::null(), ClearRenderTargetView: clear_rtv,
        _clear_uav_uint: core::ptr::null(), ClearUnorderedAccessViewFloat: clear_uav_f,
        _mid_cs: [core::ptr::null(); 14],
        CSSetShaderResources: cs_srv, CSSetUnorderedAccessViews: cs_uav, CSSetShader: cs_sh,
        _cs_samplers: core::ptr::null(), CSSetConstantBuffers: cs_cb,
        _tail: [core::ptr::null(); 38], ClearState: clear_state, Flush: flush,
    };

    let mut dc = ID3D11DeviceContext { lp_vtbl: &vtbl };
    let cb_ring = D3d11CbRing {
        bufs: core::array::from_fn(|i| (0x9000 + i * 0x10) as *mut c_void),
        cursor: 0,
    };
    let pipes = [D3d11Pipe { vs: 0x3001 as *mut c_void, ps: 0x3002 as *mut c_void, blend: 0x3003 as *mut c_void }];
    let desc = AtlasTextureDesc { id: AtlasTextureId(1), format: AtlasFormat::R8Unorm, width: 32, height: 32, storage: false };
    let atlases = [(0x2000 as *mut c_void, 0x2001 as *mut c_void, desc)];

    // SAFETY: mock vtable and sentinel handles live for this test.
    let mut exec = unsafe { D3d11FfiExecutor::new(&mut dc, &pipes, 1024, cb_ring, &atlases) };
    let srvs = [0x10 as *mut c_void; 9];
    // SAFETY: sentinel pointers only logged by the mock vtable.
    unsafe {
        exec.set_context(D3d11Context {
            target_tex: 0x4000 as *mut c_void, target_rtv: 0x4001 as *mut c_void, target_srv: 0x4002 as *mut c_void,
            target_extent: [320, 240], rasterizer: 0x5000 as *mut c_void, sampler: 0x5001 as *mut c_void,
            quad_srvs: srvs, stroke_cov_srvs: srvs, blur_rtv: 0x8001 as *mut c_void,
            stroke_direct: D3d11Pipe { vs: 0x6001 as *mut c_void, ps: 0x6002 as *mut c_void, blend: 0x6003 as *mut c_void },
            stroke_cov: D3d11Pipe { vs: 0x6001 as *mut c_void, ps: 0x6004 as *mut c_void, blend: 0x6005 as *mut c_void },
            ldr: false,
        });
        exec.set_glyph_bake(D3d11GlyphBake {
            atlas_rtv: 0x7001 as *mut c_void,
            bake_pipe: D3d11Pipe { vs: 0x3001 as *mut c_void, ps: 0x7002 as *mut c_void, blend: 0x7003 as *mut c_void },
            bake_srvs: srvs, first: 12, count: 5, clear: true,
        });
    }

    let px = vec![0x7fu8; 16];
    exec.upload_atlas_rect(AtlasUploadDesc {
        texture: desc.id, format: desc.format, rect: AtlasUploadRect { x: 2, y: 3, width: 4, height: 4 },
        bytes: &px, bytes_per_row: 4,
    }).expect("atlas upload");

    exec.begin_render_pass(RenderPassDesc { width: 320, height: 240, clear_color: Some([0.0; 4]) }).expect("begin");
    assert!(exec.set_scissor(ScissorRect { x: i32::MAX as u32, y: 0, width: 1, height: 1 }).is_err());
    exec.set_scissor(ScissorRect { x: 0, y: 0, width: 320, height: 240 }).expect("scissor");
    exec.bind_pipeline(PipelineId(0)).expect("bind");
    exec.draw_instanced(DrawCall { vertex_count: 6, instance_count: 3, first_vertex: 0, first_instance: 7 }).expect("draw");
    // Inverted union-stroke window must return InvalidDimensions without underflow.
    assert_eq!(
        exec.draw_stroke(StrokeDraw { prim: 0, end_prim: 1, target: 0, segs: 4, batch: false, union: true, window: [80, 60, 20, 10] }),
        Err(FfiError::InvalidDimensions { width: 0, height: 0 })
    );
    exec.draw_stroke(StrokeDraw { prim: 3, end_prim: 4, target: 3, segs: 4, batch: false, union: true, window: [10, 20, 60, 70] }).expect("union stroke");
    exec.end_render_pass().expect("end");
    exec.present(SurfaceId(0)).expect("present");
    exec.finish().expect("finish");

    let log = LOG.lock().expect("log").clone();
    assert!(log.contains(&"update(0x2000) 2,3..6,7 pitch=4".to_string()), "atlas UpdateSubresource logged");
    assert!(log.contains(&"rtv=0x7001".to_string()), "glyph bake RTV bound");
    assert!(log.contains(&"cb_words z=-1.0 w4=12".to_string()), "glyph bake CB uploaded");
    assert!(log.contains(&"draw 6x5".to_string()), "glyph bake drew 5 instances");
    assert!(log.contains(&"cb_words z=0.0 w4=7".to_string()), "first_instance=7 packed in dynamic CB");
    assert!(log.contains(&"draw 6x3".to_string()), "quad draw executed");
    assert!(log.contains(&"rtv=0x8001".to_string()), "union stroke blur scratch RTV bound");
    assert!(log.contains(&"draw 6x4".to_string()), "union stroke coverage pass drew 4 segs");
    assert!(log.contains(&"draw 6x1".to_string()), "union stroke composite drew 1 quad");
    // CB ring rotated across multiple slots.
    assert!(exec.cb_cursor() > 2, "dynamic CB ring must advance across draws");
    // Final end_render_pass unbinds RTV (`rtv=0x0`) to prevent post-pass SRV/RTV hazard.
    assert_eq!(log.last().map(String::as_str), Some("rtv=0x0"));
}
