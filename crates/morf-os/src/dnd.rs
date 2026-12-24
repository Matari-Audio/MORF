#![forbid(unsafe_code)]
//! Hexagonal bidirectional OS Drag-and-Drop (inbound drops + outbound drag-out with preview).

use std::error::Error;
use std::fmt;

pub const DRAG_PREVIEW_SIZE: (u32, u32) = (224, 90);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundDragOutcome {
    Copied,
    Cancelled,
    Rejected,
    Indeterminate,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundDragEvent {
    Started,
    Finished(OutboundDragOutcome),
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn map_dnd_events(
    u: matari_audio_drag_and_drop::Update,
    out: &mut Vec<crate::NativeEvent>,
) {
    use matari_audio_drag_and_drop::{
        LinuxOutcome as L, Outcome as O, PreviewStatus as P, SessionEvent as S,
    };
    for ev in u.events() {
        let mapped = match ev {
            S::OutboundStarted { .. } => OutboundDragEvent::Started,
            S::Preview {
                route,
                status: P::Unavailable { stage, native_code },
                ..
            } => {
                eprintln!(
                    "morf-os outbound drag preview unavailable (route={route:?}, stage={stage:?}, native_code={native_code:?})"
                );
                continue;
            }
            S::OutboundTerminal { outcome, .. } => OutboundDragEvent::Finished(match outcome {
                O::Copied | O::Linux(L::Exported) => OutboundDragOutcome::Copied,
                O::Cancelled | O::Linux(L::Cancelled) => OutboundDragOutcome::Cancelled,
                O::Rejected | O::Linux(L::Rejected(_)) => OutboundDragOutcome::Rejected,
                O::Linux(L::Indeterminate) => OutboundDragOutcome::Indeterminate,
                O::Failed(f) => OutboundDragOutcome::Failed(format!("{f:?}")),
                O::Linux(L::Failed(f)) => OutboundDragOutcome::Failed(format!("{f:?}")),
                _ => OutboundDragOutcome::Indeterminate,
            }),
            _ => continue,
        };
        out.push(crate::NativeEvent::OutboundDrag(mapped));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropData {
    Files(Vec<String>),
    Text(String),
    Custom { mime: String, bytes: Vec<u8> },
}
impl DropData {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Files(p) => p.is_empty(),
            Self::Text(t) => t.is_empty(),
            Self::Custom { mime, bytes } => mime.is_empty() || bytes.is_empty(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DropEffect {
    #[default]
    None,
    Copy,
    Move,
    Link,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InboundDropEvent {
    Enter(DropData),
    Hover { x: f32, y: f32 },
    Leave,
    Drop(DropData),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragPreview {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

impl DragPreview {
    pub fn new(width: u32, height: u32, rgba8: Vec<u8>) -> Result<Self, DragError> {
        let expected = width
            .checked_mul(height)
            .and_then(|px| px.checked_mul(4))
            .and_then(|b| usize::try_from(b).ok());
        if width == 0 || height == 0 || expected != Some(rgba8.len()) {
            return Err(DragError::InvalidPreviewSize);
        }
        Ok(Self {
            width,
            height,
            rgba8,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundDragSpec {
    pub data: DropData,
    pub preview: Option<DragPreview>,
    pub allowed: Vec<DropEffect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragError {
    Busy,
    InvalidPreviewSize,
    EmptyPayload,
}

impl fmt::Display for DragError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl Error for DragError {}

pub trait OutboundDragPort {
    fn start_os_drag(&mut self, spec: &OutboundDragSpec) -> Result<DropEffect, DragError>;
}

#[derive(Debug, Default)]
pub struct DragCoordinator {
    outbound_active: bool,
    last_outbound_effect: Option<DropEffect>,
    inbound_data: Option<DropData>,
    inbound_hover: Option<(f32, f32)>,
    last_drop: Option<DropData>,
}

impl DragCoordinator {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            outbound_active: false,
            last_outbound_effect: None,
            inbound_data: None,
            inbound_hover: None,
            last_drop: None,
        }
    }

    pub fn start_drag(
        &mut self,
        port: &mut impl OutboundDragPort,
        spec: &OutboundDragSpec,
    ) -> Result<DropEffect, DragError> {
        if self.outbound_active {
            return Err(DragError::Busy);
        }
        if spec.data.is_empty() {
            return Err(DragError::EmptyPayload);
        }
        self.outbound_active = true;
        match port.start_os_drag(spec) {
            Ok(effect) => {
                self.last_outbound_effect = Some(effect);
                Ok(effect)
            }
            Err(err) => {
                self.outbound_active = false;
                Err(err)
            }
        }
    }

    pub fn finish_drag(&mut self) -> Option<DropEffect> {
        self.outbound_active = false;
        self.last_outbound_effect.take()
    }
    #[must_use]
    pub const fn is_outbound_active(&self) -> bool {
        self.outbound_active
    }

    pub fn handle_inbound(&mut self, event: InboundDropEvent) {
        match event {
            InboundDropEvent::Enter(data) => {
                self.inbound_data = Some(data);
                self.inbound_hover = None;
            }
            InboundDropEvent::Hover { x, y } => {
                self.inbound_hover = Some((x, y));
            }
            InboundDropEvent::Leave => {
                self.inbound_data = None;
                self.inbound_hover = None;
            }
            InboundDropEvent::Drop(data) => {
                self.inbound_data = None;
                self.inbound_hover = None;
                self.last_drop = Some(data);
            }
        }
    }

    #[must_use]
    pub fn inbound_active(&self) -> Option<&DropData> {
        self.inbound_data.as_ref()
    }
    #[must_use]
    pub const fn inbound_position(&self) -> Option<(f32, f32)> {
        self.inbound_hover
    }
    pub fn take_last_drop(&mut self) -> Option<DropData> {
        self.last_drop.take()
    }
}

#[derive(Debug, Default)]
pub struct HeadlessDragPort {
    pub next_effect: DropEffect,
    pub recorded: Vec<OutboundDragSpec>,
}
impl HeadlessDragPort {
    #[must_use]
    pub const fn new(next_effect: DropEffect) -> Self {
        Self {
            next_effect,
            recorded: Vec::new(),
        }
    }
}
impl OutboundDragPort for HeadlessDragPort {
    fn start_os_drag(&mut self, spec: &OutboundDragSpec) -> Result<DropEffect, DragError> {
        self.recorded.push(spec.clone());
        Ok(self.next_effect)
    }
}

/// Parses an RFC 2483 `text/uri-list` payload into local filesystem paths (`file://` URIs, `%XX` decoded).
#[must_use]
pub fn parse_uri_list(bytes: &[u8]) -> Vec<String> {
    std::str::from_utf8(bytes)
        .into_iter()
        .flat_map(str::lines)
        .filter_map(local_file_uri)
        .collect()
}

fn is_local_file_host(host: &str) -> bool {
    host.is_empty() || host.eq_ignore_ascii_case("localhost") || is_this_machine(host)
}

#[cfg(target_os = "linux")]
fn is_this_machine(host: &str) -> bool {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .is_ok_and(|local| host.eq_ignore_ascii_case(local.trim()))
}

#[cfg(not(target_os = "linux"))]
const fn is_this_machine(_host: &str) -> bool {
    false
}

fn local_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (scheme, mut path) = trimmed.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    if let Some(authority) = path.strip_prefix("//") {
        let (host, _) = authority.split_once('/')?;
        if !is_local_file_host(host) {
            return None;
        }
        path = &authority[host.len()..];
    }
    if !path.starts_with('/') || path.contains(['?', '#']) {
        return None;
    }
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            hex_val(bytes.next()?)? << 4 | hex_val(bytes.next()?)?
        } else {
            byte
        };
        if byte == 0 {
            return None;
        }
        decoded.push(byte);
    }
    String::from_utf8(decoded).ok()
}

#[inline]
const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
