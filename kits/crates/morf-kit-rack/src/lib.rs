#![forbid(unsafe_code)]
//! `morf-kit-rack`: generic borderless tonal rack and module kit built on MORF 2 and
//! [`morf_kit`].
//!
//! Provides:
//! - [`RackOrder`], [`RackState`], [`RackEdit`], and [`ModuleMeta`]: pure headless rack state
//!   with unique-key ordering, fold/bypass/solo/mute flags, keyboard reorder (`Alt+Arrow`,
//!   `Escape` cancel), and drag-to-reorder transactions routed through
//!   [`morf_kit::behavior::Reorder`] and [`morf_kit::behavior::Edit`].
//! - [`ModuleCard`], [`ModuleAnatomy`], [`ModuleCardIds`], [`ModuleAction`], and [`RailSide`]:
//!   composable borderless tonal module cards with optional left/top identity rail, embedded
//!   well slot, controls region, trailing header slot, and focus-visible rings.
//! - [`AddSlot`] / [`add_slot`]: quiet tonal `+ Add` trigger slot for end-of-rack or
//!   between-module insertion.
//! - [`Rack`], [`RackConfig`], [`RackResponse`], [`RackGroup`], [`GroupState`], and
//!   [`GroupAction`]: horizontal and vertical flow layouts with smooth spring reorder
//!   insertion indicator and wired pointer/keyboard reorder.

mod anatomy;
mod grouped;
mod model;
mod rack;

pub use anatomy::{
    AddSlot, AddSlotResponse, ModuleAction, ModuleAnatomy, ModuleCard, ModuleCardIds,
    ModuleCardResponse, RailSide, add_slot, module_card,
};
pub use grouped::{
    DropTarget, GroupDropGeometry, GroupEntry, GroupedRackEdit, GroupedRackOrder, GroupedRackState,
    MoveCard, resolve_drop_target,
};
pub use model::{ModuleMeta, RackEdit, RackOrder, RackState, ReorderMode, SoloMode};
pub use rack::{
    GroupAction, GroupState, Rack, RackConfig, RackGroup, RackGroupResponse, RackResponse,
    insertion_bar, new_group_drop_zone, rack, rack_group,
};
