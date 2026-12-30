//! Headless in-memory window backend for tests and offscreen hosts.

use super::{EmbeddedWakeCallback, NativeInputQueue};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Debug)]
pub(super) struct HeadlessState {
    pub(super) pixels: Vec<u8>,
    pub(super) pixels_size: (u32, u32),
    pub(super) damage_tracker: super::CpuSlotDamageTracker<1>,
    pub(super) last_present_damage: Option<Vec<[u32; 4]>>,
    pub(super) last_alpha_mode: super::CpuAlphaMode,
    pub(super) refresh_hz: f64,
    pub(super) wake: Arc<AtomicBool>,
    pub(super) clipboard: Option<String>,
    pub(super) clipboard_set_override: Option<bool>,
    pub(super) pending_clipboard_rx:
        std::sync::Mutex<std::collections::VecDeque<super::ClipboardJob>>,
    pub(super) clipboard_image: morf_core::ClipboardImageOutcome,
    pub(super) pending_clipboard_image_rx:
        std::sync::Mutex<std::collections::VecDeque<super::ClipboardImageJob>>,
    pub(super) queue: NativeInputQueue,
    pub(super) ime_cursor_rect: Option<crate::LogicalRect>,
    pub(super) outbound_drags: Vec<(Vec<std::path::PathBuf>, Option<crate::dnd::DragPreview>)>,
    pub(super) work_area: Option<(i32, i32, u32, u32)>,
    pub(super) caps: crate::WindowCaps,
    pub(super) title: String,
    pub(super) visible: bool,
    pub(super) focused: bool,
    pub(super) focus_request_override: Option<bool>,
    pub(super) focus_request_count: usize,
    pub(super) backdrop: crate::Backdrop,
    pub(super) last_stamp: (u32, u32),
    pub(super) scale: super::ScaleState,
    pub(super) dock: Option<crate::shell::DockOptions>,
    pub(super) dock_reserved: bool,
    pub(super) dock_work_area: (i32, i32, u32, u32),
    pub(super) surface_ready: bool,
    pub(super) embedded_wake: Option<EmbeddedWakeCallback>,
    pub(super) embedded_wake_active: bool,
    pub(super) embedded_wake_delay: Option<std::time::Duration>,
    pub(super) bg_color: Option<[u8; 4]>,
    pub(super) last_gpu_prepare_size: Option<(u32, u32)>,
    pub(super) cpu_present_deferred: bool,
    pub(super) present_error: bool,
    pub(super) first_frame_shown: bool,
    pub(super) visibility_snapshot: Option<super::WindowVisibilitySnapshot>,
    #[cfg(target_os = "linux")]
    pub(super) event_fd_override: Option<i32>,
}

impl HeadlessState {
    pub(super) fn new(
        w: u32,
        h: u32,
        title: &str,
        backdrop: crate::Backdrop,
        focus: bool,
        work_area: Option<(i32, i32, u32, u32)>,
        caps: crate::WindowCaps,
    ) -> Self {
        Self {
            pixels: vec![0; (w as usize).saturating_mul(h as usize).saturating_mul(4)],
            pixels_size: (0, 0),
            damage_tracker: super::CpuSlotDamageTracker::new(),
            last_present_damage: None,
            last_alpha_mode: super::CpuAlphaMode::Straight,
            refresh_hz: 60.0,
            wake: Arc::new(AtomicBool::new(false)),
            clipboard: None,
            clipboard_set_override: None,
            pending_clipboard_rx: std::sync::Mutex::new(std::collections::VecDeque::new()),
            clipboard_image: morf_core::ClipboardImageOutcome::Empty,
            pending_clipboard_image_rx: std::sync::Mutex::new(std::collections::VecDeque::new()),
            queue: NativeInputQueue::new(),
            ime_cursor_rect: None,
            outbound_drags: Vec::new(),
            work_area,
            caps,
            title: title.to_owned(),
            visible: true,
            focused: focus,
            focus_request_override: None,
            focus_request_count: 0,
            backdrop,
            last_stamp: (0, 0),
            scale: super::ScaleState::new(1.0),
            dock: None,
            dock_reserved: false,
            dock_work_area: work_area.unwrap_or((
                0,
                0,
                crate::FALLBACK_WORK_AREA.0,
                crate::FALLBACK_WORK_AREA.1,
            )),
            surface_ready: true,
            embedded_wake: None,
            embedded_wake_active: false,
            embedded_wake_delay: None,
            bg_color: None,
            last_gpu_prepare_size: None,
            cpu_present_deferred: false,
            present_error: false,
            first_frame_shown: false,
            visibility_snapshot: None,
            #[cfg(target_os = "linux")]
            event_fd_override: None,
        }
    }
}
