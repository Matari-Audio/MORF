//! MORF 2's Classic tier: the look and the immediate-mode authoring style MORF 1 editors were
//! written in, built from morf-next core and the kit controls.
//!
//! - [`theme`]: the pigment palette (`Pigment`, `Palette`, `Mode`, `Theme`, `Corner`, `Corners`).
//! - [`tokens`]: Classic spacing and type sizes.
//! - [`roles`]: role colours resolved against what lies underneath, as MORF 1 painted them.
//! - [`editor`]: the plugin editor (MORF 1's `MorfEditor`).
//! - [`canvas`]: MORF 1's canvas call shape (`f64` points, role paints).
//! - [`widgets`]: MORF 1's knob, slider, button, toggle, drag_value, stepped and meter.
//! - [`bridge`]: param binding with host gesture bracketing.
//! - [`scene`]: layout frame and surface lookups over `Ui`.
//! - [`ext`]: Classic builder, colour, semantic action and query names.
//!
//! `tools/morf-port` rewrites a MORF 1 editor onto this crate; new editors may use it directly.

pub mod bridge;
pub mod canvas;
pub mod editor;
pub mod ext;
pub mod prelude;
pub mod roles;
pub mod scene;
pub mod tokens;
pub mod widgets;

pub use morf::Buttons;
pub use morf_kit_classic_compat::{
    AsResolvedScene, ClassicInput, CubicSegment, Curve, CurveHandles, CurvePoint, ElPayloadExt,
    FINE_DRAG, Handle, HitBounds, HostScale, ParentWindow, PointerInput, Requests, Shadow,
    ShadowKind, Shared, Spring, State, StateStyle, Styled, Tab, View, audit, curve, dialog,
    geometry, host, lock, scene_v1, theme, vello, walk_el,
};

pub mod input {
    pub use crate::ext::Gesture as Response;
    pub use morf_kit_classic_compat::input::Hit;
}

pub use bridge::{Bridge, widget_id};
pub use canvas::{Draw, Paint, Path, Point, Size, TextRun, canvas};
pub use editor::{Editor, Editor as MorfEditor, Font, FontExt, Setup};
pub use ext::{
    Area, ColorExt, ElExt, Gesture, IdExt, Insets, Interaction, IntoFrameSize, LayoutStats, PinExt,
    RoleExt, SemanticAction, UiExt, Weight,
};
pub use scene::{
    ClassicFrame, Frame, Layout, OwnedLayout, OwnedScene, Scene, SceneId, Surface, scene,
};
pub use theme::{Corner, Corners, Mode, Palette, Pigment, Theme, contrast, luminance, readable_on};
pub use tokens::{L, M, S, Space, Xl, Xs, body, caption, text, title};
pub use widgets::{
    Control, Domain, ExactEntry, Knob, Levels, Meter, Response, Variant, button, chooser,
    drag_value, icon_button, knob, meter, slider, stepped, text_input, toggle,
};
