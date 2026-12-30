#![deny(unsafe_code)]
//! `morf-os`: Zero-dependency, zero-`winit` desktop windowing, DAW child-view embedding
//! (VST3/CLAP/AU/AAX), floating/docked OS windows, and causal native input/IME/DnD queues.

mod access;
pub mod dnd;
pub mod external;
pub mod floating;
pub mod keys;
#[allow(unsafe_code)]
pub mod native_window;
mod prefs;
pub use access::{AccessAction, AccessError, AccessNode, AccessTree, AtSpiTransport};
pub use keys::{FieldClaim, KeyClaims, PhysicalKey};
pub use prefs::{prefers_high_contrast, prefers_reduced_motion, under_wine};

/// Desktop edge-docking configuration types shared across all OS window backends.
pub mod shell {
    /// Minimum dock strip thickness in logical points (`100..=1024`).
    pub const MIN_DOCK_THICKNESS_PX: u32 = 100;
    /// Maximum dock strip thickness in logical points (`100..=1024`).
    pub const MAX_DOCK_THICKNESS_PX: u32 = 1024;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum DockEdge {
        Top,
        Bottom,
        Left,
        Right,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DockOptions {
        pub edge: DockEdge,
        /// Requested dock strip thickness in logical points (scaled by monitor DPI on physical backends).
        pub thickness_px: u32,
        pub output: Option<String>,
        pub namespace: Option<String>,
    }

    impl DockOptions {
        #[must_use]
        pub fn new(edge: DockEdge, thickness_px: u32, output: Option<String>) -> Self {
            Self {
                edge,
                thickness_px: thickness_px.clamp(MIN_DOCK_THICKNESS_PX, MAX_DOCK_THICKNESS_PX),
                output,
                namespace: None,
            }
        }

        #[must_use]
        pub fn with_namespace(mut self, namespace: impl Into<String>) -> Self {
            self.namespace = Some(namespace.into());
            self
        }
    }
}

pub use floating::{
    Backdrop, FALLBACK_WORK_AREA, FloatingWindowRole, MAX_PLUGIN_WINDOWS, OpenedWindow, Placement,
    PluginWindowEvent, PluginWindows, UserIntent, WindowCaps, WindowId, WindowRefused,
    WindowRequest, clamp_size_to_bounds, resolve_placement,
};
pub use morf_core::{
    ClipboardImage, ClipboardImageDelivery, ClipboardImageFormat, ClipboardImageOutcome,
    ClipboardImageRequest, ClipboardImageRequestId, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES,
    MAX_CLIPBOARD_IMAGE_DIMENSION, MAX_CLIPBOARD_IMAGE_PIXELS,
};
pub use native_window::{
    ClipboardImageJob, ClipboardImagePoll, ClipboardImageResponse, ClipboardJob, ClipboardPoll,
    ClipboardReadResult, ClipboardResponse, CpuAlphaMode, CpuSurfaceAlpha, EmbeddedWakeOutcome,
    MainThreadError, MainThreadPump, MainThreadStep, MainThreadWaker, NamedMutexGuard,
    NativeButton, NativeEvent, NativeImeEvent, NativeInputEvent, NativeInputQueue, NativeKey,
    NativeMods, NativeWindow, ParentWindow, RawSurfaceHandle, ScrollMeta, ScrollPhase,
    TopLevelKind, WaitWake, WakeHandle, WindowError, WindowOpenOptions, WindowResizeLimits,
    WindowVisibilitySnapshot, acquire_named_mutex, dispatch_on_main_thread, dock_outputs,
    is_macos_main_thread, run_on_main_thread,
};
#[cfg(target_os = "linux")]
pub use native_window::{EventFdMux, probe_linux_display_libs};
pub use shell::{DockEdge, DockOptions};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
impl LogicalRect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn right(self) -> f32 {
        self.x + self.width
    }
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }
}

#[derive(Debug, Clone, Default)]
pub struct WakeFlag {
    signaled: Arc<AtomicBool>,
}
impl WakeFlag {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn signal(&self) {
        self.signaled.store(true, Ordering::Release);
    }
    pub fn take(&self) -> bool {
        self.signaled.swap(false, Ordering::AcqRel)
    }
    pub fn is_signaled(&self) -> bool {
        self.signaled.load(Ordering::Acquire)
    }
}
