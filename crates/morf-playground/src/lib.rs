//! A bounded expression interpreter for the browser playground, not a Rust compiler.
#![forbid(unsafe_code)]
use morf_scene::Role::*;
use morf_scene::prelude::*;
use morf_scene::{Pad, SpacingToken};
use std::sync::LazyLock;
use syn::{Expr, Lit, Token, parse::Parser, punctuated::Punctuated, spanned::Spanned};
use wasm_bindgen::prelude::*;

/// Single-source registry of every `El` builder method accepted by the
/// playground DSL. Checked against `crates/morf-scene` in `#[cfg(test)]` to
/// prevent silent API drift.
pub const PLAYGROUND_METHODS: &[&str] = &[
    "w",
    "h",
    "square",
    "gap",
    "pad",
    "flex",
    "grow",
    "inside",
    "bend",
    "radius",
    "pill",
    "fill",
    "weld",
    "apart",
    "stroke",
    "stroke_width",
    "shell",
    "opacity",
    "offset",
    "at_pct",
    "turn",
    "id",
    "text_size",
    "text_align",
    "icon_fill",
    "grade",
    "weight",
    "cut",
    "keep",
    "center",
    "start",
    "end",
    "between",
    "around",
    "evenly",
    "left",
    "right",
    "top",
    "bottom",
    "clip",
    "wrap",
    "full",
    "segmented",
    "no_fill",
    "no_stroke",
];

const MAX_BINDINGS: usize = 16;
/// A `PLAYGROUND_METHODS` entry with no arm in `element`: a bug, not user error.
const UNDISPATCHED: &str = "registered playground method has no dispatch arm";

/// Material Symbols Outlined, cut down to the icons `icon("name")` accepts;
/// see `fonts/README.md`. Variable in FILL, GRAD, opsz and wght. Parsed once,
/// so every render shares one face and its glyph caches.
static ICONS: LazyLock<Font> = LazyLock::new(|| {
    Font::new(&include_bytes!("../fonts/MaterialSymbolsOutlined-ui.ttf")[..])
        .expect("the bundled icon font parses")
});
static TEXT: LazyLock<Font> = LazyLock::new(|| {
    Font::new(epaint_default_fonts::HACK_REGULAR).expect("the bundled text font parses")
});

type Args = Punctuated<Expr, Token![,]>;

struct Program {
    bindings: Vec<(String, Expr)>,
    body: Expr,
}

impl syn::parse::Parse for Program {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let mut bindings: Vec<(String, Expr)> = Vec::new();
        while input.peek(Token![let]) {
            let let_kw: Token![let] = input.parse()?;
            if bindings.len() >= MAX_BINDINGS {
                return Err(error(
                    &let_kw,
                    "scenes are limited to at most 16 let bindings",
                ));
            }
            if input.peek(Token![mut]) {
                let mut_kw: Token![mut] = input.parse()?;
                return Err(error(
                    &mut_kw,
                    "let bindings in the playground are immutable",
                ));
            }
            let ident: syn::Ident = input.parse()?;
            let name = ident.to_string();
            if bindings.iter().any(|(existing, _)| existing == &name) {
                return Err(error(&ident, "duplicate let binding name"));
            }
            let _: Token![=] = input.parse()?;
            let value: Expr = input.parse()?;
            let _: Token![;] = input.parse()?;
            bindings.push((name, value));
        }
        let body: Expr = input.parse()?;
        if !input.is_empty() {
            return Err(
                input.error("expected a single trailing MORF expression after let bindings")
            );
        }
        Ok(Self { bindings, body })
    }
}

/// Immutable top-level `let ident = expr;` bindings in declaration order.
#[derive(Clone, Copy)]
struct Bindings<'a> {
    entries: &'a [(String, Expr)],
}

impl<'a> Bindings<'a> {
    /// Look up a bare identifier, returning its bound expression together with
    /// the strictly shorter prefix environment visible at its declaration site.
    fn get(self, e: &Expr) -> Option<(&'a Expr, Bindings<'a>)> {
        let Expr::Path(p) = e else {
            return None;
        };
        let ident = p.path.get_ident()?.to_string();
        let idx = self.entries.iter().position(|(k, _)| *k == ident)?;
        Some((
            &self.entries[idx].1,
            Bindings {
                entries: &self.entries[..idx],
            },
        ))
    }
}

fn error(at: &impl Spanned, message: &str) -> syn::Error {
    syn::Error::new(at.span(), message)
}
fn count(args: &Args, wanted: usize) -> syn::Result<()> {
    if args.len() == wanted {
        Ok(())
    } else {
        Err(error(args, &format!("expected {wanted} arguments")))
    }
}
fn number(e: &Expr, env: Bindings<'_>) -> syn::Result<f64> {
    if let Some((bound, next)) = env.get(e) {
        return number(bound, next);
    }
    let value = match e {
        Expr::Lit(l) => match &l.lit {
            Lit::Float(n) => n.base10_parse()?,
            Lit::Int(n) => n.base10_parse()?,
            _ => return Err(error(e, "expected a number")),
        },
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => -number(&u.expr, env)?,
        Expr::Paren(p) => number(&p.expr, env)?,
        _ => return Err(error(e, "use a numeric literal")),
    };
    if value.is_finite() && value.abs() <= 4096. {
        Ok(value)
    } else {
        Err(error(
            e,
            "numbers must be finite and between -4096 and 4096",
        ))
    }
}
fn spacing(e: &Expr, env: Bindings<'_>) -> syn::Result<Spacing> {
    if let Some((bound, next)) = env.get(e) {
        return spacing(bound, next);
    }
    if let Expr::Paren(p) = e {
        return spacing(&p.expr, env);
    }
    if let Expr::Path(p) = e
        && (p.path.segments.len() == 1
            || (p.path.segments.len() == 2 && p.path.segments[0].ident == "SpacingToken"))
    {
        match p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .as_deref()
        {
            Some("Xs") => return Ok(Spacing::Token(SpacingToken::Xs)),
            Some("S") => return Ok(Spacing::Token(SpacingToken::S)),
            Some("M") => return Ok(Spacing::Token(SpacingToken::M)),
            Some("L") => return Ok(Spacing::Token(SpacingToken::L)),
            Some("Xl") => return Ok(Spacing::Token(SpacingToken::Xl)),
            _ => {}
        }
    }
    if let Expr::Call(c) = e
        && let Expr::Path(p) = c.func.as_ref()
    {
        let names: Vec<_> = p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        if names == ["step"] || names == ["Spacing", "step"] {
            count(&c.args, 1)?;
            return Ok(Spacing::step(number(&c.args[0], env)?));
        }
        if names == ["Spacing", "px"] {
            count(&c.args, 1)?;
            return Ok(Spacing::px(number(&c.args[0], env)?));
        }
    }
    if matches!(e, Expr::Lit(_) | Expr::Unary(_)) {
        return Ok(Spacing::Px(number(e, env)?));
    }
    Err(error(
        e,
        "expected a number, SpacingToken (Xs, S, M, L, Xl), or step(n)",
    ))
}
fn pad_arg(e: &Expr, env: Bindings<'_>) -> syn::Result<Pad> {
    if let Some((bound, next)) = env.get(e) {
        return pad_arg(bound, next);
    }
    if let Expr::Tuple(t) = e
        && t.elems.len() == 2
    {
        return Ok(Pad::Axes(
            spacing(&t.elems[0], env)?,
            spacing(&t.elems[1], env)?,
        ));
    }
    Ok(Pad::All(spacing(e, env)?))
}
fn corner(e: &Expr, env: Bindings<'_>) -> syn::Result<Corner> {
    if let Some((bound, next)) = env.get(e) {
        return corner(bound, next);
    }
    if let Expr::Path(p) = e
        && (p.path.segments.len() == 1
            || (p.path.segments.len() == 2 && p.path.segments[0].ident == "Corner"))
    {
        match p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .as_deref()
        {
            Some("Selector") => return Ok(Corner::Selector),
            Some("Field") => return Ok(Corner::Field),
            Some("Box") => return Ok(Corner::Box),
            _ => {}
        }
    }
    Err(error(e, "expected Corner::Selector, Field, or Box"))
}
fn radius(e: &Expr, env: Bindings<'_>) -> syn::Result<Radius> {
    if let Some((bound, next)) = env.get(e) {
        return radius(bound, next);
    }
    if let Expr::Paren(p) = e {
        return radius(&p.expr, env);
    }
    if let Expr::Path(p) = e {
        let names: Vec<_> = p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["Theme"] | ["Radius", "Theme"] => return Ok(Radius::Theme),
            ["Pill"] | ["Radius", "Pill"] => return Ok(Radius::Pill),
            ["Selector"] | ["Corner", "Selector"] => return Ok(Radius::Token(Corner::Selector)),
            ["Field"] | ["Corner", "Field"] => return Ok(Radius::Token(Corner::Field)),
            ["Box"] | ["Corner", "Box"] => return Ok(Radius::Token(Corner::Box)),
            _ => {}
        }
    }
    if let Expr::Call(c) = e
        && let Expr::Path(p) = c.func.as_ref()
    {
        let names: Vec<_> = p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["Radius", "Px"] => {
                count(&c.args, 1)?;
                return Ok(Radius::Px(number(&c.args[0], env)?));
            }
            ["Radius", "Scale"] => {
                count(&c.args, 1)?;
                return Ok(Radius::Scale(number(&c.args[0], env)?));
            }
            ["Radius", "Pair"] => {
                count(&c.args, 2)?;
                return Ok(Radius::Pair(
                    number(&c.args[0], env)?,
                    number(&c.args[1], env)?,
                ));
            }
            ["Radius", "Token"] => {
                count(&c.args, 1)?;
                return Ok(Radius::Token(corner(&c.args[0], env)?));
            }
            _ => {}
        }
    }
    if let Expr::Tuple(t) = e
        && t.elems.len() == 2
    {
        return Ok(Radius::Pair(
            number(&t.elems[0], env)?,
            number(&t.elems[1], env)?,
        ));
    }
    if matches!(e, Expr::Lit(_) | Expr::Unary(_)) {
        return Ok(Radius::Px(number(e, env)?));
    }
    Err(error(
        e,
        "expected a number, Radius::Theme/Pill/Scale(n)/Pair(a, b), or Corner::Selector/Field/Box",
    ))
}
fn turn(e: &Expr, env: Bindings<'_>) -> syn::Result<Turn> {
    if let Some((bound, next)) = env.get(e) {
        return turn(bound, next);
    }
    if let Expr::Path(p) = e {
        match p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .as_deref()
        {
            Some("Cw") => return Ok(Turn::Cw),
            Some("Ccw") => return Ok(Turn::Ccw),
            _ => {}
        }
    }
    Err(error(e, "expected Turn::Cw or Turn::Ccw"))
}
fn string(e: &Expr, env: Bindings<'_>) -> syn::Result<String> {
    if let Some((bound, next)) = env.get(e) {
        return string(bound, next);
    }
    if let Expr::Lit(l) = e
        && let Lit::Str(s) = &l.lit
    {
        return Ok(s.value());
    }
    Err(error(e, "expected a quoted string"))
}
/// `Center` or `TextAlign::Center`.
fn text_align(e: &Expr, env: Bindings<'_>) -> syn::Result<TextAlign> {
    if let Some((bound, next)) = env.get(e) {
        return text_align(bound, next);
    }
    if let Expr::Path(p) = e
        && (p.path.segments.len() == 1
            || (p.path.segments.len() == 2 && p.path.segments[0].ident == "TextAlign"))
    {
        match p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .as_deref()
        {
            Some("Start") => return Ok(TextAlign::Start),
            Some("Center") => return Ok(TextAlign::Center),
            Some("End") => return Ok(TextAlign::End),
            _ => {}
        }
    }
    Err(error(e, "expected TextAlign::Start, Center or End"))
}
fn paint(e: &Expr, env: Bindings<'_>) -> syn::Result<Fill> {
    if let Some((bound, next)) = env.get(e) {
        return paint(bound, next);
    }
    if let Expr::Path(p) = e {
        let name = p
            .path
            .segments
            .last()
            .map_or_default(|s| s.ident.to_string());
        let role = match name.as_str() {
            "Background" => Background,
            "Surface" => Surface,
            "Raised" => Raised,
            "Field" => Field,
            "Primary" => Primary,
            "Secondary" => Secondary,
            "Tertiary" => Tertiary,
            "Success" => Success,
            "Warning" => Warning,
            "Danger" => Danger,
            "Ink" => Ink,
            "Dim" => Dim,
            _ => return Err(error(e, "unknown palette role")),
        };
        if p.path.segments.len() == 1
            || (p.path.segments.len() == 2 && p.path.segments[0].ident == "Role")
        {
            return Ok(role.into());
        }
    }
    if let Expr::Call(c) = e
        && let Expr::Path(p) = c.func.as_ref()
    {
        let names: Vec<_> = p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        if names == ["Color", "oklch"] {
            count(&c.args, 3)?;
            return Ok(Color::oklch(
                number(&c.args[0], env)? as f32,
                number(&c.args[1], env)? as f32,
                number(&c.args[2], env)? as f32,
            )
            .into());
        }
        if names == ["Gradient", "vertical"] {
            count(&c.args, 2)?;
            return Ok(Gradient::vertical(paint(&c.args[0], env)?, paint(&c.args[1], env)?).into());
        }
    }
    Err(error(
        e,
        "use a palette role, Color::oklch(l, c, h), or Gradient::vertical(a, b)",
    ))
}
fn element(e: &Expr, depth: usize, nodes: &mut usize, env: Bindings<'_>) -> syn::Result<El> {
    *nodes += 1;
    if depth > 48 || *nodes > 512 {
        return Err(error(e, "scene exceeds the playground complexity limit"));
    }
    if let Some((bound, next)) = env.get(e) {
        return element(bound, depth + 1, nodes, next);
    }
    let child = |e: &Expr, nodes: &mut usize| element(e, depth + 1, nodes, env);
    match e {
        Expr::Paren(p) => child(&p.expr, nodes),
        Expr::Macro(m) => {
            let name = m.mac.path.get_ident().map_or_default(ToString::to_string);
            let args = Args::parse_terminated.parse2(m.mac.tokens.clone())?;
            let children = args
                .iter()
                .map(|a| child(a, nodes))
                .collect::<syn::Result<Vec<_>>>()?;
            match name.as_str() {
                "row" => Ok(row(children)),
                "col" => Ok(col(children)),
                "stack" => Ok(stack(children)),
                _ => Err(error(e, "supported macros: row!, col!, stack!")),
            }
        }
        Expr::Call(c) => {
            let name = if let Expr::Path(p) = c.func.as_ref() {
                p.path.get_ident().map(ToString::to_string)
            } else {
                None
            };
            match name.as_deref() {
                Some("block") => {
                    count(&c.args, 2)?;
                    Ok(block(number(&c.args[0], env)?, number(&c.args[1], env)?))
                }
                Some("text") => {
                    count(&c.args, 1)?;
                    Ok(text(string(&c.args[0], env)?))
                }
                Some("spacer") => {
                    count(&c.args, 0)?;
                    Ok(spacer())
                }
                Some("icon") => {
                    count(&c.args, 1)?;
                    let name = string(&c.args[0], env)?;
                    // The subset carries a few dozen of the font's names; a
                    // name it lacks would draw .notdef, so refuse it here.
                    let in_subset =
                        |ch: &char| morf_text::glyph_path(&ICONS, *ch, 24., &[], 1.).is_ok();
                    match morf_symbols::codepoint(&name).filter(in_subset) {
                        Some(ch) => Ok(icon(ch).font(ICONS.clone())),
                        None => Err(error(
                            &c.args[0],
                            "not an icon in the playground's Material Symbols subset; see crates/morf-playground/fonts/README.md",
                        )),
                    }
                }
                _ => Err(error(
                    e,
                    "supported constructors: block(w, h), text(\"…\"), icon(\"home\"), spacer()",
                )),
            }
        }
        Expr::MethodCall(m) => {
            let el = child(&m.receiver, nodes)?;
            let name = m.method.to_string();
            let args = &m.args;
            if !PLAYGROUND_METHODS.contains(&name.as_str()) {
                return Err(error(
                    e,
                    "method is not in the playground subset; see Syntax",
                ));
            }
            let arity = match name.as_str() {
                "pill" | "center" | "start" | "end" | "between" | "around" | "evenly" | "left"
                | "right" | "top" | "bottom" | "clip" | "wrap" | "full" | "segmented" | "weld"
                | "apart" | "no_fill" | "no_stroke" => 0,
                "offset" | "shell" | "at_pct" => 2,
                "pad" if args.len() == 2 => 2,
                _ => 1,
            };
            count(args, arity)?;
            Ok(match name.as_str() {
                "w" => el.w(number(&args[0], env)?),
                "h" => el.h(number(&args[0], env)?),
                "square" => el.square(number(&args[0], env)?),
                "gap" => el.gap(spacing(&args[0], env)?),
                "pad" if args.len() == 2 => {
                    el.pad((spacing(&args[0], env)?, spacing(&args[1], env)?))
                }
                "pad" => el.pad(pad_arg(&args[0], env)?),
                "flex" => el.flex(number(&args[0], env)?),
                "grow" => el.grow(number(&args[0], env)?),
                "inside" => el.inside(spacing(&args[0], env)?),
                "bend" => el.bend(number(&args[0], env)?),
                "radius" => el.radius(radius(&args[0], env)?),
                "pill" => el.pill(),
                "fill" => el.fill(paint(&args[0], env)?),
                "weld" => el.weld(),
                "apart" => el.apart(),
                "stroke" => el.stroke(paint(&args[0], env)?),
                "stroke_width" => el.stroke_width(number(&args[0], env)?),
                "shell" => el.shell(spacing(&args[0], env)?, paint(&args[1], env)?),
                "opacity" => el.opacity(number(&args[0], env)? as f32),
                "offset" => el.offset(number(&args[0], env)?, number(&args[1], env)?),
                "at_pct" => el.at_pct(number(&args[0], env)?, number(&args[1], env)?),
                "turn" => el.turn(turn(&args[0], env)?),
                "id" => el.id(string(&args[0], env)?),
                "text_size" => el.text_size(number(&args[0], env)?),
                "text_align" => el.text_align(text_align(&args[0], env)?),
                "icon_fill" => el.icon_fill(number(&args[0], env)? as f32),
                "grade" => el.grade(number(&args[0], env)? as f32),
                "weight" => el.text_axis("wght", number(&args[0], env)? as f32),
                "cut" => el.cut(child(&args[0], nodes)?),
                "keep" => el.keep(child(&args[0], nodes)?),
                "center" => el.center(),
                "start" => el.start(),
                "end" => el.end(),
                "between" => el.between(),
                "around" => el.around(),
                "evenly" => el.evenly(),
                "left" => el.left(),
                "right" => el.right(),
                "top" => el.top(),
                "bottom" => el.bottom(),
                "clip" => el.clip(),
                "wrap" => el.wrap(),
                "full" => el.full(),
                "segmented" => el.segmented(),
                "no_fill" => el.no_fill(),
                "no_stroke" => el.no_stroke(),
                _ => return Err(error(e, UNDISPATCHED)),
            })
        }
        _ => Err(error(
            e,
            "enter one MORF expression (optionally preceded by up to 16 immutable let bindings); loops and arbitrary Rust are not supported",
        )),
    }
}
fn parse(source: &str) -> Result<El, String> {
    if source.len() > 16_384 {
        return Err("Keep the scene below 16 KiB.".into());
    }
    // Bound nesting before the Rust parser sees user-controlled tokens. Quoted
    // brackets count too: conservative limits are fine for this small editor.
    let mut nesting = 0usize;
    for ch in source.chars() {
        if "([{".contains(ch) {
            nesting += 1;
        }
        if ")]}".contains(ch) {
            nesting = nesting.saturating_sub(1);
        }
        if nesting > 64 {
            return Err("Scene nesting is limited to 64 levels.".into());
        }
    }
    let expr = syn::parse_str::<Program>(source).and_then(|program| {
        let env = Bindings {
            entries: &program.bindings,
        };
        element(&program.body, 0, &mut 0, env)
    });
    expr.map_err(|e| {
        let at = e.span().start();
        format!("{}:{}: {e}", at.line, at.column + 1)
    })
}
#[wasm_bindgen]
pub struct Frame {
    pixels: Vec<u8>,
    pub surfaces: u32,
    pub paint_ops: u32,
}
#[wasm_bindgen]
impl Frame {
    /// Consumes the frame so repeated edits do not retain WASM pixel buffers.
    pub fn pixels(self) -> Vec<u8> {
        self.pixels
    }
}
#[wasm_bindgen]
pub fn render(source: &str, width: u16, height: u16) -> Result<Frame, String> {
    if !(64..=1024).contains(&width) || !(64..=1024).contains(&height) {
        return Err("Canvas dimensions must be between 64 and 1024.".into());
    }
    let root = stack([parse(source)?]).center().pad(32.).fill(Background);
    let mut spec = SceneSpec::new(root).offered(Size::new(width.into(), height.into()));
    spec.font = Some(TEXT.clone());
    spec.theme.palette =
        morf_scene::Palette::from_seed(Color::oklch(0.75, 0.14, 260.), morf_scene::Mode::Dark);
    spec.theme.palette.neutral = morf_scene::Palette::NEUTRAL.neutral;
    let scene = resolve(&spec).map_err(|e| e.to_string())?;
    let pixels = morf_vello::software::rgba8(
        &scene,
        morf_vello::kurbo::Affine::IDENTITY,
        (width.into(), height.into()),
    )?;
    Ok(Frame {
        surfaces: scene.surfaces().count() as u32,
        paint_ops: scene.paint.len() as u32,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const EXAMPLES: [&str; 6] = [
        include_str!("../../../playground/examples/icons.morf"),
        include_str!("../../../playground/examples/weld.morf"),
        include_str!("../../../playground/examples/regions.morf"),
        include_str!("../../../playground/examples/cut.morf"),
        include_str!("../../../playground/examples/layout.morf"),
        include_str!("../../../playground/examples/axiomatic_tokens.morf"),
    ];

    /// `El` builder methods in `morf-scene` that are intentionally host-only or
    /// interactive-runtime-only (closures, loaded fonts, accessibility tree,
    /// pointer/scroll hooks, multi-frame animation/reconciliation, live-text
    /// measurement hints) and should not be exposed in the static playground.
    const INTERNAL_ONLY_ALLOWLIST: &[&str] = &[
        // Paints (closures, Style structs, pointer cursor)
        "preset",
        "base",
        "cursor",
        "when",
        // Styled (closures, host fonts, interactive state, a11y, animation)
        "outline",
        "font",
        "reserve",
        "reserve_all",
        "described",
        "value_description",
        "numeric_step",
        "measure_as",
        "on",
        "tip",
        "a11y",
        "named",
        "focusable",
        "button_a11y",
        "slider_a11y",
        "group_a11y",
        "captures_wheel",
        "tracks_pointer",
        "disabled",
        "animate_with",
        "no_scrollbar",
        "animate",
        "animate_layout",
        "animate_layout_with",
        "appear",
        "identity",
        "morph",
    ];

    /// Currently unexposed `El` builder methods in `morf-scene` queued for
    /// future playground support. Kept explicit so CI passes today while
    /// catching any *new* `El` builder method added to `morf-scene` immediately
    /// until it is either wired into `PLAYGROUND_METHODS` or allowlisted.
    const PENDING_PLAYGROUND_EXPOSURE: &[&str] = &[
        // Paints
        "corners",
        "shadow",
        "shadows",
        "elevation",
        "blend",
        "mask",
        "backdrop_blur",
        // Styled
        "alpha_mask",
        "rotation",
        "text_weight",
        "text_axis",
        "baseline",
        "lines",
        // ShapeLayout
        "border_align",
    ];

    fn is_self_builder(sig: &syn::Signature) -> bool {
        let Some(syn::FnArg::Receiver(receiver)) = sig.inputs.first() else {
            return false;
        };
        if receiver.reference.is_some() {
            return false;
        }
        matches!(
            &sig.output,
            syn::ReturnType::Type(_, ty)
                if matches!(ty.as_ref(), syn::Type::Path(p) if p.path.is_ident("Self"))
        )
    }

    fn scan_scene_el_builders(source: &str, out: &mut BTreeSet<String>) {
        let file = syn::parse_file(source).expect("morf-scene source parses as valid Rust");
        for item in file.items {
            match item {
                syn::Item::Trait(t)
                    if matches!(t.vis, syn::Visibility::Public(_))
                        && matches!(
                            t.ident.to_string().as_str(),
                            "Paints" | "Styled" | "ShapeLayout"
                        ) =>
                {
                    for member in t.items {
                        if let syn::TraitItem::Fn(method) = member
                            && is_self_builder(&method.sig)
                        {
                            out.insert(method.sig.ident.to_string());
                        }
                    }
                }
                syn::Item::Impl(imp)
                    if imp.trait_.is_none()
                        && matches!(
                            imp.self_ty.as_ref(),
                            syn::Type::Path(p) if p.path.is_ident("El")
                        ) =>
                {
                    for member in imp.items {
                        if let syn::ImplItem::Fn(method) = member
                            && matches!(method.vis, syn::Visibility::Public(_))
                            && is_self_builder(&method.sig)
                        {
                            out.insert(method.sig.ident.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn playground_methods_registry_matches_scene_el_builders() {
        let mut unique_registry = BTreeSet::new();
        for &name in PLAYGROUND_METHODS {
            assert!(
                unique_registry.insert(name),
                "duplicate method in PLAYGROUND_METHODS: {name}"
            );
        }

        let mut discovered = BTreeSet::new();
        scan_scene_el_builders(
            include_str!("../../morf-scene/src/element.rs"),
            &mut discovered,
        );
        scan_scene_el_builders(
            include_str!("../../morf-scene/src/regions.rs"),
            &mut discovered,
        );
        assert!(
            !discovered.is_empty(),
            "expected to discover El builder methods in morf-scene"
        );

        let allowlist: BTreeSet<&str> = INTERNAL_ONLY_ALLOWLIST.iter().copied().collect();
        let pending: BTreeSet<&str> = PENDING_PLAYGROUND_EXPOSURE.iter().copied().collect();

        for &name in &allowlist {
            assert!(
                !unique_registry.contains(name),
                "{name} is both exposed in PLAYGROUND_METHODS and in INTERNAL_ONLY_ALLOWLIST"
            );
            assert!(
                !pending.contains(name),
                "{name} is listed in both INTERNAL_ONLY_ALLOWLIST and PENDING_PLAYGROUND_EXPOSURE"
            );
            assert!(
                discovered.contains(name),
                "stale entry in INTERNAL_ONLY_ALLOWLIST (not found in morf-scene): {name}"
            );
        }
        for &name in &pending {
            assert!(
                !unique_registry.contains(name),
                "{name} is now exposed in PLAYGROUND_METHODS; remove it from PENDING_PLAYGROUND_EXPOSURE"
            );
            assert!(
                discovered.contains(name),
                "stale entry in PENDING_PLAYGROUND_EXPOSURE (not found in morf-scene): {name}"
            );
        }

        let uncategorized: Vec<&str> = discovered
            .iter()
            .map(String::as_str)
            .filter(|name| {
                !unique_registry.contains(name)
                    && !allowlist.contains(name)
                    && !pending.contains(name)
            })
            .collect();
        assert!(
            uncategorized.is_empty(),
            "new El builder method(s) in morf-scene missing from morf-playground: {uncategorized:?}. \
             Expose them in PLAYGROUND_METHODS or add them to INTERNAL_ONLY_ALLOWLIST."
        );
    }

    #[test]
    fn every_registered_method_has_a_dispatch_arm() {
        // Argument shapes the playground accepts; one of them fits each arity.
        const ARGS: &[&str] = &["", "4.", "4., 4.", "4., Primary", "\"x\"", "block(4., 4.)"];
        for &name in PLAYGROUND_METHODS {
            for args in ARGS {
                let source = format!("block(10., 10.).{name}({args})");
                if let Err(message) = parse(&source) {
                    assert!(!message.contains(UNDISPATCHED), "{source}: {message}");
                }
            }
        }
    }

    #[test]
    fn published_examples_render_and_edits_change_pixels() {
        for source in EXAMPLES {
            let frame = render(source, 640, 480).expect(source);
            assert_eq!(frame.pixels.len(), 640 * 480 * 4);
            assert!(frame.surfaces > 1);
            assert!(
                frame
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p != &frame.pixels[..4])
            );
        }
        let a = render("block(100., 100.).fill(Primary)", 320, 240).unwrap();
        let b = render("block(100., 100.).fill(Secondary)", 320, 240).unwrap();
        assert_ne!(a.pixels, b.pixels);
    }
    #[test]
    fn spacing_radius_tokens_and_auto_layout_render() {
        for source in [
            "row![block(20., 20.).fill(Primary), block(20., 20.).fill(Secondary)].gap(Xs).pad(S)",
            "row![block(20., 20.).fill(Primary), block(20., 20.).fill(Secondary)].gap(M).pad(L, Xs)",
            "row![block(20., 20.).fill(Primary), block(20., 20.).fill(Secondary)].gap(SpacingToken::Xl).pad((M, S))",
            "row![block(20., 20.).fill(Primary), block(20., 20.).fill(Secondary)].gap(step(1.5))",
            "block(80., 40.).fill(Primary).radius(Corner::Field)",
            "block(80., 40.).fill(Primary).radius(Corner::Box)",
            "block(80., 40.).fill(Primary).radius(Corner::Selector)",
            "block(80., 40.).fill(Primary).radius(Radius::Theme)",
            "block(80., 40.).fill(Primary).radius(Radius::Pill)",
            "block(80., 40.).fill(Primary).radius(Radius::Scale(0.5))",
            "block(80., 40.).fill(Primary).radius((12., 6.))",
        ] {
            assert!(parse(source).is_ok(), "rejected {source}");
        }

        let around = render(
            "row![block(24., 24.).fill(Primary), block(24., 24.).fill(Secondary)].w(200.).around()",
            280,
            120,
        )
        .unwrap();
        let evenly = render(
            "row![block(24., 24.).fill(Primary), block(24., 24.).fill(Secondary)].w(200.).evenly()",
            280,
            120,
        )
        .unwrap();
        assert_ne!(around.pixels, evenly.pixels);

        let top_left = render(
            "stack![block(160., 100.).fill(Surface), block(20., 20.).fill(Primary).top().left()]",
            240,
            180,
        )
        .unwrap();
        let bottom_right = render(
            "stack![block(160., 100.).fill(Surface), block(20., 20.).fill(Primary).bottom().right()]",
            240,
            180,
        )
        .unwrap();
        assert_ne!(top_left.pixels, bottom_right.pixels);
    }
    #[test]
    fn bounded_let_bindings_substitute_and_enforce_limits() {
        let with_lets = r#"
            let accent = Primary;
            let gap_sz = M;
            let corner_r = Corner::Field;
            let chip = block(48., 28.).radius(corner_r).fill(accent);
            row![chip, chip.fill(Secondary)].gap(gap_sz).pad(L)
        "#;
        let inlined = "row![block(48., 28.).radius(Corner::Field).fill(Primary), block(48., 28.).radius(Corner::Field).fill(Primary).fill(Secondary)].gap(M).pad(L)";
        assert_eq!(
            render(with_lets, 320, 160).unwrap().pixels,
            render(inlined, 320, 160).unwrap().pixels,
        );

        // Mutable, duplicate, and >16 bindings are rejected.
        assert!(parse("let mut x = 10.; block(x, x)").is_err());
        assert!(parse("let x = 10.; let x = 20.; block(x, x)").is_err());
        let too_many = (0..17)
            .map(|i| format!("let v{i} = {i}.;\n"))
            .collect::<String>()
            + "block(10., 10.)";
        assert!(parse(&too_many).is_err());

        // Exponential substitution fan-out is bounded by the node limit.
        let fanout = "\
            let a = row![block(2., 2.), block(2., 2.)];\
            let b = row![a, a];\
            let c = row![b, b];\
            let d = row![c, c];\
            let e = row![d, d];\
            let f = row![e, e];\
            let g = row![f, f];\
            let h = row![g, g];\
            let i = row![h, h];\
            row![i, i]";
        assert!(parse(fanout).is_err());
    }
    #[test]
    fn icons_morph_with_fill_and_reject_names_outside_the_subset() {
        let at = |fill: &str| {
            render(
                &format!("icon(\"favorite\").text_size(96.).icon_fill({fill}).fill(Ink)"),
                160,
                160,
            )
            .unwrap()
            .pixels
        };
        let blank = render("spacer()", 160, 160).unwrap().pixels;
        let ink = |px: &[u8]| px.iter().zip(&blank).filter(|(a, b)| a != b).count();
        let (hollow, half, solid) = (ink(&at("0.")), ink(&at("0.5")), ink(&at("1.")));
        assert!(hollow < half && half < solid, "{hollow} {half} {solid}");
        assert!(parse("icon(\"home\").weight(700.).grade(200.)").is_ok());
        // In the font, not in the subset.
        assert!(parse("icon(\"10k\")").is_err());
        assert!(parse("icon(\"no_such_icon\")").is_err());
    }
    #[test]
    fn turns_and_pct_placement_parse_and_paint() {
        let upright = render("block(60., 12.).fill(Primary)", 160, 160).unwrap();
        let turned = render("block(60., 12.).fill(Primary).turn(Turn::Ccw)", 160, 160).unwrap();
        assert_ne!(upright.pixels, turned.pixels);
        let a = "stack![block(200., 100.), block(8., 8.).fill(Ink).at_pct(37., 100.)]";
        let b = "stack![block(200., 100.), block(8., 8.).fill(Ink).at_pct(80., 100.)]";
        assert_ne!(
            render(a, 320, 240).unwrap().pixels,
            render(b, 320, 240).unwrap().pixels
        );
    }
    #[test]
    fn malformed_and_unbounded_programs_are_rejected() {
        for source in [
            "loop {}",
            "std::process::exit(0)",
            "block(2.)",
            "block(2., 3.).unknown(0.)",
            "block(1e99, 20.)",
            "block(2., 3.).fill(Unknown)",
            "block(2., 3.).fill(Primary).offset(0.)",
            "text(\"a\").text_align(Middle)",
            "block(2., 3.).turn(Turn::Half)",
            "block(2., 3.).at_pct(50.)",
            "row![block(10., 10.)].gap(Unknown)",
            "block(10., 10.).radius(Corner::Unknown)",
        ] {
            assert!(parse(source).is_err(), "accepted {source}");
        }
        for align in ["Start", "Center", "TextAlign::End"] {
            let source = format!("text(\"a\").w(80.).text_align({align})");
            assert!(parse(&source).is_ok(), "rejected {source}");
        }
        assert!(parse(&"(".repeat(100)).is_err());
        assert!(parse(&"x".repeat(17_000)).is_err());
        assert!(render("block(10., 10.)", 65535, 65535).is_err());
    }
}
