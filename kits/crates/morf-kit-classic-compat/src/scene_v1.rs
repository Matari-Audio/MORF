//! MORF 1 `El` tree-walking, `StateStyle`, `Styled`, and `Shadow` compatibility helpers so editors
//! never need to match on `morf::ElKind` or internal fields directly.

use std::fmt;
use std::sync::Arc;

use morf::dsl::ShadowSpec;
use morf::prelude::{El, ElKind, Fill, Style};

/// MORF 1 `morf::scene::text(value)` accepting `impl Into<Arc<str>>`.
pub fn text(value: impl Into<Arc<str>>) -> El {
    morf::prelude::text(value.into().as_ref())
}

/// MORF 1 `morf::scene::Content` view over an [`El`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Other,
}

/// MORF 1 element capability bitflags (`morf::scene::Element::FOCUSABLE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Element;

impl Element {
    pub const FOCUSABLE: u32 = 1;
    pub const DISABLED: u32 = 2;
}

/// MORF 1 interactive visual state (`State::Hover`, `State::Press`, `State::FocusVisible`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Idle,
    Hover,
    Press,
    Active,
    FocusVisible,
    Disabled,
}

/// MORF 1 state style transform closure (`morf::scene::StateStyle`).
#[derive(Clone)]
pub struct StateStyle(pub Arc<dyn Fn(Style) -> Style + Send + Sync>);

impl fmt::Debug for StateStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StateStyle(..)")
    }
}

impl StateStyle {
    /// Applies this state transform to `style`.
    pub fn apply(&self, style: Style) -> Style {
        (self.0)(style)
    }
}

/// Read-only view of an [`El`]'s MORF 1 payload (`node.payload()`).
#[derive(Debug)]
pub struct PayloadRef<'a> {
    pub content: Content,
    pub style: &'a Style,
    flags: u32,
}

impl PayloadRef<'_> {
    /// Whether `flag` (e.g. [`Element::FOCUSABLE`]) is set on this element.
    pub const fn has(&self, flag: u32) -> bool {
        (self.flags & flag) != 0
    }
}

/// Collector for MORF 1 `node.payload_mut().states.push((state, StateStyle))`.
///
/// Focus rings are painted by `morf-next` natively; state pushes stay valid without requiring
/// editors to mutate `ElKind`.
#[derive(Debug, Default)]
pub struct StateSink {
    pub entries: Vec<(State, StateStyle)>,
}

impl StateSink {
    pub fn push(&mut self, entry: (State, StateStyle)) {
        self.entries.push(entry);
    }
}

/// Mutable view of an [`El`]'s MORF 1 payload (`node.payload_mut()`).
#[derive(Debug)]
pub struct PayloadMut<'a> {
    pub style: &'a mut Style,
    pub states: StateSink,
}

/// MORF 1 payload accessors on [`El`].
pub trait ElPayloadExt {
    fn payload(&self) -> PayloadRef<'_>;
    fn payload_mut(&mut self) -> PayloadMut<'_>;
    /// Attaches one or more Classic [`Shadow`] specs to this element (MORF 1's `El::shadows`).
    fn classic_shadows(self, shadows: impl IntoIterator<Item = Shadow>) -> Self;
}

impl ElPayloadExt for El {
    fn payload(&self) -> PayloadRef<'_> {
        let content = match &self.kind {
            ElKind::Text(s) => Content::Text(s.as_str().to_owned()),
            _ => Content::Other,
        };
        let mut flags = 0;
        if self.focusable {
            flags |= Element::FOCUSABLE;
        }
        if self.disabled {
            flags |= Element::DISABLED;
        }
        PayloadRef {
            content,
            style: &self.style,
            flags,
        }
    }

    fn payload_mut(&mut self) -> PayloadMut<'_> {
        PayloadMut {
            style: &mut self.style,
            states: StateSink::default(),
        }
    }

    fn classic_shadows(self, shadows: impl IntoIterator<Item = Shadow>) -> Self {
        El::shadows(self, shadows.into_iter().map(Shadow::into_spec))
    }
}

/// Walks an [`El`] tree depth-first (pre-order), visiting every node cleanly without exposing
/// `ElKind` internals.
pub fn walk_el(node: &mut El, visit: &mut impl FnMut(&mut El)) {
    visit(node);
    for child in &mut node.children {
        walk_el(child, visit);
    }
}

/// MORF 1 `Tab` face descriptor passed to custom segmented-tab renderers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tab<'a> {
    pub index: usize,
    pub label: &'a str,
    pub selected: bool,
}

/// MORF 1 `Styled` trait (`Styled::disabled` used with `.when(!on, Styled::disabled)`).
pub trait Styled: Sized {
    fn disabled(self) -> Self;
}

impl Styled for El {
    fn disabled(self) -> Self {
        El::disabled(self)
    }
}

/// MORF 1 shadow kind (`ShadowKind::Drop` / `ShadowKind::Inset`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShadowKind {
    #[default]
    Drop,
    Inset,
}

/// MORF 1 shadow struct (`Shadow { blur, dx, dy, spread, kind, fill }`).
#[derive(Debug, Clone, PartialEq)]
pub struct Shadow {
    pub blur: f64,
    pub dx: f64,
    pub dy: f64,
    pub spread: f64,
    pub kind: ShadowKind,
    pub fill: Fill,
}

impl Shadow {
    pub fn into_spec(self) -> ShadowSpec {
        let offset = [self.dx as f32, self.dy as f32];
        match self.kind {
            ShadowKind::Drop => {
                ShadowSpec::drop(offset, self.blur as f32, self.spread as f32, self.fill)
            }
            ShadowKind::Inset => {
                ShadowSpec::inset(offset, self.blur as f32, self.spread as f32, self.fill)
            }
        }
    }
}

impl From<Shadow> for ShadowSpec {
    fn from(s: Shadow) -> Self {
        s.into_spec()
    }
}

/// MORF 1 `morf::scene::Canvas` constructor wrapper.
#[derive(Debug, Clone, Copy, Default)]
pub struct Canvas;
impl Canvas {
    #[allow(clippy::new_ret_no_self)]
    pub fn new<F>(draw: F) -> F {
        draw
    }
}

/// MORF 1 `morf::scene::bar` scrollbar key & thumb geometry helpers.
pub mod bar {
    pub fn bar_key(viewport: &str, vertical: bool) -> String {
        format!("{viewport}.{}", if vertical { "vbar" } else { "hbar" })
    }
    pub fn thumb(
        start: f64,
        length: f64,
        view: f64,
        total: f64,
        offset: f64,
    ) -> Option<(f64, f64)> {
        if !(length > 0.0 && view > 0.0 && total > view) {
            return None;
        }
        let along = (length * (view / total)).clamp(16.0_f64.min(length), length);
        Some((
            start + (offset / (total - view).max(1e-9)).clamp(0.0, 1.0) * (length - along),
            along,
        ))
    }
}

/// MORF 1 `morf::scene::Layer` paint-layer tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layer {
    #[default]
    Draw,
    Overlay,
}
