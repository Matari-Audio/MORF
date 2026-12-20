//! Headless in-memory window backend for tests and offscreen hosts.

use super::NativeInputQueue;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Debug)]
pub(super) struct HeadlessState {
    pub(super) pixels: Vec<u8>,
    pub(super) wake: Arc<AtomicBool>,
    pub(super) clipboard: Option<String>,
    pub(super) queue: NativeInputQueue,
    pub(super) ime_cursor_rect: Option<crate::LogicalRect>,
    pub(super) outbound_drags: Vec<(Vec<std::path::PathBuf>, Option<crate::dnd::DragPreview>)>,
    pub(super) work_area: Option<(i32, i32, u32, u32)>,
    pub(super) caps: crate::WindowCaps,
    pub(super) title: String,
    pub(super) visible: bool,
    pub(super) focused: bool,
    pub(super) backdrop: crate::Backdrop,
    pub(super) last_stamp: (u32, u32),
    pub(super) scale: f64,
    pub(super) dock: Option<crate::shell::DockOptions>,
    pub(super) dock_reserved: bool,
    pub(super) dock_work_area: (i32, i32, u32, u32),
    pub(super) surface_ready: bool,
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
            wake: Arc::new(AtomicBool::new(false)),
            clipboard: None,
            queue: NativeInputQueue::new(),
            ime_cursor_rect: None,
            outbound_drags: Vec::new(),
            work_area,
            caps,
            title: title.to_owned(),
            visible: true,
            focused: focus,
            backdrop,
            last_stamp: (0, 0),
            scale: 1.0,
            dock: None,
            dock_reserved: false,
            dock_work_area: work_area.unwrap_or((
                0,
                0,
                crate::FALLBACK_WORK_AREA.0,
                crate::FALLBACK_WORK_AREA.1,
            )),
            surface_ready: true,
        }
    }
}
