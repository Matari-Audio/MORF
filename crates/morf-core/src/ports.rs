//! Hexagonal port traits defining strict architectural boundaries.
//!
//! `morf-core` never depends on a GPU API, windowing library, or text engine.
//! Adapters (`morf-gpu`) implement these ports.

use crate::geom::{Rect, Size};

/// 8-byte generational node handle for accessibility diffs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId {
    pub index: u32,
    pub generation: u32,
}

impl Default for NodeId {
    #[inline]
    fn default() -> Self {
        Self::INVALID
    }
}

impl NodeId {
    pub const INVALID: Self = Self {
        index: u32::MAX,
        generation: 0,
    };

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.index != u32::MAX
    }
}

/// Accessibility role emitted to [`AccessPort`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum A11yRole {
    #[default]
    Generic,
    Group,
    Button,
    Slider,
    Switch,
    Label,
    Dialog,
    Menu,
    Meter,
}

/// Opaque surface identifier (main window, DAW child view, OS popover, or dock tear-off).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SurfaceId(pub u32);

/// Native OS surface classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSurfaceKind {
    /// Standalone top-level window (`NSWindow`, Win32 `WS_OVERLAPPEDWINDOW`, Wayland `xdg_toplevel`).
    TopLevel,
    /// Embedded DAW plugin child view (`NSView`, Win32 `WS_CHILD`, Wayland `wl_subsurface` / X11 child).
    DawChild,
    /// Escaping OS popover (`NSPanel`, Win32 `WS_POPUP | WS_EX_NOACTIVATE`, Wayland `xdg_popup`).
    Popover,
    /// Detached dockable floating pane.
    DockFloating,
}

/// Configuration for creating a native OS surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceConfig {
    pub kind: NativeSurfaceKind,
    pub size: Size,
    pub min_size: Size,
    pub scale: f32,
    pub vsync_display_link: bool,
}

/// Placement policy for an OS-level escaping popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopoverPlacement {
    BelowStart,
    AboveStart,
    RightStart,
    LeftStart,
}

/// Specification for spawning an OS-level popover that can escape plugin bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PopoverSpec {
    pub parent: SurfaceId,
    pub anchor_rect: Rect,
    pub preferred_size: Size,
    pub placement: PopoverPlacement,
    pub flip_on_overflow: bool,
}

/// Frame damage summary handed to [`RenderPort`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "tiles stay inline so per-frame damage never allocates"
)]
pub enum FrameDamage {
    /// Zero pixels changed; submit nothing to the GPU.
    None,
    /// Up to 16 disjoint dirty rectangles in physical device pixels.
    Tiles { rects: [[u32; 4]; 16], len: usize },
    /// Full redraw (resize, theme switch, or >50% damaged area).
    Full,
}

impl FrameDamage {
    pub const MAX_TILES: usize = 16;

    pub fn from_tiles(tiles: &[[u32; 4]]) -> Result<Self, &'static str> {
        if tiles.is_empty() {
            return Ok(Self::None);
        }
        if tiles.len() > Self::MAX_TILES {
            return Err("exceeded maximum of 16 dirty tiles");
        }
        let mut rects = [[0u32; 4]; Self::MAX_TILES];
        for (dst, &rect) in rects.iter_mut().zip(tiles.iter()) {
            if rect[2] == 0 || rect[3] == 0 {
                return Err("dirty tile width and height must be non-zero");
            }
            *dst = rect;
        }
        Ok(Self::Tiles {
            rects,
            len: tiles.len(),
        })
    }

    /// Bounding box `[x0, y0, x1 - x0, y1 - y0]` covering all tiles when `len > 1`, else `None`.
    #[must_use]
    pub fn merged_bbox(&self) -> Option<[u32; 4]> {
        let Self::Tiles { rects, len } = self else {
            return None;
        };
        if *len <= 1 {
            return None;
        }
        let b = rects[..*len]
            .iter()
            .fold([u32::MAX, u32::MAX, 0, 0], |b, &[x, y, w, h]| {
                [
                    b[0].min(x),
                    b[1].min(y),
                    b[2].max(x.saturating_add(w)),
                    b[3].max(y.saturating_add(h)),
                ]
            });
        Some([b[0], b[1], b[2] - b[0], b[3] - b[1]])
    }
}

/// Hexagonal port for GPU or CPU software rendering backends.
pub trait RenderPort {
    type Error;

    fn resize(&mut self, width_px: u32, height_px: u32) -> Result<(), Self::Error>;
    fn submit(&mut self, damage: &FrameDamage) -> Result<(), Self::Error>;
    fn submitted_frames(&self) -> u64;
    fn skipped_frames(&self) -> u64;
}

/// Hexagonal port for OS windowing, DAW child views, and escaping popovers.
pub trait SurfacePort {
    type Error;

    fn create_surface(&mut self, config: SurfaceConfig) -> Result<SurfaceId, Self::Error>;
    fn spawn_popover(&mut self, spec: PopoverSpec) -> Result<SurfaceId, Self::Error>;
    fn close_surface(&mut self, id: SurfaceId) -> Result<(), Self::Error>;
    fn request_frame(&mut self, id: SurfaceId);
    fn set_cursor(&mut self, id: SurfaceId, cursor: &'static str);
}

/// Measured text metrics returned by [`TextPort`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextMeasure {
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
}

/// Hexagonal port for font shaping and measurement.
pub trait TextPort {
    fn measure(&self, text: &str, font_px: f32, max_width: Option<f32>) -> TextMeasure;
}

/// Incremental accessibility node update keyed by stable generational [`NodeId`].
#[derive(Debug, Clone, PartialEq)]
pub struct AccessNodeDiff {
    pub node: NodeId,
    pub role: A11yRole,
    pub bounds: Rect,
    pub disabled: bool,
    pub value: Option<f32>,
}

/// Hexagonal port for native accessibility providers (AccessKit).
pub trait AccessPort {
    /// Uses Rust 1.100's stabilized never type `!` for infallible adapters.
    type Error;

    fn push_updates(&mut self, diffs: &[AccessNodeDiff]) -> Result<(), Self::Error>;
}

/// Built-in infallible no-op accessibility adapter demonstrating Rust 1.100 stable `!`.
#[derive(Debug, Default)]
pub struct NullAccessPort;

impl AccessPort for NullAccessPort {
    type Error = !;

    fn push_updates(&mut self, _diffs: &[AccessNodeDiff]) -> Result<(), !> {
        Ok(())
    }
}
