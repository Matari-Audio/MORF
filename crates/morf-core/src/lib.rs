#![cfg_attr(kani, feature(never_type))]
//! `morf-core`: The UI kernel for MORF Next.
//!
//! Zero GPU dependencies, zero OS dependencies, zero `unsafe` code.
//! Provides:
//! - Scale-free 2D geometry (`Rect`, `Size`)
//! - Compile-time widget identity hashing (`WidgetId`, `fnv1a_64`)
//! - Wait-free audio-to-UI telemetry (`AtomicParam`, `TripleBuffer`, `WakeFlag`)
//! - The damage and surface types a GPU backend receives (`FrameDamage`, `SurfaceId`)

pub mod a11y;
pub mod clipboard;
pub mod geom;
pub mod id;
pub mod ports;
pub mod telemetry;

pub use a11y::A11yRole;
pub use clipboard::{
    ClipboardImage, ClipboardImageDelivery, ClipboardImageFormat, ClipboardImageOutcome,
    ClipboardImageRequest, ClipboardImageRequestId, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES,
    MAX_CLIPBOARD_IMAGE_DIMENSION, MAX_CLIPBOARD_IMAGE_PIXELS,
};
pub use geom::{Rect, Size};
pub use id::{WidgetId, fnv1a_64};
pub use ports::{FrameDamage, SurfaceId};
pub use telemetry::{AtomicParam, Consumer, EditBracket, Producer, TripleBuffer, WakeFlag};
