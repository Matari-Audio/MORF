//! Everything a Classic editor names, in one glob: `use morf_kit_classic::prelude::*;` stands
//! where MORF 1's `use morf::prelude::*;` stood. Classic spacing, type and widgets shadow the
//! morf-next items of the same name, so this prelude is not used together with morf's.

pub use morf::prelude::{
    A11y, Align, Axis, BorderAlign, BorderRamp, Button, Buttons, Cap, Color, Cursor, Ease, Edit,
    El, ElKind, Fill, Id, IntoEl, Justify, Key, KeyPress, Len, Mods, Padding, Pin, PinAlign,
    PinEdge, PxVal, Radius, Role, Style, TextAlign, TipPolicy, Ui, Vec2, block, col, fits, grid,
    image, pct, row, spacer, stack,
};

pub use morf_kit_classic_compat::{
    ClassicInput as Input, Curve, CurveHandles, CurvePoint, ElPayloadExt, FINE_DRAG, Handle,
    HostScale, ParentWindow, PointerInput, Requests, Shadow, ShadowKind, Spring, State, StateStyle,
    Styled, Tab, walk_el,
};

pub use crate::bridge::{Bridge, widget_id};
pub use crate::canvas::{Draw, Paint, Path, Point, Size, TextRun, canvas};
pub use crate::editor::{Editor as MorfEditor, Font, FontExt, Setup};
pub use crate::ext::{
    Area, ColorExt, ElExt, IdExt, Insets, Interaction, LayoutStats, PinExt, RoleExt,
    SemanticAction, UiExt, Weight,
};
pub use crate::scene::{ClassicFrame, Frame, Layout, Scene, SceneId, Surface, scene};
pub use crate::theme::{Corner, Corners, Mode, Palette, Pigment, Theme};
pub use crate::tokens::{L, M, S, Space, Xl, Xs, body, caption, text, title};
pub use crate::widgets::{
    Control, Domain, ExactEntry, Knob, Levels, Meter, Response, Variant, button, chooser,
    drag_value, icon_button, knob, meter, slider, stepped, text_input, toggle,
};
