//! SPIR-V 1.3 back end: a fragment module with morf-hal-native's quad pipeline interface (`local_px` and `inst`
//! inputs, the prims and styles buffers) and a fixed prelude that computes the rounded-rect SDF and coverage as
//! `quad.frag` kind 0 does. `main` writes `shade() * coverage`, dropped outside the clip rect.
//!
//! Primitive (kind 10): `meta.x >> 16` is the corner radius in Q8.8 px, `meta.y` the style index of the header
//! vec4 `[0, 0, 0, scale]` that the parameter vec4s follow, `meta.z` the clip, `meta.w` the time (f32 bits).

use std::collections::HashMap;

use crate::ir::{BinOp, Builtin, Func, In, Module, Op, Stmt, Ty, live};

// Opcodes.
const EXT_IMPORT: u32 = 11;
const EXT: u32 = 12;
const CAP: u32 = 17;
const MEM_MODEL: u32 = 14;
const ENTRY: u32 = 15;
const EXEC_MODE: u32 = 16;
const DECORATE: u32 = 71;
const MEMBER_DECORATE: u32 = 72;
const T_VOID: u32 = 19;
const T_BOOL: u32 = 20;
const T_INT: u32 = 21;
const T_FLOAT: u32 = 22;
const T_VEC: u32 = 23;
const T_IMAGE: u32 = 25;
const T_SAMPLED_IMAGE: u32 = 27;
const T_RTARR: u32 = 29;
const T_STRUCT: u32 = 30;
const T_PTR: u32 = 32;
const T_FN: u32 = 33;
const C_TRUE: u32 = 41;
const C_FALSE: u32 = 42;
const CONST: u32 = 43;
const FUNCTION: u32 = 54;
const PARAM: u32 = 55;
const FN_END: u32 = 56;
const CALL: u32 = 57;
const VAR: u32 = 59;
const LOAD: u32 = 61;
const STORE: u32 = 62;
const CHAIN: u32 = 65;
const SHUFFLE: u32 = 79;
const CONSTRUCT: u32 = 80;
const EXTRACT: u32 = 81;
const IMG_FETCH: u32 = 95;
const OP_IMAGE: u32 = 100;
const F2S: u32 = 110;
const U2F: u32 = 112;
const BITCAST: u32 = 124;
const FNEG: u32 = 127;
const IADD: u32 = 128;
const FADD: u32 = 129;
const ISUB: u32 = 130;
const FSUB: u32 = 131;
const IMUL: u32 = 132;
const FMUL: u32 = 133;
const FDIV: u32 = 136;
const SMOD: u32 = 139;
const FREM: u32 = 140;
const VXS: u32 = 142;
const DOT: u32 = 148;
const L_EQ: u32 = 164;
const L_NE: u32 = 165;
const L_OR: u32 = 166;
const L_AND: u32 = 167;
const L_NOT: u32 = 168;
const SELECT: u32 = 169;
const IEQ: u32 = 170;
const INE: u32 = 171;
const S_GE: u32 = 175;
const U_LT: u32 = 176;
const F_EQ: u32 = 180;
const F_NE: u32 = 183;
const F_LT: u32 = 184;
const F_GT: u32 = 186;
const F_LE: u32 = 188;
const F_GE: u32 = 190;
const SHR: u32 = 194;
const BITWISE_AND: u32 = 199;
const LOOP_MERGE: u32 = 246;
const SEL_MERGE: u32 = 247;
const LABEL: u32 = 248;
const BRANCH: u32 = 249;
const BRANCH_COND: u32 = 250;
const KILL: u32 = 252;
const RET: u32 = 253;
const RET_VAL: u32 = 254;
const UNREACHABLE: u32 = 255;
// Storage classes.
const UNIFORM_CONST: u32 = 0;
const INPUT: u32 = 1;
const OUTPUT: u32 = 3;
const PRIVATE: u32 = 6;
const FUNC: u32 = 7;
const PUSH_CONST: u32 = 9;
const STORAGE: u32 = 12;

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Void,
    Bool,
    F32,
    U32,
    I32,
    Vec(u32, u32),
    Image2D(u32),
    SampledImage(u32),
    Ptr(u32, u32),
    Fn(Vec<u32>),
}

#[derive(Default)]
struct B {
    next: u32,
    ann: Vec<u32>,
    glob: Vec<u32>,
    code: Vec<u32>,
    types: HashMap<Key, u32>,
    consts: HashMap<(u32, u32), u32>,
}

fn op(sec: &mut Vec<u32>, code: u32, args: &[u32]) {
    sec.push(((args.len() as u32 + 1) << 16) | code);
    sec.extend_from_slice(args);
}
fn string(s: &str) -> Vec<u32> {
    let mut b = s.as_bytes().to_vec();
    b.resize((b.len() / 4 + 1) * 4, 0);
    b.chunks(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

impl B {
    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }
    fn ty(&mut self, k: Key) -> u32 {
        if let Some(&id) = self.types.get(&k) {
            return id;
        }
        let args: Vec<u32> = match &k {
            Key::Void | Key::Bool | Key::F32 | Key::U32 | Key::I32 => Vec::new(),
            Key::Vec(c, n) => vec![*c, *n],
            Key::Image2D(c) => vec![*c, 1, 0, 0, 0, 1, 0],
            Key::SampledImage(im) => vec![*im],
            Key::Ptr(class, t) => vec![*class, *t],
            Key::Fn(sig) => sig.clone(),
        };
        let id = self.id();
        let (code, rest) = match k {
            Key::Void => (T_VOID, vec![]),
            Key::Bool => (T_BOOL, vec![]),
            Key::F32 => (T_FLOAT, vec![32]),
            Key::U32 => (T_INT, vec![32, 0]),
            Key::I32 => (T_INT, vec![32, 1]),
            Key::Vec(..) => (T_VEC, args),
            Key::Image2D(_) => (T_IMAGE, args),
            Key::SampledImage(_) => (T_SAMPLED_IMAGE, args),
            Key::Ptr(..) => (T_PTR, args),
            Key::Fn(_) => (T_FN, args),
        };
        let mut w = vec![id];
        w.extend(rest);
        op(&mut self.glob, code, &w);
        self.types.insert(k, id);
        id
    }
    fn f32(&mut self) -> u32 {
        self.ty(Key::F32)
    }
    fn u32t(&mut self) -> u32 {
        self.ty(Key::U32)
    }
    fn i32t(&mut self) -> u32 {
        self.ty(Key::I32)
    }
    fn vty(&mut self, n: u32) -> u32 {
        let f = self.f32();
        self.ty(Key::Vec(f, n))
    }
    fn ivty(&mut self, n: u32) -> u32 {
        let i = self.i32t();
        self.ty(Key::Vec(i, n))
    }
    fn ir_ty(&mut self, t: Ty) -> u32 {
        match t {
            Ty::Bool => self.ty(Key::Bool),
            Ty::F32 => self.f32(),
            _ => self.vty(t.n() as u32),
        }
    }
    fn ptr(&mut self, class: u32, t: u32) -> u32 {
        self.ty(Key::Ptr(class, t))
    }
    fn constant(&mut self, t: u32, bits: u32) -> u32 {
        if let Some(&id) = self.consts.get(&(t, bits)) {
            return id;
        }
        let id = self.id();
        op(&mut self.glob, CONST, &[t, id, bits]);
        self.consts.insert((t, bits), id);
        id
    }
    fn cf(&mut self, v: f32) -> u32 {
        let t = self.f32();
        self.constant(t, v.to_bits())
    }
    fn cu(&mut self, v: u32) -> u32 {
        let t = self.u32t();
        self.constant(t, v)
    }
    fn ci(&mut self, v: i32) -> u32 {
        let t = self.i32t();
        self.constant(t, v as u32)
    }
    fn cb(&mut self, v: bool) -> u32 {
        let t = self.ty(Key::Bool);
        if let Some(&id) = self.consts.get(&(t, u32::from(v))) {
            return id;
        }
        let id = self.id();
        op(&mut self.glob, if v { C_TRUE } else { C_FALSE }, &[t, id]);
        self.consts.insert((t, u32::from(v)), id);
        id
    }
    /// One instruction with a result of type `t` in the function code.
    fn emit(&mut self, code: u32, t: u32, args: &[u32]) -> u32 {
        let id = self.id();
        let mut w = vec![t, id];
        w.extend_from_slice(args);
        op(&mut self.code, code, &w);
        id
    }
    fn label(&mut self, id: u32) {
        op(&mut self.code, LABEL, &[id]);
    }
    fn global(&mut self, class: u32, t: u32) -> u32 {
        let p = self.ptr(class, t);
        let id = self.id();
        op(&mut self.glob, VAR, &[p, id, class]);
        id
    }
    fn deco(&mut self, id: u32, d: &[u32]) {
        let mut w = vec![id];
        w.extend_from_slice(d);
        op(&mut self.ann, DECORATE, &w);
    }
}

/// The shader's interface and prelude state.
struct Io {
    glsl: u32,
    styles: u32,
    inputs: HashMap<u8, u32>,
    base: u32,
    hdr_base: u32,
    sample_fn: u32,
    sample_data_fn: u32,
    sample_image_fn: u32,
    sample_image_linear_fn: u32,
    sample_ramp_fn: u32,
}

/// The module as SPIR-V words.
#[must_use]
pub fn spirv(m: &Module) -> Vec<u32> {
    let mut b = B::default();
    let glsl = b.id();
    b.f32(); // f32 keeps its id ahead of u32.
    let (u, v2, v4) = (b.u32t(), b.vty(2), b.vty(4));
    let uv4 = b.ty(Key::Vec(u, 4));
    // Interface: prims (binding 0), styles (binding 1), varyings, frag coord, output.
    let prim = b.id();
    op(&mut b.glob, T_STRUCT, &[prim, v4, uv4]);
    let (prim_arr, prims_block, styles_arr, styles_block) = (b.id(), b.id(), b.id(), b.id());
    op(&mut b.glob, T_RTARR, &[prim_arr, prim]);
    op(&mut b.glob, T_STRUCT, &[prims_block, prim_arr]);
    op(&mut b.glob, T_RTARR, &[styles_arr, v4]);
    op(&mut b.glob, T_STRUCT, &[styles_block, styles_arr]);
    let (prims, styles) = (
        b.global(STORAGE, prims_block),
        b.global(STORAGE, styles_block),
    );
    for (i, off) in [(0, 0), (1, 16)] {
        op(&mut b.ann, MEMBER_DECORATE, &[prim, i, 35, off]);
    }
    b.deco(prim_arr, &[6, 32]);
    b.deco(styles_arr, &[6, 16]);
    for (blk, var, binding) in [(prims_block, prims, 0), (styles_block, styles, 1)] {
        b.deco(blk, &[2]);
        op(&mut b.ann, MEMBER_DECORATE, &[blk, 0, 24]);
        op(&mut b.ann, MEMBER_DECORATE, &[blk, 0, 35, 0]);
        b.deco(var, &[24]);
        b.deco(var, &[34, 0]);
        b.deco(var, &[33, binding]);
    }
    let pc_blk = b.id();
    op(&mut b.glob, T_STRUCT, &[pc_blk, v4]);
    b.deco(pc_blk, &[2]);
    op(&mut b.ann, MEMBER_DECORATE, &[pc_blk, 0, 35, 0]);
    let pc = b.global(PUSH_CONST, pc_blk);
    let (local_px, inst, frag, out) = (
        b.global(INPUT, v2),
        b.global(INPUT, u),
        b.global(INPUT, v4),
        b.global(OUTPUT, v4),
    );
    b.deco(local_px, &[30, 0]);
    b.deco(inst, &[14]);
    b.deco(inst, &[30, 1]);
    b.deco(frag, &[11, 15]);
    b.deco(out, &[30, 0]);
    // Private globals the prelude fills for `shade`.
    let mut inputs = HashMap::new();
    for (_, i, t) in In::ALL {
        let ty = b.ir_ty(t);
        inputs.insert(i as u8, b.global(PRIVATE, ty));
    }
    let (base, hdr_base) = (b.global(PRIVATE, u), b.global(PRIVATE, u));
    let f = b.f32();
    let img_ty = b.ty(Key::Image2D(f));
    let simp_ty = b.ty(Key::SampledImage(img_ty));
    let bind_tex = |b: &mut B, binding: u32| -> u32 {
        let v = b.global(UNIFORM_CONST, simp_ty);
        b.deco(v, &[34, 0]);
        b.deco(v, &[33, binding]);
        v
    };
    let sample_ramp_fn = if m.uses_ramp {
        let tex = bind_tex(&mut b, 3);
        emit_sample_ramp_fn(&mut b, glsl, styles, hdr_base, tex, img_ty, simp_ty)
    } else {
        0
    };
    let has_img_srgb = m
        .funcs
        .iter()
        .any(|func| func.vals.iter().any(|v| matches!(v.op, Op::SampleImage(_))));
    let has_img_linear = m.funcs.iter().any(|func| {
        func.vals
            .iter()
            .any(|v| matches!(v.op, Op::SampleImageLinear(_)))
    });
    let (sample_image_fn, sample_image_linear_fn) = if has_img_srgb || has_img_linear {
        let tex = bind_tex(&mut b, 5);
        let srgb_fn = if has_img_srgb {
            emit_sample_image_fn(&mut b, glsl, styles, hdr_base, tex, img_ty, simp_ty, true)
        } else {
            0
        };
        let linear_fn = if has_img_linear {
            emit_sample_image_fn(&mut b, glsl, styles, hdr_base, tex, img_ty, simp_ty, false)
        } else {
            0
        };
        (srgb_fn, linear_fn)
    } else {
        (0, 0)
    };
    let sample_data_fn = if m.uses_data {
        let tex = bind_tex(&mut b, 8);
        emit_sample_data_fn(&mut b, glsl, styles, hdr_base, tex, img_ty, simp_ty)
    } else {
        0
    };
    let mut io = Io {
        glsl,
        styles,
        inputs,
        base,
        hdr_base,
        sample_fn: 0,
        sample_data_fn,
        sample_image_fn,
        sample_image_linear_fn,
        sample_ramp_fn,
    };

    let fids: Vec<u32> = m.funcs.iter().map(|_| b.id()).collect();
    for (k, func) in m.funcs.iter().enumerate() {
        emit_func(&mut b, &mut io, func, fids[k], &fids);
    }
    let main = emit_main(
        &mut b,
        &io,
        [prims, local_px, inst, frag, out, pc],
        fids[m.entry() as usize],
        m.uses_extended_header(),
    );

    let mut head = Vec::new();
    op(&mut head, CAP, &[1]);
    let mut w = vec![glsl];
    w.extend(string("GLSL.std.450"));
    op(&mut head, EXT_IMPORT, &w);
    op(&mut head, MEM_MODEL, &[0, 1]);
    let mut w = vec![4, main];
    w.extend(string("main"));
    w.extend([local_px, inst, frag, out]);
    op(&mut head, ENTRY, &w);
    op(&mut head, EXEC_MODE, &[main, 7]);
    let mut words = vec![0x0723_0203, 0x0001_0300, 0, b.next + 1, 0];
    for sec in [head, b.ann, b.glob, b.code] {
        words.extend(sec);
    }
    words
}

/// `main`: the prelude, `shade()`, coverage and clip.
fn emit_main(
    b: &mut B,
    io: &Io,
    [prims, local_px, inst, frag, out, pc]: [u32; 6],
    shade: u32,
    extended: bool,
) -> u32 {
    let (f, u, v2, v4, bl) = (b.f32(), b.u32t(), b.vty(2), b.vty(4), b.ty(Key::Bool));
    let uv4 = b.ty(Key::Vec(u, 4));
    let void = b.ty(Key::Void);
    let fn_t = b.ty(Key::Fn(vec![void]));
    let main = b.id();
    op(&mut b.code, FUNCTION, &[void, main, 0, fn_t]);
    let l = b.id();
    b.label(l);
    let (c0, c1, c3, c5) = (b.cu(0), b.cu(1), b.cu(3), b.cu(5));
    let i = b.emit(LOAD, u, &[inst]);
    let (p_v4, p_uv4) = (b.ptr(STORAGE, v4), b.ptr(STORAGE, uv4));
    let rp = b.emit(CHAIN, p_v4, &[prims, c0, i, c0]);
    let rect = b.emit(LOAD, v4, &[rp]);
    let mp = b.emit(CHAIN, p_uv4, &[prims, c0, i, c1]);
    let meta = b.emit(LOAD, uv4, &[mp]);
    let lp = b.emit(LOAD, v2, &[local_px]);
    let size = b.emit(SHUFFLE, v2, &[rect, rect, 2, 3]);
    let (zero, half, one) = (b.cf(0.0), b.cf(0.5), b.cf(1.0));
    let hs = b.emit(VXS, v2, &[size, half]);
    let (hx, hy) = (b.emit(EXTRACT, f, &[hs, 0]), b.emit(EXTRACT, f, &[hs, 1]));
    let hmin = b.emit(EXT, f, &[io.glsl, 37, hx, hy]);
    // Header and parameters: extended shaders use 5 header vec4s (pointer/hovered/scale, radii, data_rect, image_rect, ramp_info).
    let my = b.emit(EXTRACT, u, &[meta, 1]);
    let s3 = b.emit(IMUL, u, &[my, c3]);
    let hp = b.emit(CHAIN, p_v4, &[io.styles, c0, s3]);
    let header = b.emit(LOAD, v4, &[hp]);
    let scale = b.emit(EXTRACT, f, &[header, 3]);
    let (pointer, hovered, radii, r, base) = if extended {
        let ptr = b.emit(SHUFFLE, v2, &[header, header, 0, 1]);
        let hov = b.emit(EXTRACT, f, &[header, 2]);
        let r_idx = b.emit(IADD, u, &[s3, c1]);
        let radp = b.emit(CHAIN, p_v4, &[io.styles, c0, r_idx]);
        let raw_r = b.emit(LOAD, v4, &[radp]);
        let z4 = b.emit(CONSTRUCT, v4, &[zero, zero, zero, zero]);
        let m4 = b.emit(CONSTRUCT, v4, &[hmin, hmin, hmin, hmin]);
        let cl_r = b.emit(EXT, v4, &[io.glsl, 43, raw_r, z4, m4]);
        let (r0, r1, r2, r3) = (
            b.emit(EXTRACT, f, &[cl_r, 0]),
            b.emit(EXTRACT, f, &[cl_r, 1]),
            b.emit(EXTRACT, f, &[cl_r, 2]),
            b.emit(EXTRACT, f, &[cl_r, 3]),
        );
        let (lpx, lpy) = (b.emit(EXTRACT, f, &[lp, 0]), b.emit(EXTRACT, f, &[lp, 1]));
        let x_pos = b.emit(F_GE, bl, &[lpx, zero]);
        let y_pos = b.emit(F_GE, bl, &[lpy, zero]);
        let top_r = b.emit(SELECT, f, &[x_pos, r1, r0]);
        let bot_r = b.emit(SELECT, f, &[x_pos, r2, r3]);
        let corner_r = b.emit(SELECT, f, &[y_pos, bot_r, top_r]);
        let pbase = b.emit(IADD, u, &[s3, c5]);
        (ptr, hov, cl_r, corner_r, pbase)
    } else {
        let mx = b.emit(EXTRACT, u, &[meta, 0]);
        let c16 = b.cu(16);
        let rq = b.emit(SHR, u, &[mx, c16]);
        let rf = b.emit(U2F, f, &[rq]);
        let inv256 = b.cf(1.0 / 256.0);
        let param = b.emit(FMUL, f, &[rf, inv256]);
        let ur = b.emit(EXT, f, &[io.glsl, 37, param, hmin]);
        let r4 = b.emit(CONSTRUCT, v4, &[ur, ur, ur, ur]);
        let z2 = b.emit(CONSTRUCT, v2, &[zero, zero]);
        let pbase = b.emit(IADD, u, &[s3, c1]);
        (z2, zero, r4, ur, pbase)
    };
    // sd_box: length(max(q, 0)) + min(max(q.x, q.y), 0) - r, q = abs(p) - (hs - r).
    let rv = b.emit(CONSTRUCT, v2, &[r, r]);
    let inner = b.emit(FSUB, v2, &[hs, rv]);
    let ap = b.emit(EXT, v2, &[io.glsl, 4, lp]);
    let q = b.emit(FSUB, v2, &[ap, inner]);
    let z2 = b.emit(CONSTRUCT, v2, &[zero, zero]);
    let qo = b.emit(EXT, v2, &[io.glsl, 40, q, z2]);
    let len = b.emit(EXT, f, &[io.glsl, 66, qo]);
    let (qx, qy) = (b.emit(EXTRACT, f, &[q, 0]), b.emit(EXTRACT, f, &[q, 1]));
    let qm = b.emit(EXT, f, &[io.glsl, 40, qx, qy]);
    let qi = b.emit(EXT, f, &[io.glsl, 37, qm, zero]);
    let s0 = b.emit(FADD, f, &[len, qi]);
    let sd = b.emit(FSUB, f, &[s0, r]);
    // aa: t = clamp(0.5 - sd, 0, 1); t * t * (3 - 2 t).
    let t0 = b.emit(FSUB, f, &[half, sd]);
    let t = b.emit(EXT, f, &[io.glsl, 43, t0, zero, one]);
    let (two, three) = (b.cf(2.0), b.cf(3.0));
    let tt = b.emit(FMUL, f, &[t, t]);
    let t2 = b.emit(FMUL, f, &[two, t]);
    let k = b.emit(FSUB, f, &[three, t2]);
    let cov = b.emit(FMUL, f, &[tt, k]);
    let mw = b.emit(EXTRACT, u, &[meta, 3]);
    let time = b.emit(BITCAST, f, &[mw]);
    let local = b.emit(FADD, v2, &[lp, hs]);
    let uv = b.emit(FDIV, v2, &[local, size]);
    for (k, v) in [
        (In::Local, local),
        (In::Size, size),
        (In::Uv, uv),
        (In::Sdf, sd),
        (In::Coverage, cov),
        (In::Time, time),
        (In::Scale, scale),
        (In::Pointer, pointer),
        (In::Hovered, hovered),
        (In::Radii, radii),
    ] {
        op(&mut b.code, STORE, &[io.inputs[&(k as u8)], v]);
    }
    op(&mut b.code, STORE, &[io.base, base]);
    op(&mut b.code, STORE, &[io.hdr_base, s3]);
    let col = b.emit(CALL, v4, &[shade]);
    let col = b.emit(VXS, v4, &[col, cov]);
    // Clip: styles[((meta.z & 0x0fffffff) - 1) * 3] is a device-px rect (top 4 bits carry BlendMode); pixel centres outside discard.
    let clip_mask = b.cu(0x0fff_ffff);
    let mz_raw = b.emit(EXTRACT, u, &[meta, 2]);
    let mz = b.emit(BITWISE_AND, u, &[mz_raw, clip_mask]);
    let none = b.emit(IEQ, bl, &[mz, c0]);
    let mz1 = b.emit(ISUB, u, &[mz, c1]);
    let ci = b.emit(IMUL, u, &[mz1, c3]);
    let ci = b.emit(SELECT, u, &[none, c0, ci]);
    let cp = b.emit(CHAIN, p_v4, &[io.styles, c0, ci]);
    let cl = b.emit(LOAD, v4, &[cp]);
    let fc = b.emit(LOAD, v4, &[frag]);
    let p_pc = b.ptr(PUSH_CONST, v4);
    let pc_p = b.emit(CHAIN, p_pc, &[pc, c0]);
    let pcv = b.emit(LOAD, v4, &[pc_p]);
    let mut outside = b.cb(false);
    for (axis, lo, ext) in [(0, 0, 2), (1, 1, 3)] {
        let p0 = b.emit(EXTRACT, f, &[fc, axis]);
        let off = b.emit(EXTRACT, f, &[pcv, axis + 2]);
        let p = b.emit(FADD, f, &[p0, off]);
        let lo_v = b.emit(EXTRACT, f, &[cl, lo]);
        let ext_v = b.emit(EXTRACT, f, &[cl, ext]);
        let hi = b.emit(FADD, f, &[lo_v, ext_v]);
        let below = b.emit(F_LT, bl, &[p, lo_v]);
        let above = b.emit(F_GE, bl, &[p, hi]);
        let o = b.emit(L_OR, bl, &[below, above]);
        outside = b.emit(L_OR, bl, &[outside, o]);
    }
    let inside = b.emit(L_NOT, bl, &[none]);
    let drop = b.emit(L_AND, bl, &[inside, outside]);
    let (kill_blk, keep_blk) = (b.id(), b.id());
    op(&mut b.code, SEL_MERGE, &[keep_blk, 0]);
    op(&mut b.code, BRANCH_COND, &[drop, kill_blk, keep_blk]);
    b.label(kill_blk);
    op(&mut b.code, KILL, &[]);
    b.label(keep_blk);
    op(&mut b.code, STORE, &[out, col]);
    op(&mut b.code, RET, &[]);
    op(&mut b.code, FN_END, &[]);
    main
}

/// Per-function emission state: value ids, slot variables, loop counter slots, and the innermost loop's merge block.
struct Fe<'a> {
    f: &'a Func,
    ids: Vec<u32>,
    vars: Vec<u32>,
    loop_iters: HashMap<u32, u32>,
    fids: &'a [u32],
    breaks: Vec<u32>,
}

fn collect_loop_vars(stmts: &[Stmt], out: &mut Vec<u32>) {
    for s in live(stmts) {
        match s {
            Stmt::Loop { var, body, .. } => {
                out.push(*var);
                collect_loop_vars(body, out);
            }
            Stmt::If(_, t, e) => {
                collect_loop_vars(t, out);
                collect_loop_vars(e, out);
            }
            _ => {}
        }
    }
}

fn emit_func(b: &mut B, io: &mut Io, func: &Func, id: u32, fids: &[u32]) {
    let ret = b.ir_ty(func.ret);
    let args: Vec<u32> = func.args.iter().map(|&t| b.ir_ty(t)).collect();
    let mut sig = vec![ret];
    sig.extend(&args);
    let fn_t = b.ty(Key::Fn(sig));
    op(&mut b.code, FUNCTION, &[ret, id, 0, fn_t]);
    let params: Vec<u32> = args
        .iter()
        .map(|&t| {
            let p = b.id();
            op(&mut b.code, PARAM, &[t, p]);
            p
        })
        .collect();
    let l = b.id();
    b.label(l);
    let mut fe = Fe {
        f: func,
        ids: vec![0; func.vals.len()],
        vars: Vec::new(),
        loop_iters: HashMap::new(),
        fids,
        breaks: Vec::new(),
    };
    for &t in &func.vars {
        let ty = b.ir_ty(t);
        let p = b.ptr(FUNC, ty);
        fe.vars.push(b.emit(VAR, p, &[FUNC]));
    }
    let mut loop_vars = Vec::new();
    collect_loop_vars(&func.body, &mut loop_vars);
    let u = b.u32t();
    let p_u = b.ptr(FUNC, u);
    for var in loop_vars {
        fe.loop_iters
            .entry(var)
            .or_insert_with(|| b.emit(VAR, p_u, &[FUNC]));
    }
    for (v, val) in func.vals.iter().enumerate() {
        if let Op::Arg(a) = val.op {
            fe.ids[v] = params[a as usize];
        }
    }
    if block(b, io, &mut fe, &func.body) {
        op(&mut b.code, UNREACHABLE, &[]);
    }
    op(&mut b.code, FN_END, &[]);
}

/// Emits `stmts`; returns whether control falls through (the current block is still open).
fn block(b: &mut B, io: &mut Io, fe: &mut Fe<'_>, stmts: &[Stmt]) -> bool {
    for s in live(stmts) {
        match s {
            Stmt::Def(v) => {
                if !matches!(fe.f.vals[*v as usize].op, Op::Arg(_)) {
                    fe.ids[*v as usize] = value(b, io, fe, *v);
                }
            }
            Stmt::Store(x, v) => op(
                &mut b.code,
                STORE,
                &[fe.vars[*x as usize], fe.ids[*v as usize]],
            ),
            Stmt::If(c, t, e) => {
                let (then, els, merge) = (b.id(), b.id(), b.id());
                op(&mut b.code, SEL_MERGE, &[merge, 0]);
                op(&mut b.code, BRANCH_COND, &[fe.ids[*c as usize], then, els]);
                b.label(then);
                let a = block(b, io, fe, t);
                if a {
                    op(&mut b.code, BRANCH, &[merge]);
                }
                b.label(els);
                let c = block(b, io, fe, e);
                if c {
                    op(&mut b.code, BRANCH, &[merge]);
                }
                b.label(merge);
                if !a && !c {
                    op(&mut b.code, UNREACHABLE, &[]);
                    return false;
                }
            }
            Stmt::Loop {
                var,
                from,
                trips,
                body,
            } => {
                let (f, u, bl) = (b.f32(), b.u32t(), b.ty(Key::Bool));
                let (header, body_l, cont, merge) = (b.id(), b.id(), b.id(), b.id());
                let (slot, iter_slot, from_c, trips_c, u0, u1) = (
                    fe.vars[*var as usize],
                    fe.loop_iters[var],
                    b.cf(*from),
                    b.cu(*trips),
                    b.cu(0),
                    b.cu(1),
                );
                op(&mut b.code, STORE, &[iter_slot, u0]);
                op(&mut b.code, BRANCH, &[header]);
                b.label(header);
                let iter = b.emit(LOAD, u, &[iter_slot]);
                let c = b.emit(U_LT, bl, &[iter, trips_c]);
                op(&mut b.code, LOOP_MERGE, &[merge, cont, 0]);
                op(&mut b.code, BRANCH_COND, &[c, body_l, merge]);
                b.label(body_l);
                let iter_f = b.emit(U2F, f, &[iter]);
                let val_f = b.emit(FADD, f, &[from_c, iter_f]);
                op(&mut b.code, STORE, &[slot, val_f]);
                fe.breaks.push(merge);
                if block(b, io, fe, body) {
                    op(&mut b.code, BRANCH, &[cont]);
                }
                fe.breaks.pop();
                b.label(cont);
                let iter_cur = b.emit(LOAD, u, &[iter_slot]);
                let iter_next = b.emit(IADD, u, &[iter_cur, u1]);
                op(&mut b.code, STORE, &[iter_slot, iter_next]);
                op(&mut b.code, BRANCH, &[header]);
                b.label(merge);
            }
            Stmt::Break => {
                op(
                    &mut b.code,
                    BRANCH,
                    &[fe.breaks.last().copied().unwrap_or(0)],
                );
                return false;
            }
            Stmt::Return(v) => {
                op(&mut b.code, RET_VAL, &[fe.ids[*v as usize]]);
                return false;
            }
        }
    }
    true
}

fn value(b: &mut B, io: &mut Io, fe: &Fe<'_>, v: u32) -> u32 {
    let val = &fe.f.vals[v as usize];
    let (t, n) = (b.ir_ty(val.ty), val.ty.n() as u32);
    let id = |x: u32| fe.ids[x as usize];
    let ty_of = |x: u32| fe.f.vals[x as usize].ty;
    let f = b.f32();
    match &val.op {
        Op::Const(c) => b.cf(*c),
        Op::Bool(x) => b.cb(*x),
        Op::Arg(_) => id(v),
        Op::Load(x) => b.emit(LOAD, t, &[fe.vars[*x as usize]]),
        Op::Input(i) => b.emit(LOAD, t, &[io.inputs[&(*i as u8)]]),
        Op::Param(o) => {
            let (u, v4) = (b.u32t(), b.vty(4));
            let base = b.emit(LOAD, u, &[io.base]);
            let k = b.cu(o / 4);
            let idx = b.emit(IADD, u, &[base, k]);
            let p = b.ptr(STORAGE, v4);
            let c0 = b.cu(0);
            let ptr = b.emit(CHAIN, p, &[io.styles, c0, idx]);
            let slot = b.emit(LOAD, v4, &[ptr]);
            let lane = o % 4;
            match n {
                1 => b.emit(EXTRACT, t, &[slot, lane]),
                4 => slot,
                _ => {
                    let mut w = vec![slot, slot];
                    w.extend((0..n).map(|i| lane + i));
                    b.emit(SHUFFLE, t, &w)
                }
            }
        }
        Op::Construct(parts) => {
            if n == 1 {
                id(parts[0])
            } else {
                let w: Vec<u32> = parts.iter().map(|&p| id(p)).collect();
                b.emit(CONSTRUCT, t, &w)
            }
        }
        Op::Swizzle(x, idx) => {
            if idx.len() == 1 {
                b.emit(EXTRACT, t, &[id(*x), u32::from(idx[0])])
            } else {
                let mut w = vec![id(*x), id(*x)];
                w.extend(idx.iter().map(|&i| u32::from(i)));
                b.emit(SHUFFLE, t, &w)
            }
        }
        Op::Neg(x) => b.emit(FNEG, t, &[id(*x)]),
        Op::Not(x) => b.emit(L_NOT, t, &[id(*x)]),
        Op::Bin(o, x, y) => {
            let boolean = ty_of(*x) == Ty::Bool;
            let code = match o {
                BinOp::Add => FADD,
                BinOp::Sub => FSUB,
                BinOp::Mul => FMUL,
                BinOp::Div => FDIV,
                BinOp::Rem => FREM,
                BinOp::Lt => F_LT,
                BinOp::Le => F_LE,
                BinOp::Gt => F_GT,
                BinOp::Ge => F_GE,
                BinOp::Eq => {
                    if boolean {
                        L_EQ
                    } else {
                        F_EQ
                    }
                }
                BinOp::Ne => {
                    if boolean {
                        L_NE
                    } else {
                        F_NE
                    }
                }
                BinOp::And => L_AND,
                BinOp::Or => L_OR,
            };
            b.emit(code, t, &[id(*x), id(*y)])
        }
        Op::Select { cond, t: a, f: c } => {
            if n == 1 {
                return b.emit(SELECT, t, &[id(*cond), id(*a), id(*c)]);
            }
            // SPIR-V 1.3 selects vectors only with a vector condition: select per component.
            let lanes: Vec<u32> = (0..n)
                .map(|i| {
                    let (x, y) = (
                        b.emit(EXTRACT, f, &[id(*a), i]),
                        b.emit(EXTRACT, f, &[id(*c), i]),
                    );
                    b.emit(SELECT, f, &[id(*cond), x, y])
                })
                .collect();
            b.emit(CONSTRUCT, t, &lanes)
        }
        Op::Builtin(op, args) => {
            let ext = |inst: u32| -> Vec<u32> {
                let mut w = vec![io.glsl, inst];
                w.extend(args.iter().map(|&a| id(a)));
                w
            };
            let inst = match op {
                Builtin::Abs => 4,
                Builtin::Floor => 8,
                Builtin::Ceil => 9,
                Builtin::Fract => 10,
                Builtin::Sqrt => 31,
                Builtin::InverseSqrt => 32,
                Builtin::Exp => 27,
                Builtin::Exp2 => 29,
                Builtin::Log => 28,
                Builtin::Log2 => 30,
                Builtin::Sin => 13,
                Builtin::Cos => 14,
                Builtin::Tan => 15,
                Builtin::Asin => 16,
                Builtin::Acos => 17,
                Builtin::Atan => 18,
                Builtin::Sign => 6,
                Builtin::Trunc => 3,
                Builtin::Round => 2,
                Builtin::Min => 37,
                Builtin::Max => 40,
                Builtin::Pow => 26,
                Builtin::Step => 48,
                Builtin::Atan2 => 25,
                Builtin::Clamp => 43,
                Builtin::Mix => 46,
                Builtin::Smoothstep => 49,
                Builtin::Length => 66,
                Builtin::Distance => 67,
                Builtin::Normalize => 69,
                Builtin::Cross => 68,
                Builtin::Reflect => 71,
                Builtin::Refract => 72,
                Builtin::Saturate => {
                    let (z, o) = (b.cf(0.0), b.cf(1.0));
                    let (z, o) = if n == 1 {
                        (z, o)
                    } else {
                        (
                            b.emit(CONSTRUCT, t, &vec![z; n as usize]),
                            b.emit(CONSTRUCT, t, &vec![o; n as usize]),
                        )
                    };
                    return b.emit(EXT, t, &[io.glsl, 43, id(args[0]), z, o]);
                }
                Builtin::Dot => {
                    return if ty_of(args[0]).n() == 1 {
                        b.emit(FMUL, t, &[id(args[0]), id(args[1])])
                    } else {
                        b.emit(DOT, t, &[id(args[0]), id(args[1])])
                    };
                }
            };
            b.emit(EXT, t, &ext(inst))
        }
        Op::Call(k, args) => {
            let mut w = vec![fe.fids[*k as usize]];
            w.extend(args.iter().map(|&a| id(a)));
            b.emit(CALL, t, &w)
        }
        Op::Sample(uv) => b.emit(CALL, t, &[io.sample_fn, id(*uv)]),
        Op::SampleData(uv) => b.emit(CALL, t, &[io.sample_data_fn, id(*uv)]),
        Op::SampleImage(uv) => b.emit(CALL, t, &[io.sample_image_fn, id(*uv)]),
        Op::SampleImageLinear(uv) => b.emit(CALL, t, &[io.sample_image_linear_fn, id(*uv)]),
        Op::SampleRamp(tv) => b.emit(CALL, t, &[io.sample_ramp_fn, id(*tv)]),
    }
}

/// Shared clamped bilinear texel-coord helper for atlas sub-rect `rect = [ox, oy, w, h]`: returns
/// `(valid, ix0, ix1, iy0, iy1, fx, fy)` matching `rt::bilerp_coords` bit-for-bit.
fn emit_atlas_bilerp(
    b: &mut B,
    glsl: u32,
    rect: u32,
    uv: u32,
) -> (u32, u32, u32, u32, u32, u32, u32) {
    let (f, i, bl, v2) = (b.f32(), b.i32t(), b.ty(Key::Bool), b.vty(2));
    let (zero, half, one) = (b.cf(0.0), b.cf(0.5), b.cf(1.0));
    let (i0, i1) = (b.ci(0), b.ci(1));
    let (ox, oy, w, h) = (
        b.emit(EXTRACT, f, &[rect, 0]),
        b.emit(EXTRACT, f, &[rect, 1]),
        b.emit(EXTRACT, f, &[rect, 2]),
        b.emit(EXTRACT, f, &[rect, 3]),
    );
    let w_ok = b.emit(F_GT, bl, &[w, zero]);
    let h_ok = b.emit(F_GT, bl, &[h, zero]);
    let valid = b.emit(L_AND, bl, &[w_ok, h_ok]);
    let w_safe = b.emit(EXT, f, &[glsl, 40, w, one]);
    let h_safe = b.emit(EXT, f, &[glsl, 40, h, one]);
    let (z2, o2, h2) = (
        b.emit(CONSTRUCT, v2, &[zero, zero]),
        b.emit(CONSTRUCT, v2, &[one, one]),
        b.emit(CONSTRUCT, v2, &[half, half]),
    );
    let uvc = b.emit(EXT, v2, &[glsl, 43, uv, z2, o2]);
    let sz = b.emit(CONSTRUCT, v2, &[w_safe, h_safe]);
    let sc = b.emit(FMUL, v2, &[uvc, sz]);
    let p = b.emit(FSUB, v2, &[sc, h2]);
    let fl = b.emit(EXT, v2, &[glsl, 8, p]);
    let frac = b.emit(FSUB, v2, &[p, fl]);
    let (fx, fy) = (
        b.emit(EXTRACT, f, &[frac, 0]),
        b.emit(EXTRACT, f, &[frac, 1]),
    );
    let (flx, fly) = (b.emit(EXTRACT, f, &[fl, 0]), b.emit(EXTRACT, f, &[fl, 1]));
    let (oxi, oyi) = (b.emit(F2S, i, &[ox]), b.emit(F2S, i, &[oy]));
    let (wi, hi) = (b.emit(F2S, i, &[w_safe]), b.emit(F2S, i, &[h_safe]));
    let (wm1, hm1) = (b.emit(ISUB, i, &[wi, i1]), b.emit(ISUB, i, &[hi, i1]));
    let (x0r, y0r) = (b.emit(F2S, i, &[flx]), b.emit(F2S, i, &[fly]));
    let (x1r, y1r) = (b.emit(IADD, i, &[x0r, i1]), b.emit(IADD, i, &[y0r, i1]));
    let (cx0, cx1) = (
        b.emit(EXT, i, &[glsl, 45, x0r, i0, wm1]),
        b.emit(EXT, i, &[glsl, 45, x1r, i0, wm1]),
    );
    let (cy0, cy1) = (
        b.emit(EXT, i, &[glsl, 45, y0r, i0, hm1]),
        b.emit(EXT, i, &[glsl, 45, y1r, i0, hm1]),
    );
    let (ix0, ix1) = (b.emit(IADD, i, &[oxi, cx0]), b.emit(IADD, i, &[oxi, cx1]));
    let (iy0, iy1) = (b.emit(IADD, i, &[oyi, cy0]), b.emit(IADD, i, &[oyi, cy1]));
    let ix0 = b.emit(SELECT, i, &[valid, ix0, i0]);
    let ix1 = b.emit(SELECT, i, &[valid, ix1, i0]);
    let iy0 = b.emit(SELECT, i, &[valid, iy0, i0]);
    let iy1 = b.emit(SELECT, i, &[valid, iy1, i0]);
    (valid, ix0, ix1, iy0, iy1, fx, fy)
}

/// Emits `__sample_data(uv: vec2<f32>) -> f32` reading `styles[hdr_base + 2]` from `data_atlas` (binding 8).
fn emit_sample_data_fn(
    b: &mut B,
    glsl: u32,
    styles: u32,
    hdr_base: u32,
    tex: u32,
    img_ty: u32,
    simp_ty: u32,
) -> u32 {
    let (f, u, v2, v4, iv2) = (b.f32(), b.u32t(), b.vty(2), b.vty(4), b.ivty(2));
    let fn_t = b.ty(Key::Fn(vec![f, v2]));
    let id = b.id();
    op(&mut b.code, FUNCTION, &[f, id, 0, fn_t]);
    let uv = b.id();
    op(&mut b.code, PARAM, &[v2, uv]);
    let l = b.id();
    b.label(l);
    let (c0, c2, i0, zero) = (b.cu(0), b.cu(2), b.ci(0), b.cf(0.0));
    let hb = b.emit(LOAD, u, &[hdr_base]);
    let idx = b.emit(IADD, u, &[hb, c2]);
    let p_v4 = b.ptr(STORAGE, v4);
    let rp = b.emit(CHAIN, p_v4, &[styles, c0, idx]);
    let rect = b.emit(LOAD, v4, &[rp]);
    let (valid, ix0, ix1, iy0, iy1, fx, fy) = emit_atlas_bilerp(b, glsl, rect, uv);
    let simp = b.emit(LOAD, simp_ty, &[tex]);
    let img = b.emit(OP_IMAGE, img_ty, &[simp]);
    let mut fetch_x = |ix: u32, iy: u32| -> u32 {
        let coord = b.emit(CONSTRUCT, iv2, &[ix, iy]);
        let t = b.emit(IMG_FETCH, v4, &[img, coord, 0x2, i0]);
        b.emit(EXTRACT, f, &[t, 0])
    };
    let (c00, c10, c01, c11) = (
        fetch_x(ix0, iy0),
        fetch_x(ix1, iy0),
        fetch_x(ix0, iy1),
        fetch_x(ix1, iy1),
    );
    let top = b.emit(EXT, f, &[glsl, 46, c00, c10, fx]);
    let bot = b.emit(EXT, f, &[glsl, 46, c01, c11, fx]);
    let res = b.emit(EXT, f, &[glsl, 46, top, bot, fy]);
    let out = b.emit(SELECT, f, &[valid, res, zero]);
    op(&mut b.code, RET_VAL, &[out]);
    op(&mut b.code, FN_END, &[]);
    id
}

/// Emits `__sample_image[_linear](uv: vec2<f32>) -> vec4<f32>` reading `styles[hdr_base + 3]` from `images`
/// (binding 5). When `decode_srgb` is true, decodes sRGB RGB to linear per texel before bilinear interpolation
/// (matching `rt::sample_image`); when false, interpolates raw linear `[0, 1]` RGBA8 texels (`rt::sample_image_linear`).
#[allow(clippy::too_many_arguments)]
fn emit_sample_image_fn(
    b: &mut B,
    glsl: u32,
    styles: u32,
    hdr_base: u32,
    tex: u32,
    img_ty: u32,
    simp_ty: u32,
    decode_srgb: bool,
) -> u32 {
    let (f, u, v2, v4, iv2) = (b.f32(), b.u32t(), b.vty(2), b.vty(4), b.ivty(2));
    let fn_t = b.ty(Key::Fn(vec![v4, v2]));
    let id = b.id();
    op(&mut b.code, FUNCTION, &[v4, id, 0, fn_t]);
    let uv = b.id();
    op(&mut b.code, PARAM, &[v2, uv]);
    let l = b.id();
    b.label(l);
    let (c0, c3, i0, zero) = (b.cu(0), b.cu(3), b.ci(0), b.cf(0.0));
    let hb = b.emit(LOAD, u, &[hdr_base]);
    let idx = b.emit(IADD, u, &[hb, c3]);
    let p_v4 = b.ptr(STORAGE, v4);
    let rp = b.emit(CHAIN, p_v4, &[styles, c0, idx]);
    let rect = b.emit(LOAD, v4, &[rp]);
    let (valid, ix0, ix1, iy0, iy1, fx, fy) = emit_atlas_bilerp(b, glsl, rect, uv);
    let simp = b.emit(LOAD, simp_ty, &[tex]);
    let img = b.emit(OP_IMAGE, img_ty, &[simp]);
    let (c00, c10, c01, c11) = if decode_srgb {
        let v3 = b.vty(3);
        let inv1292 = b.cf(1.0 / 12.92);
        let off055 = b.cf(0.055);
        let inv1055 = b.cf(1.0 / 1.055);
        let exp24 = b.cf(2.4);
        let thresh = b.cf(0.04045 + 1e-7);
        let v3_off = b.emit(CONSTRUCT, v3, &[off055, off055, off055]);
        let v3_exp = b.emit(CONSTRUCT, v3, &[exp24, exp24, exp24]);
        let v3_thr = b.emit(CONSTRUCT, v3, &[thresh, thresh, thresh]);
        let v3_z = b.emit(CONSTRUCT, v3, &[zero, zero, zero]);
        let mut fetch_lin = |ix: u32, iy: u32| -> u32 {
            let coord = b.emit(CONSTRUCT, iv2, &[ix, iy]);
            let t = b.emit(IMG_FETCH, v4, &[img, coord, 0x2, i0]);
            let rgb = b.emit(SHUFFLE, v3, &[t, t, 0, 1, 2]);
            let a = b.emit(EXTRACT, f, &[t, 3]);
            let lo = b.emit(VXS, v3, &[rgb, inv1292]);
            let sum = b.emit(FADD, v3, &[rgb, v3_off]);
            let base = b.emit(VXS, v3, &[sum, inv1055]);
            let base = b.emit(EXT, v3, &[glsl, 40, base, v3_z]);
            let hi = b.emit(EXT, v3, &[glsl, 26, base, v3_exp]);
            let st = b.emit(EXT, v3, &[glsl, 48, v3_thr, rgb]);
            let lin = b.emit(EXT, v3, &[glsl, 46, lo, hi, st]);
            b.emit(CONSTRUCT, v4, &[lin, a])
        };
        (
            fetch_lin(ix0, iy0),
            fetch_lin(ix1, iy0),
            fetch_lin(ix0, iy1),
            fetch_lin(ix1, iy1),
        )
    } else {
        let mut fetch_raw = |ix: u32, iy: u32| -> u32 {
            let coord = b.emit(CONSTRUCT, iv2, &[ix, iy]);
            b.emit(IMG_FETCH, v4, &[img, coord, 0x2, i0])
        };
        (
            fetch_raw(ix0, iy0),
            fetch_raw(ix1, iy0),
            fetch_raw(ix0, iy1),
            fetch_raw(ix1, iy1),
        )
    };
    let fx4 = b.emit(CONSTRUCT, v4, &[fx, fx, fx, fx]);
    let fy4 = b.emit(CONSTRUCT, v4, &[fy, fy, fy, fy]);
    let top = b.emit(EXT, v4, &[glsl, 46, c00, c10, fx4]);
    let bot = b.emit(EXT, v4, &[glsl, 46, c01, c11, fx4]);
    let res = b.emit(EXT, v4, &[glsl, 46, top, bot, fy4]);
    let bl = b.ty(Key::Bool);
    let bv4 = b.ty(Key::Vec(bl, 4));
    let v4_ok = b.emit(CONSTRUCT, bv4, &[valid, valid, valid, valid]);
    let z4 = b.emit(CONSTRUCT, v4, &[zero, zero, zero, zero]);
    let out = b.emit(SELECT, v4, &[v4_ok, res, z4]);
    op(&mut b.code, RET_VAL, &[out]);
    op(&mut b.code, FN_END, &[]);
    id
}

/// Emits `__sample_ramp(t: f32) -> vec4<f32>` reading `styles[hdr_base + 4]` (`[ramp_row, has_ramp, ..]`)
/// from `color_ramp` (binding 3, 256-entry OKLab row), matching `rt::sample_ramp`.
fn emit_sample_ramp_fn(
    b: &mut B,
    glsl: u32,
    styles: u32,
    hdr_base: u32,
    tex: u32,
    img_ty: u32,
    simp_ty: u32,
) -> u32 {
    let (f, u, i, bl, v4, iv2) = (
        b.f32(),
        b.u32t(),
        b.i32t(),
        b.ty(Key::Bool),
        b.vty(4),
        b.ivty(2),
    );
    let fn_t = b.ty(Key::Fn(vec![v4, f]));
    let id = b.id();
    op(&mut b.code, FUNCTION, &[v4, id, 0, fn_t]);
    let tv = b.id();
    op(&mut b.code, PARAM, &[f, tv]);
    let l = b.id();
    b.label(l);
    let (c0, c4, i0, i1, i255) = (b.cu(0), b.cu(4), b.ci(0), b.ci(1), b.ci(255));
    let (zero, half, one, f255) = (b.cf(0.0), b.cf(0.5), b.cf(1.0), b.cf(255.0));
    let hb = b.emit(LOAD, u, &[hdr_base]);
    let idx = b.emit(IADD, u, &[hb, c4]);
    let p_v4 = b.ptr(STORAGE, v4);
    let rp = b.emit(CHAIN, p_v4, &[styles, c0, idx]);
    let info = b.emit(LOAD, v4, &[rp]);
    let row_f = b.emit(EXTRACT, f, &[info, 0]);
    let has = b.emit(EXTRACT, f, &[info, 1]);
    let valid = b.emit(F_GT, bl, &[has, half]);
    let tc = b.emit(EXT, f, &[glsl, 43, tv, zero, one]);
    let fx = b.emit(FMUL, f, &[tc, f255]);
    let fl = b.emit(EXT, f, &[glsl, 8, fx]);
    let frac = b.emit(FSUB, f, &[fx, fl]);
    let x0r = b.emit(F2S, i, &[fl]);
    let x1r = b.emit(IADD, i, &[x0r, i1]);
    let x0 = b.emit(EXT, i, &[glsl, 45, x0r, i0, i255]);
    let x1 = b.emit(EXT, i, &[glsl, 45, x1r, i0, i255]);
    let row0 = b.emit(F2S, i, &[row_f]);
    let row = b.emit(EXT, i, &[glsl, 45, row0, i0, i255]);
    let x0 = b.emit(SELECT, i, &[valid, x0, i0]);
    let x1 = b.emit(SELECT, i, &[valid, x1, i0]);
    let row = b.emit(SELECT, i, &[valid, row, i0]);
    let simp = b.emit(LOAD, simp_ty, &[tex]);
    let img = b.emit(OP_IMAGE, img_ty, &[simp]);
    let coord0 = b.emit(CONSTRUCT, iv2, &[x0, row]);
    let coord1 = b.emit(CONSTRUCT, iv2, &[x1, row]);
    let a = b.emit(IMG_FETCH, v4, &[img, coord0, 0x2, i0]);
    let bv = b.emit(IMG_FETCH, v4, &[img, coord1, 0x2, i0]);
    let fr4 = b.emit(CONSTRUCT, v4, &[frac, frac, frac, frac]);
    let res = b.emit(EXT, v4, &[glsl, 46, a, bv, fr4]);
    let bv4 = b.ty(Key::Vec(bl, 4));
    let v4_ok = b.emit(CONSTRUCT, bv4, &[valid, valid, valid, valid]);
    let z4 = b.emit(CONSTRUCT, v4, &[zero, zero, zero, zero]);
    let out = b.emit(SELECT, v4, &[v4_ok, res, z4]);
    op(&mut b.code, RET_VAL, &[out]);
    op(&mut b.code, FN_END, &[]);
    id
}

/// The effect module as SPIR-V 1.3 words for `post.vert` + `post` descriptor layout:
/// binding 0 = `src` sampled 2D image, binding 2 = `Styles { vec4[]; }`,
/// push constants = `struct Push { vec4 a; uvec4 b; }` (`a = [w, h, time, scale]`, `b = [param_base, mirror, 0, 0]`).
#[must_use]
pub fn spirv_effect(m: &Module) -> Vec<u32> {
    let mut b = B::default();
    let glsl = b.id();
    let (f, u, v2, v4) = (b.f32(), b.u32t(), b.vty(2), b.vty(4));
    let uv4 = b.ty(Key::Vec(u, 4));
    // Set 0, binding 0: combined image sampler `src`.
    let img_ty = b.ty(Key::Image2D(f));
    let simp_ty = b.ty(Key::SampledImage(img_ty));
    let src = b.global(UNIFORM_CONST, simp_ty);
    b.deco(src, &[34, 0]);
    b.deco(src, &[33, 0]);
    // Set 0, binding 2: readonly buffer Styles { vec4 styles[]; }.
    let styles_arr = b.id();
    op(&mut b.glob, T_RTARR, &[styles_arr, v4]);
    b.deco(styles_arr, &[6, 16]);
    let styles_blk = b.id();
    op(&mut b.glob, T_STRUCT, &[styles_blk, styles_arr]);
    b.deco(styles_blk, &[2]);
    op(&mut b.ann, MEMBER_DECORATE, &[styles_blk, 0, 24]);
    op(&mut b.ann, MEMBER_DECORATE, &[styles_blk, 0, 35, 0]);
    let styles = b.global(STORAGE, styles_blk);
    b.deco(styles, &[24]);
    b.deco(styles, &[34, 0]);
    b.deco(styles, &[33, 2]);
    // Push constants: struct Push { vec4 a; uvec4 b; } (32 bytes, matches post_layouts[1]).
    let push_blk = b.id();
    op(&mut b.glob, T_STRUCT, &[push_blk, v4, uv4]);
    b.deco(push_blk, &[2]);
    op(&mut b.ann, MEMBER_DECORATE, &[push_blk, 0, 35, 0]);
    op(&mut b.ann, MEMBER_DECORATE, &[push_blk, 1, 35, 16]);
    let push = b.global(PUSH_CONST, push_blk);
    // Built-in fragment coord and colour output.
    let (frag, out) = (b.global(INPUT, v4), b.global(OUTPUT, v4));
    b.deco(frag, &[11, 15]);
    b.deco(out, &[30, 0]);
    // Private globals for Input, param_base, layer size, and mirror flag.
    let mut inputs = HashMap::new();
    for (_, i, t) in In::ALL {
        let ty = b.ir_ty(t);
        inputs.insert(i as u8, b.global(PRIVATE, ty));
    }
    let (base, layer_size, mirror_flag) = (
        b.global(PRIVATE, u),
        b.global(PRIVATE, v2),
        b.global(PRIVATE, u),
    );
    let sample_fn = emit_sample_fn(&mut b, glsl, src, img_ty, simp_ty, layer_size, mirror_flag);
    debug_assert!(
        !m.uses_resources(),
        "effect shaders cannot use fill resource samplers"
    );
    let mut io = Io {
        glsl,
        styles,
        inputs,
        base,
        hdr_base: base,
        sample_fn,
        sample_data_fn: 0,
        sample_image_fn: 0,
        sample_image_linear_fn: 0,
        sample_ramp_fn: 0,
    };

    let fids: Vec<u32> = m.funcs.iter().map(|_| b.id()).collect();
    for (k, func) in m.funcs.iter().enumerate() {
        emit_func(&mut b, &mut io, func, fids[k], &fids);
    }
    let main = emit_effect_main(
        &mut b,
        &io,
        [push, frag, out, layer_size, mirror_flag],
        fids[m.entry() as usize],
    );

    let mut head = Vec::new();
    op(&mut head, CAP, &[1]);
    let mut w = vec![glsl];
    w.extend(string("GLSL.std.450"));
    op(&mut head, EXT_IMPORT, &w);
    op(&mut head, MEM_MODEL, &[0, 1]);
    let mut w = vec![4, main];
    w.extend(string("main"));
    w.extend([frag, out]);
    op(&mut head, ENTRY, &w);
    op(&mut head, EXEC_MODE, &[main, 7]);
    let mut words = vec![0x0723_0203, 0x0001_0300, 0, b.next + 1, 0];
    for sec in [head, b.ann, b.glob, b.code] {
        words.extend(sec);
    }
    words
}

/// Emits `__sample(uv: vec2<f32>) -> vec4<f32>`: exact `texelFetch` bilinear inside `[0..w, 0..h)` with
/// clamp-to-edge (`mirror == 0`) or mirror-at-edge (`mirror != 0`), matching `morf_gpu::effects::sample_bilerp`.
fn emit_sample_fn(
    b: &mut B,
    glsl: u32,
    src: u32,
    img_ty: u32,
    simp_ty: u32,
    layer_size: u32,
    mirror_flag: u32,
) -> u32 {
    let (f, u, i, bl, v2, v4, iv2) = (
        b.f32(),
        b.u32t(),
        b.i32t(),
        b.ty(Key::Bool),
        b.vty(2),
        b.vty(4),
        b.ivty(2),
    );
    let fn_t = b.ty(Key::Fn(vec![v4, v2]));
    let id = b.id();
    op(&mut b.code, FUNCTION, &[v4, id, 0, fn_t]);
    let uv = b.id();
    op(&mut b.code, PARAM, &[v2, uv]);
    let l = b.id();
    b.label(l);
    let size = b.emit(LOAD, v2, &[layer_size]);
    let mir_u = b.emit(LOAD, u, &[mirror_flag]);
    let u0 = b.cu(0);
    let mirror = b.emit(INE, bl, &[mir_u, u0]);
    let half = b.cf(0.5);
    let h2 = b.emit(CONSTRUCT, v2, &[half, half]);
    let scaled = b.emit(FMUL, v2, &[uv, size]);
    let p = b.emit(FSUB, v2, &[scaled, h2]);
    let fl = b.emit(EXT, v2, &[glsl, 8, p]);
    let frac = b.emit(FSUB, v2, &[p, fl]);
    let (fx, fy) = (
        b.emit(EXTRACT, f, &[frac, 0]),
        b.emit(EXTRACT, f, &[frac, 1]),
    );
    let (flx, fly) = (b.emit(EXTRACT, f, &[fl, 0]), b.emit(EXTRACT, f, &[fl, 1]));
    let (sx, sy) = (
        b.emit(EXTRACT, f, &[size, 0]),
        b.emit(EXTRACT, f, &[size, 1]),
    );
    let (i0, i1, i2) = (b.ci(0), b.ci(1), b.ci(2));
    let wi0 = b.emit(F2S, i, &[sx]);
    let hi0 = b.emit(F2S, i, &[sy]);
    let wi = b.emit(EXT, i, &[glsl, 42, wi0, i1]);
    let hi = b.emit(EXT, i, &[glsl, 42, hi0, i1]);
    let x0 = b.emit(F2S, i, &[flx]);
    let y0 = b.emit(F2S, i, &[fly]);
    let x1 = b.emit(IADD, i, &[x0, i1]);
    let y1 = b.emit(IADD, i, &[y0, i1]);
    let mut wrap = |coord: u32, n: u32| -> u32 {
        let nm1 = b.emit(ISUB, i, &[n, i1]);
        let cl = b.emit(EXT, i, &[glsl, 45, coord, i0, nm1]);
        let p2 = b.emit(IMUL, i, &[n, i2]);
        let m = b.emit(SMOD, i, &[coord, p2]);
        let p2m1 = b.emit(ISUB, i, &[p2, i1]);
        let refl = b.emit(ISUB, i, &[p2m1, m]);
        let hi_half = b.emit(S_GE, bl, &[m, n]);
        let mir = b.emit(SELECT, i, &[hi_half, refl, m]);
        let is_one = b.emit(IEQ, bl, &[n, i1]);
        let mir = b.emit(SELECT, i, &[is_one, i0, mir]);
        b.emit(SELECT, i, &[mirror, mir, cl])
    };
    let (ix0, ix1) = (wrap(x0, wi), wrap(x1, wi));
    let (iy0, iy1) = (wrap(y0, hi), wrap(y1, hi));
    let simp = b.emit(LOAD, simp_ty, &[src]);
    let img = b.emit(OP_IMAGE, img_ty, &[simp]);
    let mut fetch = |ix: u32, iy: u32| -> u32 {
        let coord = b.emit(CONSTRUCT, iv2, &[ix, iy]);
        b.emit(IMG_FETCH, v4, &[img, coord, 0x2, i0])
    };
    let (c00, c10, c01, c11) = (
        fetch(ix0, iy0),
        fetch(ix1, iy0),
        fetch(ix0, iy1),
        fetch(ix1, iy1),
    );
    let fx4 = b.emit(CONSTRUCT, v4, &[fx, fx, fx, fx]);
    let fy4 = b.emit(CONSTRUCT, v4, &[fy, fy, fy, fy]);
    let top = b.emit(EXT, v4, &[glsl, 46, c00, c10, fx4]);
    let bot = b.emit(EXT, v4, &[glsl, 46, c01, c11, fx4]);
    let res = b.emit(EXT, v4, &[glsl, 46, top, bot, fy4]);
    op(&mut b.code, RET_VAL, &[res]);
    op(&mut b.code, FN_END, &[]);
    id
}

fn emit_effect_main(
    b: &mut B,
    io: &Io,
    [push, frag, out, layer_size, mirror_flag]: [u32; 5],
    shade: u32,
) -> u32 {
    let (f, u, v2, v4) = (b.f32(), b.u32t(), b.vty(2), b.vty(4));
    let uv4 = b.ty(Key::Vec(u, 4));
    let void = b.ty(Key::Void);
    let fn_t = b.ty(Key::Fn(vec![void]));
    let main = b.id();
    op(&mut b.code, FUNCTION, &[void, main, 0, fn_t]);
    let l = b.id();
    b.label(l);
    let (c0, c1) = (b.cu(0), b.cu(1));
    let (p_v4, p_uv4) = (b.ptr(PUSH_CONST, v4), b.ptr(PUSH_CONST, uv4));
    let pa = b.emit(CHAIN, p_v4, &[push, c0]);
    let a = b.emit(LOAD, v4, &[pa]);
    let pb = b.emit(CHAIN, p_uv4, &[push, c1]);
    let bv = b.emit(LOAD, uv4, &[pb]);
    let size = b.emit(SHUFFLE, v2, &[a, a, 0, 1]);
    let time = b.emit(EXTRACT, f, &[a, 2]);
    let scale = b.emit(EXTRACT, f, &[a, 3]);
    let param_base = b.emit(EXTRACT, u, &[bv, 0]);
    let mir = b.emit(EXTRACT, u, &[bv, 1]);
    let fc = b.emit(LOAD, v4, &[frag]);
    let local = b.emit(SHUFFLE, v2, &[fc, fc, 0, 1]);
    let uv = b.emit(FDIV, v2, &[local, size]);
    let (zero, one) = (b.cf(0.0), b.cf(1.0));
    let z2 = b.emit(CONSTRUCT, v2, &[zero, zero]);
    let z4 = b.emit(CONSTRUCT, v4, &[zero, zero, zero, zero]);
    for (k, v) in [
        (In::Local, local),
        (In::Size, size),
        (In::Uv, uv),
        (In::Sdf, zero),
        (In::Coverage, one),
        (In::Time, time),
        (In::Scale, scale),
        (In::Pointer, z2),
        (In::Hovered, zero),
        (In::Radii, z4),
    ] {
        op(&mut b.code, STORE, &[io.inputs[&(k as u8)], v]);
    }
    op(&mut b.code, STORE, &[io.base, param_base]);
    op(&mut b.code, STORE, &[layer_size, size]);
    op(&mut b.code, STORE, &[mirror_flag, mir]);
    let col = b.emit(CALL, v4, &[shade]);
    op(&mut b.code, STORE, &[out, col]);
    op(&mut b.code, RET, &[]);
    op(&mut b.code, FN_END, &[]);
    main
}
