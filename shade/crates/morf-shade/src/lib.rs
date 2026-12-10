//! MORF 2 shaders, compiled when the crate builds:
//!
//! ```ignore
//! #[derive(Clone, Copy, morf_shade::Params)]
//! #[repr(C)]
//! struct Glow { color: [f32; 4], level: f32 }
//!
//! static GLOW: morf::ShaderFill<Glow> = morf_shade::shader! {
//!     name: "glow",
//!     params: Glow,
//!     source: r#"
//!         struct Params { color: vec4<f32>, level: f32 }
//!         fn shade(in: Input, p: Params) -> vec4<f32> { return p.color * (p.level * in.coverage); }
//!     "#,
//! };
//! ```
//!
//! `shader!` takes `source` (inline WGSL) or `file` (relative to the crate's manifest). Its output holds only
//! the SPIR-V words, the generated Rust function and the parameter layout; nothing of the compiler is linked.
//! The WGSL `struct Params` must match the Rust struct field for field, which the output checks at compile time.
//! The output names `morf::` paths: the calling crate depends on `morf`.

use proc_macro::{Delimiter, TokenStream, TokenTree};
use std::fmt::Write;

fn error(msg: &str) -> TokenStream {
    format!("::core::compile_error!({msg:?})")
        .parse()
        .unwrap_or_default()
}

/// The text of a string literal token (plain or raw), or `None`.
fn unquote(lit: &str) -> Option<String> {
    if let Some(raw) = lit.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        return raw
            .get(hashes + 1..raw.len() - hashes - 1)
            .map(str::to_owned);
    }
    let body = lit.strip_prefix('"')?.strip_suffix('"')?;
    let (mut out, mut chars) = (String::new(), body.chars());
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            '\n' => {
                while chars.clone().next().is_some_and(char::is_whitespace) {
                    chars.next();
                }
            }
            c => out.push(c),
        }
    }
    Some(out)
}

/// `key: value` pairs separated by commas, values as token text.
fn pairs(input: TokenStream) -> Result<Vec<(String, Vec<TokenTree>)>, String> {
    let mut out: Vec<(String, Vec<TokenTree>)> = Vec::new();
    let mut toks = input.into_iter().peekable();
    while let Some(t) = toks.next() {
        let TokenTree::Ident(key) = t else {
            return Err(format!("expected a key, found `{t}`"));
        };
        match toks.next() {
            Some(TokenTree::Punct(p)) if p.as_char() == ':' || p.as_char() == '=' => {}
            _ => return Err(format!("expected `:` after `{key}`")),
        }
        let mut value = Vec::new();
        while let Some(t) = toks.peek() {
            if matches!(t, TokenTree::Punct(p) if p.as_char() == ',') {
                toks.next();
                break;
            }
            value.extend(toks.next());
        }
        out.push((key.to_string(), value));
    }
    Ok(out)
}

/// Compiles a WGSL-subset fill into a `morf::ShaderFill<P>` constant. See the crate docs.
#[proc_macro]
pub fn shader(input: TokenStream) -> TokenStream {
    expand(input, false).unwrap_or_else(|e| error(&e))
}

/// Compiles a WGSL-subset layer/backdrop effect (`sample(uv) -> vec4<f32>`) into a `morf::ShaderEffect<P>` constant.
/// Takes `name`, `params`, optional `reads: [Time]`, optional `reach: <f32>` (logical px), and `source` or `file`.
#[proc_macro]
pub fn effect(input: TokenStream) -> TokenStream {
    expand(input, true).unwrap_or_else(|e| error(&e))
}

fn expand(input: TokenStream, is_effect: bool) -> Result<TokenStream, String> {
    let (mut name, mut params, mut src, mut file_path, mut decl_pointer, mut reach) = (
        String::from("shader"),
        String::from("()"),
        None,
        None,
        false,
        0.0f32,
    );
    for (key, value) in pairs(input)? {
        let text: String = value
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        let lit = || {
            value
                .first()
                .and_then(|t| unquote(&t.to_string()))
                .ok_or_else(|| format!("`{key}` takes a string literal"))
        };
        match key.as_str() {
            "name" => name = lit()?,
            "params" => params = text,
            "reach" if is_effect => {
                reach = text
                    .replace(' ', "")
                    .parse::<f32>()
                    .map_err(|_| format!("`reach` takes a finite f32 literal, found `{text}`"))?;
                if !reach.is_finite() || reach < 0.0 {
                    return Err("`reach` must be finite and >= 0".into());
                }
            }
            // `reads: [Time, Pointer]` declares dynamic inputs; the IR also detects `in.time` / `in.pointer` / `in.hovered`.
            "reads" => {
                if let Some(TokenTree::Group(g)) = value.first() {
                    for t in g.stream() {
                        if let TokenTree::Ident(id) = t {
                            match id.to_string().as_str() {
                                "Time" => {}
                                "Pointer" => decl_pointer = true,
                                other => {
                                    return Err(format!(
                                        "unknown `reads` entry `{other}`: expected `Time` or `Pointer`"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            "source" => src = Some(lit()?),
            "file" => {
                let dir = std::env::var("CARGO_MANIFEST_DIR").map_err(|e| e.to_string())?;
                let path = std::path::Path::new(&dir).join(lit()?);
                src = Some(
                    std::fs::read_to_string(&path)
                        .map_err(|e| format!("{}: {e}", path.display()))?,
                );
                file_path = Some(path.to_string_lossy().into_owned());
            }
            _ => {
                return Err(format!(
                    "unknown key `{key}`: expected name, params, reads, source, file{}",
                    if is_effect { " or reach" } else { "" }
                ));
            }
        }
    }
    let src = src.ok_or("`source` or `file` is required")?;
    let m = if is_effect {
        morf_shade_compiler::compile_effect(&src)
    } else {
        morf_shade_compiler::compile(&src)
    }
    .map_err(|e| format!("shader `{name}`: {e}"))?;
    let words = if is_effect {
        morf_shade_compiler::spirv_effect(&m)
    } else {
        morf_shade_compiler::spirv(&m)
    };
    let mut out = String::from("{\n");
    // Register the WGSL file with cargo so editing it rebuilds the crate that expands `shader!`.
    if let Some(p) = &file_path {
        let _ = writeln!(out, "const _: &str = ::core::include_str!({p:?});");
    }
    out.push_str(&if is_effect {
        morf_shade_compiler::rust_effect(&m, morf_shade_compiler::RT_SRC)
    } else {
        morf_shade_compiler::rust(&m, morf_shade_compiler::RT_SRC)
    });
    let _ = write!(out, "const __SPIRV: &[u32] = &[");
    for w in &words {
        let _ = write!(out, "{w:#x},");
    }
    if is_effect {
        let msl_src = morf_shade_compiler::msl_effect(&m);
        let hlsl_src = morf_shade_compiler::hlsl_effect(&m);
        let _ = writeln!(
            out,
            "];\nconst __MSL: &str = {msl_src:?};\nconst __HLSL: &str = {hlsl_src:?};"
        );
        out.push_str("const __WGSL: &[(&str, u32, u32)] = &[");
        for f in &m.params {
            let _ = write!(out, "({:?}, {}, {}),", f.name, f.offset, f.ty.n());
        }
        let _ = write!(
            out,
            "];\nconst _: () = ::core::assert!(morf::shader_params_match::<{params}>(__WGSL), \"shader `{name}`: the Rust params struct and the WGSL `struct Params` differ (names, order or types)\");\n"
        );
        let _ = write!(
            out,
            "morf::ShaderEffect::<{params}>::new(morf::EffectShaderDesc {{ name: {name:?}, id: {:#x}, spirv: __SPIRV, msl: __MSL, hlsl: __HLSL, cpu: __shade, reach: f32::from_bits({:#010x}), reads_time: {} }}, <{params} as morf::ShaderParams>::FIELDS)\n}}",
            morf_shade_compiler::id(&src),
            reach.to_bits(),
            m.reads_time
        );
    } else {
        let msl_src = morf_shade_compiler::msl(&m);
        let hlsl_src = morf_shade_compiler::hlsl(&m);
        let _ = writeln!(
            out,
            "];\nconst __MSL: &str = {msl_src:?};\nconst __HLSL: &str = {hlsl_src:?};"
        );
        out.push_str("const __WGSL: &[(&str, u32, u32)] = &[");
        for f in &m.params {
            let _ = write!(out, "({:?}, {}, {}),", f.name, f.offset, f.ty.n());
        }
        let _ = write!(
            out,
            "];\nconst _: () = ::core::assert!(morf::shader_params_match::<{params}>(__WGSL), \"shader `{name}`: the Rust params struct and the WGSL `struct Params` differ (names, order or types)\");\n"
        );
        let source_path = match &file_path {
            Some(p) => {
                format!("if ::core::cfg!(debug_assertions) {{ Some({p:?}) }} else {{ None }}")
            }
            None => String::from("None"),
        };
        let _ = write!(
            out,
            "morf::ShaderFill::<{params}>::new(morf::ShaderDesc {{ name: {name:?}, id: {:#x}, spirv: __SPIRV, msl: __MSL, hlsl: __HLSL, cpu: __shade, params: <{params} as morf::ShaderParams>::FIELDS, reads_time: {}, reads_pointer: {}, extended: {}, source_path: {source_path} }})\n}}",
            morf_shade_compiler::id(&src),
            m.reads_time,
            m.reads_pointer || decl_pointer,
            m.uses_extended_header()
        );
    }
    out.parse()
        .map_err(|e| format!("shader `{name}`: generated code does not parse: {e:?}"))
}

/// `impl morf::ShaderParams`: fields of `f32` or `[f32; 2..=4]`, packed in declaration order with vectors of
/// 3 and 4 on a multiple of 4 floats and of 2 on a multiple of 2 (the layout `shader!` reads).
#[proc_macro_derive(Params)]
pub fn derive_params(input: TokenStream) -> TokenStream {
    derive(input).unwrap_or_else(|e| error(&e))
}

fn derive(input: TokenStream) -> Result<TokenStream, String> {
    let toks: Vec<TokenTree> = input.into_iter().collect();
    let at = toks
        .iter()
        .position(|t| matches!(t, TokenTree::Ident(i) if i.to_string() == "struct"))
        .ok_or("Params derives on a struct")?;
    let name = toks
        .get(at + 1)
        .map(ToString::to_string)
        .ok_or("struct name")?;
    let body = toks[at..]
        .iter()
        .find_map(|t| match t {
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => Some(g.stream()),
            _ => None,
        })
        .ok_or("Params needs named fields")?;
    let (mut fields, mut off) = (String::new(), 0u32);
    let mut pack = String::new();
    let body: Vec<TokenTree> = body.into_iter().collect();
    for field in body
        .split(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ','))
        .filter(|f| !f.is_empty())
    {
        let colon = field
            .iter()
            .position(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ':'))
            .ok_or("field without a type")?;
        let fname = field[colon - 1].to_string();
        let ty: String = field[colon + 1..]
            .iter()
            .map(ToString::to_string)
            .collect::<String>()
            .replace(' ', "");
        let n: u32 = match ty.as_str() {
            "f32" => 1,
            "[f32;2]" => 2,
            "[f32;3]" => 3,
            "[f32;4]" => 4,
            _ => return Err(format!("`{fname}: {ty}`: params are f32 or [f32; 2..=4]")),
        };
        off = off.next_multiple_of(if n >= 3 { 4 } else { n });
        let _ = write!(
            fields,
            "morf::ParamField {{ name: {fname:?}, offset: {off}, len: {n} }},"
        );
        if n == 1 {
            let _ = write!(pack, "out[b + {off}] = self.{fname};");
        } else {
            let _ = write!(
                pack,
                "out[b + {off}..b + {}].copy_from_slice(&self.{fname});",
                off + n
            );
        }
        off += n;
    }
    format!("impl morf::ShaderParams for {name} {{
        const FIELDS: &'static [morf::ParamField] = &[{fields}];
        const LEN: usize = {off};
        fn pack(&self, out: &mut ::std::vec::Vec<f32>) {{ let b = out.len(); out.resize(b + {off}, 0.0); {pack} }}
    }}").parse().map_err(|e| format!("Params: {e:?}"))
}
