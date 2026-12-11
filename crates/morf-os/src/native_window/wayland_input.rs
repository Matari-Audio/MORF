use super::linux::{Ptr, WL_MARSHAL_FLAG_DESTROY as DESTROY, WlInputState, WlMarshalFlagsFn, dlclose, dlopen, protocol_interface};
use super::NativeCursor;
use crate::dnd::{DropData, InboundDropEvent, parse_uri_list};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::ptr::{null, null_mut};
use rustix::event::epoll;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1};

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
struct CursorImage { width: u32, height: u32, hot_x: u32, hot_y: u32, delay: u32 }
#[repr(C)]
struct Cursor { count: u32, images: *const *mut CursorImage, name: *const c_char }

struct Theme {
    lib: Ptr,
    theme: Ptr,
    destroy: unsafe extern "C" fn(Ptr),
    lookup: unsafe extern "C" fn(Ptr, *const c_char) -> *const Cursor,
    buffer: unsafe extern "C" fn(*mut CursorImage) -> Ptr,
}

impl Theme {
    fn load(shm: Ptr) -> Option<Self> {
        // SAFETY: libwayland-cursor consumes the live wl_shm from the same connection.
        let lib = unsafe { dlopen(c"libwayland-cursor.so.0".as_ptr(), 1) };
        if lib.is_null() { return None; }
        let theme = (|| {
            use super::linux::dlsym;
            macro_rules! opt_sym { ($name:literal, $ty:ty) => {{
                let symbol = unsafe { dlsym(lib, $name.as_ptr()) };
                if symbol.is_null() { return None; }
                unsafe { std::mem::transmute::<Ptr, $ty>(symbol) }
            }}; }
            let load = opt_sym!(c"wl_cursor_theme_load", unsafe extern "C" fn(*const c_char, i32, Ptr) -> Ptr);
            let destroy = opt_sym!(c"wl_cursor_theme_destroy", unsafe extern "C" fn(Ptr));
            let lookup = opt_sym!(c"wl_cursor_theme_get_cursor", unsafe extern "C" fn(Ptr, *const c_char) -> *const Cursor);
            let buffer = opt_sym!(c"wl_cursor_image_get_buffer", unsafe extern "C" fn(*mut CursorImage) -> Ptr);
            let size = std::env::var("XCURSOR_SIZE").ok().and_then(|s| s.parse::<i32>().ok()).unwrap_or(24).clamp(1, 256);
            let name = std::env::var("XCURSOR_THEME").ok().and_then(|s| std::ffi::CString::new(s).ok());
            let theme = unsafe { load(name.as_ref().map_or(null(), |n| n.as_ptr()), size, shm) };
            (!theme.is_null()).then_some(Self { lib, theme, destroy, lookup, buffer })
        })();
        if theme.is_none() { unsafe { dlclose(lib) }; }
        theme
    }

    fn image(&self, names: [&CStr; 3]) -> Option<(*const CursorImage, Ptr)> {
        for name in names {
            // SAFETY: libwayland-cursor owns its cursor and image arrays until theme destruction.
            unsafe {
                let Some(cursor) = (self.lookup)(self.theme, name.as_ptr()).as_ref() else { continue; };
                if cursor.count == 0 || cursor.images.is_null() { continue; }
                let image = *cursor.images;
                if image.is_null() { continue; }
                let buffer = (self.buffer)(image);
                if !buffer.is_null() { return Some((image, buffer)); }
            }
        }
        None
    }
}

impl Drop for Theme {
    fn drop(&mut self) { unsafe { (self.destroy)(self.theme); dlclose(self.lib); } }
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
    pub(super) fn init(&mut self, mf: WlMarshalFlagsFn, manager: Ptr, compositor: Ptr, surface_iface: *const c_void, version: u32, shm: Ptr) {
        self.version = version;
        // SAFETY: all proxies belong to the same Wayland connection and queue.
        unsafe {
            if manager.is_null() && !shm.is_null() && let Some(theme) = Theme::load(shm) {
                self.surface = mf(compositor, 0, surface_iface, version, 0, null::<c_void>());
                self.theme = Some(theme);
            }
        }
    }

    pub(super) fn attach(&mut self, mf: WlMarshalFlagsFn, manager: Ptr, pointer: Ptr) {
        self.detach(mf);
        if !manager.is_null() {
            self.device = unsafe { mf(manager, 1, protocol_interface::<WpCursorShapeDeviceV1>(), 1, 0, null::<c_void>(), pointer) };
        }
    }

    pub(super) fn apply(&self, mf: WlMarshalFlagsFn, pointer: Ptr, version: u32) {
        if pointer.is_null() { return; }
        let (shape, name, alias) = shape(self.requested);
        // The caller has the pointer enter serial for this window's current focus.
        unsafe {
            if !self.device.is_null() {
                mf(self.device, 1, null(), 1, 0, self.serial, shape as u32);
            } else if !self.surface.is_null() && let Some(theme) = &self.theme
                && let Some((image, buffer)) = theme.image([name, alias, c"left_ptr"])
            {
                let image = &*image;
                mf(pointer, 0, null(), version, 0, self.serial, self.surface, image.hot_x as i32, image.hot_y as i32);
                mf(self.surface, 1, null(), self.version, 0, buffer, 0i32, 0i32);
                mf(self.surface, 2, null(), self.version, 0, 0i32, 0i32, image.width as i32, image.height as i32);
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
        if !self.surface.is_null() { unsafe { mf(self.surface, 0, null(), self.version, DESTROY) }; self.surface = null_mut(); }
        self.theme.take();
    }
}

const URI_LIST: &CStr = c"text/uri-list";
const URI_LIST_UTF8: &CStr = c"text/uri-list;charset=utf-8";
const MAX_DROP_BYTES: u64 = 1024 * 1024;
const COPY: u32 = 1;

fn match_uri_mime(mime: &CStr) -> Option<&'static CStr> {
    if mime == URI_LIST { Some(URI_LIST) } else if mime == URI_LIST_UTF8 { Some(URI_LIST_UTF8) } else { None }
}

#[derive(Default)]
struct Offer { uri_mime: Option<&'static CStr>, action: u32 }
type Transfer = (Ptr, io::Take<UnixStream>, Vec<u8>);

#[derive(Default)]
pub(super) struct FileDrops {
    pub(super) device: Ptr,
    pub(super) version: u32,
    pub(super) epoll: Option<OwnedFd>,
    offers: HashMap<Ptr, Offer>,
    active: Option<Ptr>,
    foreign: Option<Ptr>,
    transfer: Option<Transfer>,
    pub(super) events: Vec<InboundDropEvent>,
}

impl FileDrops {
    fn record_mime(&mut self, offer: Ptr, mime: &CStr) {
        if let Some(matched) = match_uri_mime(mime) && let Some(entry) = self.offers.get_mut(&offer)
            && (entry.uri_mime.is_none() || matched == URI_LIST)
        {
            entry.uri_mime = Some(matched);
        }
    }
    fn release(&mut self, mf: WlMarshalFlagsFn, offer: Ptr) { let ver = self.version; self.release_with(offer, |o| unsafe { let _ = mf(o, 2, null(), ver, DESTROY); }); }
    fn release_with(&mut self, offer: Ptr, on_destroy: impl FnOnce(Ptr)) { if self.offers.remove(&offer).is_some() { on_destroy(offer); } }
    fn enter_offer_with(&mut self, on_self: bool, pos: InboundDropEvent, offer: Ptr, mut on_destroy: impl FnMut(Ptr), on_accept: impl FnOnce(Ptr, &'static CStr)) {
        if let Some(old) = self.active.take() && old != offer { self.release_with(old, &mut on_destroy); }
        if let Some(old) = self.foreign.take() && old != offer { self.release_with(old, &mut on_destroy); }
        if !offer.is_null() && on_self && self.epoll.is_some() && let Some(mime) = self.offers.get(&offer).and_then(|o| o.uri_mime) {
            self.active = Some(offer);
            on_accept(offer, mime);
            self.events.extend([InboundDropEvent::Enter(DropData::Files(Vec::new())), pos]);
        } else if !offer.is_null() { self.foreign = Some(offer); }
    }
    fn leave_offer_with(&mut self, mut on_destroy: impl FnMut(Ptr)) {
        if let Some(offer) = self.active.take() { self.release_with(offer, &mut on_destroy); self.events.push(InboundDropEvent::Leave); }
        if let Some(offer) = self.foreign.take() { self.release_with(offer, &mut on_destroy); }
    }

    pub(super) fn drain(&mut self, mf: WlMarshalFlagsFn) {
        let mut completed = None;
        self.drain_with(|offer, accepted| completed = Some((offer, accepted)));
        if let Some((offer, accepted)) = completed {
            if accepted && self.version >= 3 && self.offers.get(&offer).is_some_and(|o| o.action == COPY) {
                unsafe { mf(offer, 3, null(), self.version, 0) };
            }
            self.release(mf, offer);
        }
    }

    fn drain_with(&mut self, mut on_done: impl FnMut(Ptr, bool)) {
        let Some((offer, pipe, buf)) = self.transfer.as_mut() else { return; };
        let result = pipe.read_to_end(buf);
        if result.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock) { return; }
        let offer = *offer;
        let paths = if result.is_ok() && buf.len() as u64 <= MAX_DROP_BYTES { parse_uri_list(buf) } else { Vec::new() };
        self.transfer = None;
        let accepted = !paths.is_empty();
        self.events.push(if accepted { InboundDropEvent::Drop(DropData::Files(paths)) } else { InboundDropEvent::Leave });
        on_done(offer, accepted);
    }

    pub(super) fn destroy(&mut self, mf: WlMarshalFlagsFn, proxy_destroy: unsafe extern "C" fn(Ptr)) {
        self.transfer = None;
        (self.active, self.foreign) = (None, None);
        for (offer, _) in self.offers.drain() { unsafe { mf(offer, 2, null(), self.version, DESTROY) }; }
        if !self.device.is_null() {
            unsafe { if self.version >= 2 { mf(self.device, 2, null(), self.version, DESTROY); } else { proxy_destroy(self.device); } }
            self.device = null_mut();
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
listener!(offer_listener { mime(Ptr, Ptr, *const c_char), source_actions(Ptr, Ptr, u32), action(Ptr, Ptr, u32) });
listener!(device_listener { data_offer(Ptr, Ptr, Ptr), enter(Ptr, Ptr, u32, Ptr, i32, i32, Ptr), leave(Ptr, Ptr),
    motion(Ptr, Ptr, u32, i32, i32), drop_file(Ptr, Ptr), selection(Ptr, Ptr, Ptr) });
pub(super) use device_listener::ptr as data_device_listener;

unsafe extern "C" fn mime(data: Ptr, offer: Ptr, mime: *const c_char) {
    if data.is_null() || mime.is_null() { return; }
    unsafe { &mut *data.cast::<WlInputState>() }.drops.record_mime(offer, unsafe { CStr::from_ptr(mime) });
}
unsafe extern "C" fn source_actions(_: Ptr, _: Ptr, _: u32) {}
unsafe extern "C" fn action(data: Ptr, offer: Ptr, action: u32) {
    if !data.is_null() && let Some(offer) = unsafe { &mut *data.cast::<WlInputState>() }.drops.offers.get_mut(&offer) { offer.action = action; }
}
unsafe extern "C" fn data_offer(data: Ptr, _: Ptr, offer: Ptr) {
    if data.is_null() || offer.is_null() { return; }
    let st = unsafe { &mut *data.cast::<WlInputState>() };
    st.drops.offers.insert(offer, Offer::default());
    unsafe { (st.proxy_add_listener)(offer, offer_listener::ptr(), data) };
}
unsafe extern "C" fn selection(data: Ptr, _: Ptr, offer: Ptr) {
    if !data.is_null() { let st = unsafe { &mut *data.cast::<WlInputState>() }; st.drops.release(st.marshal_flags, offer); }
}
unsafe extern "C" fn enter(data: Ptr, _: Ptr, serial: u32, surface: Ptr, x: i32, y: i32, offer: Ptr) {
    if data.is_null() { return; }
    let st = unsafe { &mut *data.cast::<WlInputState>() };
    let (mf, ver) = (st.marshal_flags, st.drops.version);
    st.drops.enter_offer_with(surface == st.surface, hover(x, y, st.scale), offer, |o| unsafe { let _ = mf(o, 2, null(), ver, DESTROY); }, |o, mime| unsafe {
        mf(o, 0, null(), ver, 0, serial, mime.as_ptr());
        if ver >= 3 { mf(o, 4, null(), ver, 0, COPY, COPY); }
    });
}
fn hover(x: i32, y: i32, scale: f32) -> InboundDropEvent { InboundDropEvent::Hover { x: x as f32 * scale / 256.0, y: y as f32 * scale / 256.0 } }
unsafe extern "C" fn motion(data: Ptr, _: Ptr, _: u32, x: i32, y: i32) {
    if !data.is_null() { let st = unsafe { &mut *data.cast::<WlInputState>() }; if st.drops.active.is_some() { st.drops.events.push(hover(x, y, st.scale)); } }
}
unsafe extern "C" fn leave(data: Ptr, _: Ptr) {
    if !data.is_null() { let st = unsafe { &mut *data.cast::<WlInputState>() }; let (mf, ver) = (st.marshal_flags, st.drops.version); st.drops.leave_offer_with(|o| unsafe { let _ = mf(o, 2, null(), ver, DESTROY); }); }
}
unsafe extern "C" fn drop_file(data: Ptr, _: Ptr) {
    if data.is_null() { return; }
    let st = unsafe { &mut *data.cast::<WlInputState>() };
    let Some(offer) = st.drops.active.take() else { return; };
    if let Some(epoll) = &st.drops.epoll && let Ok((rx, tx)) = UnixStream::pair()
        && rx.set_nonblocking(true).is_ok()
        && epoll::add(epoll, rx.as_fd(), epoll::EventData::new_u64(0), epoll::EventFlags::IN).is_ok()
    {
        if let Some((old, _, _)) = st.drops.transfer.take() { st.drops.release(st.marshal_flags, old); }
        let mime = st.drops.offers.get(&offer).and_then(|o| o.uri_mime).unwrap_or(URI_LIST);
        // libwayland duplicates the transmitted fd before returning.
        unsafe { (st.marshal_flags)(offer, 1, null(), st.drops.version, 0, mime.as_ptr(), tx.as_raw_fd()) };
        st.drops.transfer = Some((offer, rx.take(MAX_DROP_BYTES + 1), Vec::new()));
    } else {
        st.drops.release(st.marshal_flags, offer);
        st.drops.events.push(InboundDropEvent::Leave);
    }
}

fn read_keymap_bytes(file: &std::fs::File, size: u32) -> Option<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    if !(1..=1_048_576).contains(&size) { return None; }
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

pub(super) struct Keyboard {
    api: &'static xkbcommon_dl::XkbCommon,
    state: *mut xkbcommon_dl::xkb_state,
}

impl Keyboard {
    pub(super) fn read(file: std::fs::File, size: u32) -> Option<Self> {
        use xkbcommon_dl::{xkb_context_flags, xkb_keymap_compile_flags, xkb_keymap_format};
        let bytes = read_keymap_bytes(&file, size)?;
        let text = CStr::from_bytes_until_nul(&bytes).ok()?;
        let api = xkbcommon_dl::xkbcommon_option()?;
        // SAFETY: each constructor is checked, and child objects retain their parent.
        unsafe {
            let ctx = (api.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
            if ctx.is_null() { return None; }
            let map = (api.xkb_keymap_new_from_string)(ctx, text.as_ptr(), xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1, xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS);
            (api.xkb_context_unref)(ctx);
            if map.is_null() { return None; }
            let state = (api.xkb_state_new)(map);
            (api.xkb_keymap_unref)(map);
            (!state.is_null()).then(|| Self { api, state })
        }
    }

    pub(super) fn update(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) -> super::NativeMods {
        use xkbcommon_dl::{xkb_state_component, XKB_MOD_NAME_ALT, XKB_MOD_NAME_CTRL, XKB_MOD_NAME_LOGO, XKB_MOD_NAME_SHIFT};
        unsafe {
            (self.api.xkb_state_update_mask)(self.state, depressed, latched, locked, 0, 0, group);
            let active = |name: &[u8]| (self.api.xkb_state_mod_name_is_active)(self.state, name.as_ptr().cast(), xkb_state_component::XKB_STATE_MODS_EFFECTIVE) > 0;
            super::NativeMods { shift: active(XKB_MOD_NAME_SHIFT), ctrl: active(XKB_MOD_NAME_CTRL), alt: active(XKB_MOD_NAME_ALT), meta: active(XKB_MOD_NAME_LOGO) }
        }
    }

    /// The keysym `evdev` produces in the current state.
    pub(super) fn sym(&self, evdev: u32) -> u32 {
        // SAFETY: `state` is the live state this keyboard owns.
        unsafe { (self.api.xkb_state_key_get_one_sym)(self.state, evdev.saturating_add(8)) }
    }

    pub(super) fn key(&self, evdev: u32) -> (super::NativeKey, String) {
        let keycode = evdev.saturating_add(8);
        let (sym, text) = unsafe {
            ((self.api.xkb_state_key_get_one_sym)(self.state, keycode), (self.api.xkb_state_key_get_utf32)(self.state, keycode))
        };
        let text = char::from_u32(text).filter(|c| !c.is_control()).map_or_else(String::new, |c| c.to_string());
        (super::linux::x11_keysym(sym.into(), &text), text)
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) { unsafe { (self.api.xkb_state_unref)(self.state) }; }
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
        let mut f = std::fs::OpenOptions::new().create(true).truncate(true).read(true).write(true).open(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        f.write_all(b"xkb_keymap {}\0\0\0").unwrap();
        assert_eq!(f.stream_position().unwrap(), 16);
        let bytes = read_keymap_bytes(&f, 16).unwrap();
        assert_eq!(CStr::from_bytes_until_nul(&bytes).unwrap(), c"xkb_keymap {}");
        assert_eq!(f.stream_position().unwrap(), 16, "pread must not mutate shared compositor fd offset");
    }

    #[test]
    fn file_drops_drain_handles_partial_nonblocking_chunks_and_eof() {
        use std::io::Write;
        let (rx, mut tx) = UnixStream::pair().unwrap();
        rx.set_nonblocking(true).unwrap();
        let mut drops = FileDrops { transfer: Some((null_mut(), rx.take(MAX_DROP_BYTES + 1), Vec::new())), ..Default::default() };
        let mut done = None;
        tx.write_all(b"file:///tmp/a").unwrap();
        drops.drain_with(|_, ok| done = Some(ok));
        assert!(drops.transfer.is_some() && drops.events.is_empty() && done.is_none());
        tx.write_all(b"%20b.wav\r\n").unwrap();
        drop(tx);
        drops.drain_with(|_, ok| done = Some(ok));
        assert!(drops.transfer.is_none() && done == Some(true));
        assert_eq!(drops.events, vec![InboundDropEvent::Drop(DropData::Files(vec!["/tmp/a b.wav".into()]))]);
    }

    #[test]
    fn foreign_surface_enter_defers_offer_destroy_until_leave_or_next_enter() {
        let (o1, o2, mut destroyed, mut d) = (3usize as Ptr, 4usize as Ptr, Vec::new(), FileDrops::default());
        d.offers.extend([(o1, Offer { uri_mime: Some(URI_LIST), action: 0 }), (o2, Offer { uri_mime: Some(URI_LIST), action: 0 })]);
        d.enter_offer_with(false, hover(0, 0, 1.0), o1, |o| destroyed.push(o), |_, _| panic!("foreign must not accept"));
        assert!(destroyed.is_empty() && d.foreign == Some(o1) && d.events.is_empty());
        d.enter_offer_with(false, hover(0, 0, 1.0), o2, |o| destroyed.push(o), |_, _| panic!("foreign must not accept"));
        assert!(destroyed == [o1] && d.foreign == Some(o2));
        d.leave_offer_with(|o| destroyed.push(o));
        assert!(destroyed == [o1, o2] && d.foreign.is_none() && d.events.is_empty());
    }

    #[test]
    fn inbound_offers_accept_uri_list_and_utf8_variant() {
        let (o1, o2, o3) = (11usize as Ptr, 12usize as Ptr, 13usize as Ptr);
        let mut drops = FileDrops { epoll: epoll::create(epoll::CreateFlags::CLOEXEC).ok(), ..Default::default() };
        for o in [o1, o2, o3] { drops.offers.insert(o, Offer::default()); }
        drops.record_mime(o1, c"text/uri-list;charset=utf-8");
        drops.record_mime(o2, c"text/uri-list;charset=utf-8");
        drops.record_mime(o2, c"text/uri-list");
        drops.record_mime(o3, c"text/plain");
        let mut accepted = Vec::new();
        drops.enter_offer_with(true, hover(0, 0, 1.0), o1, |_| {}, |o, m| accepted.push((o, m)));
        drops.enter_offer_with(true, hover(0, 0, 1.0), o2, |_| {}, |o, m| accepted.push((o, m)));
        drops.enter_offer_with(true, hover(0, 0, 1.0), o3, |_| {}, |o, m| accepted.push((o, m)));
        assert_eq!(accepted, vec![(o1, URI_LIST_UTF8), (o2, URI_LIST)]);
        assert_eq!(drops.active, None);
        assert_eq!(drops.foreign, Some(o3));
    }
}