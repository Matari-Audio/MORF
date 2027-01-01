#![forbid(unsafe_code)]
//! `morf`: Zero-bloat, direct-layout, tree-ordered-paint declarative UI crate.

pub use morf_core as core;
pub use morf_font as font;
pub use morf_geometry as geometry;
pub use morf_gpu as gpu;
pub use morf_interact as interact;
pub use morf_layout as layout;
pub use morf_layout::motion;
pub use morf_os as os;
pub use morf_text as text;
pub use morf_theme as theme;

pub mod compute;
pub(crate) mod damage;
pub(crate) mod draw_hash;
pub mod dsl;
pub mod effect;
pub mod grip;
pub mod host;
pub mod image;
pub mod layout_el;
pub mod renderer;
pub mod runtime;
pub mod shader;
pub mod slot_tree;
#[cfg(feature = "surface-tree")]
pub(crate) mod surface;
pub mod symbols;
pub mod ux;
pub mod viewport;

pub use dsl::{
    A11y, A11yRole, BorderRamp, El, Fit, Font, GridTrack, Id, Image, ImageFilter, ImageFormat,
    ImageStyle, IntoOutline, MemoToken, Outline, ScrollAxis, TextAlign, TextStr, ValueToneMap,
    draw_font, plane_context, text_fmt, text_str,
};
pub use effect::{
    BlendMode, ColorMatrix, Effect, EffectChain, EffectFn, EffectOp, EffectShaderDesc, ShaderEffect,
};
pub use grip::{
    WINDOW_RESIZE_EDGE_THICKNESS, WINDOW_RESIZE_GRIP_SIZE, window_resize_grip,
    window_resize_grip_with_edges,
};
pub use morf_core::{Rect, Size};
pub use morf_geometry::{Border, BorderAlign, DrawFont, DrawFontMetrics, DrawText, DrawTextAlign};
pub use morf_theme::{AccentScope, Color, Corners, Look, Plane, PlaneContext, PlaneRole};
pub use renderer::{
    GroupSpan, KeyedSpan, PaintCmd, Pixmap, ResolvedScene, SoftwareRenderer, fallback_glyph_bits,
};
pub use runtime::{
    AccessNode, Axis, Button, Buttons, Clipboard, ClipboardImage, ClipboardImageDelivery,
    ClipboardImageFormat, ClipboardImageOutcome, ClipboardImageRequest, ClipboardImageRequestId,
    DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES, DEFAULT_DOUBLE_CLICK_MAX_PX, DEFAULT_DOUBLE_CLICK_MAX_SECS,
    DRAG_THRESHOLD, Edit, FileDrag, Frame, FrameStages, HitTarget, Ime, Input, InputState, Key,
    KeyEvent, KeyPress, Mods, MotionPolicy, OutboundDragEvent, OutboundDragOutcome, PhysicalKey,
    PointerInput, PrimaryHitProbe, TipPolicy, Ui, Vec2,
};
pub use shader::{
    ParamField, ShaderCpuOverride, ShaderData, ShaderDesc, ShaderFill, ShaderInput, ShaderParams,
    ShaderResources, shader_params_match,
};
pub use slot_tree::{DirtyFlags, SlotId, SlotKey, SlotStats};
#[cfg(feature = "surface-tree")]
pub use surface::SurfaceNode;
pub use viewport::{HostBounds, ResolvedViewport, ViewportState};

/// What a view needs to compose an interface (`use morf::prelude::*;`).
///
/// Drawing by hand, vector paths and renderer internals live in [`raw`].
pub mod prelude {
    pub use crate::dsl::{
        A11y, A11yRole, Align, BorderRamp, Color, Corners, Cursor, El, ElKind, Fill, Fit, Font,
        GridTrack, Id, Image, ImageFilter, ImageStyle, IntoEl, IntoOutline, IntoPin, Justify, L,
        Len, M, Outline, Padding, Pin, PinAlign, PinAnchor, PinEdge, PxVal, Radius, Role, S,
        ScrollAxis, SpacingToken, Style, TextAlign, TextStr, XL, XS, Xl, Xs, bar, block, body,
        caption, clamp_len, col, cq, divider_hairline, fits, grid, icon, icon_glyph, image, pct,
        row, spacer, stack, text, text_fmt, text_str, title,
    };
    pub use crate::effect::{BlendMode, ColorMatrix, Effect, EffectChain, ShaderEffect};
    pub use crate::grip::{
        WINDOW_RESIZE_EDGE_THICKNESS, WINDOW_RESIZE_GRIP_SIZE, window_resize_grip,
        window_resize_grip_with_edges,
    };
    pub use crate::host::{Driver, Shared, View, lock};
    pub use crate::runtime::{
        Axis, Button, Buttons, Clipboard, ClipboardImage, ClipboardImageDelivery,
        ClipboardImageFormat, ClipboardImageOutcome, ClipboardImageRequest,
        ClipboardImageRequestId, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES, DRAG_THRESHOLD, Edit,
        FINE_DRAG, FileDrag, Frame, Ime, Input, Key, KeyEvent, KeyPress, Mods, MotionPolicy,
        OutboundDragEvent, OutboundDragOutcome, PhysicalKey, PointerInput, TipPolicy, Ui, Vec2,
        dialog, popover,
    };
    pub use crate::symbols as sym;
    pub use crate::ux::{
        AudioValueParser, DEFAULT_TOOLTIP_DELAY_SECS, TooltipController, WARM_WINDOW_SECS,
        parse_audio_value,
    };
    pub use crate::viewport::{HostBounds, ResolvedViewport, ViewportState};
    pub use crate::{col, fits, grid, row, stack};
    pub use morf_core::{Rect, Size};
    pub use morf_geometry::vector::{Border, BorderAlign};
    pub use morf_layout::motion::{Ease, Spring, Tween};
    pub use morf_theme::{AccentScope, Look, PlaneRole, Theme};
}

/// Drawing by hand: canvases, paths, paints, SVG and the renderer behind them.
///
/// Component crates import this. An editor that needs it is missing a component.
pub mod raw {
    pub use crate::dsl::{
        CanvasContent, CanvasKey, Focus, MemoToken, canvas, canvas_keyed, canvas_sized, canvas_unit,
    };
    pub use crate::renderer::{PaintCmd, Pixmap, ResolvedScene, SoftwareRenderer};
    pub use crate::shader::{ShaderData, ShaderResources};
    pub use crate::slot_tree::{DirtyFlags, SlotId, SlotKey, SlotStats};
    pub use morf_geometry::svg::{
        SvgDocument, SvgError, SvgShape, parse_svg_color, parse_svg_path_data,
    };
    pub use morf_geometry::vector::{
        CanvasCache, Cap, ColorStop, ColorStops, Draw, FillRule, Gradient, Join, Paint, Path,
        StrokeStyle,
    };
    pub use morf_gpu::compositor::{LinearFramebuffer, linear_to_srgb};
}
