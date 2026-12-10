//! **Migration layer for `tools/morf-port` (not a permanent runtime API).**
//!
//! This crate bridges MORF 1 types so `tools/morf-port` can migrate existing editors mechanically
//! without hand-rewriting cold-path helpers on day one. Once a plugin has ported and passes its
//! look-gate, migrate each module to its native `morf-next` / `morf-kit` replacement (documented
//! per symbol in `tools/morf-port/symbols.toml`) and drop this dependency:
//!
//! - [`vello`]: headless capture/screenshot shims (`software::rgba8`, `vello_cpu`) backed by
//!   `morf::SoftwareRenderer`. **Strictly off the live frame path** (capture and screenshot tools
//!   only — never CPU-raster→GPU upload; live windows render directly via `moose_morf::MorfEditor`
//!   on Vulkan/Metal/D3D12). Native replacement: `morf::SoftwareRenderer` / `Editor::screenshot`.
//! - [`curve`]: pure-math piecewise-cubic Bézier curve (`Curve`, `CurvePoint`, `CurveHandles`,
//!   `Handle`). Native replacement: `morf::motion::curve` or plugin-local DSP transfer model.
//! - [`scene_v1`]: `El` tree-walk (`ElPayloadExt`, `walk_el`), `StateStyle`, `Styled`, `Tab`,
//!   `Shadow`. Native replacement: direct `morf::El` builders, `El::shadows`, `El::disabled`.
//! - [`host`]: `Requests`, `HostScale`, `Shared`, `lock`, `wayland::FloatingWindow`,
//!   `baseview::{Window, ThreadedWindow}` (backed by `moose_morf::PluginEditor`), `dialog`,
//!   `audit`, `geometry`. Native replacement: `moose_morf::PluginEditor` & `EditorWindows`.

pub mod curve;
pub mod host;
pub mod scene_v1;
pub mod theme;
pub mod vello;

pub use curve::{CubicSegment, Curve, CurveHandles, CurvePoint, Handle};
pub use host::{
    ClassicInput, FINE_DRAG, HitBounds, HostScale, ParentWindow, Point, PointerInput, Requests,
    Shared, Size, Spring, View, audit, baseview, dialog, geometry, input, lock, open,
    open_threaded, wayland,
};
pub use scene_v1::{
    Content, ElPayloadExt, Element, PayloadMut, PayloadRef, Shadow, ShadowKind, State, StateSink,
    StateStyle, Styled, Tab, walk_el,
};
pub use vello::AsResolvedScene;
