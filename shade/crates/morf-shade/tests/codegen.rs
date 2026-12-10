//! `codegen_matches_interpreter`: for every test shader, the Rust `shader!` generates agrees with the debug
//! interpreter over random pixels and parameters to within 2 ULP per channel.

use morf_shade::{Params, shader};
use morf_shade_compiler::{
    ExtendedInputs, Inputs, SampleResources, compile, interpret, interpret_extended,
};
use proptest::prelude::*;

/// The `morf` items the macro output names (the real ones live in `morf::shader`).
#[allow(dead_code, unreachable_pub)]
mod morf {
    pub struct ShaderInput<'a> {
        pub local: [f32; 2],
        pub size: [f32; 2],
        pub uv: [f32; 2],
        pub sdf: f32,
        pub coverage: f32,
        pub time: f32,
        pub scale: f32,
        pub pointer: [f32; 2],
        pub hovered: f32,
        pub radii: [f32; 4],
        pub data: &'a [f32],
        pub data_size: [u32; 2],
        pub image: &'a [u8],
        pub image_size: [u32; 2],
        pub ramp: &'a [[f32; 4]],
    }
    pub struct ParamField {
        pub name: &'static str,
        pub offset: u32,
        pub len: u32,
    }
    pub trait ShaderParams {
        const FIELDS: &'static [ParamField];
        const LEN: usize;
        fn pack(&self, out: &mut Vec<f32>);
    }
    impl ShaderParams for () {
        const FIELDS: &'static [ParamField] = &[];
        const LEN: usize = 0;
        fn pack(&self, _: &mut Vec<f32>) {}
    }
    pub struct ShaderDesc {
        pub name: &'static str,
        pub id: u64,
        pub spirv: &'static [u32],
        pub msl: &'static str,
        pub hlsl: &'static str,
        pub cpu: fn(&ShaderInput<'_>, &[f32]) -> [f32; 4],
        pub params: &'static [ParamField],
        pub reads_time: bool,
        pub reads_pointer: bool,
        pub extended: bool,
        pub source_path: Option<&'static str>,
    }
    pub struct ShaderFill<P> {
        pub desc: ShaderDesc,
        _p: std::marker::PhantomData<fn() -> P>,
    }
    impl<P> ShaderFill<P> {
        pub const fn new(desc: ShaderDesc) -> Self {
            Self {
                desc,
                _p: std::marker::PhantomData,
            }
        }
    }
    const fn same(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    pub const fn shader_params_match<P: ShaderParams>(wgsl: &[(&str, u32, u32)]) -> bool {
        let f = P::FIELDS;
        if f.len() != wgsl.len() {
            return false;
        }
        let mut i = 0;
        while i < f.len() {
            if !same(f[i].name, wgsl[i].0) || f[i].offset != wgsl[i].1 || f[i].len != wgsl[i].2 {
                return false;
            }
            i += 1;
        }
        true
    }
}
use morf::ShaderParams as _;

#[derive(Params)]
#[allow(dead_code)]
struct Glow {
    color: [f32; 4],
    level: f32,
    spread: f32,
}
#[derive(Params)]
#[allow(dead_code)]
struct Sphere {
    light: [f32; 3],
    radius: f32,
    base: [f32; 4],
}
#[derive(Params)]
#[allow(dead_code)]
struct Materials {
    kind: f32,
    tint: [f32; 3],
    scale: f32,
    hue: f32,
}
macro_rules! p64 { ($($f:ident)*) => { #[derive(Params)] #[allow(dead_code)] struct P64 { $($f: f32,)* } } }
p64!(p0 p1 p2 p3 p4 p5 p6 p7 p8 p9 p10 p11 p12 p13 p14 p15 p16 p17 p18 p19 p20 p21 p22 p23 p24 p25 p26 p27 p28 p29 p30 p31
     p32 p33 p34 p35 p36 p37 p38 p39 p40 p41 p42 p43 p44 p45 p46 p47 p48 p49 p50 p51 p52 p53 p54 p55 p56 p57 p58 p59 p60 p61 p62 p63);

#[derive(Params)]
#[allow(dead_code)]
struct PointerRadii {
    base: [f32; 4],
    glow: [f32; 4],
    radius_scale: f32,
}
#[derive(Params)]
#[allow(dead_code)]
struct Waveform {
    thickness: f32,
    image_mix: f32,
}

static GLOW: morf::ShaderFill<Glow> =
    shader! { name: "glow", params: Glow, file: "tests/shaders/glow.wgsl" };
static SPHERE: morf::ShaderFill<Sphere> =
    shader! { name: "sphere", params: Sphere, file: "tests/shaders/sphere.wgsl" };
static MATERIALS: morf::ShaderFill<Materials> =
    shader! { name: "materials", params: Materials, file: "tests/shaders/materials.wgsl" };
static P64S: morf::ShaderFill<P64> =
    shader! { name: "params64", params: P64, file: "tests/shaders/params64.wgsl" };
static POINTER_RADII: morf::ShaderFill<PointerRadii> = shader! { name: "pointer_radii", params: PointerRadii, reads: [Pointer], file: "tests/shaders/pointer_radii.wgsl" };
static WAVEFORM: morf::ShaderFill<Waveform> =
    shader! { name: "waveform", params: Waveform, file: "tests/shaders/waveform.wgsl" };

/// Distance in representable f32s; NaN only matches NaN.
fn ulps(a: f32, b: f32) -> u32 {
    if a.is_nan() || b.is_nan() {
        return if a.is_nan() && b.is_nan() {
            0
        } else {
            u32::MAX
        };
    }
    let key = |x: f32| {
        let i = x.to_bits() as i32;
        if i < 0 { i32::MIN.wrapping_sub(i) } else { i }
    };
    key(a).abs_diff(key(b))
}

fn pixel() -> impl Strategy<Value = Inputs> {
    (
        (1.0f32..400.0, 1.0f32..400.0),
        (0.0f32..1.0, 0.0f32..1.0),
        -50.0f32..50.0,
        0.0f32..1.0,
        0.0f32..100.0,
        1.0f32..3.0,
    )
        .prop_map(|((w, h), (u, v), sdf, coverage, time, scale)| Inputs {
            local: [u * w, v * h],
            size: [w, h],
            uv: [u, v],
            sdf,
            coverage,
            time,
            scale,
        })
}

fn check(
    name: &str,
    desc: &morf::ShaderDesc,
    src: &str,
    len: usize,
    i: &Inputs,
    p: &[f32],
) -> Result<(), TestCaseError> {
    let m = compile(src).map_err(|e| TestCaseError::fail(format!("{name}: {e}")))?;
    prop_assert_eq!(m.param_len as usize, len, "{}: layout", name);
    let want = interpret(&m, i, p);
    let input = morf::ShaderInput {
        local: i.local,
        size: i.size,
        uv: i.uv,
        sdf: i.sdf,
        coverage: i.coverage,
        time: i.time,
        scale: i.scale,
        pointer: [0.0; 2],
        hovered: 0.0,
        radii: [0.0; 4],
        data: &[],
        data_size: [0, 0],
        image: &[],
        image_size: [0, 0],
        ramp: &[],
    };
    let got = (desc.cpu)(&input, p);
    for c in 0..4 {
        prop_assert!(
            ulps(got[c], want[c]) <= 2,
            "{}: channel {} rust {} vs interpreter {}",
            name,
            c,
            got[c],
            want[c]
        );
    }
    Ok(())
}

fn check_ext(
    name: &str,
    desc: &morf::ShaderDesc,
    src: &str,
    len: usize,
    ext: &ExtendedInputs,
    res: &SampleResources<'_>,
    p: &[f32],
) -> Result<(), TestCaseError> {
    let m = compile(src).map_err(|e| TestCaseError::fail(format!("{name}: {e}")))?;
    prop_assert_eq!(m.param_len as usize, len, "{}: layout", name);
    let want = interpret_extended(&m, ext, res, p);
    let i = &ext.base;
    let input = morf::ShaderInput {
        local: i.local,
        size: i.size,
        uv: i.uv,
        sdf: i.sdf,
        coverage: i.coverage,
        time: i.time,
        scale: i.scale,
        pointer: ext.pointer,
        hovered: ext.hovered,
        radii: ext.radii,
        data: res.data,
        data_size: res.data_size,
        image: res.image,
        image_size: res.image_size,
        ramp: res.ramp,
    };
    let got = (desc.cpu)(&input, p);
    for c in 0..4 {
        prop_assert!(
            ulps(got[c], want[c]) <= 2,
            "{}: channel {} rust {} vs interpreter {}",
            name,
            c,
            got[c],
            want[c]
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]
    #[test]
    fn codegen_matches_interpreter(
        i in pixel(),
        p in proptest::collection::vec(-2.0f32..2.0, 64),
        ptr in (0.0f32..400.0, 0.0f32..400.0),
        hovered in proptest::bool::ANY,
        radii in (0.0f32..40.0, 0.0f32..40.0, 0.0f32..40.0, 0.0f32..40.0),
        data in proptest::collection::vec(-1.0f32..1.0, 16),
    ) {
        check("glow", &GLOW.desc, include_str!("shaders/glow.wgsl"), Glow::LEN, &i, &p[..Glow::LEN])?;
        check("sphere", &SPHERE.desc, include_str!("shaders/sphere.wgsl"), Sphere::LEN, &i, &p[..Sphere::LEN])?;
        check("materials", &MATERIALS.desc, include_str!("shaders/materials.wgsl"), Materials::LEN, &i, &p[..Materials::LEN])?;
        check("params64", &P64S.desc, include_str!("shaders/params64.wgsl"), P64::LEN, &i, &p[..P64::LEN])?;
        let ext = ExtendedInputs { base: i, pointer: [ptr.0, ptr.1], hovered: if hovered { 1.0 } else { 0.0 }, radii: [radii.0, radii.1, radii.2, radii.3] };
        let img: Vec<u8> = (0..16u8).flat_map(|k| [k.wrapping_mul(17), k.wrapping_mul(31), k.wrapping_mul(53), 200]).collect();
        let ramp: Vec<[f32; 4]> = (0..256).map(|k| { let t = k as f32 / 255.0; [t, 1.0 - t, 0.5 * t, 1.0] }).collect();
        let res = SampleResources { data: &data, data_size: [8, 2], image: &img, image_size: [4, 4], ramp: &ramp };
        check_ext("pointer_radii", &POINTER_RADII.desc, include_str!("shaders/pointer_radii.wgsl"), PointerRadii::LEN, &ext, &res, &p[..PointerRadii::LEN])?;
        check_ext("waveform", &WAVEFORM.desc, include_str!("shaders/waveform.wgsl"), Waveform::LEN, &ext, &res, &[p[0].abs() * 0.25 + 0.02, p[1].abs() * 0.5])?;
    }
}

#[test]
fn macro_output_carries_the_layout_and_spirv() {
    assert_eq!(
        Sphere::FIELDS
            .iter()
            .map(|f| (f.name, f.offset, f.len))
            .collect::<Vec<_>>(),
        [("light", 0, 3), ("radius", 3, 1), ("base", 4, 4)]
    );
    let mut out = vec![9.0];
    Sphere {
        light: [1.0, 2.0, 3.0],
        radius: 4.0,
        base: [5.0, 6.0, 7.0, 8.0],
    }
    .pack(&mut out);
    assert_eq!(
        out,
        [9.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
        "pack appends at the field offsets"
    );
    assert!(GLOW.desc.reads_time && !SPHERE.desc.reads_time);
    assert_ne!(GLOW.desc.id, SPHERE.desc.id);
    assert_eq!(
        (P64S.desc.params.len(), SPHERE.desc.spirv[0], GLOW.desc.name),
        (64, 0x0723_0203, "glow")
    );
}
