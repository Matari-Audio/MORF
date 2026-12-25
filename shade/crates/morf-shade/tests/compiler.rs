//! The compiler rows of `frameworks/morf-next/docs/specs/shaders.md`: the front end accepts the subset and rejects
//! textures, recursion and unbounded loops at their source position; every test shader's SPIR-V passes
//! `spirv-val --target-env vulkan1.3`.

use morf_shade_compiler::ir::{Stmt, Ty};
use morf_shade_compiler::{compile, spirv};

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
    fn loops(b: &[Stmt], out: &mut Vec<(f32, f32, bool)>) {
        for s in b {
            match s {
                Stmt::Loop { from, to, body, .. } => {
                    out.push((*from, *to, format!("{body:?}").contains("Break")));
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
        vec![(0.0, 128.0, true)],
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
