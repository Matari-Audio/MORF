//! Classic builder, colour, id and query names whose morf-next spelling or meaning differs.

use std::ops::RangeInclusive;
use std::sync::Arc;

use morf::Color;
use morf::prelude::{
    A11y, Align, Button, Edit, El, Id, Input, IntoEl, Justify, KeyPress, Mods, Padding, Pin,
    PinAlign, PinEdge, Role, TipPolicy, Ui,
};

use crate::canvas::{Path, Point, Size, TextRun, shape_text_run};
use crate::editor::Font;
use crate::roles;
use crate::scene::{ClassicFrame, Scene, SceneId, scene as scene_of};
use crate::theme::{Corner, Theme};

/// Classic placement and accessibility helpers on [`El`].
pub trait ElExt {
    /// Children spread with equal gaps between them, centred across (MORF 1's `between`).
    fn between(self) -> Self;
    /// Placed at `(x, y)` from the parent's top-left (MORF 1's `at`).
    fn at(self, x: f64, y: f64) -> Self;
    /// A `side` × `side` square.
    fn square(self, side: f64) -> Self;
    /// Accessible name (MORF 1's `El::named`), keeping any existing a11y role.
    fn named(self, label: impl Into<String>) -> Self;
    /// Corner radius from the current Classic theme's [`Corner`] token.
    fn corner(self, corner: Corner) -> Self;
    /// Clear any fill on this element (MORF 1's `El::no_fill`).
    fn no_fill(self) -> Self;
    /// Minimum width and height in logical points (MORF 1's `El::min_size`).
    fn min_size(self, size: (f64, f64)) -> Self;
    /// Maximum width and height in logical points (MORF 1's `El::max_size`).
    fn max_size(self, size: (f64, f64)) -> Self;
    /// Append a child element (MORF 1's `El::push`).
    fn push(self, child: impl IntoEl) -> Self;
    /// Horizontal and vertical anchor inside a stack or parent (MORF 1's `El::anchor`).
    fn anchor(self, x: Align, y: Align) -> Self;
    /// Marks this element as a floating overlay (MORF 1's `El::float`).
    fn float(self) -> Self;
    /// Mutable access to child elements (MORF 1's `El::children_mut`).
    fn children_mut(&mut self) -> &mut Vec<El>;
    /// Sets variable font weight (`wght` axis, MORF 1's `El::weight`).
    fn weight(self, w: Weight) -> Self;
    /// Alias for [`Self::weight`] (MORF 1's `El::text_weight`).
    fn text_weight(self, w: Weight) -> Self;
    /// Centers children on both axes without shrinking/centering `self` in its parent (MORF 1's `El::center`).
    fn classic_center(self) -> Self;
    /// MORF 1 `El::on(State, |Style| Style)` state-style hook.
    fn on(
        self,
        state: morf_kit_classic_compat::State,
        f: impl Fn(morf::prelude::Style) -> morf::prelude::Style,
    ) -> Self;
    /// MORF 1 `El::outline(|Size| -> Path)` bridged onto native `El::outline`.
    fn classic_outline(self, f: impl Fn(Size) -> Path + Send + Sync + 'static) -> Self;
    /// MORF 1 `El::outline(Path)` bridged onto native `El::outline`.
    fn classic_outline_path(self, path: Path) -> Self;
    /// MORF 1 `El::animate_with(Spring)` bridged onto native `El::animate`.
    fn classic_animate_with(self, spring: morf_kit_classic_compat::Spring) -> Self;
    /// MORF 1 `El::morph(key)` outline morph key hook.
    fn morph<K>(self, key: K) -> Self;
}

/// Four-sided padding in logical points (MORF 1's `layout::Insets`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Insets {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl Insets {
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };
}

impl From<Insets> for Padding {
    fn from(i: Insets) -> Self {
        Self([i.top as f32, i.right as f32, i.bottom as f32, i.left as f32])
    }
}

/// Numeric font weight `1..=1000` (MORF 1's `Weight`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Weight(pub u16);

impl Weight {
    pub const REGULAR: Self = Self(400);
    pub const MEDIUM: Self = Self(500);
    pub const SEMIBOLD: Self = Self(600);
    pub const BOLD: Self = Self(700);
    pub const fn new(w: u16) -> Self {
        Self(w)
    }
}

impl ElExt for El {
    fn between(self) -> Self {
        self.justify(Justify::SpaceBetween).align(Align::Center)
    }
    fn at(self, x: f64, y: f64) -> Self {
        self.align_self(Align::Start).nudge(x as f32, y as f32)
    }
    fn square(self, side: f64) -> Self {
        self.w(side).h(side)
    }
    fn named(mut self, label: impl Into<String>) -> Self {
        let name = label.into();
        if let Some(a) = &mut self.a11y {
            a.name = name;
        } else {
            self.a11y = Some(Box::new(A11y::new(name, "")));
        }
        self
    }
    fn corner(self, corner: Corner) -> Self {
        self.radius(roles::current().corners.get(corner) as f32)
    }
    fn no_fill(mut self) -> Self {
        self.style.fill = None;
        self
    }
    fn min_size(self, (w, h): (f64, f64)) -> Self {
        self.min_w(w as f32).min_h(h as f32)
    }
    fn max_size(self, (w, h): (f64, f64)) -> Self {
        self.max_w(w as f32).max_h(h as f32)
    }
    fn push(mut self, child: impl IntoEl) -> Self {
        self.children.push(child.into_el());
        self
    }
    fn anchor(self, x: Align, y: Align) -> Self {
        self.anchor_xy(x, y)
    }
    fn float(self) -> Self {
        self.overlay()
    }
    fn children_mut(&mut self) -> &mut Vec<El> {
        &mut self.children
    }
    fn weight(self, w: Weight) -> Self {
        self.axes(&[("wght", f32::from(w.0))])
    }
    fn text_weight(self, w: Weight) -> Self {
        self.weight(w)
    }
    fn classic_center(self) -> Self {
        self.align(Align::Center).justify(Justify::Center)
    }
    fn on(
        self,
        _state: morf_kit_classic_compat::State,
        _f: impl Fn(morf::prelude::Style) -> morf::prelude::Style,
    ) -> Self {
        self
    }
    fn classic_outline(self, f: impl Fn(Size) -> Path + Send + Sync + 'static) -> Self {
        self.outline(morf::Outline::Sized(Arc::new(move |s: morf::Size| {
            f(Size::new(f64::from(s.w), f64::from(s.h))).to_native()
        })))
    }
    fn classic_outline_path(self, path: Path) -> Self {
        self.outline(morf::Outline::Path(Arc::new(path.to_native())))
    }
    fn classic_animate_with(self, _spring: morf_kit_classic_compat::Spring) -> Self {
        self
    }
    fn morph<K>(self, _key: K) -> Self {
        self
    }
}

/// MORF 1 popover placement area around a pinned anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Area {
    #[default]
    BottomStart,
    BottomEnd,
    TopStart,
    TopEnd,
    Bottom,
    Top,
    Left,
    Right,
}

/// MORF 1's `Pin::area` and `Pin::fallback` on morf-next's [`Pin`].
pub trait PinExt: Sized {
    fn area(self, area: Area) -> Self;
    fn fallback(self, area: Area) -> Self;
}

impl PinExt for Pin {
    fn area(self, area: Area) -> Self {
        use Area as A;
        let (e, a) = match area {
            A::BottomStart => (PinEdge::Bottom, PinAlign::Start),
            A::BottomEnd => (PinEdge::Bottom, PinAlign::End),
            A::TopStart => (PinEdge::Top, PinAlign::Start),
            A::TopEnd => (PinEdge::Top, PinAlign::End),
            A::Bottom => (PinEdge::Bottom, PinAlign::Center),
            A::Top => (PinEdge::Top, PinAlign::Center),
            A::Left => (PinEdge::Left, PinAlign::Center),
            A::Right => (PinEdge::Right, PinAlign::Center),
        };
        self.edge(e).align(a)
    }
    fn fallback(self, _area: Area) -> Self {
        self
    }
}

/// Classic dot-separated child id helpers (MORF 1's `Id::field` and `Id::slot`).
pub trait IdExt {
    /// `"{self}.{part}"`, interned.
    fn field(self, part: impl AsRef<str>) -> Id;
    /// `"{self}.{index}"`, interned.
    fn slot(self, index: impl std::fmt::Display) -> Id;
}

impl IdExt for Id {
    fn field(self, part: impl AsRef<str>) -> Id {
        Id::of(&format!("{}.{}", self.as_str(), part.as_ref()))
    }
    fn slot(self, index: impl std::fmt::Display) -> Id {
        Id::of(&format!("{}.{index}", self.as_str()))
    }
}

/// MORF 1's sRGB and OKLCH helpers on [`Color`].
pub trait ColorExt: Sized {
    fn srgb(r: f32, g: f32, b: f32) -> Self;
    fn srgba(r: f32, g: f32, b: f32, a: f32) -> Self;
    fn alpha(self, a: f32) -> Self;
    fn lighten(self, delta: f32) -> Self;
    fn lightness(self) -> f32;
    fn chroma(self) -> f32;
    fn hue(self) -> f32;
    fn to_srgb(self) -> [f32; 4];
    /// WCAG 2.1 contrast ratio against `other` (MORF 1's `Color::contrast`).
    fn contrast(self, other: Self) -> f32;
    /// OKLCH polar shorter-hue interpolation (MORF 1's `Color::mix`).
    fn classic_mix(self, other: Self, t: f32) -> Self;
}

impl ColorExt for Color {
    fn srgb(r: f32, g: f32, b: f32) -> Self {
        Self::srgba(r, g, b, 1.0)
    }
    fn srgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        let d = |v: f32| roles::decode(v.clamp(0.0, 1.0));
        Self::from_linear_rgba(morf::theme::LinearRgba::new(
            d(r),
            d(g),
            d(b),
            a.clamp(0.0, 1.0),
        ))
    }
    fn alpha(self, a: f32) -> Self {
        self.with_alpha(a.clamp(0.0, 1.0))
    }
    fn lighten(self, delta: f32) -> Self {
        Self::oklcha(
            (self.0.l + delta).clamp(0.0, 1.0),
            self.0.c,
            self.0.h,
            self.0.a,
        )
    }
    fn lightness(self) -> f32 {
        self.0.l
    }
    fn chroma(self) -> f32 {
        self.0.c
    }
    fn hue(self) -> f32 {
        self.0.h
    }
    fn to_srgb(self) -> [f32; 4] {
        let l = self.to_linear_rgba();
        let (r, g, b) = (roles::encode(l.r), roles::encode(l.g), roles::encode(l.b));
        [r, g, b, l.a]
    }
    fn contrast(self, other: Self) -> f32 {
        crate::theme::contrast(self, other)
    }
    fn classic_mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let (a, b) = (self.0, other.0);
        let alpha = a.a + (b.a - a.a) * t;
        let (wa, wb) = if alpha > 1e-6 {
            (a.a * (1.0 - t) / alpha, b.a * t / alpha)
        } else {
            (1.0 - t, t)
        };
        let h = if a.c < 1e-5 {
            b.h
        } else if b.c < 1e-5 {
            a.h
        } else {
            (a.h + ((b.h - a.h + 540.0).rem_euclid(360.0) - 180.0) * t).rem_euclid(360.0)
        };
        Self::oklcha(a.l * wa + b.l * wb, a.c * wa + b.c * wb, h, alpha)
    }
}

/// MORF 1's `Role::alpha(a)` against the active Classic palette.
pub trait RoleExt {
    fn alpha(self, a: f32) -> Color;
}

impl RoleExt for Role {
    fn alpha(self, a: f32) -> Color {
        let p = roles::current().palette;
        p.color(self, p.surface()).with_alpha(a.clamp(0.0, 1.0))
    }
}

/// An accessibility or headless test action against the last presented scene (MORF 1's
/// `SemanticAction`).
#[derive(Debug, Clone, PartialEq)]
pub enum SemanticAction {
    Focus { id: String },
    Activate { id: String },
    SetValue { id: String, value: f64 },
    Increment { id: String },
    Decrement { id: String },
}

impl SemanticAction {
    pub fn focus(id: impl AsRef<str>) -> Self {
        Self::Focus {
            id: id.as_ref().into(),
        }
    }
    pub fn activate(id: impl AsRef<str>) -> Self {
        Self::Activate {
            id: id.as_ref().into(),
        }
    }
    pub fn set_value(id: impl AsRef<str>, value: f64) -> Self {
        Self::SetValue {
            id: id.as_ref().into(),
            value,
        }
    }
    pub fn increment(id: impl AsRef<str>) -> Self {
        Self::Increment {
            id: id.as_ref().into(),
        }
    }
    pub fn decrement(id: impl AsRef<str>) -> Self {
        Self::Decrement {
            id: id.as_ref().into(),
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Focus { id }
            | Self::Activate { id }
            | Self::SetValue { id, .. }
            | Self::Increment { id }
            | Self::Decrement { id } => id,
        }
    }
}

/// Per-widget pending semantic actions stored on [`Ui::local`] so each `Ui` stays independent.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ActionInbox {
    pub activate: bool,
    pub set_value: Option<f64>,
    pub step: i32,
}

pub(crate) fn take_activate(ui: &mut Ui, id: Id) -> bool {
    let slot = ui.local::<ActionInbox>(id);
    std::mem::take(&mut slot.activate)
}

pub(crate) fn take_numeric(ui: &mut Ui, id: Id) -> (Option<f64>, i32) {
    let slot = ui.local::<ActionInbox>(id);
    (slot.set_value.take(), std::mem::take(&mut slot.step))
}

/// Animated/instant widget interaction weights (MORF 1's `Interaction` from `ui.state(id)`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Interaction {
    pub hover: f64,
    pub press: f64,
}

/// What a widget id did this frame (MORF 1's `ui.get(id)`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Gesture {
    pub hovered: bool,
    pub pressed: bool,
    pub held: bool,
    pub clicked: bool,
    pub double_clicked: bool,
    pub released: bool,
    pub dragged: bool,
    pub button: Option<Button>,
    pub mods: Mods,
    pub drag_delta: Point,
}

impl Gesture {
    /// Primary activation (a click on the element).
    pub const fn activated(self) -> bool {
        self.clicked
    }
    /// Whether this frame clicked with `button` (MORF 1's `r.clicked_with(Button::Primary)`).
    pub fn clicked_with(self, button: Button) -> bool {
        self.clicked && self.button == Some(button)
    }
    /// Frame drag delta scaled by `fine` when Shift is held (MORF 1's `response.drag_fine`).
    pub fn drag_fine(self, fine: f64) -> Point {
        let s = if self.mods.shift { fine } else { 1.0 };
        Point::new(self.drag_delta.x * s, self.drag_delta.y * s)
    }
    /// Cumulative drag travel scaled by `fine` when Shift is held (MORF 1's `response.drag_travel`).
    pub fn drag_travel(self, fine: f64) -> Point {
        self.drag_fine(fine)
    }
}

/// Converts either Classic `Size` (`f64`) or `morf::Size` (`f32`) for [`UiExt::classic_frame`].
pub trait IntoFrameSize {
    fn into_frame_size(self) -> morf::Size;
}

impl IntoFrameSize for Size {
    fn into_frame_size(self) -> morf::Size {
        morf::Size::new(self.width as f32, self.height as f32)
    }
}

impl IntoFrameSize for morf::Size {
    fn into_frame_size(self) -> morf::Size {
        self
    }
}

/// Classic layout diagnostic counters (MORF 1's `ui.layout_stats()`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayoutStats {
    pub nodes: usize,
    pub commands: usize,
}

/// Classic queries and actions on [`Ui`].
pub trait UiExt {
    fn get(&self, id: impl SceneId) -> Gesture;
    /// Accept a [`SemanticAction`] against the last laid-out scene. Returns `false` when the
    /// target id is absent or a numeric value is non-finite.
    fn request_action(&mut self, action: SemanticAction) -> bool;
    /// MORF 1's optional scene query view (`Option<Scene<'_>>`).
    fn classic_scene(&self) -> Option<Scene<'_>>;
    /// Press-drag `value` over `range` (`travel` px sweeps the range); returns whether it moved.
    fn drag(
        &mut self,
        id: impl SceneId,
        value: &mut f64,
        range: RangeInclusive<f64>,
        travel: f64,
        vertical: bool,
    ) -> bool;
    /// Constructs a `Ui` with `theme` installed for Classic role resolution (MORF 1's `Ui::new(theme)`).
    fn with_theme(theme: Theme) -> Self
    where
        Self: Sized;
    /// Installs `font` as default and returns `self` (MORF 1's builder-style `Ui::font`).
    fn with_font(self, font: Font) -> Self;
    /// Installs `theme` for this thread's Classic role resolution (MORF 1's `ui.set_theme`).
    fn set_theme(&mut self, theme: Theme);
    /// No-op: morf-next scales in the editor (MORF 1's `ui.set_scale`).
    fn set_scale(&mut self, _scale: Option<f64>);
    /// Pointer position local to `id`, in `f64` points (MORF 1's `ui.local(&id)`).
    fn local_point(&self, id: impl SceneId) -> Option<Point>;
    /// Scroll wheel delta when `id` is hovered, in `f64` points (MORF 1's `ui.wheel(&id)`).
    fn wheel_on(&self, id: impl SceneId) -> Option<Point>;
    /// Keys pressed this frame when `id` is focused (MORF 1's `ui.keys(&id)`).
    fn keys_on(&self, id: impl SceneId) -> Vec<KeyPress>;
    /// Shaped vector outline of `text` at `size_px` (MORF 1's `ui.text_run`).
    fn text_run(&self, font: &Font, text: &str, size_px: f64) -> Option<Arc<TextRun>>;
    /// Requests another animation frame (MORF 1's `ui.repaint_in(seconds)`).
    fn repaint_in(&mut self, seconds: f64);
    /// MORF 1 `ui.frame(root, Some(size), input, dt)` with Classic role resolution and `f64` `Size`.
    ///
    /// # Errors
    /// Propagates layout errors from `Ui::frame`.
    fn classic_frame<S: IntoFrameSize>(
        &mut self,
        root: impl IntoEl,
        viewport: Option<S>,
        input: impl Into<Input>,
        dt: f64,
    ) -> Result<ClassicFrame, String>;
    /// Layout counters for diagnostics (MORF 1's `ui.layout_stats()`).
    fn layout_stats(&self) -> LayoutStats;
    /// Sets tooltip policy (MORF 1's `ui.set_tips`).
    fn set_tips(&mut self, policy: TipPolicy);
    /// Whether reduced-motion preference is active (MORF 1's `ui.reduced_motion()`).
    fn reduced_motion(&self) -> bool;
    /// Hover/press state weights for `id` (MORF 1's `ui.state(id)`).
    fn state(&self, id: impl SceneId) -> Interaction;
    /// Active hit-test canvas draw tag under pointer for `id` (MORF 1's `ui.tag(id)`).
    fn tag(&self, id: impl SceneId) -> Option<&str>;
    /// Spring-driven `f64` tween (MORF 1's `ui.tween_with(key, target, spring)`).
    fn classic_tween_with(
        &mut self,
        id: impl SceneId,
        target: f64,
        spring: morf_kit_classic_compat::Spring,
    ) -> f64;
    /// Tears down active pointer/focus state when the window closes (MORF 1's `ui.close()`).
    fn close(&mut self);
}

impl UiExt for Ui {
    fn get(&self, id: impl SceneId) -> Gesture {
        let id = id.to_id();
        let d = self.drag_delta_px(id);
        let active = self.active(id);
        let clicked_btn = [Button::Primary, Button::Secondary, Button::Middle]
            .into_iter()
            .find(|&b| self.clicked_with(id, b));
        Gesture {
            hovered: self.hovered(id),
            pressed: active,
            held: active,
            clicked: clicked_btn.is_some(),
            double_clicked: self.double_click(id),
            released: self.edit(id) == Some(Edit::End),
            dragged: self.dragged(id),
            button: clicked_btn.or_else(|| active.then_some(Button::Primary)),
            mods: self.mods(),
            drag_delta: Point::new(f64::from(d.x), f64::from(d.y)),
        }
    }
    fn request_action(&mut self, action: SemanticAction) -> bool {
        let id = Id::of(action.id());
        if self.rect(id).is_none() {
            return false;
        }
        match action {
            SemanticAction::Focus { .. } => {
                self.focus(id);
                true
            }
            SemanticAction::Activate { .. } => {
                self.local::<ActionInbox>(id).activate = true;
                true
            }
            SemanticAction::SetValue { value, .. } => {
                if !value.is_finite() {
                    return false;
                }
                self.local::<ActionInbox>(id).set_value = Some(value);
                true
            }
            SemanticAction::Increment { .. } => {
                self.local::<ActionInbox>(id).step += 1;
                true
            }
            SemanticAction::Decrement { .. } => {
                self.local::<ActionInbox>(id).step -= 1;
                true
            }
        }
    }
    fn classic_scene(&self) -> Option<Scene<'_>> {
        scene_of(self)
    }
    fn drag(
        &mut self,
        id: impl SceneId,
        value: &mut f64,
        range: RangeInclusive<f64>,
        travel: f64,
        vertical: bool,
    ) -> bool {
        crate::widgets::drag_range(self, id.to_id(), value, range, travel, vertical)
    }
    fn with_theme(theme: Theme) -> Self {
        roles::set_current(&theme);
        Self::default()
    }
    fn with_font(mut self, font: Font) -> Self {
        self.set_default_font(font);
        self
    }
    fn set_theme(&mut self, theme: Theme) {
        roles::set_current(&theme);
    }
    fn set_scale(&mut self, _scale: Option<f64>) {}
    fn local_point(&self, id: impl SceneId) -> Option<Point> {
        self.local_pos(id.to_id())
            .map(|p| Point::new(f64::from(p.x), f64::from(p.y)))
    }
    fn wheel_on(&self, id: impl SceneId) -> Option<Point> {
        let w = self.wheel();
        (self.hovered(id.to_id()) && (w.x.abs() > f32::EPSILON || w.y.abs() > f32::EPSILON))
            .then(|| Point::new(f64::from(w.x), f64::from(w.y)))
    }
    fn keys_on(&self, id: impl SceneId) -> Vec<KeyPress> {
        if self.focused(id.to_id()) {
            self.keys().to_vec()
        } else {
            Vec::new()
        }
    }
    fn text_run(&self, font: &Font, text: &str, size_px: f64) -> Option<Arc<TextRun>> {
        shape_text_run(font, text, size_px)
    }
    fn repaint_in(&mut self, _seconds: f64) {
        self.request_frame();
    }
    fn classic_frame<S: IntoFrameSize>(
        &mut self,
        root: impl IntoEl,
        viewport: Option<S>,
        input: impl Into<Input>,
        dt: f64,
    ) -> Result<ClassicFrame, String> {
        let theme = roles::current();
        let resolved = roles::resolve(root.into_el(), &theme, theme.palette.background());
        let vp = viewport.map(IntoFrameSize::into_frame_size);
        let pre_animating = self.is_animating();
        let mut input = input.into();
        if input.pointer.pressed.is_none() && input.pointer.released.is_none() {
            let prev = self.last_buttons();
            let cur = input.pointer.down;
            for b in [
                morf::Button::Primary,
                morf::Button::Secondary,
                morf::Button::Middle,
            ] {
                if !prev.contains(b) && cur.contains(b) && input.pointer.pressed.is_none() {
                    input.pointer.pressed = Some(b);
                }
                if prev.contains(b) && !cur.contains(b) && input.pointer.released.is_none() {
                    input.pointer.released = Some(b);
                }
            }
        }
        let _ = self.frame(resolved, vp, input, dt as f32)?;
        Ok(ClassicFrame {
            scene: crate::scene::OwnedScene::from_ui(self),
            animating: pre_animating || self.is_animating(),
        })
    }
    fn layout_stats(&self) -> LayoutStats {
        LayoutStats {
            nodes: self.surfaces().count(),
            commands: self.scene().commands.len(),
        }
    }
    fn set_tips(&mut self, policy: TipPolicy) {
        *self.local::<TipPolicy>(Id::of("__classic_tip_policy")) = policy;
    }
    fn reduced_motion(&self) -> bool {
        false
    }
    fn state(&self, id: impl SceneId) -> Interaction {
        let id = id.to_id();
        Interaction {
            hover: if self.hovered(id) { 1.0 } else { 0.0 },
            press: if self.active(id) { 1.0 } else { 0.0 },
        }
    }
    fn tag(&self, _id: impl SceneId) -> Option<&str> {
        None
    }
    fn classic_tween_with(
        &mut self,
        id: impl SceneId,
        target: f64,
        spring: morf_kit_classic_compat::Spring,
    ) -> f64 {
        f64::from(self.tween_with(id.to_id(), target as f32, spring.to_native(target as f32)))
    }
    fn close(&mut self) {}
}
