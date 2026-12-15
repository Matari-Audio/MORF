//! Native macOS AppKit / CoreGraphics window backend (typed `objc2` / `objc2-app-kit` / `objc2-foundation` / `objc2-quartz-core`).

use super::{
    NativeCursor, NativeEvent, NativeImeEvent, NativeKey, NativeMods, RawSurfaceHandle,
    WindowError, macos_key_from_parts, macos_screen_rect_to_top_left,
    macos_top_left_to_screen_origin,
};
use crate::dnd::{DropData, InboundDropEvent};
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{
    AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, NSObjectProtocol, ProtocolObject, Sel,
};
use objc2::{AnyThread, ClassType, MainThreadMarker, MainThreadOnly, Message, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSCursor,
    NSCursorFrameResizeDirections, NSCursorFrameResizePosition, NSDragOperation, NSDraggingInfo,
    NSEvent, NSEventModifierFlags, NSPanel, NSPasteboard, NSScreen, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSVisualEffectBlendingMode, NSVisualEffectState,
    NSVisualEffectView, NSWindow, NSWindowCollectionBehavior, NSWindowDelegate,
    NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSNotFound, NSNumber, NSPoint, NSRange,
    NSRangePointer, NSRect, NSSize, NSString, NSURL,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Arc, Mutex, OnceLock};

type Ptr = *mut c_void;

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

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Ptr;
    fn CGColorSpaceRelease(space: Ptr);
    fn CGDataProviderCreateWithData(
        info: Ptr,
        data: *const c_void,
        size: usize,
        release_data: Option<unsafe extern "C" fn(Ptr, *const c_void, usize)>,
    ) -> Ptr;
    fn CGDataProviderRelease(provider: Ptr);
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: Ptr,
        bitmap_info: u32,
        provider: Ptr,
        decode: *const f64,
        should_interpolate: bool,
        intent: i32,
    ) -> Ptr;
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
    fn CFRunLoopSourceCreate(
        allocator: Ptr,
        order: isize,
        context: *mut CfRunLoopSourceContext,
    ) -> Ptr;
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
struct MacWakeInner {
    rl: Ptr,
    source: Ptr,
}

// SAFETY: `CFRunLoopRef` and `CFRunLoopSourceRef` are documented thread-safe for signaling/wakeup;
// `MacWake` serializes access and detach/release behind a `Mutex`.
unsafe impl Send for MacWakeInner {}

#[derive(Debug)]
pub(super) struct MacWake(Mutex<MacWakeInner>);
impl MacWake {
    fn current() -> Self {
        // SAFETY: `CFRunLoopGetCurrent` returns the calling thread's runloop (non-owning).
        let rl = unsafe { CFRunLoopGetCurrent() };
        let mut source = null_mut();
        if !rl.is_null() {
            // SAFETY: `rl` is a valid `CFRunLoopRef`; retained here and released once in `detach`.
            unsafe { CFRetain(rl) };
            let mut ctx = CfRunLoopSourceContext {
                version: 0,
                info: null_mut(),
                retain: None,
                release: None,
                copy_description: None,
                equal: None,
                hash: None,
                schedule: None,
                cancel: None,
                perform: Some(wake_source_perform),
            };
            // SAFETY: `ctx` is initialized for version 0 and copied by `CFRunLoopSourceCreate`.
            source = unsafe { CFRunLoopSourceCreate(null_mut(), 0, &mut ctx) };
            if !source.is_null() {
                // SAFETY: `rl`, `source`, and `kCFRunLoopDefaultMode` are valid CoreFoundation refs.
                unsafe { CFRunLoopAddSource(rl, source, kCFRunLoopDefaultMode) };
            }
        }
        Self(Mutex::new(MacWakeInner { rl, source }))
    }

    pub(super) fn wake(&self) {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !g.source.is_null() {
            // SAFETY: `g.source` is live while held under the mutex before `detach`.
            unsafe { CFRunLoopSourceSignal(g.source) };
        }
        if !g.rl.is_null() {
            // SAFETY: `g.rl` is live while held under the mutex before `detach`.
            unsafe { CFRunLoopWakeUp(g.rl) };
        }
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
            if !rl.is_null() {
                // SAFETY: `rl` and `source` are still retained and valid until `CFRelease` below.
                unsafe { CFRunLoopRemoveSource(rl, source, kCFRunLoopDefaultMode) };
            }
            // SAFETY: `source` was created in `current()` and is invalidated/released once here.
            unsafe {
                CFRunLoopSourceInvalidate(source);
                CFRelease(source);
            }
        }
        if !rl.is_null() {
            // SAFETY: `rl` was retained in `current()` and is released once here.
            unsafe { CFRelease(rl) };
        }
    }
}
impl Drop for MacWake {
    fn drop(&mut self) {
        self.detach();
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
    drag_event: Option<Retained<NSEvent>>,
    last_pos: (f32, f32),
    last_input_ms: u32,
    keys: crate::keys::KeyGate,
    ime_rect: Option<crate::LogicalRect>,
    marked_text: String,
    ime_handled_keydown: bool,
}

thread_local! {
    static VIEWS: RefCell<HashMap<usize, AppKitEventQueue>> = RefCell::default();
}

#[inline]
fn view_key(view: &NSView) -> usize {
    std::ptr::from_ref(view) as usize
}

fn with_view<T>(view: &NSView, f: impl FnOnce(&mut AppKitEventQueue) -> T) -> Option<T> {
    VIEWS
        .try_with(|views| views.borrow_mut().get_mut(&view_key(view)).map(f))
        .ok()
        .flatten()
}

fn push_view_event(view: &NSView, ev: NativeEvent) {
    with_view(view, |q| q.events.push(ev));
}

fn view_scale(view: &NSView) -> f64 {
    with_view(view, |q| q.scale).unwrap_or(1.0)
}

fn ns_mods(ev: &NSEvent) -> NativeMods {
    let f = ev.modifierFlags();
    NativeMods {
        shift: f.contains(NSEventModifierFlags::Shift),
        ctrl: f.contains(NSEventModifierFlags::Control),
        alt: f.contains(NSEventModifierFlags::Option),
        meta: f.contains(NSEventModifierFlags::Command),
    }
}

fn record_event_time(view: &NSView, ev: &NSEvent) {
    let ts_sec = ev.timestamp();
    if ts_sec.is_finite() && ts_sec >= 0.0 {
        let ms = (ts_sec * 1000.0) as u64 as u32;
        with_view(view, |q| q.last_input_ms = ms);
    }
}

fn ns_point_phys(view: &NSView, pt_in_window: NSPoint) -> (f32, f32) {
    let pt = view.convertPoint_fromView(pt_in_window, None);
    let scale = view_scale(view);
    ((pt.x * scale) as f32, (pt.y * scale) as f32)
}

fn ns_string_or_attributed_to_rust(obj: Option<&AnyObject>) -> String {
    let Some(obj) = obj else { return String::new() };
    if let Some(attr) = obj.downcast_ref::<NSAttributedString>() {
        attr.string().to_string()
    } else if let Some(ns_str) = obj.downcast_ref::<NSString>() {
        ns_str.to_string()
    } else {
        String::new()
    }
}

fn filter_event_chars(ns: Option<Retained<NSString>>) -> String {
    ns.map_or_else(String::new, |s| {
        s.to_string().chars().filter(|c| !c.is_control()).collect()
    })
}

fn ns_event_chars(ev: &NSEvent) -> String {
    filter_event_chars(ev.characters())
}

fn ns_event_chars_ignoring_mods(ev: &NSEvent) -> String {
    filter_event_chars(ev.charactersIgnoringModifiers())
}

fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    let screens = NSScreen::screens(mtm);
    let primary = screens.firstObject().or_else(|| NSScreen::mainScreen(mtm));
    let Some(primary) = primary else {
        return 1080.0;
    };
    let h = primary.frame().size.height;
    if h.is_finite() && h > 0.0 { h } else { 1080.0 }
}

fn handle_mouse_moved(view: &NSView, ev: &NSEvent) {
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.last_pos = (x, y);
        q.events.push(NativeEvent::PointerMove(x, y, mods));
    });
}

fn handle_drag_updated(
    view: &NSView,
    drag: &ProtocolObject<dyn NSDraggingInfo>,
) -> NSDragOperation {
    let mask = drag.draggingSourceOperationMask();
    if !mask.contains(NSDragOperation::Copy) {
        return NSDragOperation::None;
    }
    let (x, y) = ns_point_phys(view, drag.draggingLocation());
    with_view(view, |q| {
        if !q.dragging {
            return NSDragOperation::None;
        }
        q.drops.push(InboundDropEvent::Hover { x, y });
        NSDragOperation::Copy
    })
    .unwrap_or(NSDragOperation::None)
}

extern "C-unwind" fn yes_imp(_view: *const NSView, _cmd: Sel) -> Bool {
    Bool::YES
}

extern "C-unwind" fn mouse_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `mouseDown:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.drag_event = Some(ev.retain());
        q.last_pos = (x, y);
        q.events.push(NativeEvent::PointerDown(1, x, y, mods));
    });
}

extern "C-unwind" fn mouse_dragged_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `mouseDragged:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.drag_event = Some(ev.retain());
        q.last_pos = (x, y);
        q.events.push(NativeEvent::PointerMove(x, y, mods));
    });
}

extern "C-unwind" fn mouse_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `mouseUp:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.drag_event = None;
        q.last_pos = (x, y);
        q.events.push(NativeEvent::PointerUp(1, x, y, mods));
    });
}

extern "C-unwind" fn right_mouse_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `rightMouseDown:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    push_view_event(view, NativeEvent::PointerDown(3, x, y, ns_mods(ev)));
}

extern "C-unwind" fn right_mouse_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `rightMouseUp:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    push_view_event(view, NativeEvent::PointerUp(3, x, y, ns_mods(ev)));
}

extern "C-unwind" fn other_mouse_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `otherMouseDown:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    push_view_event(view, NativeEvent::PointerDown(2, x, y, ns_mods(ev)));
}

extern "C-unwind" fn other_mouse_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `otherMouseUp:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    push_view_event(view, NativeEvent::PointerUp(2, x, y, ns_mods(ev)));
}

extern "C-unwind" fn mouse_moved_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `mouseMoved:`/`*Dragged:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    handle_mouse_moved(view, ev);
}

extern "C-unwind" fn scroll_wheel_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `scrollWheel:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    let unit = if ev.hasPreciseScrollingDeltas() {
        10.0
    } else {
        1.0
    };
    let x = -ev.scrollingDeltaX() as f32 / unit;
    let y = ev.scrollingDeltaY() as f32 / unit;
    push_view_event(view, NativeEvent::Wheel(x, y, ns_mods(ev)));
}

extern "C-unwind" fn set_frame_size_imp(view: *const NSView, _cmd: Sel, size: NSSize) {
    // SAFETY: AppKit invokes `setFrameSize:` with a live `NSView` subclass receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `view` is a subclass of `NSView`; forwarding `setFrameSize:` to `NSView` superclass.
    let _: () = unsafe { msg_send![super(view, NSView::class()), setFrameSize: size] };
    let s = view_scale(view);
    push_view_event(
        view,
        NativeEvent::Resize(
            (size.width * s).round() as u32,
            (size.height * s).round() as u32,
        ),
    );
}

extern "C-unwind" fn backing_changed_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: AppKit invokes `viewDidChangeBackingProperties` with a live `NSView` subclass receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `view` is a subclass of `NSView`; forwarding `viewDidChangeBackingProperties` to superclass.
    let _: () = unsafe { msg_send![super(view, NSView::class()), viewDidChangeBackingProperties] };
    let scale = query_scale(view);
    let changed = with_view(view, |q| {
        if q.scale == scale {
            return false;
        }
        q.scale = scale;
        q.events.push(NativeEvent::ScaleChanged(scale));
        true
    })
    .unwrap_or(false);
    if changed {
        if let Some(layer) = view.layer() {
            layer.setContentsScale(scale);
        }
        let r = view.bounds();
        push_view_event(
            view,
            NativeEvent::Resize(
                (r.size.width * scale).round() as u32,
                (r.size.height * scale).round() as u32,
            ),
        );
    }
}

#[allow(deprecated)]
fn appkit_cursor(cursor: NativeCursor) -> Retained<NSCursor> {
    if matches!(cursor, NativeCursor::NwseResize | NativeCursor::NeswResize)
        && NSCursor::class()
            .metaclass()
            .responds_to(sel!(frameResizeCursorFromPosition:inDirections:))
    {
        let pos = if cursor == NativeCursor::NwseResize {
            NSCursorFrameResizePosition::TopLeft
        } else {
            NSCursorFrameResizePosition::TopRight
        };
        return NSCursor::frameResizeCursorFromPosition_inDirections(
            pos,
            NSCursorFrameResizeDirections::All,
        );
    }
    match cursor {
        NativeCursor::Default | NativeCursor::Move => NSCursor::arrowCursor(),
        NativeCursor::Pointer => NSCursor::pointingHandCursor(),
        NativeCursor::Text => NSCursor::IBeamCursor(),
        NativeCursor::Grab => NSCursor::openHandCursor(),
        NativeCursor::Grabbing => NSCursor::closedHandCursor(),
        NativeCursor::EwResize => NSCursor::resizeLeftRightCursor(),
        NativeCursor::NsResize => NSCursor::resizeUpDownCursor(),
        NativeCursor::NwseResize | NativeCursor::NeswResize | NativeCursor::Crosshair => {
            NSCursor::crosshairCursor()
        }
        NativeCursor::NotAllowed => NSCursor::operationNotAllowedCursor(),
    }
}

extern "C-unwind" fn reset_cursor_rects_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: AppKit invokes `resetCursorRects` with a live `NSView` receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    let Some(cursor) = with_view(view, |q| q.cursor) else {
        return;
    };
    let cur = appkit_cursor(cursor);
    view.addCursorRect_cursor(view.bounds(), &cur);
}

extern "C-unwind" fn mouse_entered_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `mouseEntered:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    push_view_event(view, NativeEvent::PointerEnter);
    handle_mouse_moved(view, ev);
}

extern "C-unwind" fn mouse_exited_imp(view: *const NSView, _cmd: Sel, _ev: *const NSEvent) {
    // SAFETY: AppKit invokes `mouseExited:` with a live `NSView` receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    push_view_event(view, NativeEvent::PointerLeave);
}

extern "C-unwind" fn gain_focus_imp(view: *const NSView, _cmd: Sel) -> Bool {
    // SAFETY: AppKit invokes `becomeFirstResponder` with a live `NSView` receiver.
    if let Some(view) = unsafe { view.as_ref() } {
        push_view_event(view, NativeEvent::FocusChanged(true));
    }
    Bool::YES
}

extern "C-unwind" fn lose_focus_imp(view: *const NSView, _cmd: Sel) -> Bool {
    // SAFETY: AppKit invokes `resignFirstResponder` with a live `NSView` receiver.
    if let Some(view) = unsafe { view.as_ref() } {
        with_view(view, |q| {
            if !q.marked_text.is_empty() {
                q.marked_text.clear();
                q.ime_events.push(NativeImeEvent::Clear);
            }
            q.events.push(NativeEvent::FocusChanged(false));
        });
    }
    Bool::YES
}

extern "C-unwind" fn request_close_imp(
    view: *const NSView,
    _cmd: Sel,
    _sender: *const NSWindow,
) -> Bool {
    // SAFETY: AppKit invokes `windowShouldClose:` with our live delegate `NSView`.
    if let Some(view) = unsafe { view.as_ref() } {
        push_view_event(view, NativeEvent::CloseRequested);
    }
    Bool::NO
}

fn file_paths(drag: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<String> {
    let pb = drag.draggingPasteboard();
    let classes = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: `NSURL` conforms to `NSPasteboardReading` and `options` is `None`.
    let Some(objs) = (unsafe { pb.readObjectsForClasses_options(&classes, None) }) else {
        return Vec::new();
    };
    objs.iter()
        .filter_map(|obj| {
            let url = obj.downcast_ref::<NSURL>()?;
            if !url.isFileURL() {
                return None;
            }
            let resolved = url.filePathURL();
            let path = resolved.as_deref().unwrap_or(url).path()?;
            Some(path.to_string())
        })
        .collect()
}

extern "C-unwind" fn drag_entered_imp(
    view: *const NSView,
    _cmd: Sel,
    drag: *const ProtocolObject<dyn NSDraggingInfo>,
) -> NSDragOperation {
    // SAFETY: AppKit invokes `draggingEntered:` with a live `NSView` and `id<NSDraggingInfo>`.
    let (Some(view), Some(drag)) = (unsafe { view.as_ref() }, unsafe { drag.as_ref() }) else {
        return NSDragOperation::None;
    };
    if !drag
        .draggingSourceOperationMask()
        .contains(NSDragOperation::Copy)
    {
        return NSDragOperation::None;
    }
    let paths = file_paths(drag);
    with_view(view, |q| {
        q.dragging = !paths.is_empty();
        if q.dragging {
            q.drops
                .push(InboundDropEvent::Enter(DropData::Files(paths)));
        }
    });
    handle_drag_updated(view, drag)
}

extern "C-unwind" fn drag_updated_imp(
    view: *const NSView,
    _cmd: Sel,
    drag: *const ProtocolObject<dyn NSDraggingInfo>,
) -> NSDragOperation {
    // SAFETY: AppKit invokes `draggingUpdated:` with a live `NSView` and `id<NSDraggingInfo>`.
    let (Some(view), Some(drag)) = (unsafe { view.as_ref() }, unsafe { drag.as_ref() }) else {
        return NSDragOperation::None;
    };
    handle_drag_updated(view, drag)
}

extern "C-unwind" fn drag_exited_imp(
    view: *const NSView,
    _cmd: Sel,
    _drag: *const ProtocolObject<dyn NSDraggingInfo>,
) {
    // SAFETY: AppKit invokes `draggingExited:` with a live `NSView` receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    with_view(view, |q| {
        if std::mem::take(&mut q.dragging) {
            q.drops.push(InboundDropEvent::Leave);
        }
    });
}

extern "C-unwind" fn drag_performed_imp(
    view: *const NSView,
    _cmd: Sel,
    drag: *const ProtocolObject<dyn NSDraggingInfo>,
) -> Bool {
    // SAFETY: AppKit invokes `performDragOperation:` with a live `NSView` and `id<NSDraggingInfo>`.
    let (Some(view), Some(drag)) = (unsafe { view.as_ref() }, unsafe { drag.as_ref() }) else {
        return Bool::NO;
    };
    let paths = file_paths(drag);
    Bool::new(
        with_view(view, |q| {
            q.dragging = false;
            let valid = !paths.is_empty();
            q.drops.push(if valid {
                InboundDropEvent::Drop(DropData::Files(paths))
            } else {
                InboundDropEvent::Leave
            });
            valid
        })
        .unwrap_or(false),
    )
}

/// Intercepts Cmd/Ctrl key equivalents (e.g. Cmd+C/V/X/Z/A) when this view is first responder
/// and `KeyClaims` claims them, preventing the host DAW's menu bar from stealing them.
extern "C-unwind" fn perform_key_equivalent_imp(
    view: *const NSView,
    _cmd: Sel,
    ev: *const NSEvent,
) -> Bool {
    // SAFETY: AppKit invokes `performKeyEquivalent:` with a live `NSView` and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return Bool::NO;
    };
    let mods = ns_mods(ev);
    let is_first = view
        .window()
        .and_then(|win| win.firstResponder())
        .is_some_and(|fr| {
            std::ptr::eq(
                Retained::as_ptr(&fr).cast::<AnyObject>(),
                std::ptr::from_ref(view).cast::<AnyObject>(),
            )
        });
    if is_first && (mods.meta || mods.ctrl) {
        let code = ev.keyCode();
        let unmodified = ns_event_chars_ignoring_mods(ev);
        let typed = ns_event_chars(ev);
        let key = macos_key_from_parts(code, &unmodified, &typed);
        let kept = with_view(view, |q| q.keys.admit(key, &typed, mods, true)).unwrap_or(false);
        if kept {
            record_event_time(view, ev);
            push_view_event(
                view,
                NativeEvent::KeyDown {
                    key,
                    text: typed,
                    mods,
                },
            );
            return Bool::YES;
        }
    }
    // SAFETY: `view` is a subclass of `NSView`; forwarding `performKeyEquivalent:` to superclass.
    let handled: bool =
        unsafe { msg_send![super(view, NSView::class()), performKeyEquivalent: ev] };
    Bool::new(handled)
}

/// Whether the editor keeps a key; one it does not keep goes up the responder chain to the host.
fn admit_key(
    view: &NSView,
    ev: &NSEvent,
    pressed: bool,
) -> Option<(NativeKey, String, NativeMods)> {
    let code = ev.keyCode();
    let unmodified = ns_event_chars_ignoring_mods(ev);
    let text = ns_event_chars(ev);
    let (key, mods) = (macos_key_from_parts(code, &unmodified, &text), ns_mods(ev));
    if with_view(view, |q| q.keys.admit(key, &text, mods, pressed)).unwrap_or(true) {
        record_event_time(view, ev);
        return Some((key, text, mods));
    }
    push_view_event(
        view,
        NativeEvent::KeyPassed {
            key,
            mods,
            pressed,
            xkb: None,
        },
    );
    if pressed {
        // SAFETY: `view` is a subclass of `NSView`; forwarding `keyDown:` up the responder chain.
        let _: () = unsafe { msg_send![super(view, NSView::class()), keyDown: ev] };
    } else {
        // SAFETY: `view` is a subclass of `NSView`; forwarding `keyUp:` up the responder chain.
        let _: () = unsafe { msg_send![super(view, NSView::class()), keyUp: ev] };
    }
    None
}

extern "C-unwind" fn key_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `keyDown:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    let Some((key, text, mods)) = admit_key(view, ev, true) else {
        return;
    };
    let route_to_ime = with_view(view, |q| {
        let active =
            (q.ime_rect.is_some() || !q.marked_text.is_empty()) && !mods.ctrl && !mods.meta;
        q.ime_handled_keydown = false;
        active
    })
    .unwrap_or(false);
    if route_to_ime {
        let arr = NSArray::from_slice(&[ev]);
        view.interpretKeyEvents(&arr);
        if with_view(view, |q| std::mem::take(&mut q.ime_handled_keydown)).unwrap_or(false) {
            return;
        }
    }
    push_view_event(view, NativeEvent::KeyDown { key, text, mods });
}

extern "C-unwind" fn key_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `keyUp:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    if let Some((key, _, mods)) = admit_key(view, ev, false) {
        push_view_event(view, NativeEvent::KeyUp { key, mods });
    }
}

// ---- NSTextInputClient protocol callbacks ----

extern "C-unwind" fn insert_text_imp(
    view: *const NSView,
    _cmd: Sel,
    text_obj: *const AnyObject,
    _replacement: NSRange,
) {
    // SAFETY: AppKit invokes `insertText:replacementRange:` with a live `NSView` and optional text object.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `text_obj` is either null or a live `NSString`/`NSAttributedString`.
    let text = ns_string_or_attributed_to_rust(unsafe { text_obj.as_ref() });
    with_view(view, |q| {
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

extern "C-unwind" fn set_marked_text_imp(
    view: *const NSView,
    _cmd: Sel,
    text_obj: *const AnyObject,
    _selected: NSRange,
    _replacement: NSRange,
) {
    // SAFETY: AppKit invokes `setMarkedText:selectedRange:replacementRange:` with a live `NSView`.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `text_obj` is either null or a live `NSString`/`NSAttributedString`.
    let text = ns_string_or_attributed_to_rust(unsafe { text_obj.as_ref() });
    with_view(view, |q| {
        q.marked_text = text.clone();
        q.ime_handled_keydown = true;
        if text.is_empty() {
            q.ime_events.push(NativeImeEvent::Clear);
        } else {
            q.ime_events.push(NativeImeEvent::Preedit(text));
        }
    });
}

extern "C-unwind" fn unmark_text_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: AppKit invokes `unmarkText` with a live `NSView` receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    with_view(view, |q| {
        if !q.marked_text.is_empty() {
            q.marked_text.clear();
            q.ime_events.push(NativeImeEvent::Clear);
            q.ime_handled_keydown = true;
        }
    });
}

extern "C-unwind" fn has_marked_text_imp(view: *const NSView, _cmd: Sel) -> Bool {
    // SAFETY: AppKit invokes `hasMarkedText` with a live `NSView` receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return Bool::NO;
    };
    Bool::new(with_view(view, |q| !q.marked_text.is_empty()).unwrap_or(false))
}

extern "C-unwind" fn marked_range_imp(view: *const NSView, _cmd: Sel) -> NSRange {
    // SAFETY: AppKit invokes `markedRange` with a live `NSView` receiver.
    let len = unsafe { view.as_ref() }
        .and_then(|v| with_view(v, |q| q.marked_text.encode_utf16().count()))
        .unwrap_or(0);
    if len == 0 {
        NSRange {
            location: NSNotFound as usize,
            length: 0,
        }
    } else {
        NSRange {
            location: 0,
            length: len,
        }
    }
}

extern "C-unwind" fn selected_range_imp(_view: *const NSView, _cmd: Sel) -> NSRange {
    NSRange {
        location: 0,
        length: 0,
    }
}

extern "C-unwind" fn valid_attrs_imp(
    _view: *const NSView,
    _cmd: Sel,
) -> *mut NSArray<NSAttributedStringKey> {
    Retained::autorelease_return(NSArray::new())
}

extern "C-unwind" fn attr_substring_imp(
    _view: *const NSView,
    _cmd: Sel,
    _range: NSRange,
    _actual: NSRangePointer,
) -> *mut NSAttributedString {
    null_mut()
}

extern "C-unwind" fn first_rect_for_range_imp(
    view: *const NSView,
    _cmd: Sel,
    _range: NSRange,
    _actual: NSRangePointer,
) -> NSRect {
    // SAFETY: AppKit invokes `firstRectForCharacterRange:actualRange:` with a live `NSView` receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 16.0));
    };
    let local = with_view(view, |q| q.ime_rect).flatten().map_or_else(
        || NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 16.0)),
        |r| {
            NSRect::new(
                NSPoint::new(f64::from(r.x), f64::from(r.y)),
                NSSize::new(f64::from(r.width.max(1.0)), f64::from(r.height.max(1.0))),
            )
        },
    );
    let Some(win) = view.window() else {
        return local;
    };
    let in_win = view.convertRect_toView(local, None);
    win.convertRectToScreen(in_win)
}

extern "C-unwind" fn char_index_for_point_imp(
    _view: *const NSView,
    _cmd: Sel,
    _pt: NSPoint,
) -> usize {
    0
}

extern "C-unwind" fn do_command_by_sel_imp(_view: *const NSView, _cmd: Sel, _sel: Sel) {}

unsafe extern "C" fn release_rgba_box(_: Ptr, data: *const c_void, size: usize) {
    if !data.is_null() {
        // SAFETY: `data` was produced by `Box::into_raw(rgba.to_vec().into_boxed_slice())` with length `size`.
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                data as *mut u8,
                size,
            )));
        }
    }
}

/// Registers a per-dylib-unique `NSView` subclass via `objc2::runtime::ClassBuilder` so multiple
/// plugin binaries loaded into one DAW host never collide on Objective-C class registration.
fn ensure_view_class() -> Option<&'static AnyClass> {
    static VIEW_CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *VIEW_CLASS.get_or_init(|| {
        let name = CString::new(format!(
            "MorfNativeView_{:x}",
            yes_imp as *const () as usize
        ))
        .ok()?;
        if let Some(existing) = AnyClass::get(&name) {
            return Some(existing);
        }
        let mut builder = ClassBuilder::new(&name, NSView::class())?;
        // SAFETY: Every selector and `extern "C-unwind" fn` signature matches the corresponding
        // `NSView`, `NSResponder`, `NSWindowDelegate`, `NSDraggingDestination`, and
        // `NSTextInputClient` Objective-C method contract; `ClassBuilder::add_method` computes
        // exact architecture-specific type encodings from the Rust function types.
        unsafe {
            builder.add_method(
                sel!(acceptsFirstResponder),
                yes_imp as extern "C-unwind" fn(*const NSView, Sel) -> Bool,
            );
            builder.add_method(
                sel!(isFlipped),
                yes_imp as extern "C-unwind" fn(*const NSView, Sel) -> Bool,
            );
            builder.add_method(
                sel!(mouseDown:),
                mouse_down_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(mouseUp:),
                mouse_up_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(rightMouseDown:),
                right_mouse_down_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(rightMouseUp:),
                right_mouse_up_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(otherMouseDown:),
                other_mouse_down_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(otherMouseUp:),
                other_mouse_up_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(mouseMoved:),
                mouse_moved_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(mouseDragged:),
                mouse_dragged_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(rightMouseDragged:),
                mouse_moved_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(otherMouseDragged:),
                mouse_moved_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(scrollWheel:),
                scroll_wheel_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(performKeyEquivalent:),
                perform_key_equivalent_imp
                    as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent) -> Bool,
            );
            builder.add_method(
                sel!(keyDown:),
                key_down_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(keyUp:),
                key_up_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(setFrameSize:),
                set_frame_size_imp as extern "C-unwind" fn(*const NSView, Sel, NSSize),
            );
            builder.add_method(
                sel!(viewDidChangeBackingProperties),
                backing_changed_imp as extern "C-unwind" fn(*const NSView, Sel),
            );
            builder.add_method(
                sel!(becomeFirstResponder),
                gain_focus_imp as extern "C-unwind" fn(*const NSView, Sel) -> Bool,
            );
            builder.add_method(
                sel!(resignFirstResponder),
                lose_focus_imp as extern "C-unwind" fn(*const NSView, Sel) -> Bool,
            );
            builder.add_method(
                sel!(resetCursorRects),
                reset_cursor_rects_imp as extern "C-unwind" fn(*const NSView, Sel),
            );
            builder.add_method(
                sel!(mouseEntered:),
                mouse_entered_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(mouseExited:),
                mouse_exited_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(windowShouldClose:),
                request_close_imp
                    as extern "C-unwind" fn(*const NSView, Sel, *const NSWindow) -> Bool,
            );
            builder.add_method(
                sel!(draggingEntered:),
                drag_entered_imp
                    as extern "C-unwind" fn(
                        *const NSView,
                        Sel,
                        *const ProtocolObject<dyn NSDraggingInfo>,
                    ) -> NSDragOperation,
            );
            builder.add_method(
                sel!(draggingUpdated:),
                drag_updated_imp
                    as extern "C-unwind" fn(
                        *const NSView,
                        Sel,
                        *const ProtocolObject<dyn NSDraggingInfo>,
                    ) -> NSDragOperation,
            );
            builder.add_method(
                sel!(draggingExited:),
                drag_exited_imp
                    as extern "C-unwind" fn(
                        *const NSView,
                        Sel,
                        *const ProtocolObject<dyn NSDraggingInfo>,
                    ),
            );
            builder.add_method(
                sel!(performDragOperation:),
                drag_performed_imp
                    as extern "C-unwind" fn(
                        *const NSView,
                        Sel,
                        *const ProtocolObject<dyn NSDraggingInfo>,
                    ) -> Bool,
            );
            // NSTextInputClient IME hooks
            builder.add_method(
                sel!(insertText:replacementRange:),
                insert_text_imp
                    as extern "C-unwind" fn(*const NSView, Sel, *const AnyObject, NSRange),
            );
            builder.add_method(
                sel!(setMarkedText:selectedRange:replacementRange:),
                set_marked_text_imp
                    as extern "C-unwind" fn(*const NSView, Sel, *const AnyObject, NSRange, NSRange),
            );
            builder.add_method(
                sel!(unmarkText),
                unmark_text_imp as extern "C-unwind" fn(*const NSView, Sel),
            );
            builder.add_method(
                sel!(hasMarkedText),
                has_marked_text_imp as extern "C-unwind" fn(*const NSView, Sel) -> Bool,
            );
            builder.add_method(
                sel!(markedRange),
                marked_range_imp as extern "C-unwind" fn(*const NSView, Sel) -> NSRange,
            );
            builder.add_method(
                sel!(selectedRange),
                selected_range_imp as extern "C-unwind" fn(*const NSView, Sel) -> NSRange,
            );
            builder.add_method(
                sel!(validAttributesForMarkedText),
                valid_attrs_imp
                    as extern "C-unwind" fn(
                        *const NSView,
                        Sel,
                    )
                        -> *mut NSArray<NSAttributedStringKey>,
            );
            builder.add_method(
                sel!(attributedSubstringForProposedRange:actualRange:),
                attr_substring_imp
                    as extern "C-unwind" fn(
                        *const NSView,
                        Sel,
                        NSRange,
                        NSRangePointer,
                    ) -> *mut NSAttributedString,
            );
            builder.add_method(
                sel!(firstRectForCharacterRange:actualRange:),
                first_rect_for_range_imp
                    as extern "C-unwind" fn(*const NSView, Sel, NSRange, NSRangePointer) -> NSRect,
            );
            builder.add_method(
                sel!(characterIndexForPoint:),
                char_index_for_point_imp
                    as extern "C-unwind" fn(*const NSView, Sel, NSPoint) -> usize,
            );
            builder.add_method(
                sel!(doCommandBySelector:),
                do_command_by_sel_imp as extern "C-unwind" fn(*const NSView, Sel, Sel),
            );
        }
        if let Some(proto) = AnyProtocol::get(c"NSTextInputClient") {
            builder.add_protocol(proto);
        }
        if let Some(proto) = AnyProtocol::get(c"NSWindowDelegate") {
            builder.add_protocol(proto);
        }
        Some(builder.register())
    })
}

fn alloc_custom_view(
    cls: &'static AnyClass,
    frame: NSRect,
    _mtm: MainThreadMarker,
) -> Option<Retained<NSView>> {
    // SAFETY: `cls` is a registered `NSView` subclass and we hold `MainThreadMarker`.
    let alloc: Allocated<NSView> = unsafe { msg_send![cls, alloc] };
    // SAFETY: `alloc` is freshly allocated for an `NSView` subclass; `initWithFrame:` is its designated initializer.
    unsafe { msg_send![alloc, initWithFrame: frame] }
}

fn view_as_window_delegate(view: &NSView) -> &ProtocolObject<dyn NSWindowDelegate> {
    // SAFETY: `view` is an instance of our custom `NSView` subclass that implements `windowShouldClose:`
    // and conforms to `NSWindowDelegate`.
    unsafe { &*std::ptr::from_ref(view).cast::<ProtocolObject<dyn NSWindowDelegate>>() }
}

fn query_scale(view_or_parent: &NSView) -> f64 {
    let mtm = view_or_parent.mtm();
    let s = if let Some(win) = view_or_parent.window() {
        win.backingScaleFactor()
    } else if let Some(main) = NSScreen::mainScreen(mtm) {
        main.backingScaleFactor()
    } else {
        1.0
    };
    if s.is_finite() && s > 0.0 {
        s.clamp(1.0, 4.0)
    } else {
        1.0
    }
}

fn setup_view(view: &NSView, scale: f64, family: usize) {
    VIEWS.with_borrow_mut(|views| {
        views.insert(
            view_key(view),
            AppKitEventQueue {
                events: Vec::new(),
                ime_events: Vec::new(),
                drops: Vec::new(),
                scale,
                dragging: false,
                family,
                cursor: NativeCursor::Default,
                drag_event: None,
                last_pos: (0.0, 0.0),
                last_input_ms: 0,
                keys: crate::keys::KeyGate::default(),
                ime_rect: None,
                marked_text: String::new(),
                ime_handled_keydown: false,
            },
        );
    });
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setContentsScale(scale);
    }
    let file_url_type = NSString::from_str("public.file-url");
    let types = NSArray::from_slice(&[&*file_url_type]);
    view.registerForDraggedTypes(&types);
    let opts = NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::MouseMoved
        | NSTrackingAreaOptions::ActiveAlways
        | NSTrackingAreaOptions::InVisibleRect;
    let owner: &AnyObject = view;
    // SAFETY: `owner` (`view`) outlives the tracking area added to itself; `userInfo` is `None`.
    let area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(),
            NSRect::ZERO,
            opts,
            Some(owner),
            None,
        )
    };
    view.addTrackingArea(&area);
}

fn find_screen(mtm: MainThreadMarker, output: Option<&str>) -> Option<Retained<NSScreen>> {
    if let Some(want) = output {
        let screens = NSScreen::screens(mtm);
        for scr in screens.iter() {
            if scr.localizedName().to_string() == want {
                return Some(scr);
            }
        }
    }
    NSScreen::mainScreen(mtm)
}

#[derive(Debug)]
pub(super) struct AppKitWindow {
    view: Retained<NSView>,
    parent: Option<NonNull<NSView>>,
    panel: Option<Retained<NSWindow>>,
    family: usize,
    wake: Arc<MacWake>,
    dock_options: Option<crate::shell::DockOptions>,
    dock_reserved: bool,
    granted_backdrop: crate::Backdrop,
    effect_view: Option<Retained<NSVisualEffectView>>,
}

impl AppKitWindow {
    pub(super) fn open_with_options(
        parent: usize,
        w: u32,
        h: u32,
        title: &str,
        options: &super::WindowOpenOptions,
    ) -> Result<Self, WindowError> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Err(WindowError::WindowCreateFailed);
        };
        autoreleasepool(|_| {
            if parent == 0
                && let Some(opts) = &options.dock
            {
                let clamped = crate::shell::DockOptions::new(
                    opts.edge,
                    opts.thickness_px,
                    opts.output.clone(),
                );
                let view_cls =
                    ensure_view_class().ok_or(WindowError::LibraryUnavailable("AppKit"))?;
                let scr = find_screen(mtm, clamped.output.as_deref());
                let vf = scr.as_deref().map_or_else(
                    || {
                        NSRect::new(
                            NSPoint::new(0.0, 0.0),
                            NSSize::new(f64::from(w), f64::from(h)),
                        )
                    },
                    |s| s.visibleFrame(),
                );
                let (fx, fy, fw, fh) = super::dock::macos_dock_frame(
                    clamped.edge,
                    clamped.thickness_px,
                    (vf.origin.x, vf.origin.y, vf.size.width, vf.size.height),
                );
                let win_rect = NSRect::new(NSPoint::new(fx, fy), NSSize::new(fw, fh));
                // SAFETY: valid borderless buffered `NSWindow` initialized on the main thread.
                let win = unsafe {
                    NSWindow::initWithContentRect_styleMask_backing_defer(
                        NSWindow::alloc(mtm),
                        win_rect,
                        NSWindowStyleMask::Borderless,
                        NSBackingStoreType::Buffered,
                        false,
                    )
                };
                let scale = scr
                    .as_deref()
                    .map_or(1.0, |s| s.backingScaleFactor().max(1.0));
                let view_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(fw, fh));
                let view = alloc_custom_view(view_cls, view_rect, mtm)
                    .ok_or(WindowError::WindowCreateFailed)?;
                let family = view_key(&view);
                setup_view(&view, scale, family);
                win.setLevel(3);
                win.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces);
                // SAFETY: `Retained<NSWindow>` owns the window lifetime; disable AppKit release-on-close.
                unsafe { win.setReleasedWhenClosed(false) };
                win.setDelegate(Some(view_as_window_delegate(&view)));
                win.setContentView(Some(&view));
                let mut docked = Self {
                    view,
                    parent: None,
                    panel: Some(win),
                    family,
                    wake: Arc::new(MacWake::current()),
                    dock_options: Some(clamped),
                    dock_reserved: false,
                    granted_backdrop: crate::Backdrop::Opaque,
                    effect_view: None,
                };
                let _ = docked.set_backdrop(options.backdrop);
                docked.set_title(title);
                docked.set_visible(true);
                return Ok(docked);
            }
            let parent_ptr =
                NonNull::new(parent as *mut NSView).ok_or(WindowError::WindowCreateFailed)?;
            let cls = ensure_view_class().ok_or(WindowError::LibraryUnavailable("AppKit"))?;
            // SAFETY: caller supplied a live parent `NSView` handle on the main thread.
            let parent_view = unsafe { parent_ptr.as_ref() };
            let scale = query_scale(parent_view);
            let frame = NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(f64::from(w) / scale, f64::from(h) / scale),
            );
            let view = alloc_custom_view(cls, frame, mtm).ok_or(WindowError::WindowCreateFailed)?;
            let family = view_key(&view);
            setup_view(&view, scale, family);
            parent_view.addSubview(&view);
            Ok(Self {
                view,
                parent: Some(parent_ptr),
                panel: None,
                family,
                wake: Arc::new(MacWake::current()),
                dock_options: None,
                dock_reserved: false,
                granted_backdrop: crate::Backdrop::Opaque,
                effect_view: None,
            })
        })
    }

    pub(super) fn granted_backdrop(&self) -> crate::Backdrop {
        self.granted_backdrop
    }

    pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
        let Some(panel) = self.panel.as_deref() else {
            self.granted_backdrop = crate::Backdrop::Opaque;
            return crate::Backdrop::Opaque;
        };
        let granted = crate::Backdrop::grant(requested, self.window_caps());
        let mtm = self.view.mtm();
        autoreleasepool(|_| {
            if self.effect_view.take().is_some() {
                self.view.removeFromSuperview();
                panel.setContentView(Some(&self.view));
            }
            if granted == crate::Backdrop::Opaque {
                panel.setOpaque(true);
                panel.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
            } else {
                panel.setOpaque(false);
                panel.setBackgroundColor(Some(&NSColor::clearColor()));
                if granted == crate::Backdrop::Frosted {
                    let bounds = self.view.bounds();
                    let vev =
                        NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
                    vev.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
                    vev.setState(NSVisualEffectState::Active);
                    let mask = NSAutoresizingMaskOptions::ViewWidthSizable
                        | NSAutoresizingMaskOptions::ViewHeightSizable;
                    vev.setAutoresizingMask(mask);
                    self.view.setAutoresizingMask(mask);
                    self.view.removeFromSuperview();
                    panel.setContentView(Some(&vev));
                    vev.addSubview(&self.view);
                    self.effect_view = Some(vev);
                }
            }
        });
        self.granted_backdrop = granted;
        granted
    }

    pub(super) fn is_dock_reserved(&self) -> bool {
        self.dock_reserved
    }

    pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> {
        self.dock_options.as_ref().map(|d| d.edge)
    }

    pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) -> Option<(u32, u32)> {
        let panel = self.panel.as_deref()?;
        let opts = self.dock_options.as_mut()?;
        opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
        let (edge, clamped_px, output) = (opts.edge, opts.thickness_px, opts.output.clone());
        let mtm = self.view.mtm();
        let s = view_scale(&self.view);
        autoreleasepool(|_| {
            let scr = panel
                .screen()
                .or_else(|| find_screen(mtm, output.as_deref()))?;
            let vf = scr.visibleFrame();
            let (fx, fy, fw, fh) = super::dock::macos_dock_frame(
                edge,
                clamped_px,
                (vf.origin.x, vf.origin.y, vf.size.width, vf.size.height),
            );
            panel.setFrame_display(NSRect::new(NSPoint::new(fx, fy), NSSize::new(fw, fh)), true);
            self.view.setFrameSize(NSSize::new(fw, fh));
            Some((
                (fw * s).round().max(1.0) as u32,
                (fh * s).round().max(1.0) as u32,
            ))
        })
    }

    pub(super) fn wake(&self) -> Arc<MacWake> {
        Arc::clone(&self.wake)
    }

    pub(super) fn scale_factor(&self) -> f64 {
        view_scale(&self.view)
    }

    pub(super) fn set_scale(&mut self, scale: f64) {
        if scale.is_finite() && scale > 0.0 {
            let clamped = scale.clamp(0.25, 8.0);
            with_view(&self.view, |q| q.scale = clamped);
            if let Some(layer) = self.view.layer() {
                layer.setContentsScale(clamped);
            }
        }
    }

    pub(super) fn sync_configured_size(&mut self, w: u32, h: u32) {
        let scale = self.scale_factor().max(1.0);
        if let Some(layer) = self.view.layer() {
            layer.setContentsScale(scale);
        }
        let _ = (w, h);
    }

    pub(super) fn last_input_stamp(&self) -> (u32, u32) {
        (0, with_view(&self.view, |q| q.last_input_ms).unwrap_or(0))
    }

    pub(super) fn refresh_hz(&self) -> f64 {
        let mtm = self.view.mtm();
        autoreleasepool(|_| {
            let scr = self
                .panel
                .as_deref()
                .and_then(|p| p.screen())
                .or_else(|| self.view.window().and_then(|w| w.screen()))
                .or_else(|| NSScreen::mainScreen(mtm));
            if let Some(scr) = scr.as_deref()
                && scr.respondsToSelector(sel!(maximumFramesPerSecond))
            {
                let fps = scr.maximumFramesPerSecond();
                if (20..=1000).contains(&fps) {
                    return fps as f64;
                }
            }
            // SAFETY: `CGMainDisplayID` is a thread-safe CoreGraphics display query.
            let mut display_id = unsafe { CGMainDisplayID() };
            if let Some(scr) = scr.as_deref() {
                let desc = scr.deviceDescription();
                let key = NSString::from_str("NSScreenNumber");
                if let Some(obj) = desc.objectForKey(&key)
                    && let Some(num) = obj.downcast_ref::<NSNumber>()
                {
                    let id = num.unsignedIntValue();
                    if id != 0 {
                        display_id = id;
                    }
                }
            }
            // SAFETY: `CGDisplayCopyDisplayMode` returns an owned `CGDisplayModeRef` (or null), released below.
            let mode = unsafe { CGDisplayCopyDisplayMode(display_id) };
            if !mode.is_null() {
                // SAFETY: `mode` is non-null and valid until `CGDisplayModeRelease`.
                let hz = unsafe { CGDisplayModeGetRefreshRate(mode) };
                // SAFETY: `mode` was returned by `CGDisplayCopyDisplayMode` and released once.
                unsafe { CGDisplayModeRelease(mode) };
                if hz.is_finite() && (20.0..=1000.0).contains(&hz) {
                    return hz;
                }
            }
            60.0
        })
    }

    pub(super) fn initial_size(&self) -> (u32, u32) {
        let r = self.view.bounds();
        let s = self.scale_factor();
        (
            (r.size.width * s).round() as u32,
            (r.size.height * s).round() as u32,
        )
    }

    pub(super) fn set_title(&mut self, title: &str) {
        let Some(panel) = self.panel.as_deref() else {
            return;
        };
        autoreleasepool(|_| {
            let s = NSString::from_str(title);
            panel.setTitle(&s);
        });
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        let Some(panel) = self.panel.as_deref() else {
            return;
        };
        if visible {
            panel.orderFront(None);
        } else {
            panel.orderOut(None);
        }
    }

    pub(super) fn focus(&mut self) -> bool {
        let Some(panel) = self.panel.as_deref() else {
            return false;
        };
        panel.makeKeyAndOrderFront(None);
        true
    }

    /// Returns the work area in cross-platform top-left logical coordinates.
    pub(super) fn work_area(&self) -> Option<(i32, i32, u32, u32)> {
        let mtm = self.view.mtm();
        autoreleasepool(|_| {
            let scr = self
                .panel
                .as_deref()
                .and_then(|p| p.screen())
                .or_else(|| self.view.window().and_then(|w| w.screen()))
                .or_else(|| NSScreen::mainScreen(mtm))?;
            let vf = scr.visibleFrame();
            if vf.size.width <= 0.0 || vf.size.height <= 0.0 {
                return None;
            }
            let sh = primary_screen_height(mtm);
            Some(macos_screen_rect_to_top_left(
                (vf.origin.x, vf.origin.y, vf.size.width, vf.size.height),
                sh,
            ))
        })
    }

    pub(super) fn window_caps(&self) -> crate::WindowCaps {
        crate::WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: crate::Backdrop::Frosted,
        }
    }

    pub(super) fn open_top_level(
        &self,
        req: &crate::WindowRequest,
    ) -> Result<(Self, crate::Backdrop), WindowError> {
        let mtm = self.view.mtm();
        autoreleasepool(|_| {
            let caps = self.window_caps();
            let granted = crate::Backdrop::grant(req.backdrop, caps);
            let sh = primary_screen_height(mtm);
            let wa = self.work_area().unwrap_or((
                0,
                0,
                crate::FALLBACK_WORK_AREA.0,
                crate::FALLBACK_WORK_AREA.1,
            ));
            let (lw, lh) =
                crate::clamp_size_to_bounds(req.size, req.min_size, None, Some((wa.2, wa.3)));
            let editor = if let Some(win) = self.view.window() {
                let rect = self.view.bounds();
                let origin = self.view.convertPoint_toView(
                    NSPoint::new(rect.origin.x, rect.origin.y + rect.size.height),
                    None,
                );
                let pt = win.convertPointToScreen(origin);
                macos_screen_rect_to_top_left((pt.x, pt.y, rect.size.width, rect.size.height), sh)
            } else {
                wa
            };
            let (lx, ly) = crate::resolve_placement(req.placement, (lw, lh), editor, wa);
            let (ax, ay) = macos_top_left_to_screen_origin((lx, ly), (lw, lh), sh);
            let view_cls = ensure_view_class().ok_or(WindowError::LibraryUnavailable("AppKit"))?;
            let mut mask = NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::UtilityWindow;
            if req.resizable {
                mask |= NSWindowStyleMask::Resizable;
            }
            let rect = NSRect::new(
                NSPoint::new(ax, ay),
                NSSize::new(f64::from(lw), f64::from(lh)),
            );
            let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
                NSPanel::alloc(mtm),
                rect,
                mask,
                NSBackingStoreType::Buffered,
                false,
            );
            let panel: Retained<NSWindow> = Retained::into_super(panel);
            let scale = query_scale(&self.view);
            let view_rect = NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(f64::from(lw), f64::from(lh)),
            );
            let view = alloc_custom_view(view_cls, view_rect, mtm)
                .ok_or(WindowError::WindowCreateFailed)?;
            setup_view(&view, scale, self.family);
            // SAFETY: `Retained<NSWindow>` owns the panel lifetime; disable AppKit release-on-close.
            unsafe { panel.setReleasedWhenClosed(false) };
            panel.setDelegate(Some(view_as_window_delegate(&view)));
            panel.setContentMinSize(NSSize::new(
                f64::from(req.min_size.0.max(1)),
                f64::from(req.min_size.1.max(1)),
            ));
            panel.setContentView(Some(&view));
            if let Some(parent_win) = self.view.window() {
                // SAFETY: both `parent_win` and `panel` are live main-thread `NSWindow`s.
                unsafe { parent_win.addChildWindow_ordered(&panel, NSWindowOrderingMode::Above) };
            }
            let mut child = Self {
                view,
                parent: None,
                panel: Some(panel),
                family: self.family,
                wake: Arc::new(MacWake::current()),
                dock_options: None,
                dock_reserved: false,
                granted_backdrop: crate::Backdrop::Opaque,
                effect_view: None,
            };
            let granted = child.set_backdrop(granted);
            child.set_title(&req.title);
            if req.focus {
                let _ = child.focus();
            } else {
                child.set_visible(true);
            }
            Ok((child, granted))
        })
    }

    pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        Some(RawSurfaceHandle::Metal {
            ns_view: Retained::as_ptr(&self.view) as usize,
        })
    }

    pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        let hosted = self.parent.is_some();
        with_view(&self.view, |q| q.keys.set(claims, hosted));
    }

    pub(super) fn set_keyboard_focus(&mut self, focused: bool) {
        if let Some(win) = self.view.window() {
            if focused {
                let _ = win.makeFirstResponder(Some(&self.view));
            } else if let Some(parent_ptr) = self.parent {
                // SAFETY: `parent_ptr` is the live host `NSView` passed to `open_with_options`.
                let parent_view = unsafe { parent_ptr.as_ref() };
                let _ = win.makeFirstResponder(Some(parent_view));
            } else {
                let _ = win.makeFirstResponder(None);
            }
        }
    }

    pub(super) fn clipboard_get(&self) -> Option<String> {
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            for ty_name in ["public.utf8-plain-text", "NSStringPboardType"] {
                let ty = NSString::from_str(ty_name);
                if let Some(s) = pb.stringForType(&ty) {
                    return Some(s.to_string());
                }
            }
            None
        })
    }

    pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            let ns_str = NSString::from_str(text);
            let ns_ty = NSString::from_str("public.utf8-plain-text");
            let _ = pb.clearContents();
            pb.setString_forType(&ns_str, &ns_ty)
        })
    }

    pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        if VIEWS.with_borrow(|views| {
            views.values().any(|q| {
                q.family == self.family
                    && (!q.events.is_empty() || !q.drops.is_empty() || !q.ime_events.is_empty())
            })
        }) {
            return true;
        }
        // SAFETY: `kCFRunLoopDefaultMode` is a constant system CFStringRef; runs the current thread's runloop.
        unsafe {
            CFRunLoopRunInMode(
                kCFRunLoopDefaultMode,
                timeout_ms.map_or(1.0e9, |m| f64::from(m) / 1000.0),
                1,
            ) != 3
        }
    }

    pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        with_view(&self.view, |q| out.append(&mut q.events));
    }

    pub(super) fn poll_ime_events(&mut self, out: &mut Vec<NativeImeEvent>) {
        with_view(&self.view, |q| out.append(&mut q.ime_events));
    }

    pub(super) fn set_ime_cursor_rect(&mut self, rect: Option<crate::LogicalRect>) {
        with_view(&self.view, |q| {
            q.ime_rect = rect;
            if rect.is_none() && !q.marked_text.is_empty() {
                q.marked_text.clear();
                q.ime_events.push(NativeImeEvent::Clear);
            }
        });
        if let Some(ic) = self.view.inputContext() {
            if rect.is_none() {
                ic.discardMarkedText();
            }
            ic.invalidateCharacterCoordinates();
        }
    }

    pub(super) fn poll_file_drops(&mut self, out: &mut Vec<InboundDropEvent>) {
        with_view(&self.view, |q| out.append(&mut q.drops));
    }

    pub(super) fn present_rgba8(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), WindowError> {
        autoreleasepool(|_| {
            // SAFETY: `CGColorSpaceCreateDeviceRGB` creates an owned RGB colorspace released below.
            let cs = unsafe { CGColorSpaceCreateDeviceRGB() };
            if cs.is_null() {
                return Err(WindowError::PresentFailed);
            }
            let owned = rgba.to_vec().into_boxed_slice();
            let (len, raw) = (owned.len(), Box::into_raw(owned) as *mut u8);
            // SAFETY: `raw` is a leaked `Box<[u8]>` of length `len`, reclaimed by `release_rgba_box` on provider release.
            let provider = unsafe {
                CGDataProviderCreateWithData(null_mut(), raw.cast(), len, Some(release_rgba_box))
            };
            if provider.is_null() {
                // SAFETY: provider creation failed so `release_rgba_box` was not called; reclaim `raw`.
                unsafe {
                    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(raw, len)));
                    CGColorSpaceRelease(cs);
                }
                return Err(WindowError::PresentFailed);
            }
            // SAFETY: `cs` and `provider` are valid CoreGraphics objects matching RGBA8 PremultipliedLast (`bitmap_info = 3`).
            let cg_image = unsafe {
                CGImageCreate(
                    width as usize,
                    height as usize,
                    8,
                    32,
                    (width as usize) * 4,
                    cs,
                    3,
                    provider,
                    null(),
                    false,
                    0,
                )
            };
            if cg_image.is_null() {
                // SAFETY: `provider` and `cs` were created above and released once here.
                unsafe {
                    CGDataProviderRelease(provider);
                    CGColorSpaceRelease(cs);
                }
                return Err(WindowError::PresentFailed);
            }
            let res = if let Some(layer) = self.view.layer() {
                // SAFETY: `CGImageRef` is toll-free bridged to `id` (`AnyObject`) for `CALayer.contents`;
                // `CALayer` retains the image on assignment.
                unsafe {
                    let img_obj = &*cg_image.cast::<AnyObject>();
                    layer.setContents(Some(img_obj));
                }
                layer.setNeedsDisplay();
                Ok(())
            } else {
                Err(WindowError::PresentFailed)
            };
            // SAFETY: `cg_image`, `provider`, and `cs` were created above and released once here.
            unsafe {
                CGImageRelease(cg_image);
                CGDataProviderRelease(provider);
                CGColorSpaceRelease(cs);
            }
            res
        })
    }

    pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        let Some(panel) = self.panel.as_deref() else {
            return;
        };
        let s = self.scale_factor().max(1.0);
        let (w, h) = min.map_or((1.0, 1.0), |(w, h)| {
            (
                (f64::from(w) / s).ceil().max(1.0),
                (f64::from(h) / s).ceil().max(1.0),
            )
        });
        panel.setContentMinSize(NSSize::new(w, h));
    }

    pub(super) fn resize(&mut self, w: u32, h: u32) {
        let scale = self.scale_factor();
        let size = NSSize::new(f64::from(w) / scale, f64::from(h) / scale);
        if let Some(panel) = self.panel.as_deref() {
            panel.setContentSize(size);
        } else {
            self.view.setFrameSize(size);
        }
    }

    pub(super) fn set_cursor(&mut self, cursor: NativeCursor) {
        with_view(&self.view, |q| q.cursor = cursor);
        if let Some(window) = self.view.window() {
            window.invalidateCursorRectsForView(&self.view);
        }
    }

    pub(super) fn start_outbound_drag(
        &mut self,
        proxy: &super::dnd_outbound::RawHandleProxy,
        ticket: matari_audio_drag_and_drop::StartTicket,
    ) -> Result<(), super::dnd_outbound::OutboundStartErr> {
        use super::dnd_outbound::OutboundStartErr;
        let mtm = self.view.mtm();
        autoreleasepool(|_| {
            let ev = with_view(&self.view, |q| q.drag_event.take())
                .flatten()
                .or_else(|| NSApplication::sharedApplication(mtm).currentEvent());
            let Some(ev) = ev else {
                return Err(OutboundStartErr::Rejected(ticket.reject(
                    std::io::Error::other("AppKit outbound drag missing initiating NSEvent"),
                )));
            };
            // SAFETY: `ev` is a retained `NSEvent` kept alive across `ticket.start`.
            let origin = match unsafe {
                matari_audio_drag_and_drop::DragOrigin::with_appkit_event(
                    proxy,
                    NonNull::from(&*ev).cast(),
                )
            } {
                Ok(origin) => origin,
                Err(err) => {
                    return Err(OutboundStartErr::Rejected(
                        ticket.reject(std::io::Error::other(format!("{err:?}"))),
                    ));
                }
            };
            let result = ticket.start(&mut matari_audio_drag_and_drop::NativeRuntime, origin);
            drop(ev);
            with_view(&self.view, |q| {
                q.drag_event = None;
                let (lx, ly) = q.last_pos;
                q.events.extend([
                    NativeEvent::PointerUp(1, lx, ly, NativeMods::default()),
                    NativeEvent::PointerLeave,
                ]);
            });
            self.wake.wake();
            result.map_err(|err| OutboundStartErr::Failed(format!("{err:?}")))
        })
    }

    pub(super) fn destroy(&mut self) {
        autoreleasepool(|_| {
            self.wake.detach();
            let _ = VIEWS.try_with(|views| {
                views.borrow_mut().remove(&view_key(&self.view));
            });
            self.effect_view = None;
            if let Some(panel) = self.panel.take() {
                if let Some(pwin) = panel.parentWindow() {
                    pwin.removeChildWindow(&panel);
                }
                panel.setDelegate(None);
                panel.close();
            }
            self.view.removeFromSuperview();
        });
    }
}
