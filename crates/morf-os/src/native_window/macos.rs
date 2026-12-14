//! Native macOS AppKit / CoreGraphics window backend (`objc2` runtime).

use super::{
    NativeCursor, NativeEvent, NativeImeEvent, NativeKey, NativeMods, RawSurfaceHandle,
    WindowError, macos_key_from_parts, macos_screen_rect_to_top_left,
    macos_top_left_to_screen_origin,
};
use crate::dnd::{DropData, InboundDropEvent};
use objc2::runtime::Bool;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, Once};
use std::{cell::RefCell, collections::HashMap};

type Ptr = *mut c_void;

#[repr(C)] #[derive(Copy, Clone)] struct NsPoint { x: f64, y: f64 }
#[repr(C)] #[derive(Copy, Clone, Default)] struct NsRect { x: f64, y: f64, w: f64, h: f64 }
#[repr(C)] #[derive(Copy, Clone)] struct NsSize { w: f64, h: f64 }
#[repr(C)] #[derive(Copy, Clone)] struct NsRange { location: usize, length: usize }
#[repr(C)] struct ObjcSuper { receiver: Ptr, class: Ptr }
#[repr(C)]
struct CfRunLoopSourceContext {
    version: isize,
    info: Ptr,
    retain: Option<unsafe extern "C" fn(Ptr) -> Ptr>,
    release: Option<unsafe extern "C" fn(Ptr)>,
    copy_description: Option<unsafe extern "C" fn(Ptr) -> Ptr>,
    equal: Option<unsafe extern "C" fn(Ptr, Ptr) -> u8>,
    hash: Option<unsafe extern "C" fn(Ptr) -> usize>,
    schedule: Option<unsafe extern "C" fn(Ptr, Ptr, Ptr)>,
    cancel: Option<unsafe extern "C" fn(Ptr, Ptr, Ptr)>,
    perform: Option<unsafe extern "C" fn(Ptr)>,
}

#[link(name = "objc")]
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    fn objc_getClass(n: *const c_char) -> Ptr;
    fn objc_getProtocol(n: *const c_char) -> Ptr;
    fn objc_allocateClassPair(superclass: Ptr, name: *const c_char, extra: usize) -> Ptr;
    fn objc_registerClassPair(cls: Ptr);
    fn class_addMethod(cls: Ptr, sel: Ptr, imp: Ptr, types: *const c_char) -> i8;
    fn class_addProtocol(cls: Ptr, protocol: Ptr) -> i8;
    fn sel_registerName(n: *const c_char) -> Ptr;
    fn objc_msgSend();
    fn objc_msgSendSuper();
    #[cfg(target_arch = "x86_64")]
    fn objc_msgSend_stret();
    fn pthread_main_np() -> i32;
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Ptr;
    fn CGColorSpaceRelease(space: Ptr);
    fn CGDataProviderCreateWithData(info: Ptr, data: *const c_void, size: usize, release_data: Option<unsafe extern "C" fn(Ptr, *const c_void, usize)>) -> Ptr;
    fn CGDataProviderRelease(provider: Ptr);
    fn CGImageCreate(width: usize, height: usize, bits_per_component: usize, bits_per_pixel: usize, bytes_per_row: usize, space: Ptr, bitmap_info: u32, provider: Ptr, decode: *const f64, should_interpolate: bool, intent: i32) -> Ptr;
    fn CGImageRelease(image: Ptr);
    fn CGMainDisplayID() -> u32;
    fn CGDisplayCopyDisplayMode(display: u32) -> Ptr;
    fn CGDisplayModeGetRefreshRate(mode: Ptr) -> f64;
    fn CGDisplayModeRelease(mode: Ptr);
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: Ptr;
    fn CFRunLoopGetCurrent() -> Ptr;
    fn CFRunLoopWakeUp(rl: Ptr);
    fn CFRunLoopSourceCreate(allocator: Ptr, order: isize, context: *mut CfRunLoopSourceContext) -> Ptr;
    fn CFRunLoopSourceSignal(source: Ptr);
    fn CFRunLoopSourceInvalidate(source: Ptr);
    fn CFRunLoopAddSource(rl: Ptr, source: Ptr, mode: Ptr);
    fn CFRunLoopRemoveSource(rl: Ptr, source: Ptr, mode: Ptr);
    fn CFRetain(cf: Ptr) -> Ptr;
    fn CFRelease(cf: Ptr);
    fn CFRunLoopRunInMode(mode: Ptr, seconds: f64, return_after_source_handled: u8) -> i32;
}

unsafe extern "C" fn wake_source_perform(_info: Ptr) {}

#[derive(Debug)]
struct MacWakeInner { rl: Ptr, source: Ptr }
unsafe impl Send for MacWakeInner {}

#[derive(Debug)]
pub(super) struct MacWake(Mutex<MacWakeInner>);
impl MacWake {
    fn current() -> Self {
        let rl = unsafe { CFRunLoopGetCurrent() };
        let mut source = null_mut();
        if !rl.is_null() {
            unsafe { CFRetain(rl) };
            let mut ctx = CfRunLoopSourceContext {
                version: 0, info: null_mut(), retain: None, release: None,
                copy_description: None, equal: None, hash: None,
                schedule: None, cancel: None, perform: Some(wake_source_perform),
            };
            source = unsafe { CFRunLoopSourceCreate(null_mut(), 0, &mut ctx) };
            if !source.is_null() {
                unsafe { CFRunLoopAddSource(rl, source, kCFRunLoopDefaultMode) };
            }
        }
        Self(Mutex::new(MacWakeInner { rl, source }))
    }
    pub(super) fn wake(&self) {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !g.source.is_null() { unsafe { CFRunLoopSourceSignal(g.source) }; }
        if !g.rl.is_null() { unsafe { CFRunLoopWakeUp(g.rl) }; }
    }
    fn detach(&self) {
        let (rl, source) = {
            let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let pair = (g.rl, g.source);
            g.rl = null_mut();
            g.source = null_mut();
            pair
        };
        if !source.is_null() {
            if !rl.is_null() { unsafe { CFRunLoopRemoveSource(rl, source, kCFRunLoopDefaultMode) }; }
            unsafe { CFRunLoopSourceInvalidate(source); CFRelease(source); }
        }
        if !rl.is_null() { unsafe { CFRelease(rl) }; }
    }
}
impl Drop for MacWake {
    fn drop(&mut self) { self.detach(); }
}

macro_rules! objc_calls {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)+) => {$(
        unsafe fn $name(receiver: Ptr, selector: Ptr, $($arg: $ty),*) -> $ret {
            let send: unsafe extern "C" fn(Ptr, Ptr, $($ty),*) -> $ret =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            unsafe { send(receiver, selector, $($arg),*) }
        }
    )+};
}
objc_calls! {
    m0() -> Ptr; mv() -> (); mp(value: Ptr) -> (); mb(value: Bool) -> (); mu(value: usize) -> (); mi(value: isize) -> ();
    mf(value: f64) -> (); m_real() -> f64; m_short() -> u16; m_index() -> usize; m_isize() -> isize; m_u32() -> u32; m_bool() -> Bool;
    m_bool_arg(value: Ptr) -> Bool; m_bool_two(first: Ptr, second: Ptr) -> Bool;
    m_cstr(value: *const c_char) -> Ptr; m_obj(value: Ptr) -> Ptr; m_at(index: usize) -> Ptr;
    m_two(first: Ptr, second: Ptr) -> Ptr; m_set_size(size: NsSize) -> ();
    mr(rect: NsRect) -> Ptr; m_set_frame(rect: NsRect, display: Bool) -> (); minit(rect: NsRect, mask: usize, backing: usize, defer: Bool) -> Ptr;
    m_track(rect: NsRect, options: usize, owner: Ptr, info: Ptr) -> Ptr;
    madd(child: Ptr, order: isize) -> (); m_point() -> NsPoint; mc(point: NsPoint, view: Ptr) -> NsPoint;
    point_arg(point: NsPoint) -> NsPoint; cursor_rect(rect: NsRect, cursor: Ptr) -> ();
    frame_cursor(position: usize, directions: usize) -> Ptr;
}

unsafe fn rect_message(receiver: Ptr, selector: Ptr) -> NsRect {
    #[cfg(target_arch = "x86_64")]
    {
        let mut out = NsRect::default();
        let send: unsafe extern "C" fn(*mut NsRect, Ptr, Ptr) = unsafe { std::mem::transmute(objc_msgSend_stret as *const ()) };
        unsafe { send(&mut out, receiver, selector) };
        out
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let send: unsafe extern "C" fn(Ptr, Ptr) -> NsRect = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { send(receiver, selector) }
    }
}

unsafe fn rect_arg_message(receiver: Ptr, selector: Ptr, arg: NsRect) -> NsRect {
    #[cfg(target_arch = "x86_64")]
    {
        let mut out = NsRect::default();
        let send: unsafe extern "C" fn(*mut NsRect, Ptr, Ptr, NsRect) = unsafe { std::mem::transmute(objc_msgSend_stret as *const ()) };
        unsafe { send(&mut out, receiver, selector, arg) };
        out
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let send: unsafe extern "C" fn(Ptr, Ptr, NsRect) -> NsRect = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { send(receiver, selector, arg) }
    }
}

unsafe fn convert_rect_to_view(receiver: Ptr, rect: NsRect, target: Ptr) -> NsRect {
    let selector = sel(b"convertRect:toView:\0");
    #[cfg(target_arch = "x86_64")]
    {
        let mut out = NsRect::default();
        let send: unsafe extern "C" fn(*mut NsRect, Ptr, Ptr, NsRect, Ptr) = unsafe { std::mem::transmute(objc_msgSend_stret as *const ()) };
        unsafe { send(&mut out, receiver, selector, rect, target) };
        out
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let send: unsafe extern "C" fn(Ptr, Ptr, NsRect, Ptr) -> NsRect = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { send(receiver, selector, rect, target) }
    }
}

struct AppKitEventQueue {
    events: Vec<NativeEvent>,
    ime_events: Vec<NativeImeEvent>,
    drops: Vec<InboundDropEvent>,
    scale: f64,
    dragging: bool,
    family: usize,
    cursor: NativeCursor,
    drag_event: super::dnd_outbound::RetainedEventSlot<Ptr>,
    last_pos: (f32, f32),
    last_input_ms: u32,
    keys: crate::keys::KeyGate,
    ime_rect: Option<crate::LogicalRect>,
    marked_text: String,
    ime_handled_keydown: bool,
}

fn replace_drag_event(q: &mut AppKitEventQueue, ev: Ptr) {
    let next = (!ev.is_null()).then_some(ev);
    q.drag_event.replace(next, |e| unsafe { let _ = m0(e, sel(b"retain\0")); }, |old| unsafe { mv(old, sel(b"release\0")) });
}

thread_local! { static VIEWS: RefCell<HashMap<usize, AppKitEventQueue>> = RefCell::default(); }
fn with_view<T>(view: Ptr, f: impl FnOnce(&mut AppKitEventQueue) -> T) -> Option<T> {
    VIEWS.try_with(|views| views.borrow_mut().get_mut(&(view as usize)).map(f)).ok().flatten()
}
fn push_view_event(view: Ptr, ev: NativeEvent) { with_view(view, |q| q.events.push(ev)); }
fn view_scale(view: Ptr) -> f64 { with_view(view, |q| q.scale).unwrap_or(1.0) }
fn class(name: &CStr) -> Ptr { unsafe { objc_getClass(name.as_ptr()) } }
unsafe fn ns_string(text: &CStr) -> Ptr { unsafe { m_cstr(class(c"NSString"), sel(b"stringWithUTF8String:\0"), text.as_ptr()) } }

fn ns_mods(ev: Ptr) -> NativeMods {
    let f = unsafe { m_index(ev, sel(b"modifierFlags\0")) };
    NativeMods { shift: (f & (1 << 17)) != 0, ctrl: (f & (1 << 18)) != 0, alt: (f & (1 << 19)) != 0, meta: (f & (1 << 20)) != 0 }
}
fn record_event_time(view: Ptr, ev: Ptr) {
    if ev.is_null() { return; }
    let ts_sec = unsafe { m_real(ev, sel(b"timestamp\0")) };
    if ts_sec.is_finite() && ts_sec >= 0.0 {
        let ms = (ts_sec * 1000.0) as u64 as u32;
        with_view(view, |q| q.last_input_ms = ms);
    }
}
fn ns_point_phys(view: Ptr, event: Ptr, selector: &[u8]) -> (f32, f32) {
    let pt = unsafe { mc(view, sel(b"convertPoint:fromView:\0"), m_point(event, sel(selector)), null_mut()) };
    let scale = view_scale(view);
    ((pt.x * scale) as f32, (pt.y * scale) as f32)
}

unsafe fn ns_string_or_attributed_to_rust(obj: Ptr) -> String {
    if obj.is_null() { return String::new(); }
    let attr_cls = class(c"NSAttributedString");
    let ns_str = if !attr_cls.is_null() && unsafe { m_bool_arg(obj, sel(b"isKindOfClass:\0"), attr_cls) }.as_bool() {
        unsafe { m0(obj, sel(b"string\0")) }
    } else {
        obj
    };
    if ns_str.is_null() { return String::new(); }
    let utf8: *const c_char = unsafe { m0(ns_str, sel(b"UTF8String\0")) }.cast();
    if utf8.is_null() { String::new() } else { unsafe { CStr::from_ptr(utf8) }.to_string_lossy().into_owned() }
}

fn ns_event_chars_sel(ev: Ptr, selector: &[u8]) -> String {
    unsafe {
        let ns = m0(ev, sel(selector));
        if ns.is_null() { return String::new(); }
        let utf8: *const c_char = m0(ns, sel(b"UTF8String\0")).cast();
        if utf8.is_null() { String::new() } else { CStr::from_ptr(utf8).to_string_lossy().chars().filter(|c| !c.is_control()).collect() }
    }
}
fn ns_event_chars(ev: Ptr) -> String { ns_event_chars_sel(ev, b"characters\0") }
fn ns_event_chars_ignoring_mods(ev: Ptr) -> String { ns_event_chars_sel(ev, b"charactersIgnoringModifiers\0") }

unsafe fn primary_screen_height() -> f64 {
    let cls = unsafe { objc_getClass(c"NSScreen".as_ptr()) };
    if cls.is_null() { return 1080.0; }
    let screens = unsafe { m0(cls, sel(b"screens\0")) };
    let primary = if !screens.is_null() && unsafe { m_index(screens, sel(b"count\0")) } > 0 {
        unsafe { m_at(screens, sel(b"objectAtIndex:\0"), 0) }
    } else {
        unsafe { m0(cls, sel(b"mainScreen\0")) }
    };
    if primary.is_null() { return 1080.0; }
    let frame = unsafe { rect_message(primary, sel(b"frame\0")) };
    if frame.h.is_finite() && frame.h > 0.0 { frame.h } else { 1080.0 }
}

unsafe extern "C" fn yes_imp(_self: Ptr, _cmd: Ptr) -> Bool { Bool::YES }
unsafe extern "C" fn mouse_down_imp(v: Ptr, _: Ptr, ev: Ptr) {
    record_event_time(v, ev);
    let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0");
    let mods = ns_mods(ev);
    with_view(v, |q| { replace_drag_event(q, ev); q.last_pos = (x, y); q.events.push(NativeEvent::PointerDown(1, x, y, mods)); });
}
unsafe extern "C" fn mouse_dragged_imp(v: Ptr, _: Ptr, ev: Ptr) {
    let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0");
    let mods = ns_mods(ev);
    with_view(v, |q| { replace_drag_event(q, ev); q.last_pos = (x, y); q.events.push(NativeEvent::PointerMove(x, y, mods)); });
}
unsafe extern "C" fn mouse_up_imp(v: Ptr, _: Ptr, ev: Ptr) {
    record_event_time(v, ev);
    let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0");
    let mods = ns_mods(ev);
    with_view(v, |q| { replace_drag_event(q, null_mut()); q.last_pos = (x, y); q.events.push(NativeEvent::PointerUp(1, x, y, mods)); });
}
unsafe extern "C" fn right_mouse_down_imp(v: Ptr, _: Ptr, ev: Ptr) { record_event_time(v, ev); let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0"); push_view_event(v, NativeEvent::PointerDown(3, x, y, ns_mods(ev))); }
unsafe extern "C" fn right_mouse_up_imp(v: Ptr, _: Ptr, ev: Ptr) { record_event_time(v, ev); let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0"); push_view_event(v, NativeEvent::PointerUp(3, x, y, ns_mods(ev))); }
unsafe extern "C" fn other_mouse_down_imp(v: Ptr, _: Ptr, ev: Ptr) { record_event_time(v, ev); let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0"); push_view_event(v, NativeEvent::PointerDown(2, x, y, ns_mods(ev))); }
unsafe extern "C" fn other_mouse_up_imp(v: Ptr, _: Ptr, ev: Ptr) { record_event_time(v, ev); let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0"); push_view_event(v, NativeEvent::PointerUp(2, x, y, ns_mods(ev))); }
unsafe extern "C" fn mouse_moved_imp(v: Ptr, _: Ptr, ev: Ptr) {
    let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0");
    let mods = ns_mods(ev);
    with_view(v, |q| { q.last_pos = (x, y); q.events.push(NativeEvent::PointerMove(x, y, mods)); });
}
unsafe extern "C" fn scroll_wheel_imp(v: Ptr, _: Ptr, ev: Ptr) {
    unsafe {
        let unit = if m_bool(ev, sel(b"hasPreciseScrollingDeltas\0")).as_bool() { 10.0 } else { 1.0 };
        let x = -m_real(ev, sel(b"scrollingDeltaX\0")) as f32 / unit;
        let y = m_real(ev, sel(b"scrollingDeltaY\0")) as f32 / unit;
        push_view_event(v, NativeEvent::Wheel(x, y, ns_mods(ev)));
    }
}
unsafe extern "C" fn set_frame_size(v: Ptr, cmd: Ptr, size: NsSize) {
    unsafe {
        let sup = ObjcSuper { receiver: v, class: class(c"NSView") };
        let send: unsafe extern "C" fn(*const ObjcSuper, Ptr, NsSize) = std::mem::transmute(objc_msgSendSuper as *const ());
        send(&sup, cmd, size);
    }
    let s = view_scale(v);
    push_view_event(v, NativeEvent::Resize((size.w * s).round() as u32, (size.h * s).round() as u32));
}
unsafe extern "C" fn backing_changed(v: Ptr, cmd: Ptr) {
    unsafe {
        let sup = ObjcSuper { receiver: v, class: class(c"NSView") };
        let send: unsafe extern "C" fn(*const ObjcSuper, Ptr) = std::mem::transmute(objc_msgSendSuper as *const ());
        send(&sup, cmd);
    }
    let scale = query_scale(v);
    let changed = with_view(v, |q| {
        if q.scale == scale { return false; }
        q.scale = scale;
        q.events.push(NativeEvent::ScaleChanged(scale));
        true
    }).unwrap_or(false);
    if changed {
        unsafe {
            mf(m0(v, sel(b"layer\0")), sel(b"setContentsScale:\0"), scale);
            let r = rect_message(v, sel(b"bounds\0"));
            push_view_event(v, NativeEvent::Resize((r.w * scale).round() as u32, (r.h * scale).round() as u32));
        }
    }
}
unsafe fn appkit_cursor(cursor: NativeCursor) -> Ptr {
    let name: &[u8] = match cursor {
        NativeCursor::Default | NativeCursor::Move => b"arrowCursor\0",
        NativeCursor::Pointer => b"pointingHandCursor\0", NativeCursor::Text => b"IBeamCursor\0",
        NativeCursor::Grab => b"openHandCursor\0", NativeCursor::Grabbing => b"closedHandCursor\0",
        NativeCursor::EwResize => b"resizeLeftRightCursor\0", NativeCursor::NsResize => b"resizeUpDownCursor\0",
        NativeCursor::NwseResize | NativeCursor::NeswResize | NativeCursor::Crosshair => b"crosshairCursor\0",
        NativeCursor::NotAllowed => b"operationNotAllowedCursor\0",
    };
    unsafe {
        let cls = class(c"NSCursor");
        let diagonal = sel(b"frameResizeCursorFromPosition:inDirections:\0");
        if matches!(cursor, NativeCursor::NwseResize | NativeCursor::NeswResize)
            && m_bool_arg(cls, sel(b"respondsToSelector:\0"), diagonal).as_bool()
        {
            let top = if cursor == NativeCursor::NwseResize { 1 | 2 } else { 1 | 8 };
            return frame_cursor(cls, diagonal, top, 3);
        }
        m0(cls, sel(name))
    }
}
unsafe extern "C" fn reset_cursor_rects(view: Ptr, _: Ptr) {
    let Some(cursor) = with_view(view, |q| q.cursor) else { return; };
    unsafe {
        let cur = appkit_cursor(cursor);
        if !cur.is_null() { cursor_rect(view, sel(b"addCursorRect:cursor:\0"), rect_message(view, sel(b"bounds\0")), cur); }
    }
}
unsafe extern "C" fn mouse_entered(v: Ptr, _: Ptr, ev: Ptr) {
    push_view_event(v, NativeEvent::PointerEnter);
    unsafe { mouse_moved_imp(v, null_mut(), ev) };
}
unsafe extern "C" fn mouse_exited(v: Ptr, _: Ptr, _: Ptr) { push_view_event(v, NativeEvent::PointerLeave); }
unsafe extern "C" fn gain_focus(v: Ptr, _: Ptr) -> Bool { push_view_event(v, NativeEvent::FocusChanged(true)); Bool::YES }
unsafe extern "C" fn lose_focus(v: Ptr, _: Ptr) -> Bool {
    with_view(v, |q| {
        if !q.marked_text.is_empty() {
            q.marked_text.clear();
            q.ime_events.push(NativeImeEvent::Clear);
        }
        q.events.push(NativeEvent::FocusChanged(false));
    });
    Bool::YES
}
unsafe extern "C" fn request_close(v: Ptr, _: Ptr, _: Ptr) -> Bool { push_view_event(v, NativeEvent::CloseRequested); Bool::NO }

fn file_paths(drag: Ptr) -> Vec<String> {
    unsafe {
        let pb = m0(drag, sel(b"draggingPasteboard\0"));
        let classes = m_obj(class(c"NSArray"), sel(b"arrayWithObject:\0"), class(c"NSURL"));
        let urls = m_two(pb, sel(b"readObjectsForClasses:options:\0"), classes, null_mut());
        (0..m_index(urls, sel(b"count\0"))).filter_map(|i| {
            let url = m_at(urls, sel(b"objectAtIndex:\0"), i);
            if !m_bool(url, sel(b"isFileURL\0")).as_bool() { return None; }
            let resolved = m0(url, sel(b"filePathURL\0"));
            let utf8 = m0(m0(if resolved.is_null() { url } else { resolved }, sel(b"path\0")), sel(b"UTF8String\0")).cast::<c_char>();
            (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
        }).collect()
    }
}
unsafe extern "C" fn drag_entered(v: Ptr, _: Ptr, drag: Ptr) -> usize {
    if unsafe { m_index(drag, sel(b"draggingSourceOperationMask\0")) } & 1 == 0 { return 0; }
    let paths = file_paths(drag);
    with_view(v, |q| {
        q.dragging = !paths.is_empty();
        if q.dragging { q.drops.push(InboundDropEvent::Enter(DropData::Files(paths))); }
    });
    unsafe { drag_updated(v, null_mut(), drag) }
}
unsafe extern "C" fn drag_updated(v: Ptr, _: Ptr, drag: Ptr) -> usize {
    let copy = unsafe { m_index(drag, sel(b"draggingSourceOperationMask\0")) } & 1;
    if copy == 0 { return 0; }
    let (x, y) = ns_point_phys(v, drag, b"draggingLocation\0");
    with_view(v, |q| {
        if !q.dragging { return 0; }
        q.drops.push(InboundDropEvent::Hover { x, y });
        copy
    }).unwrap_or(0)
}
unsafe extern "C" fn drag_exited(v: Ptr, _: Ptr, _: Ptr) {
    with_view(v, |q| if std::mem::take(&mut q.dragging) { q.drops.push(InboundDropEvent::Leave); });
}
unsafe extern "C" fn drag_performed(v: Ptr, _: Ptr, drag: Ptr) -> Bool {
    let paths = file_paths(drag);
    Bool::new(with_view(v, |q| {
        q.dragging = false;
        let valid = !paths.is_empty();
        q.drops.push(if valid { InboundDropEvent::Drop(DropData::Files(paths)) } else { InboundDropEvent::Leave });
        valid
    }).unwrap_or(false))
}

/// Intercepts Cmd/Ctrl key equivalents (e.g. Cmd+C/V/X/Z/A) when this view is first responder
/// and `KeyClaims` claims them, preventing the host DAW's menu bar from stealing them.
unsafe extern "C" fn perform_key_equivalent_imp(v: Ptr, cmd: Ptr, ev: Ptr) -> Bool {
    let mods = ns_mods(ev);
    let is_first = unsafe {
        let win = m0(v, sel(b"window\0"));
        !win.is_null() && m0(win, sel(b"firstResponder\0")) == v
    };
    if is_first && (mods.meta || mods.ctrl) {
        let code = unsafe { m_short(ev, sel(b"keyCode\0")) };
        let unmodified = ns_event_chars_ignoring_mods(ev);
        let typed = ns_event_chars(ev);
        let key = macos_key_from_parts(code, &unmodified, &typed);
        let kept = with_view(v, |q| q.keys.admit(key, &typed, mods, true)).unwrap_or(false);
        if kept {
            record_event_time(v, ev);
            push_view_event(v, NativeEvent::KeyDown { key, text: typed, mods });
            return Bool::YES;
        }
    }
    unsafe {
        let sup = ObjcSuper { receiver: v, class: class(c"NSView") };
        let send: unsafe extern "C" fn(*const ObjcSuper, Ptr, Ptr) -> Bool = std::mem::transmute(objc_msgSendSuper as *const ());
        send(&sup, cmd, ev)
    }
}

/// Whether the editor keeps a key; one it does not keep goes up the responder chain to the host.
unsafe fn admit_key(v: Ptr, cmd: Ptr, ev: Ptr, pressed: bool) -> Option<(NativeKey, String, NativeMods)> {
    let code = unsafe { m_short(ev, sel(b"keyCode\0")) };
    let unmodified = ns_event_chars_ignoring_mods(ev);
    let text = ns_event_chars(ev);
    let (key, mods) = (macos_key_from_parts(code, &unmodified, &text), ns_mods(ev));
    if with_view(v, |q| q.keys.admit(key, &text, mods, pressed)).unwrap_or(true) {
        record_event_time(v, ev);
        return Some((key, text, mods));
    }
    push_view_event(v, NativeEvent::KeyPassed { key, mods, pressed, xkb: None });
    unsafe {
        let sup = ObjcSuper { receiver: v, class: class(c"NSView") };
        let send: unsafe extern "C" fn(*const ObjcSuper, Ptr, Ptr) = std::mem::transmute(objc_msgSendSuper as *const ());
        send(&sup, cmd, ev);
    }
    None
}

unsafe extern "C" fn key_down_imp(v: Ptr, cmd: Ptr, ev: Ptr) {
    let Some((key, text, mods)) = (unsafe { admit_key(v, cmd, ev, true) }) else { return; };
    let route_to_ime = with_view(v, |q| {
        let active = (q.ime_rect.is_some() || !q.marked_text.is_empty()) && !mods.ctrl && !mods.meta;
        q.ime_handled_keydown = false;
        active
    }).unwrap_or(false);
    if route_to_ime {
        unsafe {
            let arr = m_obj(class(c"NSArray"), sel(b"arrayWithObject:\0"), ev);
            if !arr.is_null() {
                mp(v, sel(b"interpretKeyEvents:\0"), arr);
            }
        }
        if with_view(v, |q| std::mem::take(&mut q.ime_handled_keydown)).unwrap_or(false) {
            return;
        }
    }
    push_view_event(v, NativeEvent::KeyDown { key, text, mods });
}
unsafe extern "C" fn key_up_imp(v: Ptr, cmd: Ptr, ev: Ptr) {
    if let Some((key, _, mods)) = unsafe { admit_key(v, cmd, ev, false) } {
        push_view_event(v, NativeEvent::KeyUp { key, mods });
    }
}

// ---- NSTextInputClient protocol callbacks ----

unsafe extern "C" fn insert_text_imp(v: Ptr, _: Ptr, text_obj: Ptr, _replacement: NsRange) {
    let text = unsafe { ns_string_or_attributed_to_rust(text_obj) };
    with_view(v, |q| {
        let was_marked = !q.marked_text.is_empty();
        q.marked_text.clear();
        if was_marked {
            q.ime_events.push(NativeImeEvent::Clear);
        }
        if !text.is_empty() && (was_marked || text.chars().count() > 1 || !text.is_ascii()) {
            q.ime_events.push(NativeImeEvent::Commit(text));
            q.ime_handled_keydown = true;
        }
    });
}
unsafe extern "C" fn set_marked_text_imp(v: Ptr, _: Ptr, text_obj: Ptr, _selected: NsRange, _replacement: NsRange) {
    let text = unsafe { ns_string_or_attributed_to_rust(text_obj) };
    with_view(v, |q| {
        q.marked_text = text.clone();
        q.ime_handled_keydown = true;
        if text.is_empty() {
            q.ime_events.push(NativeImeEvent::Clear);
        } else {
            q.ime_events.push(NativeImeEvent::Preedit(text));
        }
    });
}
unsafe extern "C" fn unmark_text_imp(v: Ptr, _: Ptr) {
    with_view(v, |q| {
        if !q.marked_text.is_empty() {
            q.marked_text.clear();
            q.ime_events.push(NativeImeEvent::Clear);
            q.ime_handled_keydown = true;
        }
    });
}
unsafe extern "C" fn has_marked_text_imp(v: Ptr, _: Ptr) -> Bool {
    Bool::new(with_view(v, |q| !q.marked_text.is_empty()).unwrap_or(false))
}
unsafe extern "C" fn marked_range_imp(v: Ptr, _: Ptr) -> NsRange {
    let len = with_view(v, |q| q.marked_text.encode_utf16().count()).unwrap_or(0);
    if len == 0 { NsRange { location: usize::MAX, length: 0 } } else { NsRange { location: 0, length: len } }
}
unsafe extern "C" fn selected_range_imp(_v: Ptr, _: Ptr) -> NsRange { NsRange { location: 0, length: 0 } }
unsafe extern "C" fn valid_attrs_imp(_v: Ptr, _: Ptr) -> Ptr { unsafe { m0(class(c"NSArray"), sel(b"array\0")) } }
unsafe extern "C" fn attr_substring_imp(_v: Ptr, _: Ptr, _range: NsRange, _actual: *mut NsRange) -> Ptr { null_mut() }
unsafe extern "C" fn first_rect_for_range_imp(v: Ptr, _: Ptr, _range: NsRange, _actual: *mut NsRange) -> NsRect {
    let local = with_view(v, |q| q.ime_rect).flatten().map_or(
        NsRect { x: 0.0, y: 0.0, w: 1.0, h: 16.0 },
        |r| NsRect { x: f64::from(r.x), y: f64::from(r.y), w: f64::from(r.width.max(1.0)), h: f64::from(r.height.max(1.0)) },
    );
    unsafe {
        let win = m0(v, sel(b"window\0"));
        if win.is_null() { return local; }
        let in_win = convert_rect_to_view(v, local, null_mut());
        rect_arg_message(win, sel(b"convertRectToScreen:\0"), in_win)
    }
}
unsafe extern "C" fn char_index_for_point_imp(_v: Ptr, _: Ptr, _pt: NsPoint) -> usize { 0 }
unsafe extern "C" fn do_command_by_sel_imp(_v: Ptr, _: Ptr, _sel: Ptr) {}

unsafe extern "C" fn release_rgba_box(_: Ptr, data: *const c_void, size: usize) {
    if !data.is_null() { unsafe { drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(data as *mut u8, size))); } }
}
fn sel(name: &[u8]) -> Ptr { unsafe { sel_registerName(name.as_ptr().cast()) } }

fn ensure_view_class() -> Ptr {
    let cls_name = format!("MorfNativeView_{:x}\0", yes_imp as *const () as usize);
    static REG: Once = Once::new();
    REG.call_once(|| unsafe {
        if objc_getClass(cls_name.as_ptr().cast()).is_null() {
            let sup = objc_getClass(c"NSView".as_ptr());
            let cls = if sup.is_null() { null_mut() } else { objc_allocateClassPair(sup, cls_name.as_ptr().cast(), 0) };
            if !cls.is_null() {
                #[cfg(target_arch = "aarch64")] let boolean = (c"B@:", c"B@:@");
                #[cfg(target_arch = "x86_64")] let boolean = (c"c@:", c"c@:@");
                let (ev_ty, bool_ty) = (c"v@:@", boolean.0);
                for (s, imp, ty) in [
                    (b"acceptsFirstResponder\0".as_slice(), yes_imp as *const () as Ptr, bool_ty),
                    (b"isFlipped\0", yes_imp as *const () as Ptr, bool_ty),
                    (b"mouseDown:\0", mouse_down_imp as *const () as Ptr, ev_ty),
                    (b"mouseUp:\0", mouse_up_imp as *const () as Ptr, ev_ty),
                    (b"rightMouseDown:\0", right_mouse_down_imp as *const () as Ptr, ev_ty),
                    (b"rightMouseUp:\0", right_mouse_up_imp as *const () as Ptr, ev_ty),
                    (b"otherMouseDown:\0", other_mouse_down_imp as *const () as Ptr, ev_ty),
                    (b"otherMouseUp:\0", other_mouse_up_imp as *const () as Ptr, ev_ty),
                    (b"mouseMoved:\0", mouse_moved_imp as *const () as Ptr, ev_ty),
                    (b"mouseDragged:\0", mouse_dragged_imp as *const () as Ptr, ev_ty),
                    (b"rightMouseDragged:\0", mouse_moved_imp as *const () as Ptr, ev_ty),
                    (b"otherMouseDragged:\0", mouse_moved_imp as *const () as Ptr, ev_ty),
                    (b"scrollWheel:\0", scroll_wheel_imp as *const () as Ptr, ev_ty),
                    (b"performKeyEquivalent:\0", perform_key_equivalent_imp as *const () as Ptr, boolean.1),
                    (b"keyDown:\0", key_down_imp as *const () as Ptr, ev_ty),
                    (b"keyUp:\0", key_up_imp as *const () as Ptr, ev_ty),
                    (b"setFrameSize:\0", set_frame_size as *const () as Ptr, c"v@:{CGSize=dd}"),
                    (b"viewDidChangeBackingProperties\0", backing_changed as *const () as Ptr, c"v@:"),
                    (b"becomeFirstResponder\0", gain_focus as *const () as Ptr, bool_ty),
                    (b"resignFirstResponder\0", lose_focus as *const () as Ptr, bool_ty),
                    (b"resetCursorRects\0", reset_cursor_rects as *const () as Ptr, c"v@:"),
                    (b"mouseEntered:\0", mouse_entered as *const () as Ptr, ev_ty),
                    (b"mouseExited:\0", mouse_exited as *const () as Ptr, ev_ty),
                    (b"windowShouldClose:\0", request_close as *const () as Ptr, boolean.1),
                    (b"draggingEntered:\0", drag_entered as *const () as Ptr, c"Q@:@"),
                    (b"draggingUpdated:\0", drag_updated as *const () as Ptr, c"Q@:@"),
                    (b"draggingExited:\0", drag_exited as *const () as Ptr, ev_ty),
                    (b"performDragOperation:\0", drag_performed as *const () as Ptr, boolean.1),
                    // NSTextInputClient IME hooks
                    (b"insertText:replacementRange:\0", insert_text_imp as *const () as Ptr, c"v@:@{_NSRange=QQ}"),
                    (b"setMarkedText:selectedRange:replacementRange:\0", set_marked_text_imp as *const () as Ptr, c"v@:@{_NSRange=QQ}{_NSRange=QQ}"),
                    (b"unmarkText\0", unmark_text_imp as *const () as Ptr, c"v@:"),
                    (b"hasMarkedText\0", has_marked_text_imp as *const () as Ptr, bool_ty),
                    (b"markedRange\0", marked_range_imp as *const () as Ptr, c"{_NSRange=QQ}@:"),
                    (b"selectedRange\0", selected_range_imp as *const () as Ptr, c"{_NSRange=QQ}@:"),
                    (b"validAttributesForMarkedText\0", valid_attrs_imp as *const () as Ptr, c"@@:"),
                    (b"attributedSubstringForProposedRange:actualRange:\0", attr_substring_imp as *const () as Ptr, c"@@:{_NSRange=QQ}^{_NSRange=QQ}"),
                    (b"firstRectForCharacterRange:actualRange:\0", first_rect_for_range_imp as *const () as Ptr, c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}^{_NSRange=QQ}"),
                    (b"characterIndexForPoint:\0", char_index_for_point_imp as *const () as Ptr, c"Q@:{CGPoint=dd}"),
                    (b"doCommandBySelector:\0", do_command_by_sel_imp as *const () as Ptr, c"v@::"),
                ] { class_addMethod(cls, sel(s), imp, ty.as_ptr()); }
                let proto = objc_getProtocol(c"NSTextInputClient".as_ptr());
                if !proto.is_null() { class_addProtocol(cls, proto); }
                objc_registerClassPair(cls);
            }
        }
    });
    unsafe { objc_getClass(cls_name.as_ptr().cast()) }
}

fn query_scale(view_or_parent: Ptr) -> f64 {
    unsafe {
        let win = m0(view_or_parent, sel(b"window\0"));
        let s = if !win.is_null() { m_real(win, sel(b"backingScaleFactor\0")) } else {
            let scr_cls = objc_getClass(c"NSScreen".as_ptr());
            let main = if scr_cls.is_null() { null_mut() } else { m0(scr_cls, sel(b"mainScreen\0")) };
            if main.is_null() { 1.0 } else { m_real(main, sel(b"backingScaleFactor\0")) }
        };
        if s.is_finite() && s > 0.0 { s.clamp(1.0, 4.0) } else { 1.0 }
    }
}

unsafe fn setup_view(view: Ptr, scale: f64, family: usize) {
    VIEWS.with_borrow_mut(|views| views.insert(view as usize, AppKitEventQueue {
        events: Vec::new(), ime_events: Vec::new(), drops: Vec::new(), scale, dragging: false, family,
        cursor: NativeCursor::Default, drag_event: super::dnd_outbound::RetainedEventSlot::new(),
        last_pos: (0.0, 0.0), last_input_ms: 0, keys: crate::keys::KeyGate::default(),
        ime_rect: None, marked_text: String::new(), ime_handled_keydown: false,
    }));
    unsafe {
        mu(view, sel(b"setAutoresizingMask:\0"), 2 | 16);
        mb(view, sel(b"setWantsLayer:\0"), Bool::YES);
        mf(m0(view, sel(b"layer\0")), sel(b"setContentsScale:\0"), scale);
        let types = m_obj(class(c"NSArray"), sel(b"arrayWithObject:\0"), ns_string(c"public.file-url"));
        mp(view, sel(b"registerForDraggedTypes:\0"), types);
        let area = m_track(m0(class(c"NSTrackingArea"), sel(b"alloc\0")),
            sel(b"initWithRect:options:owner:userInfo:\0"), NsRect::default(), 0x283, view, null_mut());
        if !area.is_null() { mp(view, sel(b"addTrackingArea:\0"), area); mv(area, sel(b"release\0")); }
    }
}

unsafe fn find_screen(output: Option<&str>) -> Ptr {
    let cls = unsafe { objc_getClass(c"NSScreen".as_ptr()) };
    if cls.is_null() { return null_mut(); }
    if let Some(want) = output {
        let screens = unsafe { m0(cls, sel(b"screens\0")) };
        if !screens.is_null() {
            let count = unsafe { m_index(screens, sel(b"count\0")) };
            for i in 0..count {
                let scr = unsafe { m_at(screens, sel(b"objectAtIndex:\0"), i) };
                if scr.is_null() { continue; }
                let name = unsafe { m0(scr, sel(b"localizedName\0")) };
                if !name.is_null() {
                    let utf8: *const c_char = unsafe { m0(name, sel(b"UTF8String\0")) }.cast();
                    if !utf8.is_null() && unsafe { CStr::from_ptr(utf8) }.to_str().ok() == Some(want) {
                        return scr;
                    }
                }
            }
        }
    }
    unsafe { m0(cls, sel(b"mainScreen\0")) }
}

#[derive(Debug)]
pub(super) struct AppKitWindow {
    view: Ptr,
    parent: Ptr,
    panel: Ptr,
    family: usize,
    wake: Arc<MacWake>,
    dock_options: Option<crate::shell::DockOptions>,
    dock_reserved: bool,
    granted_backdrop: crate::Backdrop,
    effect_view: Ptr,
}

impl AppKitWindow {
    pub(super) fn open_with_options(parent: usize, w: u32, h: u32, title: &str, options: &super::WindowOpenOptions) -> Result<Self, WindowError> {
        if unsafe { pthread_main_np() } == 0 { return Err(WindowError::WindowCreateFailed); }
        if parent == 0 && let Some(opts) = &options.dock {
            let clamped = crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output.clone());
            unsafe {
                let win_cls = objc_getClass(c"NSWindow".as_ptr());
                let view_cls = ensure_view_class();
                if win_cls.is_null() || view_cls.is_null() { return Err(WindowError::LibraryUnavailable("AppKit")); }
                let scr = find_screen(clamped.output.as_deref());
                let vf = if !scr.is_null() { rect_message(scr, sel(b"visibleFrame\0")) } else { NsRect { x: 0.0, y: 0.0, w: f64::from(w), h: f64::from(h) } };
                let (fx, fy, fw, fh) = super::dock::macos_dock_frame(clamped.edge, clamped.thickness_px, (vf.x, vf.y, vf.w, vf.h));
                let win = minit(m0(win_cls, sel(b"alloc\0")), sel(b"initWithContentRect:styleMask:backing:defer:\0"), NsRect { x: fx, y: fy, w: fw, h: fh }, 0, 2, Bool::NO);
                if win.is_null() { return Err(WindowError::WindowCreateFailed); }
                let scale = if !scr.is_null() { m_real(scr, sel(b"backingScaleFactor\0")).max(1.0) } else { 1.0 };
                let view = mr(m0(view_cls, sel(b"alloc\0")), sel(b"initWithFrame:\0"), NsRect { x: 0.0, y: 0.0, w: fw, h: fh });
                if view.is_null() { mv(win, sel(b"release\0")); return Err(WindowError::WindowCreateFailed); }
                setup_view(view, scale, view as usize);
                mi(win, sel(b"setLevel:\0"), 3);
                mu(win, sel(b"setCollectionBehavior:\0"), 1);
                mb(win, sel(b"setReleasedWhenClosed:\0"), Bool::NO);
                mp(win, sel(b"setDelegate:\0"), view);
                mp(win, sel(b"setContentView:\0"), view);
                let mut docked = Self { view, parent: null_mut(), panel: win, family: view as usize, wake: Arc::new(MacWake::current()), dock_options: Some(clamped), dock_reserved: false, granted_backdrop: crate::Backdrop::Opaque, effect_view: null_mut() };
                let _ = docked.set_backdrop(options.backdrop);
                docked.set_title(title);
                docked.set_visible(true);
                return Ok(docked);
            }
        }
        if parent == 0 { return Err(WindowError::WindowCreateFailed); }
        unsafe {
            let cls = ensure_view_class();
            if cls.is_null() { return Err(WindowError::LibraryUnavailable("AppKit")); }
            let scale = query_scale(parent as Ptr);
            let view = mr(m0(cls, sel(b"alloc\0")), sel(b"initWithFrame:\0"), NsRect { x: 0.0, y: 0.0, w: f64::from(w) / scale, h: f64::from(h) / scale });
            if view.is_null() { return Err(WindowError::WindowCreateFailed); }
            setup_view(view, scale, view as usize);
            mp(parent as Ptr, sel(b"addSubview:\0"), view);
            Ok(Self { view, parent: parent as Ptr, panel: null_mut(), family: view as usize, wake: Arc::new(MacWake::current()), dock_options: None, dock_reserved: false, granted_backdrop: crate::Backdrop::Opaque, effect_view: null_mut() })
        }
    }

    pub(super) fn granted_backdrop(&self) -> crate::Backdrop { self.granted_backdrop }
    pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
        if self.panel.is_null() { self.granted_backdrop = crate::Backdrop::Opaque; return crate::Backdrop::Opaque; }
        let mut granted = crate::Backdrop::grant(requested, self.window_caps());
        unsafe {
            if !self.effect_view.is_null() {
                mv(self.view, sel(b"removeFromSuperview\0"));
                mp(self.panel, sel(b"setContentView:\0"), self.view);
                self.effect_view = null_mut();
            }
            if granted == crate::Backdrop::Opaque {
                mb(self.panel, sel(b"setOpaque:\0"), Bool::YES);
                mp(self.panel, sel(b"setBackgroundColor:\0"), m0(class(c"NSColor"), sel(b"windowBackgroundColor\0")));
            } else {
                mb(self.panel, sel(b"setOpaque:\0"), Bool::NO);
                mp(self.panel, sel(b"setBackgroundColor:\0"), m0(class(c"NSColor"), sel(b"clearColor\0")));
                if granted == crate::Backdrop::Frosted {
                    let bounds = rect_message(self.view, sel(b"bounds\0"));
                    let vev = mr(m0(class(c"NSVisualEffectView"), sel(b"alloc\0")), sel(b"initWithFrame:\0"), bounds);
                    if vev.is_null() { granted = crate::Backdrop::Translucent; } else {
                        mu(vev, sel(b"setBlendingMode:\0"), 0);
                        mu(vev, sel(b"setState:\0"), 1);
                        mu(vev, sel(b"setAutoresizingMask:\0"), 18);
                        mu(self.view, sel(b"setAutoresizingMask:\0"), 18);
                        mv(self.view, sel(b"removeFromSuperview\0"));
                        mp(self.panel, sel(b"setContentView:\0"), vev);
                        mp(vev, sel(b"addSubview:\0"), self.view);
                        mv(vev, sel(b"release\0"));
                        self.effect_view = vev;
                    }
                }
            }
        }
        self.granted_backdrop = granted;
        granted
    }

    pub(super) fn is_dock_reserved(&self) -> bool { self.dock_reserved }
    pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> { self.dock_options.as_ref().map(|d| d.edge) }
    pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) -> Option<(u32, u32)> {
        if self.panel.is_null() { return None; }
        let opts = self.dock_options.as_mut()?;
        opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
        unsafe {
            let scr = { let s = m0(self.panel, sel(b"screen\0")); if s.is_null() { find_screen(opts.output.as_deref()) } else { s } };
            if scr.is_null() { return None; }
            let vf = rect_message(scr, sel(b"visibleFrame\0"));
            let (fx, fy, fw, fh) = super::dock::macos_dock_frame(opts.edge, opts.thickness_px, (vf.x, vf.y, vf.w, vf.h));
            m_set_frame(self.panel, sel(b"setFrame:display:\0"), NsRect { x: fx, y: fy, w: fw, h: fh }, Bool::YES);
            m_set_size(self.view, sel(b"setFrameSize:\0"), NsSize { w: fw, h: fh });
            let s = self.scale_factor();
            Some(((fw * s).round().max(1.0) as u32, (fh * s).round().max(1.0) as u32))
        }
    }

    pub(super) fn wake(&self) -> Arc<MacWake> { Arc::clone(&self.wake) }
    pub(super) fn scale_factor(&self) -> f64 { view_scale(self.view) }
    pub(super) fn set_scale(&mut self, scale: f64) {
        if scale.is_finite() && scale > 0.0 {
            let clamped = scale.clamp(0.25, 8.0);
            with_view(self.view, |q| q.scale = clamped);
            unsafe {
                let layer = m0(self.view, sel(b"layer\0"));
                if !layer.is_null() { mf(layer, sel(b"setContentsScale:\0"), clamped); }
            }
        }
    }
    pub(super) fn sync_configured_size(&mut self, w: u32, h: u32) {
        let scale = self.scale_factor().max(1.0);
        unsafe {
            let layer = m0(self.view, sel(b"layer\0"));
            if !layer.is_null() {
                mf(layer, sel(b"setContentsScale:\0"), scale);
            }
            let _ = (w, h);
        }
    }
    pub(super) fn last_input_stamp(&self) -> (u32, u32) {
        (0, with_view(self.view, |q| q.last_input_ms).unwrap_or(0))
    }

    pub(super) fn refresh_hz(&self) -> f64 {
        unsafe {
            let win = if !self.panel.is_null() { self.panel } else { m0(self.view, sel(b"window\0")) };
            let scr = if !win.is_null() { m0(win, sel(b"screen\0")) } else { null_mut() };
            let scr = if !scr.is_null() { scr } else {
                let cls = objc_getClass(c"NSScreen".as_ptr());
                if cls.is_null() { null_mut() } else { m0(cls, sel(b"mainScreen\0")) }
            };
            if !scr.is_null() {
                let max_fps_sel = sel(b"maximumFramesPerSecond\0");
                if m_bool_arg(scr, sel(b"respondsToSelector:\0"), max_fps_sel).as_bool() {
                    let fps = m_isize(scr, max_fps_sel);
                    if (20..=1000).contains(&fps) { return fps as f64; }
                }
            }
            let mut display_id = CGMainDisplayID();
            if !scr.is_null() {
                let desc = m0(scr, sel(b"deviceDescription\0"));
                if !desc.is_null() {
                    let num = m_obj(desc, sel(b"objectForKey:\0"), ns_string(c"NSScreenNumber"));
                    if !num.is_null() {
                        let id = m_u32(num, sel(b"unsignedIntValue\0"));
                        if id != 0 { display_id = id; }
                    }
                }
            }
            let mode = CGDisplayCopyDisplayMode(display_id);
            if !mode.is_null() {
                let hz = CGDisplayModeGetRefreshRate(mode);
                CGDisplayModeRelease(mode);
                if hz.is_finite() && (20.0..=1000.0).contains(&hz) { return hz; }
            }
        }
        60.0
    }

    pub(super) fn initial_size(&self) -> (u32, u32) {
        let r = unsafe { rect_message(self.view, sel(b"bounds\0")) };
        let s = self.scale_factor();
        ((r.w * s).round() as u32, (r.h * s).round() as u32)
    }
    pub(super) fn set_title(&mut self, title: &str) {
        if self.panel.is_null() { return; }
        let Ok(cstr) = std::ffi::CString::new(title) else { return; };
        unsafe {
            let ns_cls = objc_getClass(c"NSString".as_ptr());
            if ns_cls.is_null() { return; }
            let s = ns_string(&cstr);
            if !s.is_null() { mp(self.panel, sel(b"setTitle:\0"), s); }
        }
    }
    pub(super) fn set_visible(&mut self, visible: bool) {
        if self.panel.is_null() { return; }
        unsafe { mp(self.panel, sel(if visible { b"orderFront:\0".as_slice() } else { b"orderOut:\0".as_slice() }), null_mut()); }
    }
    pub(super) fn focus(&mut self) -> bool {
        if self.panel.is_null() { return false; }
        unsafe { mp(self.panel, sel(b"makeKeyAndOrderFront:\0"), null_mut()); }
        true
    }

    /// Returns the work area in cross-platform top-left logical coordinates.
    pub(super) fn work_area(&self) -> Option<(i32, i32, u32, u32)> {
        unsafe {
            let win = if !self.panel.is_null() { self.panel } else { m0(self.view, sel(b"window\0")) };
            let scr = if !win.is_null() { m0(win, sel(b"screen\0")) } else { null_mut() };
            let scr = if !scr.is_null() { scr } else {
                let cls = objc_getClass(c"NSScreen".as_ptr());
                if cls.is_null() { null_mut() } else { m0(cls, sel(b"mainScreen\0")) }
            };
            if scr.is_null() { return None; }
            let vf = rect_message(scr, sel(b"visibleFrame\0"));
            if vf.w <= 0.0 || vf.h <= 0.0 { return None; }
            let sh = primary_screen_height();
            Some(macos_screen_rect_to_top_left((vf.x, vf.y, vf.w, vf.h), sh))
        }
    }

    pub(super) fn window_caps(&self) -> crate::WindowCaps {
        crate::WindowCaps { windows: true, transient: true, positioning: true, backdrop: crate::Backdrop::Frosted }
    }

    pub(super) fn open_top_level(&self, req: &crate::WindowRequest) -> Result<(Self, crate::Backdrop), WindowError> {
        let caps = self.window_caps();
        let granted = crate::Backdrop::grant(req.backdrop, caps);
        let sh = unsafe { primary_screen_height() };
        let wa = self.work_area().unwrap_or((0, 0, crate::FALLBACK_WORK_AREA.0, crate::FALLBACK_WORK_AREA.1));
        let (lw, lh) = crate::clamp_size_to_bounds(req.size, req.min_size, None, Some((wa.2, wa.3)));
        let editor = unsafe {
            let win = m0(self.view, sel(b"window\0"));
            if win.is_null() { wa } else {
                let rect = rect_message(self.view, sel(b"bounds\0"));
                let origin = mc(self.view, sel(b"convertPoint:toView:\0"), NsPoint { x: rect.x, y: rect.y + rect.h }, null_mut());
                let pt = point_arg(win, sel(b"convertPointToScreen:\0"), origin);
                macos_screen_rect_to_top_left((pt.x, pt.y, rect.w, rect.h), sh)
            }
        };
        let (lx, ly) = crate::resolve_placement(req.placement, (lw, lh), editor, wa);
        let (ax, ay) = macos_top_left_to_screen_origin((lx, ly), (lw, lh), sh);
        unsafe {
            let panel_cls = objc_getClass(c"NSPanel".as_ptr());
            let view_cls = ensure_view_class();
            if panel_cls.is_null() || view_cls.is_null() { return Err(WindowError::LibraryUnavailable("AppKit")); }
            let mask: usize = 1 | 2 | (1 << 4) | if req.resizable { 8 } else { 0 };
            let rect = NsRect { x: ax, y: ay, w: f64::from(lw), h: f64::from(lh) };
            let panel = minit(m0(panel_cls, sel(b"alloc\0")), sel(b"initWithContentRect:styleMask:backing:defer:\0"), rect, mask, 2, Bool::NO);
            if panel.is_null() { return Err(WindowError::WindowCreateFailed); }
            let scale = query_scale(self.view);
            let view = mr(m0(view_cls, sel(b"alloc\0")), sel(b"initWithFrame:\0"), NsRect { x: 0.0, y: 0.0, w: f64::from(lw), h: f64::from(lh) });
            if view.is_null() { mv(panel, sel(b"release\0")); return Err(WindowError::WindowCreateFailed); }
            setup_view(view, scale, self.family);
            mb(panel, sel(b"setReleasedWhenClosed:\0"), Bool::NO);
            mp(panel, sel(b"setDelegate:\0"), view);
            m_set_size(panel, sel(b"setContentMinSize:\0"), NsSize { w: f64::from(req.min_size.0.max(1)), h: f64::from(req.min_size.1.max(1)) });
            mp(panel, sel(b"setContentView:\0"), view);
            let parent_win = m0(self.view, sel(b"window\0"));
            if !parent_win.is_null() {
                madd(parent_win, sel(b"addChildWindow:ordered:\0"), panel, 1);
            }
            let mut child = Self { view, parent: null_mut(), panel, family: self.family, wake: Arc::new(MacWake::current()), dock_options: None, dock_reserved: false, granted_backdrop: crate::Backdrop::Opaque, effect_view: null_mut() };
            let granted = child.set_backdrop(granted);
            child.set_title(&req.title);
            if req.focus { let _ = child.focus(); } else { child.set_visible(true); }
            Ok((child, granted))
        }
    }

    pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        if self.view.is_null() { None } else { Some(RawSurfaceHandle::Metal { ns_view: self.view as usize }) }
    }
    pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        let hosted = !self.parent.is_null();
        with_view(self.view, |q| q.keys.set(claims, hosted));
    }
    pub(super) fn set_keyboard_focus(&mut self, focused: bool) {
        unsafe {
            let win = m0(self.view, sel(b"window\0"));
            if !win.is_null() { m_bool_arg(win, sel(b"makeFirstResponder:\0"), if focused { self.view } else { self.parent }); }
        }
    }
    pub(super) fn clipboard_get(&self) -> Option<String> {
        unsafe {
            let (pb_cls, ns_cls) = (objc_getClass(c"NSPasteboard".as_ptr()), objc_getClass(c"NSString".as_ptr()));
            if pb_cls.is_null() || ns_cls.is_null() { return None; }
            let pb = m0(pb_cls, sel(b"generalPasteboard\0"));
            if pb.is_null() { return None; }
            for ty_name in [b"public.utf8-plain-text\0".as_slice(), b"NSStringPboardType\0".as_slice()] {
                let ty = m_cstr(ns_cls, sel(b"stringWithUTF8String:\0"), ty_name.as_ptr().cast());
                if ty.is_null() { continue; }
                let s = m_obj(pb, sel(b"stringForType:\0"), ty);
                if m_bool_arg(s, sel(b"isKindOfClass:\0"), ns_cls).as_bool() {
                    let utf8: *const c_char = m0(s, sel(b"UTF8String\0")).cast();
                    if !utf8.is_null() {
                        return CStr::from_ptr(utf8).to_str().ok().map(str::to_owned);
                    }
                }
            }
            None
        }
    }
    pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
        let Ok(cstr) = std::ffi::CString::new(text) else { return false; };
        unsafe {
            let (pb_cls, ns_cls) = (objc_getClass(c"NSPasteboard".as_ptr()), objc_getClass(c"NSString".as_ptr()));
            if pb_cls.is_null() || ns_cls.is_null() { return false; }
            let pb = m0(pb_cls, sel(b"generalPasteboard\0"));
            if pb.is_null() { return false; }
            let ns_str = ns_string(&cstr);
            let ns_ty = ns_string(c"public.utf8-plain-text");
            if ns_str.is_null() || ns_ty.is_null() { return false; }
            let _ = m_index(pb, sel(b"clearContents\0"));
            m_bool_two(pb, sel(b"setString:forType:\0"), ns_str, ns_ty).as_bool()
        }
    }
    pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        if VIEWS.with_borrow(|views| views.values().any(|q| q.family == self.family && (!q.events.is_empty() || !q.drops.is_empty() || !q.ime_events.is_empty()))) { return true; }
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, timeout_ms.map_or(1.0e9, |m| f64::from(m) / 1000.0), 1) != 3 }
    }
    pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        with_view(self.view, |q| out.append(&mut q.events));
    }
    pub(super) fn poll_ime_events(&mut self, out: &mut Vec<NativeImeEvent>) {
        with_view(self.view, |q| out.append(&mut q.ime_events));
    }
    pub(super) fn set_ime_cursor_rect(&mut self, rect: Option<crate::LogicalRect>) {
        with_view(self.view, |q| {
            q.ime_rect = rect;
            if rect.is_none() && !q.marked_text.is_empty() {
                q.marked_text.clear();
                q.ime_events.push(NativeImeEvent::Clear);
            }
        });
        unsafe {
            let ic = m0(self.view, sel(b"inputContext\0"));
            if !ic.is_null() {
                if rect.is_none() { mv(ic, sel(b"discardMarkedText\0")); }
                mv(ic, sel(b"invalidateCharacterCoordinates\0"));
            }
        }
    }
    pub(super) fn poll_file_drops(&mut self, out: &mut Vec<InboundDropEvent>) {
        with_view(self.view, |q| out.append(&mut q.drops));
    }
    pub(super) fn present_rgba8(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), WindowError> {
        unsafe {
            let cs = CGColorSpaceCreateDeviceRGB();
            if cs.is_null() { return Err(WindowError::PresentFailed); }
            let owned = rgba.to_vec().into_boxed_slice();
            let (len, raw) = (owned.len(), Box::into_raw(owned) as *mut u8);
            let provider = CGDataProviderCreateWithData(null_mut(), raw.cast(), len, Some(release_rgba_box));
            if provider.is_null() { drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(raw, len))); CGColorSpaceRelease(cs); return Err(WindowError::PresentFailed); }
            let cg_image = CGImageCreate(width as usize, height as usize, 8, 32, (width as usize) * 4, cs, 3, provider, null(), false, 0);
            if cg_image.is_null() { CGDataProviderRelease(provider); CGColorSpaceRelease(cs); return Err(WindowError::PresentFailed); }
            let l = m0(self.view, sel(b"layer\0"));
            if !l.is_null() { mp(l, sel(b"setContents:\0"), cg_image); mv(l, sel(b"setNeedsDisplay\0")); }
            CGImageRelease(cg_image); CGDataProviderRelease(provider); CGColorSpaceRelease(cs);
            if l.is_null() { Err(WindowError::PresentFailed) } else { Ok(()) }
        }
    }
    pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        if self.panel.is_null() { return; }
        let s = self.scale_factor().max(1.0);
        let (w, h) = min.map_or((1.0, 1.0), |(w, h)| ((f64::from(w) / s).ceil().max(1.0), (f64::from(h) / s).ceil().max(1.0)));
        unsafe { m_set_size(self.panel, sel(b"setContentMinSize:\0"), NsSize { w, h }); }
    }
    pub(super) fn resize(&mut self, w: u32, h: u32) {
        let scale = self.scale_factor();
        let size = NsSize { w: f64::from(w) / scale, h: f64::from(h) / scale };
        unsafe {
            if self.panel.is_null() { m_set_size(self.view, sel(b"setFrameSize:\0"), size); }
            else { m_set_size(self.panel, sel(b"setContentSize:\0"), size); }
        }
    }
    pub(super) fn set_cursor(&mut self, cursor: NativeCursor) {
        with_view(self.view, |q| q.cursor = cursor);
        unsafe {
            let window = m0(self.view, sel(b"window\0"));
            mp(window, sel(b"invalidateCursorRectsForView:\0"), self.view);
        }
    }
    pub(super) fn start_outbound_drag(
        &mut self,
        proxy: &super::dnd_outbound::RawHandleProxy,
        ticket: matari_audio_drag_and_drop::StartTicket,
    ) -> Result<(), super::dnd_outbound::OutboundStartErr> {
        use super::dnd_outbound::OutboundStartErr;
        let ev = with_view(self.view, |q| {
            q.drag_event.take_or_fallback(
                || {
                    let app = unsafe { m0(class(c"NSApplication"), sel(b"sharedApplication\0")) };
                    let cur = if app.is_null() { null_mut() } else { unsafe { m0(app, sel(b"currentEvent\0")) } };
                    (!cur.is_null()).then_some(cur)
                },
                |e| unsafe { let _ = m0(e, sel(b"retain\0")); },
            )
        }).flatten();
        let Some(ev) = ev else {
            return Err(OutboundStartErr::Rejected(ticket.reject(std::io::Error::other("AppKit outbound drag missing initiating NSEvent"))));
        };
        let origin = match unsafe { matari_audio_drag_and_drop::DragOrigin::with_appkit_event(proxy, std::ptr::NonNull::new_unchecked(ev)) } {
            Ok(origin) => origin,
            Err(err) => {
                unsafe { mv(ev, sel(b"release\0")) };
                return Err(OutboundStartErr::Rejected(ticket.reject(std::io::Error::other(format!("{err:?}")))));
            }
        };
        let result = ticket.start(&mut matari_audio_drag_and_drop::NativeRuntime, origin);
        unsafe { mv(ev, sel(b"release\0")) };
        with_view(self.view, |q| {
            replace_drag_event(q, null_mut());
            let (lx, ly) = q.last_pos;
            q.events.extend([NativeEvent::PointerUp(1, lx, ly, NativeMods::default()), NativeEvent::PointerLeave]);
        });
        self.wake.wake();
        result.map_err(|err| OutboundStartErr::Failed(format!("{err:?}")))
    }
    pub(super) fn destroy(&mut self) {
        self.wake.detach();
        let _ = VIEWS.try_with(|views| {
            if let Some(mut q) = views.borrow_mut().remove(&(self.view as usize)) {
                replace_drag_event(&mut q, null_mut());
            }
        });
        unsafe {
            if !self.panel.is_null() {
                let pwin = m0(self.panel, sel(b"parentWindow\0"));
                if !pwin.is_null() { mp(pwin, sel(b"removeChildWindow:\0"), self.panel); }
                mp(self.panel, sel(b"setDelegate:\0"), null_mut()); mv(self.panel, sel(b"close\0")); mv(self.panel, sel(b"release\0"));
            }
            mv(self.view, sel(b"removeFromSuperview\0")); mv(self.view, sel(b"release\0"));
        }
    }
}
