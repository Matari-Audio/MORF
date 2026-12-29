//! The compiler rows of `frameworks/morf-next/docs/specs/shaders.md`: the front end accepts the subset and rejects
//! textures, recursion and unbounded loops at their source position; every test shader's SPIR-V passes
//! `spirv-val --target-env vulkan1.3`.

use morf_shade_compiler::ir::{Stmt, Ty};
use morf_shade_compiler::{
    ExtendedInputs, Inputs, SampleResources, compile, compile_effect, hlsl, interpret,
    interpret_extended, msl, rust, spirv,
};

/// Every fill shader under `tests/shaders` and `benches/shaders`, by file name. `chromatic.wgsl` is an effect shader
/// (`sample(uv)`); fills reject it by design, and `effect_codegen.rs` covers it.
fn shaders() -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out: Vec<(String, String)> = ["tests/shaders", "benches/shaders"]
        .into_iter()
        .flat_map(|rel| {
            std::fs::read_dir(root.join(rel))
                .expect(rel)
                .map(|e| e.expect("entry").path())
        })
        .filter(|p| p.file_name().is_some_and(|n| n != "chromatic.wgsl"))
        .map(|p| {
            (
                p.file_name().expect("name").to_string_lossy().into_owned(),
                std::fs::read_to_string(&p).expect("read"),
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn front_end_accepts_the_subset() {
    let all = shaders();
    assert!(all.len() >= 4, "test shaders present: {}", all.len());
    for (name, src) in &all {
        let m = compile(src).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            m.funcs.last().map(|f| (f.name.as_str(), f.ret)),
            Some(("shade", Ty::V4)),
            "{name}: entry last"
        );
    }
    let sphere =
        compile(&all.iter().find(|s| s.0 == "sphere.wgsl").expect("sphere").1).expect("sphere");
    // The 128-step march is one loop (not unrolled) that breaks out.
    fn loops(b: &[Stmt], out: &mut Vec<(f32, u32, bool)>) {
        for s in b {
            match s {
                Stmt::Loop {
                    from, trips, body, ..
                } => {
                    out.push((*from, *trips, format!("{body:?}").contains("Break")));
                    loops(body, out);
                }
                Stmt::If(_, t, e) => {
                    loops(t, out);
                    loops(e, out);
                }
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    for f in &sphere.funcs {
        loops(&f.body, &mut found);
    }
    assert_eq!(
        found,
        vec![(0.0, 128, true)],
        "sphere: one 128-step loop with a break"
    );
    assert!(
        sphere.funcs.iter().any(|f| f.name == "map")
            && sphere.funcs.iter().any(|f| f.name == "normal_at"),
        "helpers lowered"
    );
    let p64 = compile(
        &all.iter()
            .find(|s| s.0 == "params64.wgsl")
            .expect("params64")
            .1,
    )
    .expect("params64");
    assert_eq!(
        (p64.params.len(), p64.param_len),
        (64, 64),
        "64 f32 params, packed"
    );
    let glow = compile(&all.iter().find(|s| s.0 == "glow.wgsl").expect("glow").1).expect("glow");
    assert!(
        glow.reads_time && !sphere.reads_time,
        "reads_time follows `in.time`"
    );
    let ptr = compile(
        &all.iter()
            .find(|s| s.0 == "pointer_radii.wgsl")
            .expect("pointer_radii")
            .1,
    )
    .expect("pointer_radii");
    assert!(
        ptr.reads_pointer && ptr.reads_radii && !ptr.reads_time && ptr.uses_extended_header(),
        "pointer_radii flags"
    );
    let wave = compile(
        &all.iter()
            .find(|s| s.0 == "waveform.wgsl")
            .expect("waveform")
            .1,
    )
    .expect("waveform");
    assert!(
        wave.uses_data && wave.uses_image && wave.uses_ramp && wave.uses_extended_header(),
        "waveform sampler flags"
    );
    assert!(
        !glow.uses_extended_header() && !sphere.uses_extended_header(),
        "simple fills stay compact"
    );
    // vec4 at 0, two scalars after it; a vec3 after a scalar starts on the next vec4.
    let offs =
        |m: &morf_shade_compiler::Module| m.params.iter().map(|f| f.offset).collect::<Vec<_>>();
    assert_eq!(offs(&glow), [0, 4, 5]);
    assert_eq!(offs(&compile("struct Params { a: f32, b: vec3<f32>, c: vec2f, d: f32, e: vec2f }\nfn shade(in: Input, p: Params) -> vec4<f32> { return vec4f(p.a); }").expect("layout")), [0, 4, 8, 10, 12]);
}

#[test]
fn front_end_rejects_with_a_source_span() {
    let head = "struct Params { a: f32 }\n";
    let cases: [(&str, &str, usize, usize); 12] = [
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    return textureSample(t, s, in.uv);\n}",
            "texture",
            3,
            12,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    return vec4f(sample_data(in.uv.x));\n}",
            "vec2<f32>",
            3,
            18,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    return sample_image(in.uv.x);\n}",
            "vec2<f32>",
            3,
            12,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    return sample_ramp(in.uv);\n}",
            "f32",
            3,
            12,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    loop { }\n}",
            "unbounded",
            3,
            5,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    while true { }\n}",
            "unbounded",
            3,
            5,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    for (var i = 0; i < p.a; i++) { }\n    return vec4f(0.0);\n}",
            "constant bound",
            3,
            25,
        ),
        (
            "fn f(x: f32) -> f32 {\n    return g(x);\n}\nfn g(x: f32) -> f32 { return f(x); }\nfn shade(in: Input, p: Params) -> vec4<f32> { return vec4f(f(1.0)); }",
            "recurs",
            5,
            30,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    return vec4f(shade(in, p).x);\n}",
            "recurs",
            3,
            18,
        ),
        (
            "@group(0) @binding(0) var tex: texture_2d<f32>;\nfn shade(in: Input, p: Params) -> vec4<f32> { return vec4f(0.0); }",
            "expected",
            2,
            1,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    if in.sdf < 0.0 { return vec4f(1.0); }\n}",
            "every path",
            2,
            1,
        ),
        (
            "fn shade(in: Input, p: Params) -> vec4<f32> {\n    let x = vec3f(1.0) + vec2f(1.0);\n    return vec4f(x, 1.0);\n}",
            "mixed vector",
            3,
            24,
        ),
    ];
    for (body, want, line, col) in cases {
        let src = format!("{head}{body}");
        let e = compile(&src).expect_err(body);
        assert!(
            e.msg.contains(want),
            "{body}: `{}` mentions `{want}`",
            e.msg
        );
        assert_eq!((e.line, e.col), (line, col), "{body}: span of `{}`", e.msg);
    }
}

/// Runs a SPIRV-Tools binary; `None` when it is not installed.
fn tool(cmd: &str, args: &[&std::ffi::OsStr]) -> Option<std::process::Output> {
    std::process::Command::new(cmd).args(args).output().ok()
}

#[test]
fn spirv_val() {
    let dir = std::env::temp_dir().join(format!("morf_shade_val_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    for (name, src) in shaders() {
        let words = spirv(&compile(&src).expect(&name));
        assert_eq!(
            (words[0], words[1], words[4]),
            (0x0723_0203, 0x0001_0300, 0),
            "{name}: header"
        );
        let path = dir.join(format!("{name}.spv"));
        std::fs::write(
            &path,
            words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<u8>>(),
        )
        .expect("write");
        // silent-skip-ok: validation needs SPIRV-Tools on PATH (the GPU runners have it); the words are still built.
        let Some(out) = tool(
            "spirv-val",
            &[
                "--target-env".as_ref(),
                "vulkan1.3".as_ref(),
                path.as_os_str(),
            ],
        ) else {
            eprintln!("spirv-val missing: {name} not validated");
            continue;
        };
        assert!(
            out.status.success(),
            "spirv-val {name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // Validate an effect shader with `sample(uv)` and helper calls.
    let fx_src = r#"
        struct Params { shift: vec2<f32>, tint: vec4<f32>, mix_amt: f32 }
        fn shift_sample(uv: vec2<f32>, d: vec2<f32>) -> vec4<f32> {
            return sample(uv + d);
        }
        fn shade(in: Input, p: Params) -> vec4<f32> {
            let r = shift_sample(in.uv, p.shift).r;
            let g = sample(in.uv).g;
            let b = shift_sample(in.uv, -p.shift).b;
            let a = sample(in.uv).a;
            return mix(vec4f(r, g, b, a), p.tint * a, p.mix_amt);
        }
    "#;
    let m = morf_shade_compiler::compile_effect(fx_src).expect("compile_effect");
    assert!(m.is_effect);
    let words = morf_shade_compiler::spirv_effect(&m);
    assert_eq!(
        (words[0], words[1], words[4]),
        (0x0723_0203, 0x0001_0300, 0),
        "effect: header"
    );
    let path = dir.join("effect.spv");
    std::fs::write(
        &path,
        words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<u8>>(),
    )
    .expect("write");
    if let Some(out) = tool(
        "spirv-val",
        &[
            "--target-env".as_ref(),
            "vulkan1.3".as_ref(),
            path.as_os_str(),
        ],
    ) {
        assert!(
            out.status.success(),
            "spirv-val effect: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

fn validate_spirv(name: &str, words: &[u32]) {
    assert_eq!(
        (words[0], words[1], words[4]),
        (0x0723_0203, 0x0001_0300, 0),
        "{name}: SPIR-V 1.3 header"
    );
    let dir = std::env::temp_dir().join(format!("morf_shade_val_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    let path = dir.join(format!("{name}.spv"));
    std::fs::write(
        &path,
        words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<u8>>(),
    )
    .expect("write spv");
    if let Some(out) = tool(
        "spirv-val",
        &[
            "--target-env".as_ref(),
            "vulkan1.3".as_ref(),
            path.as_os_str(),
        ],
    ) {
        assert!(
            out.status.success(),
            "spirv-val {name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn sample_image_linear_preserves_raw_unorm_channels_and_compiles_all_backends() {
    let src = r#"
struct Params { linear_mode: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    if (p.linear_mode > 0.5) {
        return sample_image_linear(in.uv);
    }
    return sample_image(in.uv);
}
"#;
    let m = compile(src).expect("compile sample_image_linear + sample_image");
    assert!(m.uses_image && m.uses_extended_header());
    validate_spirv("sample_image_linear_dual", &spirv(&m));

    let msl_src = msl(&m);
    assert!(msl_src.contains("_morf_sample_image_linear("));
    let msl_lin_body = msl_src
        .split("inline float4 _morf_sample_image_linear(")
        .nth(1)
        .and_then(|s| s.split("inline float4 _morf_sample_ramp(").next())
        .expect("MSL linear helper body");
    assert!(
        !msl_lin_body.contains("_morf_srgb_lin"),
        "MSL _morf_sample_image_linear must not sRGB-decode:\n{msl_lin_body}"
    );

    let hlsl_src = hlsl(&m);
    assert!(hlsl_src.contains("_morf_sample_image_linear("));
    let hlsl_lin_body = hlsl_src
        .split("float4 _morf_sample_image_linear(")
        .nth(1)
        .and_then(|s| s.split("float4 _morf_sample_ramp(").next())
        .expect("HLSL linear helper body");
    assert!(
        !hlsl_lin_body.contains("_morf_srgb_lin"),
        "HLSL _morf_sample_image_linear must not sRGB-decode:\n{hlsl_lin_body}"
    );

    let rs_src = rust(&m, morf_shade_compiler::RT_SRC);
    assert!(rs_src.contains("__rt::sample_image_linear("));

    // Neutral tangent-space normal map texel: (128, 128, 255, 255).
    let texel = [128u8, 128, 255, 255];
    let want_lin = [128.0 / 255.0, 128.0 / 255.0, 1.0, 1.0];
    let ext = ExtendedInputs {
        base: Inputs {
            local: [0.5, 0.5],
            size: [1.0, 1.0],
            uv: [0.5, 0.5],
            sdf: -1.0,
            coverage: 1.0,
            time: 0.0,
            scale: 1.0,
        },
        pointer: [0.0; 2],
        hovered: 0.0,
        radii: [0.0; 4],
    };
    let res = SampleResources {
        data: &[],
        data_size: [0, 0],
        image: &texel,
        image_size: [1, 1],
        ramp: &[],
    };
    let got_lin = interpret_extended(&m, &ext, &res, &[1.0]);
    let got_srgb = interpret_extended(&m, &ext, &res, &[0.0]);
    for ch in 0..4 {
        assert!(
            (got_lin[ch] - want_lin[ch]).abs() <= 1e-6,
            "interpret sample_image_linear ch {ch}: got {}, want {}",
            got_lin[ch],
            want_lin[ch]
        );
    }
    assert!(
        got_srgb[0] < 0.25 && got_lin[0] > 0.5,
        "sRGB decode ({}) vs raw linear ({}) must differ on 128/255",
        got_srgb[0],
        got_lin[0]
    );

    // Verify tactile_chassis_tiled.wgsl uses sample_image_linear and produces near-symmetric lighting on neutral tile.
    let tiled_src = include_str!("../benches/shaders/tactile_chassis_tiled.wgsl");
    assert!(
        tiled_src.contains("sample_image_linear("),
        "tactile_chassis_tiled.wgsl must use sample_image_linear for normal map"
    );
    let tiled_m = compile(tiled_src).expect("compile tactile_chassis_tiled");
    let neutral_tile = [128u8, 128, 128, 128];
    let tile_res = SampleResources {
        data: &[],
        data_size: [0, 0],
        image: &neutral_tile,
        image_size: [1, 1],
        ramp: &[],
    };
    // Centered light at (0, 0), strong normal_scale = 1.0 so any -0.572 normal skew would cause huge asymmetry.
    let params = [
        0.5,
        0.5,
        0.5,
        0.85, // base_col
        800.0,
        300.0,
        1.0,
        0.0, // rig
        0.0,
        0.0,
        1.0,
        1.0 / 256.0, // light_xy
    ];
    let left = ExtendedInputs {
        base: Inputs {
            local: [100.0, 200.0],
            size: [400.0, 400.0],
            uv: [0.25, 0.5],
            sdf: -50.0,
            coverage: 1.0,
            time: 0.0,
            scale: 1.0,
        },
        ..ExtendedInputs::default()
    };
    let right = ExtendedInputs {
        base: Inputs {
            local: [300.0, 200.0],
            ..left.base
        },
        ..ExtendedInputs::default()
    };
    let cl = interpret_extended(&tiled_m, &left, &tile_res, &params);
    let cr = interpret_extended(&tiled_m, &right, &tile_res, &params);
    assert!(
        (cl[0] - cr[0]).abs() < 0.005,
        "neutral normal tile should be symmetric left ({}) vs right ({})",
        cl[0],
        cr[0]
    );
}

#[test]
fn effect_rejects_fill_only_samplers_and_accepts_sample() {
    let cases = [
        (
            "sample_data",
            "struct Params { a: f32 }\nfn shade(in: Input, p: Params) -> vec4<f32> {\n    return vec4f(sample_data(in.uv));\n}",
            3,
            18,
        ),
        (
            "sample_image",
            "struct Params { a: f32 }\nfn shade(in: Input, p: Params) -> vec4<f32> {\n    return sample_image(in.uv);\n}",
            3,
            12,
        ),
        (
            "sample_image_linear",
            "struct Params { a: f32 }\nfn shade(in: Input, p: Params) -> vec4<f32> {\n    return sample_image_linear(in.uv);\n}",
            3,
            12,
        ),
        (
            "sample_ramp",
            "struct Params { a: f32 }\nfn shade(in: Input, p: Params) -> vec4<f32> {\n    return sample_ramp(in.uv.x);\n}",
            3,
            12,
        ),
        (
            "sample_image in helper",
            "struct Params { a: f32 }\nfn helper(uv: vec2<f32>) -> vec4<f32> {\n    return sample_image(uv);\n}\nfn shade(in: Input, p: Params) -> vec4<f32> {\n    return helper(in.uv);\n}",
            3,
            12,
        ),
    ];
    for (label, src, line, col) in cases {
        let err = compile_effect(src).expect_err(label);
        assert!(
            err.msg.contains("fill shaders") || err.msg.contains("not effects"),
            "{label}: unexpected message `{}`",
            err.msg
        );
        assert_eq!((err.line, err.col), (line, col), "{label}: span");
    }

    let fill_sample = "struct Params { a: f32 }\nfn shade(in: Input, p: Params) -> vec4<f32> {\n    return sample(in.uv);\n}";
    let err = compile(fill_sample).expect_err("fill must reject sample(uv)");
    assert!(err.msg.contains("sample"), "unexpected msg: {}", err.msg);
    assert_eq!((err.line, err.col), (3, 12));

    let ok_effect = "struct Params { a: f32 }\nfn shade(in: Input, p: Params) -> vec4<f32> {\n    return sample(in.uv);\n}";
    assert!(compile_effect(ok_effect).expect("effect sample").is_effect);
}

#[test]
fn loop_bounds_reject_non_terminating_f32_and_nested_overflow() {
    let bad_loops = [
        (
            "start at 2^24",
            "for (var i = 16777216.0; i < 16777218.0; i++) { acc += 1.0; }",
            "exact f32",
        ),
        (
            "upper bound 2^24+1 (16777217) must not round down to 2^24",
            "for (var i = 16777215; i < 16777217; i++) { acc += 1.0; }",
            "exact f32",
        ),
        (
            "negative bound -16777217 must not round up to -2^24",
            "for (var i = -16777217; i < -16777215; i++) { acc += 1.0; }",
            "exact f32",
        ),
        (
            "inclusive at 2^24",
            "for (var i = 16777216.0; i <= 16777216.0; i++) { acc += 1.0; }",
            "exact f32",
        ),
        (
            "inclusive reaching 2^24",
            "for (var i = 16777215.0; i <= 16777216.0; i++) { acc += 1.0; }",
            "exact f32",
        ),
        (
            "f32 overflow cancellation 1e40 - 1e40 is NaN in f32",
            "for (var i = 0.0; i < 1e40 - 1e40; i++) { acc += 1.0; }",
            "finite",
        ),
        (
            "crosses 2^24",
            "for (var i = 16777210.0; i < 16777220.0; i++) { acc += 1.0; }",
            "exact f32",
        ),
        (
            "negative past -2^24",
            "for (var i = -16777218.0; i < -16777216.0; i++) { acc += 1.0; }",
            "exact f32",
        ),
        (
            "single loop > 65536",
            "for (var i = 0; i < 65537; i++) { acc += 1.0; }",
            "65,536",
        ),
        (
            "nested 300x300 > 65536",
            "for (var i = 0; i < 300; i++) { for (var j = 0; j < 300; j++) { acc += 1.0; } }",
            "65,536",
        ),
        (
            "triple nested 50x50x50 > 65536",
            "for (var i = 0; i < 50; i++) { for (var j = 0; j < 50; j++) { for (var k = 0; k < 50; k++) { acc += 1.0; } } }",
            "65,536",
        ),
        (
            "sequential inside outer 1000*(40+40) > 65536",
            "for (var i = 0; i < 1000; i++) { for (var j = 0; j < 40; j++) { acc += 1.0; } for (var k = 0; k < 40; k++) { acc += 1.0; } }",
            "65,536",
        ),
        (
            "sequential top-level 40000+40000 > 65536",
            "for (var i = 0; i < 40000; i++) { acc += 1.0; }\n    for (var j = 0; j < 40000; j++) { acc += 1.0; }",
            "65536",
        ),
    ];
    for (label, loop_code, want) in bad_loops {
        let src = format!(
            "struct Params {{ a: f32 }}\nfn shade(in: Input, p: Params) -> vec4<f32> {{\n    var acc = 0.0;\n    {loop_code}\n    return vec4f(acc);\n}}"
        );
        let err = compile(&src).expect_err(label);
        assert!(
            err.msg.contains(want),
            "{label}: expected `{want}` in `{}`",
            err.msg
        );
        assert!(err.line > 0 && err.col > 0, "{label}: valid span");
    }

    // Helper call inside loop whose aggregate product exceeds 65,536 must also be rejected.
    let helper_overflow = r#"
struct Params { a: f32 }
fn inner(x: f32) -> f32 {
    var s = 0.0;
    for (var j = 0; j < 300; j++) { s += x; }
    return s;
}
fn shade(in: Input, p: Params) -> vec4<f32> {
    var acc = 0.0;
    for (var i = 0; i < 300; i++) { acc += inner(p.a); }
    return vec4f(acc);
}
"#;
    let err = compile(helper_overflow).expect_err("helper loop product overflow");
    assert!(
        err.msg.contains("65,536") || err.msg.contains("65536"),
        "unexpected msg: {}",
        err.msg
    );

    // Exact boundary 256x256 == 65,536 and normal loops (0..8, 0..32 raymarch, 0..=4) compile cleanly.
    let boundary = r#"
struct Params { a: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var acc = 0.0;
    for (var i = 0; i < 256; i++) {
        for (var j = 0; j < 256; j++) { acc += p.a; }
    }
    return vec4f(acc);
}
"#;
    let bm = compile(boundary).expect("256x256 exact cap succeeds");
    validate_spirv("loop_boundary_256x256", &spirv(&bm));

    let normal = r#"
struct Params { step: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var sum8 = 0.0;
    for (var i = 0; i < 8; i++) {
        sum8 += i;
    }
    var inc = 0.0;
    for (var k = 0; k <= 4; k++) {
        inc += k;
    }
    var march = 0.0;
    for (var s = 0; s < 32; s++) {
        march += p.step;
        if (march >= 0.5) { break; }
    }
    return vec4f(sum8, inc, march, 1.0);
}
"#;
    let nm = compile(normal).expect("normal loops compile");
    validate_spirv("loop_normal_u32", &spirv(&nm));
    let msl_out = msl(&nm);
    let hlsl_out = hlsl(&nm);
    let rust_out = rust(&nm, morf_shade_compiler::RT_SRC);
    assert!(msl_out.contains("for (uint _iter"));
    assert!(hlsl_out.contains("for (uint _iter"));
    assert!(rust_out.contains("for __iter_"));
    let got = interpret(&nm, &Inputs::default(), &[0.05]);
    assert_eq!(got[0], 28.0); // 0+1+..+7
    assert_eq!(got[1], 10.0); // 0+1+2+3+4
    assert!((got[2] - 0.5).abs() <= 1e-6); // 10 * 0.05 = 0.5 then break

    // Decimal fractional bounds must match the exact observable f32 loop counter condition.
    let frac = r#"
struct Params { unused: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var lt_cnt = 0.0;
    for (var i = 0.1; i < 1.1; i = i + 1.0) {
        lt_cnt += 1.0;
    }
    var le_cnt = 0.0;
    for (var j = 0.1; j <= 1.1; j++) {
        le_cnt += 1.0;
    }
    var neg_lt_cnt = 0.0;
    for (var k = -0.9; k < 1.1; k++) {
        neg_lt_cnt += 1.0;
    }
    var neg_le_cnt = 0.0;
    for (var m = -0.9; m <= 1.1; m++) {
        neg_le_cnt += 1.0;
    }
    return vec4f(lt_cnt, le_cnt, neg_lt_cnt, neg_le_cnt);
}
"#;
    let fm = compile(frac).expect("decimal fractional loops compile");
    validate_spirv("loop_fractional_bounds", &spirv(&fm));
    let fgot = interpret(&fm, &Inputs::default(), &[0.0]);
    assert_eq!(
        fgot,
        [1.0, 2.0, 2.0, 3.0],
        "0.1<1.1 (1), 0.1<=1.1 (2), -0.9<1.1 (2), -0.9<=1.1 (3)"
    );

    // Constant arithmetic cancellation in f32 (`1.00000001 - 1.0 == 0.0f32`) must yield 0 trips.
    let cancel = r#"
const N = 1.00000001 - 1.0;
struct Params { unused: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var cnt = 0.0;
    for (var i = 0.0; i < N; i++) {
        cnt += 1.0;
    }
    return vec4f(cnt, N, 0.0, 1.0);
}
"#;
    let cm = compile(cancel).expect("f32-cancelled constant bound compiles");
    validate_spirv("loop_f32_cancel_zero_trips", &spirv(&cm));
    let cgot = interpret(&cm, &Inputs::default(), &[0.0]);
    assert_eq!(cgot[0], 0.0, "1.00000001f32 - 1.0f32 == 0.0f32 -> 0 trips");
    assert_eq!(cgot[1], 0.0, "runtime N is 0.0f32");
}
