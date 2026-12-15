//! Classic scene frame lookups over morf-next's [`Ui`] layout rects.
//!
//! MORF 1 exposed `ui.scene() -> Option<&ResolvedScene>` with `.layout.frame(id)` and
//! `.surface(id).frame`. In morf-next, `Ui::scene()` returns `&ResolvedScene` (paint commands
//! only) while laid-out element rects live on `Ui::rect(id)`. [`scene`] bridges those two
//! without adding state to core.

use morf::PaintCmd;
use morf::prelude::{Id, Rect, Ui};

use crate::canvas::{Point, Size};

/// Anything MORF 1 passed to `scene.surface(...)` or `scene.layout.frame(...)` (`&str`, `String`, `Id`, `&Id`).
pub trait SceneId {
    fn to_id(self) -> Id;
}

impl SceneId for Id {
    fn to_id(self) -> Id {
        self
    }
}
impl SceneId for &Id {
    fn to_id(self) -> Id {
        *self
    }
}
macro_rules! impl_str_scene_id {
    ($($t:ty),*) => { $(impl SceneId for $t { fn to_id(self) -> Id { Id::of(self.as_ref()) } })* };
}
impl_str_scene_id!(&str, String, &String);

/// A laid-out element's bounds in logical points (MORF 1's `Rect` / `Frame` shape).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub size: Size,
}

impl Frame {
    pub fn from_rect(r: Rect) -> Self {
        Self {
            x: f64::from(r.x),
            y: f64::from(r.y),
            size: Size {
                width: f64::from(r.w),
                height: f64::from(r.h),
            },
        }
    }
    pub const fn left(self) -> f64 {
        self.x
    }
    pub const fn top(self) -> f64 {
        self.y
    }
    pub fn right(self) -> f64 {
        self.x + self.size.width
    }
    pub fn bottom(self) -> f64 {
        self.y + self.size.height
    }
    pub const fn origin(self) -> Point {
        Point::new(self.x, self.y)
    }
    pub const fn width(self) -> f64 {
        self.size.width
    }
    pub const fn height(self) -> f64 {
        self.size.height
    }
    pub fn center(self) -> Point {
        Point::new(
            self.x + self.size.width * 0.5,
            self.y + self.size.height * 0.5,
        )
    }
    pub fn contains(self, p: Point) -> bool {
        p.x >= self.x
            && p.x <= self.x + self.size.width
            && p.y >= self.y
            && p.y <= self.y + self.size.height
    }
}

impl morf_kit_classic_compat::HitBounds for Frame {
    fn hit_bounds(&self) -> [f64; 4] {
        [self.x, self.y, self.right(), self.bottom()]
    }
}

/// One named or text element in the last presented scene.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub id: Id,
    pub key: String,
    pub frame: Frame,
    pub focusable: bool,
    pub disabled: bool,
    pub clip: Option<Frame>,
    pub text_value: Option<String>,
}

impl Surface {
    pub fn placed(&self) -> Frame {
        self.frame
    }
    pub fn text_value(&self) -> Option<&str> {
        self.text_value.as_deref()
    }
}

/// Layout-frame lookup table for the last presented scene.
#[derive(Debug, Clone, Copy)]
pub struct Layout<'a> {
    ui: &'a Ui,
}

impl Layout<'_> {
    /// Logical frame of `id` from the last presented frame, if present.
    pub fn frame(&self, id: impl SceneId) -> Option<Frame> {
        self.ui.rect(id.to_id()).map(Frame::from_rect)
    }
}

/// MORF 1's scene-query view over `ui`'s last laid-out frame.
#[derive(Debug, Clone, Copy)]
pub struct Scene<'a> {
    pub layout: Layout<'a>,
    pub paint: &'a [PaintCmd],
    ui: &'a Ui,
}

fn same_rect(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() <= 0.5
        && (a.y - b.y).abs() <= 0.5
        && (a.w - b.w).abs() <= 0.5
        && (a.h - b.h).abs() <= 0.5
}

fn text_at(cmds: &[PaintCmd], r: Rect) -> Option<String> {
    cmds.iter().find_map(|c| match c {
        PaintCmd::Text { rect, text, .. } if same_rect(*rect, r) => Some(text.as_str().to_owned()),
        _ => None,
    })
}

fn mk_surface(
    id: Id,
    r: Rect,
    focusable: bool,
    disabled: bool,
    text_value: Option<String>,
) -> Surface {
    Surface {
        id,
        key: id.as_str().to_owned(),
        frame: Frame::from_rect(r),
        focusable,
        disabled,
        clip: None,
        text_value,
    }
}

fn collect_surfaces(ui: &Ui) -> Vec<Surface> {
    let cmds = &ui.scene().commands;
    let named: Vec<_> = ui.surfaces().collect();
    let mut out: Vec<_> = named
        .iter()
        .map(|&(id, r, f, d)| mk_surface(id, r, f, d, text_at(cmds, r)))
        .collect();
    for cmd in cmds {
        if let PaintCmd::Text { rect, text, .. } = cmd
            && !named.iter().any(|&(_, r, _, _)| same_rect(*rect, r))
        {
            out.push(Surface {
                id: Id::of(""),
                key: String::new(),
                frame: Frame::from_rect(*rect),
                focusable: false,
                disabled: false,
                clip: None,
                text_value: Some(text.as_str().to_owned()),
            });
        }
    }
    out
}

impl<'a> Scene<'a> {
    /// Named surface `id` from the last presented frame, if present.
    pub fn surface(&self, id: impl SceneId) -> Option<Surface> {
        let id = id.to_id();
        self.ui.rect(id).map(|r| {
            let (f, d) = self
                .ui
                .surfaces()
                .find(|(sid, ..)| *sid == id)
                .map_or((false, false), |(_, _, f, d)| (f, d));
            mk_surface(id, r, f, d, text_at(self.paint, r))
        })
    }
    /// Every named or text surface laid out in the last presented frame.
    pub fn surfaces(&self) -> impl Iterator<Item = Surface> + '_ {
        collect_surfaces(self.ui).into_iter()
    }
    /// The underlying morf-next paint scene.
    pub fn resolved(&self) -> &'a morf::ResolvedScene {
        self.ui.scene()
    }
}

impl morf_kit_classic_compat::AsResolvedScene for Scene<'_> {
    fn as_resolved_scene(&self) -> &morf::ResolvedScene {
        self.ui.scene()
    }
}

/// Owned layout-frame table held by [`OwnedScene`].
#[derive(Debug, Clone, Default)]
pub struct OwnedLayout {
    surfaces: Vec<Surface>,
}
impl OwnedLayout {
    pub fn frame(&self, id: impl SceneId) -> Option<Frame> {
        let id = id.to_id();
        self.surfaces.iter().find(|s| s.id == id).map(|s| s.frame)
    }
}

/// Owned snapshot of a presented frame returned inside [`ClassicFrame`] (headless/capture paths).
#[derive(Debug, Clone, Default)]
pub struct OwnedScene {
    pub layout: OwnedLayout,
    pub resolved: morf::ResolvedScene,
}
impl OwnedScene {
    pub fn from_ui(ui: &Ui) -> Self {
        Self {
            layout: OwnedLayout {
                surfaces: collect_surfaces(ui),
            },
            resolved: ui.scene().clone(),
        }
    }
    pub fn surface(&self, id: impl SceneId) -> Option<Surface> {
        let id = id.to_id();
        self.layout.surfaces.iter().find(|s| s.id == id).cloned()
    }
    pub fn surfaces(&self) -> impl Iterator<Item = &Surface> {
        self.layout.surfaces.iter()
    }
    pub fn resolved(&self) -> &morf::ResolvedScene {
        &self.resolved
    }
}

impl morf_kit_classic_compat::AsResolvedScene for OwnedScene {
    fn as_resolved_scene(&self) -> &morf::ResolvedScene {
        &self.resolved
    }
}

/// Result of [`crate::ext::UiExt::classic_frame`], carrying MORF 1's owned `frame.scene` and `animating`.
#[derive(Debug, Clone)]
pub struct ClassicFrame {
    pub scene: OwnedScene,
    pub animating: bool,
}

/// The last presented scene on `ui`, or `None` before the first frame.
pub fn scene(ui: &Ui) -> Option<Scene<'_>> {
    (!ui.scene().commands.is_empty() || ui.surfaces().next().is_some()).then_some(Scene {
        layout: Layout { ui },
        paint: &ui.scene().commands,
        ui,
    })
}
