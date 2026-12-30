use super::dnd_outbound::spawn_fd_writer;
use super::linux_sys::{POLLIN, PollFd, Ptr, dlclose, dlopen, poll, x11_keysym};
use super::wayland::{
    WL_MARSHAL_FLAG_DESTROY as DESTROY, WlInputState, WlMarshalFlagsFn, protocol_interface,
};
use super::{NativeCursor, NativeEvent, NativeImeEvent, NativeInputQueue, NativeKey, NativeMods};
use crate::dnd::{DropData, InboundDropEvent, parse_uri_list};
use rustix::event::epoll;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};

fn shape(cursor: NativeCursor) -> (Shape, &'static CStr, &'static CStr) {
    use NativeCursor::*;
    match cursor {
        Default => (Shape::Default, c"default", c"left_ptr"),
        Pointer => (Shape::Pointer, c"pointer", c"hand2"),
        Text => (Shape::Text, c"text", c"xterm"),
        Grab => (Shape::Grab, c"grab", c"openhand"),
        Grabbing => (Shape::Grabbing, c"grabbing", c"closedhand"),
        EwResize => (Shape::EwResize, c"ew-resize", c"sb_h_double_arrow"),
        NsResize => (Shape::NsResize, c"ns-resize", c"sb_v_double_arrow"),
        NwseResize => (Shape::NwseResize, c"nwse-resize", c"bd_double_arrow"),
        NeswResize => (Shape::NeswResize, c"nesw-resize", c"fd_double_arrow"),
        Crosshair => (Shape::Crosshair, c"crosshair", c"cross"),
        Move => (Shape::Move, c"move", c"fleur"),
        NotAllowed => (Shape::NotAllowed, c"not-allowed", c"crossed_circle"),
    }
}

#[repr(C)]
struct CursorImage {
    width: u32,
    height: u32,
    hot_x: u32,
    hot_y: u32,
    delay: u32,
}
#[repr(C)]
struct Cursor {
    count: u32,
    images: *const *mut CursorImage,
    name: *const c_char,
}

linux_symbols! {
    struct WlCursorFns {
        required load: unsafe extern "C" fn(*const c_char, i32, Ptr) -> Ptr = "wl_cursor_theme_load";
        required destroy: unsafe extern "C" fn(Ptr) = "wl_cursor_theme_destroy";
        required lookup: unsafe extern "C" fn(Ptr, *const c_char) -> *const Cursor = "wl_cursor_theme_get_cursor";
        required buffer: unsafe extern "C" fn(*mut CursorImage) -> Ptr = "wl_cursor_image_get_buffer";
    }
}

struct Theme {
    lib: Ptr,
    theme: Ptr,
    fns: WlCursorFns,
}

impl Theme {
    fn load(shm: Ptr) -> Option<Self> {
        // SAFETY: libwayland-cursor consumes the live wl_shm from the same connection.
        let lib = unsafe { dlopen(c"libwayland-cursor.so.0".as_ptr(), 1) };
        if lib.is_null() {
            return None;
        }
        let Ok(fns) = (unsafe { WlCursorFns::load(lib) }) else {
            unsafe { dlclose(lib) };
            return None;
        };
        let size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(24)
            .clamp(1, 256);
        let name = std::env::var("XCURSOR_THEME")
            .ok()
            .and_then(|s| std::ffi::CString::new(s).ok());
        let theme = unsafe { (fns.load)(name.as_ref().map_or(null(), |n| n.as_ptr()), size, shm) };
        if theme.is_null() {
            unsafe { dlclose(lib) };
            return None;
        }
        Some(Self { lib, theme, fns })
    }

    fn image(&self, names: [&CStr; 3]) -> Option<(*const CursorImage, Ptr)> {
        for name in names {
            // SAFETY: libwayland-cursor owns its cursor and image arrays until theme destruction.
            unsafe {
                let Some(cursor) = (self.fns.lookup)(self.theme, name.as_ptr()).as_ref() else {
                    continue;
                };
                if cursor.count == 0 || cursor.images.is_null() {
                    continue;
                }
                let image = *cursor.images;
                if image.is_null() {
                    continue;
                }
                let buffer = (self.fns.buffer)(image);
                if !buffer.is_null() {
                    return Some((image, buffer));
                }
            }
        }
        None
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        unsafe {
            (self.fns.destroy)(self.theme);
            dlclose(self.lib);
        }
    }
}

#[derive(Default)]
pub(super) struct PointerCursor {
    pub(super) requested: NativeCursor,
    pub(super) serial: u32,
    device: Ptr,
    surface: Ptr,
    version: u32,
    theme: Option<Theme>,
}

impl PointerCursor {
    pub(super) fn init(
        &mut self,
        mf: WlMarshalFlagsFn,
        manager: Ptr,
        compositor: Ptr,
        surface_iface: *const c_void,
        version: u32,
        shm: Ptr,
    ) {
        self.version = version;
        // SAFETY: all proxies belong to the same Wayland connection and queue.
        unsafe {
            if manager.is_null()
                && !shm.is_null()
                && let Some(theme) = Theme::load(shm)
            {
                self.surface = mf(compositor, 0, surface_iface, version, 0, null::<c_void>());
                self.theme = Some(theme);
            }
        }
    }

    pub(super) fn attach(&mut self, mf: WlMarshalFlagsFn, manager: Ptr, pointer: Ptr) {
        self.detach(mf);
        if !manager.is_null() {
            self.device = unsafe {
                mf(
                    manager,
                    1,
                    protocol_interface::<WpCursorShapeDeviceV1>(),
                    1,
                    0,
                    null::<c_void>(),
                    pointer,
                )
            };
        }
    }

    pub(super) fn apply(&self, mf: WlMarshalFlagsFn, pointer: Ptr, version: u32) {
        if pointer.is_null() {
            return;
        }
        let (shape, name, alias) = shape(self.requested);
        unsafe {
            if !self.device.is_null() {
                mf(self.device, 1, null(), 1, 0, self.serial, shape as u32);
            } else if !self.surface.is_null()
                && let Some(theme) = &self.theme
                && let Some((image, buffer)) = theme.image([name, alias, c"left_ptr"])
            {
                let image = &*image;
                mf(
                    pointer,
                    0,
                    null(),
                    version,
                    0,
                    self.serial,
                    self.surface,
                    image.hot_x as i32,
                    image.hot_y as i32,
                );
                mf(self.surface, 1, null(), self.version, 0, buffer, 0i32, 0i32);
                mf(
                    self.surface,
                    2,
                    null(),
                    self.version,
                    0,
                    0i32,
                    0i32,
                    image.width as i32,
                    image.height as i32,
                );
                mf(self.surface, 6, null(), self.version, 0);
            }
        }
    }

    pub(super) fn detach(&mut self, mf: WlMarshalFlagsFn) {
        if !self.device.is_null() {
            unsafe { mf(self.device, 0, null(), 1, DESTROY) };
            self.device = null_mut();
        }
    }

    pub(super) fn destroy(&mut self, mf: WlMarshalFlagsFn) {
        self.detach(mf);
        if !self.surface.is_null() {
            unsafe { mf(self.surface, 0, null(), self.version, DESTROY) };
            self.surface = null_mut();
        }
        self.theme.take();
    }
}

const URI_LIST: &CStr = c"text/uri-list";
const URI_LIST_UTF8: &CStr = c"text/uri-list;charset=utf-8";
const TEXT_PLAIN_UTF8: &CStr = c"text/plain;charset=utf-8";
const UTF8_STRING: &CStr = c"UTF8_STRING";
const TEXT_PLAIN: &CStr = c"text/plain";
const IMAGE_PNG: &CStr = c"image/png";
const MAX_DROP_BYTES: u64 = 1024 * 1024;
const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
const COPY: u32 = 1;

pub(super) const CLIPBOARD_MIMES: [&CStr; 3] = [TEXT_PLAIN_UTF8, UTF8_STRING, TEXT_PLAIN];
pub(super) const WAYLAND_IMAGE_TIMEOUT: Duration = Duration::from_millis(2_500);

fn match_uri_mime(mime: &CStr) -> Option<&'static CStr> {
    if mime == URI_LIST {
        Some(URI_LIST)
    } else if mime == URI_LIST_UTF8 {
        Some(URI_LIST_UTF8)
    } else {
        None
    }
}

fn match_text_mime(mime: &CStr) -> Option<(&'static CStr, u8)> {
    if mime == TEXT_PLAIN_UTF8 {
        Some((TEXT_PLAIN_UTF8, 3))
    } else if mime == UTF8_STRING {
        Some((UTF8_STRING, 2))
    } else if mime == TEXT_PLAIN {
        Some((TEXT_PLAIN, 1))
    } else {
        None
    }
}

fn match_image_mime(mime: &CStr) -> Option<&'static CStr> {
    (mime == IMAGE_PNG).then_some(IMAGE_PNG)
}

#[derive(Default)]
struct Offer {
    uri_mime: Option<&'static CStr>,
    text_mime: Option<&'static CStr>,
    text_priority: u8,
    image_mime: Option<&'static CStr>,
    action: u32,
}
type Transfer = (Ptr, io::Take<UnixStream>, Vec<u8>);

/// Live Wayland `wl_data_source` serving our OS clipboard text to other clients.
pub(super) struct WlClipboardSource {
    pub(super) proxy: Ptr,
    pub(super) version: u32,
    bytes: Arc<[u8]>,
    cancelled: bool,
}

impl WlClipboardSource {
    pub(super) fn new(proxy: Ptr, version: u32, text: &str) -> Self {
        Self {
            proxy,
            version,
            bytes: Arc::<[u8]>::from(text.as_bytes()),
            cancelled: false,
        }
    }
    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled
    }
    pub(super) fn text(&self) -> Option<String> {
        (!self.cancelled).then(|| String::from_utf8_lossy(&self.bytes).into_owned())
    }
    pub(super) fn on_send(&self, mime: &CStr, fd: OwnedFd) {
        if self.cancelled || match_text_mime(mime).is_none() {
            return;
        }
        spawn_fd_writer(fd, Arc::clone(&self.bytes));
    }
    pub(super) fn on_cancelled(&mut self) {
        self.cancelled = true;
    }
}

#[repr(C)]
struct WlClipSourceListener {
    target: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
    send: unsafe extern "C" fn(Ptr, Ptr, *const c_char, c_int),
    cancelled: unsafe extern "C" fn(Ptr, Ptr),
    dnd_drop_performed: unsafe extern "C" fn(Ptr, Ptr),
    dnd_finished: unsafe extern "C" fn(Ptr, Ptr),
    action: unsafe extern "C" fn(Ptr, Ptr, u32),
}
unsafe extern "C" fn clip_src_target(_: Ptr, _: Ptr, _: *const c_char) {}
unsafe extern "C" fn clip_src_send(data: Ptr, _: Ptr, mime: *const c_char, fd: c_int) {
    let owned_fd = (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) });
    if data.is_null() || mime.is_null() {
        return;
    }
    let Some(owned_fd) = owned_fd else {
        return;
    };
    unsafe { (&*data.cast::<WlClipboardSource>()).on_send(CStr::from_ptr(mime), owned_fd) };
}
unsafe extern "C" fn clip_src_cancelled(data: Ptr, _: Ptr) {
    if !data.is_null() {
        unsafe { &mut *data.cast::<WlClipboardSource>() }.on_cancelled();
    }
}
unsafe extern "C" fn clip_src_noop(_: Ptr, _: Ptr) {}
unsafe extern "C" fn clip_src_action(_: Ptr, _: Ptr, _: u32) {}

static WL_CLIP_SOURCE_LISTENER: WlClipSourceListener = WlClipSourceListener {
    target: clip_src_target,
    send: clip_src_send,
    cancelled: clip_src_cancelled,
    dnd_drop_performed: clip_src_noop,
    dnd_finished: clip_src_noop,
    action: clip_src_action,
};

pub(super) fn clipboard_source_listener() -> *const *const c_void {
    std::ptr::from_ref(&WL_CLIP_SOURCE_LISTENER).cast()
}

pub(super) fn sweep_clipboard_sources(
    sources: &mut Vec<*mut WlClipboardSource>,
    mf: WlMarshalFlagsFn,
    force_all: bool,
) {
    let mut idx = 0;
    while idx < sources.len() {
        let ptr = sources[idx];
        if ptr.is_null() {
            sources.swap_remove(idx);
            continue;
        }
        if force_all || unsafe { (*ptr).is_cancelled() } {
            sources.swap_remove(idx);
            let mut src = unsafe { Box::from_raw(ptr) };
            if !src.proxy.is_null() {
                unsafe { mf(src.proxy, 1, null(), src.version, DESTROY) };
                src.proxy = null_mut();
            }
        } else {
            idx += 1;
        }
    }
}

/// Reads UTF-8 / plain text from a nonblocking clipboard transfer pipe with bounded deadline.
///
/// Distinguishes clean EOF (`ClipboardReadResult::Ready`) from pipe errors, size overflow, and
/// transfer timeouts (`ClipboardReadResult::Failed`).
pub(super) fn read_clipboard_pipe(
    mut rx: UnixStream,
    timeout: Duration,
) -> super::ClipboardReadResult {
    if rx.set_nonblocking(true).is_err() {
        return super::ClipboardReadResult::Failed;
    }
    let fd = rx.as_raw_fd();
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match rx.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len().saturating_add(n) > MAX_CLIPBOARD_BYTES {
                    return super::ClipboardReadResult::Failed;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return super::ClipboardReadResult::Failed;
                }
                let mut pfd = PollFd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                };
                let rc = unsafe { poll(&mut pfd, 1, rem.as_millis().min(20) as c_int) };
                if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return super::ClipboardReadResult::Failed;
                }
                if rc <= 0 && Instant::now() >= deadline {
                    return super::ClipboardReadResult::Failed;
                }
            }
            Err(_) => return super::ClipboardReadResult::Failed,
        }
    }
    if buf.is_empty() {
        return super::ClipboardReadResult::Ready(None);
    }
    match String::from_utf8(buf) {
        Ok(text) => super::ClipboardReadResult::Ready(Some(text)),
        Err(_) => super::ClipboardReadResult::Failed,
    }
}

/// Reads binary `image/png` bytes from a nonblocking Wayland clipboard transfer pipe with an
/// explicit byte ceiling, cooperative cancellation, and bounded deadline.
///
/// Never runs binary image data through UTF-8 validation or the 1 MiB text clipboard cap.
pub(super) fn read_clipboard_image_pipe(
    mut rx: UnixStream,
    max_bytes: usize,
    timeout: Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> morf_core::ClipboardImageOutcome {
    use morf_core::{ClipboardImage, ClipboardImageOutcome};
    use std::sync::atomic::Ordering;

    if cancel.load(Ordering::Acquire) {
        return ClipboardImageOutcome::Failed("clipboard image transfer cancelled".into());
    }
    if rx.set_nonblocking(true).is_err() {
        return ClipboardImageOutcome::Failed("failed to configure Wayland clipboard pipe".into());
    }
    let fd = rx.as_raw_fd();
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if cancel.load(Ordering::Acquire) {
            return ClipboardImageOutcome::Failed("clipboard image transfer cancelled".into());
        }
        if Instant::now() >= deadline {
            return ClipboardImageOutcome::Timeout;
        }
        match rx.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len().saturating_add(n) > max_bytes {
                    return ClipboardImageOutcome::Oversized {
                        limit_bytes: max_bytes,
                    };
                }
                buf.extend_from_slice(&chunk[..n]);
                if Instant::now() >= deadline {
                    return ClipboardImageOutcome::Timeout;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return ClipboardImageOutcome::Timeout;
                }
                let mut pfd = PollFd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                };
                // SAFETY: `pfd` borrows the live `rx` file descriptor for this poll call.
                let rc = unsafe { poll(&mut pfd, 1, rem.as_millis().min(20) as c_int) };
                if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return ClipboardImageOutcome::Failed(
                        "Wayland clipboard pipe poll error".into(),
                    );
                }
                if rc <= 0 && Instant::now() >= deadline {
                    return ClipboardImageOutcome::Timeout;
                }
            }
            Err(e) => {
                return ClipboardImageOutcome::Failed(format!(
                    "Wayland clipboard pipe read error: {e}"
                ));
            }
        }
    }
    if buf.is_empty() {
        ClipboardImageOutcome::Empty
    } else {
        ClipboardImageOutcome::Image(ClipboardImage::Png(buf))
    }
}

#[derive(Default)]
pub(super) struct FileDrops {
    pub(super) device: Ptr,
    pub(super) version: u32,
    pub(super) epoll: Option<OwnedFd>,
    offers: HashMap<Ptr, Offer>,
    active: Option<Ptr>,
    foreign: Option<Ptr>,
    pub(super) clipboard_offer: Option<Ptr>,
    clipboard_has_selection: bool,
    transfer: Option<Transfer>,
    pub(super) events: Vec<InboundDropEvent>,
}

impl FileDrops {
    fn record_mime(&mut self, offer: Ptr, mime: &CStr) {
        let Some(entry) = self.offers.get_mut(&offer) else {
            return;
        };
        if let Some(matched) = match_uri_mime(mime)
            && (entry.uri_mime.is_none() || matched == URI_LIST)
        {
            entry.uri_mime = Some(matched);
        }
        if let Some((matched, prio)) = match_text_mime(mime)
            && prio > entry.text_priority
        {
            entry.text_mime = Some(matched);
            entry.text_priority = prio;
        }
        if let Some(matched) = match_image_mime(mime) {
            entry.image_mime = Some(matched);
        }
    }

    pub(super) fn set_selection_with(&mut self, offer: Ptr, mut on_destroy: impl FnMut(Ptr)) {
        let next = (!offer.is_null()).then_some(offer);
        self.clipboard_has_selection = next.is_some();
        if let Some(old) = self.clipboard_offer.take()
            && Some(old) != next
        {
            self.release_with(old, &mut on_destroy);
        }
        if let Some(o) = next {
            let keep = self
                .offers
                .get(&o)
                .is_some_and(|e| e.text_mime.is_some() || e.image_mime.is_some());
            if keep {
                self.clipboard_offer = Some(o);
            } else {
                // Selection offers neither supported text nor image/png MIME: release cleanly.
                self.release_with(o, &mut on_destroy);
            }
        }
    }

    pub(super) fn clipboard_offer_and_mime(&self) -> Option<(Ptr, &'static CStr)> {
        let offer = self.clipboard_offer?;
        let mime = self.offers.get(&offer)?.text_mime?;
        Some((offer, mime))
    }

    pub(super) fn clipboard_image_offer_and_mime(&self) -> Option<(Ptr, &'static CStr)> {
        let offer = self.clipboard_offer?;
        let mime = self.offers.get(&offer)?.image_mime?;
        Some((offer, mime))
    }

    pub(super) fn clipboard_has_selection(&self) -> bool {
        self.clipboard_has_selection
    }

    fn release(&mut self, mf: WlMarshalFlagsFn, offer: Ptr) {
        let ver = self.version;
        self.release_with(offer, |o| unsafe {
            let _ = mf(o, 2, null(), ver, DESTROY);
        });
    }
    fn release_with(&mut self, offer: Ptr, on_destroy: impl FnOnce(Ptr)) {
        if self.offers.remove(&offer).is_some() {
            on_destroy(offer);
        }
    }
    fn enter_offer_with(
        &mut self,
        on_self: bool,
        pos: InboundDropEvent,
        offer: Ptr,
        mut on_destroy: impl FnMut(Ptr),
        on_accept: impl FnOnce(Ptr, &'static CStr),
    ) {
        if let Some(old) = self.active.take()
            && old != offer
        {
            self.release_with(old, &mut on_destroy);
        }
        if let Some(old) = self.foreign.take()
            && old != offer
        {
            self.release_with(old, &mut on_destroy);
        }
        if !offer.is_null()
            && on_self
            && self.epoll.is_some()
            && let Some(mime) = self.offers.get(&offer).and_then(|o| o.uri_mime)
        {
            self.active = Some(offer);
            on_accept(offer, mime);
            self.events
                .extend([InboundDropEvent::Enter(DropData::Files(Vec::new())), pos]);
        } else if !offer.is_null() {
            self.foreign = Some(offer);
        }
    }
    fn leave_offer_with(&mut self, mut on_destroy: impl FnMut(Ptr)) {
        if let Some(offer) = self.active.take() {
            self.release_with(offer, &mut on_destroy);
            self.events.push(InboundDropEvent::Leave);
        }
        if let Some(offer) = self.foreign.take() {
            self.release_with(offer, &mut on_destroy);
        }
    }

    pub(super) fn flush_into(&mut self, queue: &mut NativeInputQueue) {
        for ev in self.events.drain(..) {
            queue.push_file_drop(ev);
        }
    }

    pub(super) fn drain(&mut self, mf: WlMarshalFlagsFn) {
        let mut completed = None;
        self.drain_with(|offer, accepted| completed = Some((offer, accepted)));
        if let Some((offer, accepted)) = completed {
            if accepted
                && self.version >= 3
                && self.offers.get(&offer).is_some_and(|o| o.action == COPY)
            {
                unsafe { mf(offer, 3, null(), self.version, 0) };
            }
            self.release(mf, offer);
        }
    }

    fn drain_with(&mut self, mut on_done: impl FnMut(Ptr, bool)) {
        let Some((offer, pipe, buf)) = self.transfer.as_mut() else {
            return;
        };
        let result = pipe.read_to_end(buf);
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
        {
            return;
        }
        let offer = *offer;
        let paths = if result.is_ok() && buf.len() as u64 <= MAX_DROP_BYTES {
            parse_uri_list(buf)
        } else {
            Vec::new()
        };
        self.transfer = None;
        let accepted = !paths.is_empty();
        self.events.push(if accepted {
            InboundDropEvent::Drop(DropData::Files(paths))
        } else {
            InboundDropEvent::Leave
        });
        on_done(offer, accepted);
    }

    pub(super) fn destroy(
        &mut self,
        mf: WlMarshalFlagsFn,
        proxy_destroy: unsafe extern "C" fn(Ptr),
    ) {
        self.transfer = None;
        (self.active, self.foreign, self.clipboard_offer) = (None, None, None);
        for (offer, _) in self.offers.drain() {
            unsafe { mf(offer, 2, null(), self.version, DESTROY) };
        }
        if !self.device.is_null() {
            unsafe {
                if self.version >= 2 {
                    mf(self.device, 2, null(), self.version, DESTROY);
                } else {
                    proxy_destroy(self.device);
                }
            }
            self.device = null_mut();
        }
    }
}

/// Client-side Wayland key repeat scheduler driven by `wl_keyboard::repeat_info`.
#[derive(Debug)]
pub(super) struct KeyRepeatState {
    rate_hz: i32,
    delay_ms: i32,
    held: Option<HeldRepeatKey>,
}

#[derive(Debug)]
struct HeldRepeatKey {
    evdev: u32,
    key: NativeKey,
    text: String,
    next_fire: Instant,
}

impl Default for KeyRepeatState {
    fn default() -> Self {
        Self {
            rate_hz: 25,
            delay_ms: 600,
            held: None,
        }
    }
}

impl KeyRepeatState {
    pub(super) fn set_info(&mut self, rate_hz: i32, delay_ms: i32) {
        self.rate_hz = rate_hz.max(0);
        self.delay_ms = delay_ms.max(0);
        if self.rate_hz == 0 {
            self.held = None;
        }
    }

    pub(super) fn arm(&mut self, evdev: u32, key: NativeKey, text: String, now: Instant) {
        if self.rate_hz <= 0 {
            self.held = None;
            return;
        }
        let delay = Duration::from_millis(self.delay_ms.max(1) as u64);
        self.held = Some(HeldRepeatKey {
            evdev,
            key,
            text,
            next_fire: now + delay,
        });
    }

    pub(super) fn disarm(&mut self, evdev: u32) {
        if self.held.as_ref().is_some_and(|h| h.evdev == evdev) {
            self.held = None;
        }
    }

    pub(super) fn clear(&mut self) {
        self.held = None;
    }

    pub(super) fn time_until_next_ms(&self, now: Instant) -> Option<u32> {
        let held = self.held.as_ref()?;
        let rem = held.next_fire.saturating_duration_since(now);
        Some(super::ceil_ms(rem))
    }

    pub(super) fn fire_due_gated(
        &mut self,
        now: Instant,
        live_mods: NativeMods,
        keys: &mut crate::keys::KeyGate,
        out: &mut NativeInputQueue,
    ) -> usize {
        if self.rate_hz <= 0 {
            self.held = None;
            return 0;
        }
        let Some(held) = self.held.as_mut() else {
            return 0;
        };
        let interval = Duration::from_micros((1_000_000u64 / (self.rate_hz as u64)).max(1000));
        let mut fired = 0usize;
        let mut revoked = false;
        const MAX_REPEATS_PER_POLL: usize = 8;
        while now >= held.next_fire && fired < MAX_REPEATS_PER_POLL {
            let (kept, key) = keys.admit_and_resolve_key(
                Some(held.evdev),
                held.key,
                &held.text,
                live_mods,
                true,
                true,
            );
            if !kept {
                revoked = true;
                break;
            }
            out.push(NativeEvent::KeyDown {
                key,
                code: crate::keys::physical_key_from_evdev(held.evdev),
                text: held.text.clone(),
                mods: live_mods,
                repeat: true,
            });
            held.next_fire += interval;
            fired += 1;
        }
        if revoked {
            self.held = None;
        } else if now >= held.next_fire {
            held.next_fire = now + interval;
        }
        fired
    }

    #[cfg(test)]
    pub(super) fn fire_due(&mut self, now: Instant, out: &mut Vec<NativeEvent>) -> usize {
        let mut q = NativeInputQueue::new();
        let mut keys = crate::keys::KeyGate::default();
        let n = self.fire_due_gated(now, NativeMods::default(), &mut keys, &mut q);
        q.drain_into(out);
        n
    }
}

/// Double-buffered state machine for `zwp_text_input_v3` IME events.
#[derive(Debug, Default)]
pub(super) struct TextInputState {
    pub(super) focused_on_self: bool,
    pub(super) enabled: bool,
    pub(super) cursor_rect: Option<crate::LogicalRect>,
    pub(super) last_sent_rect: Option<[i32; 4]>,
    pending_preedit: Option<Option<String>>,
    pending_commit: Option<String>,
    pub(super) surrounding: Option<(String, usize)>,
    pub(super) pending_delete: Option<(u32, u32)>,
    active_preedit: bool,
    pub(super) events: Vec<NativeImeEvent>,
}

impl TextInputState {
    pub(super) fn flush_into(&mut self, queue: &mut NativeInputQueue) {
        for ev in self.events.drain(..) {
            queue.push_ime(ev);
        }
    }

    pub(super) fn on_enter(&mut self, on_self: bool) {
        // Per zwp_text_input_v3 protocol, entering a surface starts disabled until the client
        // explicitly sends `enable` + `commit`; discard any stale double-buffered state.
        self.focused_on_self = on_self;
        self.enabled = false;
        self.last_sent_rect = None;
        self.pending_preedit = None;
        self.pending_commit = None;
        self.surrounding = None;
        self.pending_delete = None;
        if !on_self && std::mem::take(&mut self.active_preedit) {
            self.events.push(NativeImeEvent::Clear);
        }
    }

    pub(super) fn on_leave(&mut self) {
        // Per zwp_text_input_v3 protocol, `leave` implicitly disables the text input on the
        // compositor side and invalidates all pending double-buffered preedit/commit state.
        self.focused_on_self = false;
        self.enabled = false;
        self.last_sent_rect = None;
        self.clear_active_preedit();
    }

    /// Clears pending double-buffered IME state and emits [`NativeImeEvent::Clear`] if a
    /// preedit composition was active.
    pub(super) fn clear_active_preedit(&mut self) {
        self.pending_preedit = None;
        self.pending_commit = None;
        self.surrounding = None;
        self.pending_delete = None;
        if std::mem::take(&mut self.active_preedit) {
            self.events.push(NativeImeEvent::Clear);
        }
    }

    pub(super) fn on_preedit(&mut self, text: Option<String>) {
        if !self.focused_on_self {
            return;
        }
        self.pending_preedit = Some(text);
    }

    pub(super) fn on_commit(&mut self, text: Option<String>) {
        if !self.focused_on_self {
            return;
        }
        self.pending_commit = text.filter(|s| !s.is_empty());
    }

    pub(super) fn finish_batch(&mut self, queue: &mut NativeInputQueue) {
        // A delete is relative to the last committed UTF-8 snapshot, never a key count.
        // text-input-v3 requires applying all edits even when done's serial differs.
        // Only a future client-state resync would need to compare that serial.
        if let Some((before, after)) = self.pending_delete.take()
            && self.enabled
            && self.focused_on_self
            && let Some((text, caret)) = self.surrounding.take()
            && let Some(start) = caret.checked_sub(before as usize)
            && let Some(left) = text.get(start..caret)
            && let Some(right) = text.get(caret..caret.saturating_add(after as usize))
        {
            let (left, right) = (left.chars().count(), right.chars().count());
            if left + right <= 256 {
                if std::mem::take(&mut self.active_preedit) {
                    self.events.push(NativeImeEvent::Clear);
                }
                self.flush_into(queue);
                queue.ime_delete(left, right);
            }
        }
        if self.pending_commit.is_some() {
            self.surrounding = None;
        }
        self.on_done();
        self.flush_into(queue);
    }

    pub(super) fn on_done(&mut self) {
        let commit = self.pending_commit.take();
        let preedit = self.pending_preedit.take();
        if !self.focused_on_self {
            // Stale `done` arriving after `leave` (or while focused on another surface) must
            // never deliver stale preedit/commit events.
            if std::mem::take(&mut self.active_preedit) {
                self.events.push(NativeImeEvent::Clear);
            }
            return;
        }
        if let Some(committed) = commit {
            if std::mem::take(&mut self.active_preedit) {
                self.events.push(NativeImeEvent::Clear);
            }
            self.events.push(NativeImeEvent::Commit(committed));
        }
        match preedit {
            Some(Some(s)) if !s.is_empty() => {
                self.active_preedit = true;
                self.events.push(NativeImeEvent::Preedit(s));
            }
            _ => {
                if std::mem::take(&mut self.active_preedit) {
                    self.events.push(NativeImeEvent::Clear);
                }
            }
        }
    }
}

macro_rules! listener {
    ($name:ident { $($callback:ident($($param:ty),*)),+ $(,)? }) => {
        mod $name {
            use super::*;
            #[repr(C)]
            struct Listener($(unsafe extern "C" fn($($param),*)),+);
            static LISTENER: Listener = Listener($($callback),+);
            pub(in crate::native_window) fn ptr() -> *const *const c_void { std::ptr::from_ref(&LISTENER).cast() }
        }
    };
}
pub(super) use listener;
listener!(offer_listener { mime(Ptr, Ptr, *const c_char), source_actions(Ptr, Ptr, u32), action(Ptr, Ptr, u32) });
listener!(device_listener { data_offer(Ptr, Ptr, Ptr), enter(Ptr, Ptr, u32, Ptr, i32, i32, Ptr), leave(Ptr, Ptr),
    motion(Ptr, Ptr, u32, i32, i32), drop_file(Ptr, Ptr), selection(Ptr, Ptr, Ptr) });
pub(super) use device_listener::ptr as data_device_listener;

unsafe extern "C" fn mime(data: Ptr, offer: Ptr, mime: *const c_char) {
    if data.is_null() || mime.is_null() {
        return;
    }
    unsafe { &mut *data.cast::<WlInputState>() }
        .drops
        .record_mime(offer, unsafe { CStr::from_ptr(mime) });
}
unsafe extern "C" fn source_actions(_: Ptr, _: Ptr, _: u32) {}
unsafe extern "C" fn action(data: Ptr, offer: Ptr, action: u32) {
    if !data.is_null()
        && let Some(offer) = unsafe { &mut *data.cast::<WlInputState>() }
            .drops
            .offers
            .get_mut(&offer)
    {
        offer.action = action;
    }
}
unsafe extern "C" fn data_offer(data: Ptr, _: Ptr, offer: Ptr) {
    if data.is_null() || offer.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlInputState>() };
    st.drops.offers.insert(offer, Offer::default());
    unsafe { (st.proxy_add_listener)(offer, offer_listener::ptr(), data) };
}
unsafe extern "C" fn selection(data: Ptr, _: Ptr, offer: Ptr) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlInputState>() };
    let (mf, ver) = (st.marshal_flags, st.drops.version);
    st.drops.set_selection_with(offer, |o| unsafe {
        let _ = mf(o, 2, null(), ver, DESTROY);
    });
}
unsafe extern "C" fn enter(
    data: Ptr,
    _: Ptr,
    serial: u32,
    surface: Ptr,
    x: i32,
    y: i32,
    offer: Ptr,
) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlInputState>() };
    let (mf, ver) = (st.marshal_flags, st.drops.version);
    st.drops.enter_offer_with(
        surface == st.surface,
        hover(x, y, st.scale_f32()),
        offer,
        |o| unsafe {
            let _ = mf(o, 2, null(), ver, DESTROY);
        },
        |o, mime| unsafe {
            mf(o, 0, null(), ver, 0, serial, mime.as_ptr());
            if ver >= 3 {
                mf(o, 4, null(), ver, 0, COPY, COPY);
            }
        },
    );
    st.drops.flush_into(&mut st.events);
}
fn hover(x: i32, y: i32, scale: f32) -> InboundDropEvent {
    InboundDropEvent::Hover {
        x: x as f32 * scale / 256.0,
        y: y as f32 * scale / 256.0,
    }
}
unsafe extern "C" fn motion(data: Ptr, _: Ptr, _: u32, x: i32, y: i32) {
    if !data.is_null() {
        let st = unsafe { &mut *data.cast::<WlInputState>() };
        if st.drops.active.is_some() {
            st.events.push_file_drop(hover(x, y, st.scale_f32()));
        }
    }
}
unsafe extern "C" fn leave(data: Ptr, _: Ptr) {
    if !data.is_null() {
        let st = unsafe { &mut *data.cast::<WlInputState>() };
        let (mf, ver) = (st.marshal_flags, st.drops.version);
        st.drops.leave_offer_with(|o| unsafe {
            let _ = mf(o, 2, null(), ver, DESTROY);
        });
        st.drops.flush_into(&mut st.events);
    }
}
unsafe extern "C" fn drop_file(data: Ptr, _: Ptr) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlInputState>() };
    let Some(offer) = st.drops.active.take() else {
        return;
    };
    if let Some(epoll) = &st.drops.epoll
        && let Ok((rx, tx)) = UnixStream::pair()
        && rx.set_nonblocking(true).is_ok()
        && epoll::add(
            epoll,
            rx.as_fd(),
            epoll::EventData::new_u64(0),
            epoll::EventFlags::IN,
        )
        .is_ok()
    {
        if let Some((old, _, _)) = st.drops.transfer.take() {
            st.drops.release(st.marshal_flags, old);
        }
        let mime = st
            .drops
            .offers
            .get(&offer)
            .and_then(|o| o.uri_mime)
            .unwrap_or(URI_LIST);
        unsafe {
            (st.marshal_flags)(
                offer,
                1,
                null(),
                st.drops.version,
                0,
                mime.as_ptr(),
                tx.as_raw_fd(),
            )
        };
        st.drops.transfer = Some((offer, rx.take(MAX_DROP_BYTES + 1), Vec::new()));
    } else {
        st.drops.release(st.marshal_flags, offer);
        st.events.push_file_drop(InboundDropEvent::Leave);
    }
}

fn read_keymap_bytes(file: &std::fs::File, size: u32) -> Option<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    if !(1..=1_048_576).contains(&size) {
        return None;
    }
    let mut bytes = vec![0u8; size as usize];
    let mut pos = 0usize;
    while pos < bytes.len() {
        match file.read_at(&mut bytes[pos..], pos as u64) {
            Ok(0) => break,
            Ok(n) => pos += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    bytes.truncate(pos);
    Some(bytes)
}

struct XkbCompose {
    api: &'static xkbcommon_dl::XkbCommonCompose,
    state: *mut xkbcommon_dl::xkb_compose_state,
}

impl XkbCompose {
    fn resolve_locales() -> Vec<std::ffi::CString> {
        let mut out = Vec::new();
        for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Ok(val) = std::env::var(var)
                && !val.is_empty()
                && let Ok(c) = std::ffi::CString::new(val)
                && !out.contains(&c)
            {
                out.push(c);
            }
        }
        for fallback in [c"C", c"en_US.UTF-8"] {
            let owned = fallback.to_owned();
            if !out.contains(&owned) {
                out.push(owned);
            }
        }
        out
    }

    unsafe fn new(ctx: *mut xkbcommon_dl::xkb_context) -> Option<Self> {
        use xkbcommon_dl::{xkb_compose_compile_flags, xkb_compose_state_flags};
        let api = xkbcommon_dl::xkbcommon_compose_option()?;
        let mut table = null_mut();
        for locale in Self::resolve_locales() {
            // SAFETY: `ctx` is a live xkb_context and `locale` is NUL-terminated.
            table = unsafe {
                (api.xkb_compose_table_new_from_locale)(
                    ctx,
                    locale.as_ptr(),
                    xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS,
                )
            };
            if !table.is_null() {
                break;
            }
        }
        if table.is_null() {
            return None;
        }
        // SAFETY: `table` is non-null; `xkb_compose_state_new` retains its own reference to `table`.
        let state = unsafe {
            (api.xkb_compose_state_new)(table, xkb_compose_state_flags::XKB_COMPOSE_STATE_NO_FLAGS)
        };
        // SAFETY: release our local reference to `table`; `state` owns a reference if non-null.
        unsafe { (api.xkb_compose_table_unref)(table) };
        if state.is_null() {
            return None;
        }
        Some(Self { api, state })
    }

    fn reset(&mut self) {
        // SAFETY: `self.state` is a live `xkb_compose_state` owned by `self`.
        unsafe { (self.api.xkb_compose_state_reset)(self.state) };
    }

    fn feed(&mut self, sym: u32) -> ComposeOutcome {
        use xkbcommon_dl::{xkb_compose_feed_result, xkb_compose_status};
        // SAFETY: `self.state` is a live `xkb_compose_state` owned by `self`.
        let res = unsafe { (self.api.xkb_compose_state_feed)(self.state, sym) };
        if res == xkb_compose_feed_result::XKB_COMPOSE_FEED_IGNORED {
            return ComposeOutcome::Nothing;
        }
        // SAFETY: `self.state` is live.
        match unsafe { (self.api.xkb_compose_state_get_status)(self.state) } {
            xkb_compose_status::XKB_COMPOSE_COMPOSING => ComposeOutcome::Composing,
            xkb_compose_status::XKB_COMPOSE_COMPOSED => {
                // SAFETY: `self.state` is in `XKB_COMPOSE_COMPOSED`; `buf` is stack-allocated.
                let composed_sym = unsafe { (self.api.xkb_compose_state_get_one_sym)(self.state) };
                let mut buf = [0u8; 64];
                let n = unsafe {
                    (self.api.xkb_compose_state_get_utf8)(
                        self.state,
                        buf.as_mut_ptr().cast::<c_char>(),
                        buf.len(),
                    )
                };
                unsafe { (self.api.xkb_compose_state_reset)(self.state) };
                let text = if n > 0 {
                    let len = (n as usize).min(buf.len().saturating_sub(1));
                    std::str::from_utf8(&buf[..len])
                        .ok()
                        .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                ComposeOutcome::Composed {
                    sym: composed_sym,
                    text,
                }
            }
            xkb_compose_status::XKB_COMPOSE_CANCELLED => {
                // SAFETY: `self.state` is live; reset after cancelled sequence.
                unsafe { (self.api.xkb_compose_state_reset)(self.state) };
                ComposeOutcome::Cancelled
            }
            xkb_compose_status::XKB_COMPOSE_NOTHING => ComposeOutcome::Nothing,
        }
    }
}

impl Drop for XkbCompose {
    fn drop(&mut self) {
        // SAFETY: `self.state` is owned exclusively by `self`.
        unsafe { (self.api.xkb_compose_state_unref)(self.state) };
    }
}

enum ComposeOutcome {
    Nothing,
    Composing,
    Composed { sym: u32, text: String },
    Cancelled,
}

pub(super) struct Keyboard {
    api: &'static xkbcommon_dl::XkbCommon,
    state: *mut xkbcommon_dl::xkb_state,
    keymap: *mut xkbcommon_dl::xkb_keymap,
    compose: Option<XkbCompose>,
}

impl Keyboard {
    pub(super) fn read(file: std::fs::File, size: u32) -> Option<Self> {
        let bytes = read_keymap_bytes(&file, size)?;
        let text = CStr::from_bytes_until_nul(&bytes).ok()?;
        Self::from_keymap_cstr(text)
    }

    pub(super) fn from_keymap_cstr(text: &CStr) -> Option<Self> {
        use xkbcommon_dl::{xkb_context_flags, xkb_keymap_compile_flags, xkb_keymap_format};
        let api = xkbcommon_dl::xkbcommon_option()?;
        // SAFETY: each constructor is checked, and child objects retain their parent.
        unsafe {
            let ctx = (api.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
            if ctx.is_null() {
                return None;
            }
            let map = (api.xkb_keymap_new_from_string)(
                ctx,
                text.as_ptr(),
                xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            let compose = (!map.is_null()).then(|| XkbCompose::new(ctx)).flatten();
            (api.xkb_context_unref)(ctx);
            if map.is_null() {
                return None;
            }
            let state = (api.xkb_state_new)(map);
            if state.is_null() {
                (api.xkb_keymap_unref)(map);
                return None;
            }
            Some(Self {
                api,
                state,
                keymap: map,
                compose,
            })
        }
    }

    pub(super) fn reset_compose(&mut self) {
        if let Some(compose) = self.compose.as_mut() {
            compose.reset();
        }
    }

    pub(super) fn key_repeats(&self, evdev: u32) -> bool {
        // SAFETY: `keymap` is owned by `self` until `Drop`.
        unsafe { (self.api.xkb_keymap_key_repeats)(self.keymap, evdev.saturating_add(8)) != 0 }
    }

    pub(super) fn update(
        &mut self,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    ) -> NativeMods {
        use xkbcommon_dl::{
            XKB_MOD_NAME_ALT, XKB_MOD_NAME_CTRL, XKB_MOD_NAME_LOGO, XKB_MOD_NAME_SHIFT,
            xkb_state_component,
        };
        unsafe {
            (self.api.xkb_state_update_mask)(self.state, depressed, latched, locked, 0, 0, group);
            let active = |name: &[u8]| {
                (self.api.xkb_state_mod_name_is_active)(
                    self.state,
                    name.as_ptr().cast(),
                    xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
                ) > 0
            };
            NativeMods {
                shift: active(XKB_MOD_NAME_SHIFT),
                ctrl: active(XKB_MOD_NAME_CTRL),
                alt: active(XKB_MOD_NAME_ALT),
                meta: active(XKB_MOD_NAME_LOGO),
            }
        }
    }

    /// The keysym `evdev` produces in the current state.
    pub(super) fn sym(&self, evdev: u32) -> u32 {
        // SAFETY: `state` is the live state this keyboard owns.
        unsafe { (self.api.xkb_state_key_get_one_sym)(self.state, evdev.saturating_add(8)) }
    }

    /// Translates `evdev` into `(NativeKey, text, is_composing)`, feeding dead-key
    /// composition on key press (`pressed && allow_compose`) when `libxkbcommon` compose is available.
    pub(super) fn key_event(
        &mut self,
        evdev: u32,
        pressed: bool,
        allow_compose: bool,
    ) -> (NativeKey, String, bool) {
        let keycode = evdev.saturating_add(8);
        // SAFETY: `state` is the live state this keyboard owns.
        let sym = unsafe { (self.api.xkb_state_key_get_one_sym)(self.state, keycode) };
        if !pressed {
            return (x11_keysym(sym.into(), ""), String::new(), false);
        }
        if !allow_compose {
            self.reset_compose();
        } else if let Some(compose) = self.compose.as_mut() {
            match compose.feed(sym) {
                ComposeOutcome::Composing => {
                    return (x11_keysym(sym.into(), ""), String::new(), true);
                }
                ComposeOutcome::Composed {
                    sym: composed_sym,
                    text,
                } => {
                    let effective_sym = if composed_sym != 0 { composed_sym } else { sym };
                    return (x11_keysym(effective_sym.into(), &text), text, false);
                }
                ComposeOutcome::Cancelled => {
                    return (x11_keysym(sym.into(), ""), String::new(), false);
                }
                ComposeOutcome::Nothing => {}
            }
        }
        // SAFETY: `state` is the live state this keyboard owns.
        let utf32 = unsafe { (self.api.xkb_state_key_get_utf32)(self.state, keycode) };
        let text = char::from_u32(utf32)
            .filter(|c| !c.is_control())
            .map_or_else(String::new, |c| c.to_string());
        (x11_keysym(sym.into(), &text), text, false)
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        unsafe {
            (self.api.xkb_state_unref)(self.state);
            (self.api.xkb_keymap_unref)(self.keymap);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagonal_cursor_names_preserve_orientation() {
        assert_eq!(shape(NativeCursor::NwseResize).0, Shape::NwseResize);
        assert_eq!(shape(NativeCursor::NeswResize).0, Shape::NeswResize);
        assert_eq!(shape(NativeCursor::EwResize).1, c"ew-resize");
        assert_eq!(shape(NativeCursor::Grabbing).2, c"closedhand");
    }

    #[test]
    fn keymap_pread_preserves_shared_fd_offset_and_accepts_nul_padding() {
        use std::io::{Seek, Write};
        let path = std::env::temp_dir().join(format!("morf_km_test_{}.xkb", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let _ = std::fs::remove_file(&path);
        f.write_all(b"xkb_keymap {}\0\0\0").unwrap();
        assert_eq!(f.stream_position().unwrap(), 16);
        let bytes = read_keymap_bytes(&f, 16).unwrap();
        assert_eq!(
            CStr::from_bytes_until_nul(&bytes).unwrap(),
            c"xkb_keymap {}"
        );
        assert_eq!(
            f.stream_position().unwrap(),
            16,
            "pread must not mutate shared compositor fd offset"
        );
    }

    #[test]
    fn file_drops_drain_handles_partial_nonblocking_chunks_and_eof() {
        use std::io::Write;
        let (rx, mut tx) = UnixStream::pair().unwrap();
        rx.set_nonblocking(true).unwrap();
        let mut drops = FileDrops {
            transfer: Some((null_mut(), rx.take(MAX_DROP_BYTES + 1), Vec::new())),
            ..Default::default()
        };
        let mut done = None;
        tx.write_all(b"file:///tmp/a").unwrap();
        drops.drain_with(|_, ok| done = Some(ok));
        assert!(drops.transfer.is_some() && drops.events.is_empty() && done.is_none());
        tx.write_all(b"%20b.wav\r\n").unwrap();
        drop(tx);
        drops.drain_with(|_, ok| done = Some(ok));
        assert!(drops.transfer.is_none() && done == Some(true));
        assert_eq!(
            drops.events,
            vec![InboundDropEvent::Drop(DropData::Files(vec![
                "/tmp/a b.wav".into()
            ]))]
        );
    }

    #[test]
    fn foreign_surface_enter_defers_offer_destroy_until_leave_or_next_enter() {
        let (o1, o2, mut destroyed, mut d) = (
            3usize as Ptr,
            4usize as Ptr,
            Vec::new(),
            FileDrops::default(),
        );
        d.offers.extend([
            (
                o1,
                Offer {
                    uri_mime: Some(URI_LIST),
                    ..Default::default()
                },
            ),
            (
                o2,
                Offer {
                    uri_mime: Some(URI_LIST),
                    ..Default::default()
                },
            ),
        ]);
        d.enter_offer_with(
            false,
            hover(0, 0, 1.0),
            o1,
            |o| destroyed.push(o),
            |_, _| panic!("foreign must not accept"),
        );
        assert!(destroyed.is_empty() && d.foreign == Some(o1) && d.events.is_empty());
        d.enter_offer_with(
            false,
            hover(0, 0, 1.0),
            o2,
            |o| destroyed.push(o),
            |_, _| panic!("foreign must not accept"),
        );
        assert!(destroyed == [o1] && d.foreign == Some(o2));
        d.leave_offer_with(|o| destroyed.push(o));
        assert!(destroyed == [o1, o2] && d.foreign.is_none() && d.events.is_empty());
    }

    #[test]
    fn inbound_offers_accept_uri_list_and_utf8_variant() {
        let (o1, o2, o3) = (11usize as Ptr, 12usize as Ptr, 13usize as Ptr);
        let mut drops = FileDrops {
            epoll: epoll::create(epoll::CreateFlags::CLOEXEC).ok(),
            ..Default::default()
        };
        for o in [o1, o2, o3] {
            drops.offers.insert(o, Offer::default());
        }
        drops.record_mime(o1, c"text/uri-list;charset=utf-8");
        drops.record_mime(o2, c"text/uri-list;charset=utf-8");
        drops.record_mime(o2, c"text/uri-list");
        drops.record_mime(o3, c"text/plain");
        let mut accepted = Vec::new();
        drops.enter_offer_with(
            true,
            hover(0, 0, 1.0),
            o1,
            |_| {},
            |o, m| accepted.push((o, m)),
        );
        drops.enter_offer_with(
            true,
            hover(0, 0, 1.0),
            o2,
            |_| {},
            |o, m| accepted.push((o, m)),
        );
        drops.enter_offer_with(
            true,
            hover(0, 0, 1.0),
            o3,
            |_| {},
            |o, m| accepted.push((o, m)),
        );
        assert_eq!(accepted, vec![(o1, URI_LIST_UTF8), (o2, URI_LIST)]);
        assert_eq!(drops.active, None);
        assert_eq!(drops.foreign, Some(o3));
    }

    #[test]
    fn wayland_selection_offer_retains_best_text_mime_and_replaces_old_offer() {
        let (o1, o2, o3, o4) = (
            21usize as Ptr,
            22usize as Ptr,
            23usize as Ptr,
            24usize as Ptr,
        );
        let (mut d, mut destroyed) = (FileDrops::default(), Vec::new());
        for o in [o1, o2, o3, o4] {
            d.offers.insert(o, Offer::default());
        }
        d.record_mime(o1, c"text/plain");
        d.record_mime(o1, c"text/plain;charset=utf-8");
        d.record_mime(o2, c"UTF8_STRING");
        d.record_mime(o3, c"image/png");
        d.record_mime(o4, c"application/x-unsupported");

        d.set_selection_with(o1, |o| destroyed.push(o));
        assert!(
            destroyed.is_empty(),
            "selection must NOT destroy live text offer"
        );
        assert_eq!(d.clipboard_offer_and_mime(), Some((o1, TEXT_PLAIN_UTF8)));
        assert_eq!(d.clipboard_image_offer_and_mime(), None);

        d.set_selection_with(o2, |o| destroyed.push(o));
        assert_eq!(
            destroyed,
            vec![o1],
            "new selection replaces and destroys previous offer"
        );
        assert_eq!(d.clipboard_offer_and_mime(), Some((o2, UTF8_STRING)));

        d.set_selection_with(o3, |o| destroyed.push(o));
        assert_eq!(
            destroyed,
            vec![o1, o2],
            "image/png selection offer must be retained for clipboard image reads"
        );
        assert_eq!(d.clipboard_offer_and_mime(), None);
        assert_eq!(d.clipboard_image_offer_and_mime(), Some((o3, IMAGE_PNG)));
        assert!(d.clipboard_has_selection());

        d.set_selection_with(o4, |o| destroyed.push(o));
        assert_eq!(
            destroyed,
            vec![o1, o2, o3, o4],
            "unsupported non-text/non-image selection offer is released cleanly"
        );
        assert_eq!(d.clipboard_offer_and_mime(), None);
        assert_eq!(d.clipboard_image_offer_and_mime(), None);
        assert!(d.clipboard_has_selection());

        d.set_selection_with(null_mut(), |o| destroyed.push(o));
        assert!(!d.clipboard_has_selection());
    }

    #[test]
    fn wayland_clipboard_pipe_and_source_roundtrip() {
        let src = WlClipboardSource::new(null_mut(), 3, "MORF Wayland \u{1F3B5}");
        let (rx, tx) = UnixStream::pair().unwrap();
        src.on_send(TEXT_PLAIN_UTF8, tx.into());
        assert_eq!(
            read_clipboard_pipe(rx, Duration::from_millis(200)),
            super::super::ClipboardReadResult::Ready(Some("MORF Wayland \u{1F3B5}".into()))
        );
        assert_eq!(src.text().as_deref(), Some("MORF Wayland \u{1F3B5}"));

        // Stalled peer (write end stays open without writing) must report Failed, not Ready(None).
        let (rx_stall, _tx_stall) = UnixStream::pair().unwrap();
        assert_eq!(
            read_clipboard_pipe(rx_stall, Duration::from_millis(10)),
            super::super::ClipboardReadResult::Failed
        );

        // Malformed UTF-8 payload must report Failed, not Ready(None).
        let (rx_bad, mut tx_bad) = UnixStream::pair().unwrap();
        use std::io::Write as _;
        tx_bad.write_all(&[0xFF, 0xFE, 0x80]).unwrap();
        drop(tx_bad);
        assert_eq!(
            read_clipboard_pipe(rx_bad, Duration::from_millis(200)),
            super::super::ClipboardReadResult::Failed
        );
    }

    #[test]
    fn wayland_clipboard_image_pipe_streams_binary_png_past_text_cap_and_enforces_limits() {
        use morf_core::{ClipboardImage, ClipboardImageOutcome};
        use std::io::Write as _;
        use std::sync::atomic::AtomicBool;

        // 1. Binary non-UTF-8 PNG payload larger than the 1 MiB text clipboard cap succeeds cleanly.
        let mut big_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0xFF, 0xFE];
        big_png.resize(MAX_CLIPBOARD_BYTES + 64 * 1024, 0xC3);
        let expected = big_png.clone();
        let (rx, mut tx) = UnixStream::pair().unwrap();
        let writer = std::thread::spawn(move || {
            let _ = tx.write_all(&big_png);
        });
        let cancel = AtomicBool::new(false);
        let out = read_clipboard_image_pipe(
            rx,
            morf_core::DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES,
            Duration::from_secs(2),
            &cancel,
        );
        writer.join().unwrap();
        assert_eq!(
            out,
            ClipboardImageOutcome::Image(ClipboardImage::Png(expected))
        );

        // 2. Payload exceeding the configured image byte cap returns Oversized immediately.
        let (rx_over, mut tx_over) = UnixStream::pair().unwrap();
        let writer_over = std::thread::spawn(move || {
            let _ = tx_over.write_all(&vec![0x89; 2048]);
        });
        let out_over = read_clipboard_image_pipe(rx_over, 512, Duration::from_secs(1), &cancel);
        let _ = writer_over.join();
        assert_eq!(
            out_over,
            ClipboardImageOutcome::Oversized { limit_bytes: 512 }
        );

        // 3. Stalled writer hits bounded timeout -> Timeout (never Empty).
        let (rx_stall, _tx_stall) = UnixStream::pair().unwrap();
        assert_eq!(
            read_clipboard_image_pipe(rx_stall, 4096, Duration::from_millis(15), &cancel),
            ClipboardImageOutcome::Timeout
        );

        // 4. Cooperative cancellation aborts cleanly.
        let (rx_cancel, _tx_cancel) = UnixStream::pair().unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            read_clipboard_image_pipe(rx_cancel, 4096, Duration::from_secs(1), &cancelled),
            ClipboardImageOutcome::Failed(_)
        ));

        // 5. Clean zero-byte EOF returns Empty.
        let (rx_empty, tx_empty) = UnixStream::pair().unwrap();
        drop(tx_empty);
        assert_eq!(
            read_clipboard_image_pipe(rx_empty, 4096, Duration::from_millis(100), &cancel),
            ClipboardImageOutcome::Empty
        );

        // 6. Slow continuous trickle producer must still hit Timeout when deadline elapses,
        //    even if bytes keep arriving before individual poll sleeps expire.
        let (rx_trickle, mut tx_trickle) = UnixStream::pair().unwrap();
        let stop_trickle = std::sync::Arc::new(AtomicBool::new(false));
        let stop_worker = std::sync::Arc::clone(&stop_trickle);
        let trickle_writer = std::thread::spawn(move || {
            for _ in 0..200 {
                if stop_worker.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                if tx_trickle.write_all(&[0x42]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let started = Instant::now();
        let trickle_out =
            read_clipboard_image_pipe(rx_trickle, 4096, Duration::from_millis(25), &cancel);
        let elapsed = started.elapsed();
        stop_trickle.store(true, std::sync::atomic::Ordering::Release);
        let _ = trickle_writer.join();
        assert_eq!(trickle_out, ClipboardImageOutcome::Timeout);
        assert!(
            elapsed < Duration::from_millis(250),
            "continuous trickle must abort promptly at deadline, took {elapsed:?}"
        );
    }

    #[test]
    fn wayland_selection_offer_tracks_text_and_image_png_simultaneously() {
        let offer = 99usize as Ptr;
        let (mut d, mut destroyed) = (FileDrops::default(), Vec::new());
        d.offers.insert(offer, Offer::default());
        d.record_mime(offer, c"text/plain;charset=utf-8");
        d.record_mime(offer, c"image/png");
        d.set_selection_with(offer, |o| destroyed.push(o));
        assert!(destroyed.is_empty());
        assert_eq!(d.clipboard_offer_and_mime(), Some((offer, TEXT_PLAIN_UTF8)));
        assert_eq!(d.clipboard_image_offer_and_mime(), Some((offer, IMAGE_PNG)));
    }

    #[test]
    fn wayland_key_repeat_schedules_delay_interval_and_disarms() {
        let mut rep = KeyRepeatState::default();
        rep.set_info(20, 400); // 20 Hz = 50ms interval, 400ms initial delay
        let t0 = Instant::now();
        rep.arm(30, NativeKey::Char('a'), "a".into(), t0);

        let mut evs = Vec::new();
        assert_eq!(rep.fire_due(t0 + Duration::from_millis(399), &mut evs), 0);
        assert_eq!(rep.fire_due(t0 + Duration::from_millis(400), &mut evs), 1);
        assert_eq!(rep.fire_due(t0 + Duration::from_millis(500), &mut evs), 2);
        assert_eq!(evs.len(), 3);

        rep.disarm(30);
        assert_eq!(
            rep.time_until_next_ms(t0 + Duration::from_millis(600)),
            None
        );
        assert_eq!(rep.fire_due(t0 + Duration::from_millis(700), &mut evs), 0);

        rep.set_info(0, 400);
        rep.arm(30, NativeKey::Char('a'), "a".into(), t0);
        assert_eq!(
            rep.time_until_next_ms(t0),
            None,
            "rate == 0 disables repeat"
        );
    }

    #[test]
    fn wayland_text_input_v3_double_buffered_preedit_commit_and_leave() {
        let mut ti = TextInputState::default();
        ti.on_enter(true);
        ti.on_preedit(Some("ni".into()));
        assert!(
            ti.events.is_empty(),
            "preedit is double-buffered until done"
        );
        ti.on_done();
        assert_eq!(ti.events, vec![NativeImeEvent::Preedit("ni".into())]);

        ti.on_commit(Some("日".into()));
        ti.on_preedit(None);
        ti.on_done();
        assert_eq!(
            ti.events,
            vec![
                NativeImeEvent::Preedit("ni".into()),
                NativeImeEvent::Clear,
                NativeImeEvent::Commit("日".into()),
            ]
        );

        ti.events.clear();
        ti.on_preedit(Some("ho".into()));
        ti.on_done();
        ti.on_leave();
        assert_eq!(
            ti.events,
            vec![NativeImeEvent::Preedit("ho".into()), NativeImeEvent::Clear]
        );
    }

    #[test]
    fn wayland_text_input_v3_leave_resets_enabled_and_ignores_stale_done() {
        let mut ti = TextInputState::default();
        ti.on_enter(true);
        ti.enabled = true;
        ti.on_preedit(Some("ni".into()));
        ti.on_done();
        let mut queue = NativeInputQueue::new();
        ti.flush_into(&mut queue);
        assert_eq!(
            queue.as_slice(),
            &[NativeEvent::Ime(NativeImeEvent::Preedit("ni".into()))]
        );
        queue.clear();

        // Compositor buffers preedit+commit, then sends `leave` before `done`.
        ti.on_preedit(Some("nihon".into()));
        ti.on_commit(Some("日".into()));
        ti.on_leave();
        assert!(
            !ti.enabled,
            "leave must reset `enabled` to false so next enter re-enables text_input_v3"
        );
        assert!(!ti.focused_on_self);
        ti.flush_into(&mut queue);
        assert_eq!(
            queue.as_slice(),
            &[NativeEvent::Ime(NativeImeEvent::Clear)],
            "leave must clear active preedit immediately"
        );
        queue.clear();

        // Stale `done` arriving after `leave` must be ignored completely.
        ti.on_done();
        // Additional stale preedit/commit/done while unfocused must also be ignored.
        ti.on_preedit(Some("stale".into()));
        ti.on_commit(Some("stale".into()));
        ti.on_done();
        ti.flush_into(&mut queue);
        assert!(
            queue.is_empty(),
            "stale preedit/commit/done after leave must not emit IME events: {:?}",
            queue.as_slice()
        );

        // Re-entering starts disabled until client sends enable+commit, then works cleanly.
        ti.on_enter(true);
        assert!(!ti.enabled);
        ti.on_preedit(Some("ka".into()));
        ti.on_done();
        ti.flush_into(&mut queue);
        assert_eq!(
            queue.as_slice(),
            &[NativeEvent::Ime(NativeImeEvent::Preedit("ka".into()))]
        );
    }

    #[test]
    fn wayland_xkb_compose_dead_keys_compose_accented_chars_and_ignore_releases() {
        // Minimal self-contained XKB v1 keymap with dead_acute (evdev 10), dead_grave (11),
        // dead_circumflex (12), e (18), a (30), o (24). XKB keycode = evdev + 8.
        let keymap = c"xkb_keymap {
            xkb_keycodes \"test\" {
                minimum = 8;
                maximum = 255;
                <K10> = 18;
                <K11> = 19;
                <K12> = 20;
                <AD03> = 26;
                <AC01> = 38;
                <AD09> = 32;
            };
            xkb_types \"test\" {
                type \"ONE_LEVEL\" {
                    modifiers = none;
                    map[none] = Level1;
                };
            };
            xkb_compatibility \"test\" {};
            xkb_symbols \"test\" {
                key <K10>  { [ dead_acute ] };
                key <K11>  { [ dead_grave ] };
                key <K12>  { [ dead_circumflex ] };
                key <AD03> { [ e ] };
                key <AC01> { [ a ] };
                key <AD09> { [ o ] };
            };
        };";
        let mut kb = Keyboard::from_keymap_cstr(keymap)
            .expect("libxkbcommon.so.0 must compile minimal XKB v1 keymap");
        assert!(
            kb.compose.is_some(),
            "libxkbcommon compose table must load on Linux"
        );

        // 1. dead_acute + e => "é", with KeyRelease events ignored by compose state.
        let (_, t0, c0) = kb.key_event(10, true, true);
        assert!(
            c0 && t0.is_empty(),
            "dead_acute press must enter composing state"
        );
        let (_, t0_up, c0_up) = kb.key_event(10, false, true);
        assert!(
            !c0_up && t0_up.is_empty(),
            "dead_acute release must not disturb compose"
        );
        let (k1, t1, c1) = kb.key_event(18, true, true);
        assert_eq!(
            (k1, t1.as_str(), c1),
            (NativeKey::Char('é'), "é", false),
            "dead_acute + e must compose to é"
        );
        let (_, t1_up, _) = kb.key_event(18, false, true);
        assert!(t1_up.is_empty());

        // 2. dead_grave + a => "à"
        assert!(kb.key_event(11, true, true).2);
        let (k2, t2, c2) = kb.key_event(30, true, true);
        assert_eq!((k2, t2.as_str(), c2), (NativeKey::Char('à'), "à", false));

        // 3. dead_circumflex + o => "ô"
        assert!(kb.key_event(12, true, true).2);
        let (k3, t3, c3) = kb.key_event(24, true, true);
        assert_eq!((k3, t3.as_str(), c3), (NativeKey::Char('ô'), "ô", false));

        // 4. Focus loss / reset_compose clears in-progress dead key so next 'e' is plain.
        assert!(kb.key_event(10, true, true).2);
        kb.reset_compose();
        let (k4, t4, c4) = kb.key_event(18, true, true);
        assert_eq!((k4, t4.as_str(), c4), (NativeKey::Char('e'), "e", false));

        // 5. Disabling compose (idle hosted plugin) resets and emits plain characters.
        assert!(!kb.key_event(10, true, false).2);
        let (k5, t5, c5) = kb.key_event(18, true, false);
        assert_eq!((k5, t5.as_str(), c5), (NativeKey::Char('e'), "e", false));
    }
}
