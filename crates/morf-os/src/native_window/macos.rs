//! Native macOS AppKit / CoreGraphics window backend (typed `objc2` / `objc2-app-kit` / `objc2-foundation` / `objc2-quartz-core`).

use super::macos_logic::{
    KeyEquivDedup, MacImeShadowBuffer, NS_WINDOW_OCCLUSION_STATE_VISIBLE, OcclusionState,
    OcclusionTransition, PerformKeyEquivPlan, PumpOcclusionView, effective_macos_occlusion_bits,
    embedded_initial_logical_size, ime_consumed_keydown_after_handle_event,
    is_out_of_process_macos_host, macos_scroll_event, macos_view_is_occluded, plan_insert_text,
    plan_perform_key_equivalent, plan_view_did_move_to_window,
    should_pause_pump_for_occlusion_gated, should_sync_drawable_size, should_sync_layer_frame,
};
use super::{
    NativeButton, NativeButtons, NativeCursor, NativeEvent, NativeImeEvent, NativeInputQueue,
    NativeKey, NativeMods, RawSurfaceHandle, ResetReason, WindowError, apply_pointer_reset,
    filter_macos_event_chars, macos_key_from_parts, macos_other_button,
    macos_screen_rect_to_top_left, macos_top_left_to_screen_origin, macos_unique_objc_class_name,
};
use crate::dnd::{DropData, InboundDropEvent};
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{
    AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, NSObjectProtocol, ProtocolObject, Sel,
};
use objc2::{AnyThread, ClassType, MainThreadMarker, MainThreadOnly, Message, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSAutoresizingMaskOptions, NSBackingStoreType,
    NSColor, NSCursor, NSCursorFrameResizeDirections, NSCursorFrameResizePosition, NSDragOperation,
    NSDraggingInfo, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSPanel, NSPasteboard,
    NSScreen, NSTrackingArea, NSTrackingAreaOptions, NSView, NSViewLayerContentsPlacement,
    NSViewLayerContentsRedrawPolicy, NSVisualEffectBlendingMode, NSVisualEffectState,
    NSVisualEffectView, NSWindow, NSWindowButton, NSWindowCollectionBehavior, NSWindowDelegate,
    NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSBundle, NSDate, NSDefaultRunLoopMode,
    NSNotFound, NSNumber, NSPoint, NSProcessInfo, NSRange, NSRangePointer, NSRect, NSSize,
    NSString, NSURL,
};
use objc2_quartz_core::{CAAutoresizingMask, CALayer, CAMetalLayer, CATransaction};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

type Ptr = *mut c_void;

/// Opaque CoreGraphics color tag matching Apple's `typedef struct CGColor *CGColorRef;`
/// so Objective-C message sends to `-[NSColor CGColor]` and `-[CALayer setBackgroundColor:]`
/// carry the exact `^{CGColor=}` type encoding.
#[repr(C)]
struct CGColor {
    _private: [u8; 0],
}

// SAFETY: CoreGraphics defines `typedef struct CGColor *CGColorRef;`, whose Objective-C
// runtime type encoding is `^{CGColor=}`.
unsafe impl objc2::encode::RefEncode for CGColor {
    const ENCODING_REF: objc2::encode::Encoding =
        objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGColor", &[]));
}

const _: () = {
    const fn str_eq(a: &str, b: &str) -> bool {
        let (ab, bb) = (a.as_bytes(), b.as_bytes());
        if ab.len() != bb.len() {
            return false;
        }
        let mut i = 0;
        while i < ab.len() {
            if ab[i] != bb[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    let enc = <*const CGColor as objc2::encode::Encode>::ENCODING;
    assert!(matches!(
        enc,
        objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct(name, &[]))
            if str_eq(name, "CGColor")
    ));
};

#[repr(C)]
struct DlInfo {
    dli_fname: *const c_char,
    dli_fbase: *mut c_void,
    dli_sname: *const c_char,
    dli_saddr: *mut c_void,
}

const RTLD_NOLOAD: c_int = 0x10;
const RTLD_NODELETE: c_int = 0x80;

unsafe extern "C" {
    fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
}

/// Pins the Mach-O dylib containing our dynamically registered Objective-C classes (`RTLD_NODELETE`)
/// so host DAW plugin unloads (`dlclose`) cannot leave `libobjc` holding dangling IMP pointers.
fn pin_current_dylib_once() {
    static PINNED: OnceLock<()> = OnceLock::new();
    PINNED.get_or_init(|| {
        let mut info = DlInfo {
            dli_fname: null(),
            dli_fbase: null_mut(),
            dli_sname: null(),
            dli_saddr: null_mut(),
        };
        // SAFETY: `pin_current_dylib_once` is a valid code address in this Mach-O image,
        // and `info` is a properly aligned `DlInfo` out-parameter.
        let ok = unsafe {
            dladdr(
                pin_current_dylib_once as *const () as *const c_void,
                &mut info,
            )
        };
        if ok != 0 && !info.dli_fname.is_null() {
            // SAFETY: `dli_fname` is a NUL-terminated path owned by dyld for the loaded image.
            let _ = unsafe { dlopen(info.dli_fname, RTLD_NOLOAD | RTLD_NODELETE) };
        }
    });
}

#[inline]
fn require_main_thread(op: &'static str) -> Option<MainThreadMarker> {
    let mtm = MainThreadMarker::new();
    debug_assert!(
        mtm.is_some(),
        "AppKit entrypoint `{op}` must be called on the macOS main thread"
    );
    mtm
}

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

#[repr(C)]
struct CfRunLoopTimerContext {
    version: isize,
    info: Ptr,
    retain: Option<unsafe extern "C" fn(Ptr) -> Ptr>,
    release: Option<unsafe extern "C" fn(Ptr)>,
    copy_description: Option<unsafe extern "C" fn(Ptr) -> Ptr>,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: Ptr;
    fn CGColorSpaceCreateWithName(name: Ptr) -> Ptr;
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
    static kCFRunLoopCommonModes: Ptr;
    fn CFRunLoopGetCurrent() -> Ptr;
    fn CFRunLoopGetMain() -> Ptr;
    fn CFRunLoopWakeUp(rl: Ptr);
    fn CFRunLoopSourceCreate(
        allocator: Ptr,
        order: isize,
        context: *mut CfRunLoopSourceContext,
    ) -> Ptr;
    fn CFRunLoopSourceSignal(source: Ptr);
    fn CFRunLoopSourceInvalidate(source: Ptr);
    fn CFRunLoopAddSource(rl: Ptr, source: Ptr, mode: Ptr);
    fn CFRunLoopTimerCreate(
        allocator: Ptr,
        fire_date: f64,
        interval: f64,
        flags: usize,
        order: isize,
        callout: unsafe extern "C" fn(Ptr, Ptr),
        context: *mut CfRunLoopTimerContext,
    ) -> Ptr;
    fn CFRunLoopTimerSetNextFireDate(timer: Ptr, fire_date: f64);
    fn CFRunLoopTimerInvalidate(timer: Ptr);
    fn CFRunLoopAddTimer(rl: Ptr, timer: Ptr, mode: Ptr);
    fn CFAbsoluteTimeGetCurrent() -> f64;
    fn CFRetain(cf: Ptr) -> Ptr;
    fn CFRelease(cf: Ptr);
    fn CFRunLoopRunInMode(mode: Ptr, seconds: f64, return_after_source_handled: u8) -> i32;
}

const FAR_FUTURE_CFA: f64 = 1.0e15;

#[inline]
unsafe fn common_runloop_mode() -> Ptr {
    let m = unsafe { kCFRunLoopCommonModes };
    if m.is_null() {
        unsafe { kCFRunLoopDefaultMode }
    } else {
        m
    }
}

unsafe extern "C" fn wake_source_perform(_info: Ptr) {}

/// Wakes a run loop. [`Self::wake`] runs on the audio thread, so it takes no lock: `rl` and
/// `source` never change and stay retained until the last handle drops.
#[derive(Debug)]
pub(super) struct MacWake {
    rl: Ptr,
    source: Ptr,
    detached: AtomicBool,
    /// Replaceable generation-guarded pump waker so closing and reopening a `MainThreadPump`
    /// retargets external wakes without blocking audio threads.
    pump_waker: super::PumpWakerSlot<super::MainThreadWaker>,
}

// SAFETY: `CFRunLoopRef` and `CFRunLoopSourceRef` are documented thread-safe for signal, wake-up and
// invalidation. Both pointers are immutable and released only in `Drop`.
unsafe impl Send for MacWake {}
// SAFETY: as above.
unsafe impl Sync for MacWake {}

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
                // SAFETY: `rl`, `source`, and `common_runloop_mode()` are valid CoreFoundation refs.
                unsafe { CFRunLoopAddSource(rl, source, common_runloop_mode()) };
            }
        }
        Self {
            rl,
            source,
            detached: AtomicBool::new(false),
            pump_waker: super::PumpWakerSlot::new(),
        }
    }

    pub(super) fn set_pump_waker(&self, waker: super::MainThreadWaker) -> u64 {
        self.pump_waker.set(waker, super::MainThreadWaker::wake)
    }

    pub(super) fn clear_pump_waker(&self, token: u64) {
        let _ = self
            .pump_waker
            .clear_if_token(token, super::MainThreadWaker::wake);
    }

    pub(super) fn wake(&self) {
        if self.detached.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: both refs stay retained while `self` lives, and signalling a source that another
        // thread has just invalidated does nothing.
        unsafe {
            if !self.source.is_null() {
                CFRunLoopSourceSignal(self.source);
            }
            if !self.rl.is_null() {
                CFRunLoopWakeUp(self.rl);
            }
        }
        self.pump_waker.wake_with(super::MainThreadWaker::wake);
    }

    /// Stops wakes when the window closes. The refs live on for handles that are still out there.
    fn detach(&self) {
        self.pump_waker.clear_all();
        if !self.detached.swap(true, Ordering::AcqRel) && !self.source.is_null() {
            // SAFETY: `source` is live; invalidating also removes it from its run loop.
            unsafe { CFRunLoopSourceInvalidate(self.source) };
        }
    }
}
impl Drop for MacWake {
    fn drop(&mut self) {
        self.detach();
        // SAFETY: created or retained in `current`, released once here.
        unsafe {
            if !self.source.is_null() {
                CFRelease(self.source);
            }
            if !self.rl.is_null() {
                CFRelease(self.rl);
            }
        }
    }
}

// ---- Safe Main-Thread Dispatcher & CFRunLoop Pump (`CFRunLoopGetMain` + `kCFRunLoopCommonModes`) ----

pub(super) fn is_main_thread() -> bool {
    MainThreadMarker::new().is_some()
}

struct GlobalMainQueue {
    rl: Ptr,
    source: Ptr,
    tasks: Mutex<VecDeque<Box<dyn FnOnce() + Send>>>,
}

// SAFETY: `CFRunLoopRef` and `CFRunLoopSourceRef` are thread-safe to signal/wake across threads,
// and `tasks` is synchronized via `Mutex`.
unsafe impl Send for GlobalMainQueue {}
unsafe impl Sync for GlobalMainQueue {}

unsafe extern "C" fn global_main_queue_perform(info: Ptr) {
    if info.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    let q = unsafe { &*info.cast::<GlobalMainQueue>() };
    autoreleasepool(|_| {
        // Bound per-turn drain to current queue length (NASA Power of 10: no unbounded re-queue spin).
        let bound = q.tasks.lock().unwrap_or_else(|e| e.into_inner()).len();
        for _ in 0..bound {
            let next = q
                .tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front();
            let Some(task) = next else { break };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
        }
        let still_pending = !q.tasks.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        if still_pending && !q.source.is_null() && !q.rl.is_null() {
            unsafe {
                CFRunLoopSourceSignal(q.source);
                CFRunLoopWakeUp(q.rl);
            }
        }
    });
}

fn global_main_queue() -> Option<&'static GlobalMainQueue> {
    static QUEUE: OnceLock<Option<&'static GlobalMainQueue>> = OnceLock::new();
    *QUEUE.get_or_init(|| unsafe {
        let rl = CFRunLoopGetMain();
        if rl.is_null() {
            return None;
        }
        CFRetain(rl);
        let boxed = Box::into_raw(Box::new(GlobalMainQueue {
            rl,
            source: null_mut(),
            tasks: Mutex::new(VecDeque::new()),
        }));
        let mut ctx = CfRunLoopSourceContext {
            version: 0,
            info: boxed.cast(),
            retain: None,
            release: None,
            copy_description: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(global_main_queue_perform),
        };
        let source = CFRunLoopSourceCreate(null_mut(), 0, &mut ctx);
        if source.is_null() {
            drop(Box::from_raw(boxed));
            CFRelease(rl);
            return None;
        }
        (*boxed).source = source;
        CFRunLoopAddSource(rl, source, common_runloop_mode());
        Some(&*boxed)
    })
}

pub(super) fn dispatch_on_main(
    task: impl FnOnce() + Send + 'static,
) -> Result<(), super::MainThreadError> {
    let q = global_main_queue().ok_or(super::MainThreadError::RunLoopUnavailable)?;
    q.tasks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back(Box::new(task));
    unsafe {
        CFRunLoopSourceSignal(q.source);
        CFRunLoopWakeUp(q.rl);
    }
    Ok(())
}

pub(super) fn run_on_main<R: Send + 'static>(
    timeout: Option<Duration>,
    task: impl FnOnce() -> R + Send + 'static,
) -> Result<R, super::MainThreadError> {
    if MainThreadMarker::new().is_some() {
        return Ok(autoreleasepool(|_| task()));
    }
    let (tx, rx) = mpsc::sync_channel(1);
    dispatch_on_main(move || {
        let _ = tx.send(task());
    })?;
    match timeout {
        Some(dur) => rx.recv_timeout(dur).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => super::MainThreadError::TimedOut,
            mpsc::RecvTimeoutError::Disconnected => super::MainThreadError::Closed,
        }),
        None => rx.recv().map_err(|_| super::MainThreadError::Closed),
    }
}

trait MainPumpTask {
    fn step(&mut self) -> super::MainThreadStep;
}

struct TypedPumpTask<S, F> {
    state: S,
    step: F,
}

impl<S, F: FnMut(&mut S) -> super::MainThreadStep> MainPumpTask for TypedPumpTask<S, F> {
    fn step(&mut self) -> super::MainThreadStep {
        (self.step)(&mut self.state)
    }
}

thread_local! {
    static MAIN_PUMPS: RefCell<HashMap<u64, Box<dyn MainPumpTask>>> = RefCell::default();
}

type PumpInit = Box<dyn FnOnce() -> Box<dyn MainPumpTask> + Send>;

/// The run loop parts of a pump, set once in `spawn` and released only when the pump drops. A wake
/// from the audio thread can then read them without a lock.
struct MacPumpRefs {
    rl: Ptr,
    source: Ptr,
    timer: Ptr,
}

// SAFETY: `CFRunLoopRef`, `CFRunLoopSourceRef`, and `CFRunLoopTimerRef` are documented thread-safe
// to signal, reschedule, and invalidate.
unsafe impl Send for MacPumpRefs {}
// SAFETY: as above; the pointers never change.
unsafe impl Sync for MacPumpRefs {}

impl Drop for MacPumpRefs {
    fn drop(&mut self) {
        // SAFETY: created or retained in `spawn`, released once here.
        unsafe {
            CFRelease(self.source);
            CFRelease(self.timer);
            CFRelease(self.rl);
        }
    }
}

pub(super) struct MacPumpShared {
    id: u64,
    active: AtomicBool,
    closing: AtomicBool,
    occluded: AtomicBool,
    refs: OnceLock<MacPumpRefs>,
    pending_init: Mutex<Option<PumpInit>>,
}

impl std::fmt::Debug for MacPumpShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacPumpShared")
            .field("id", &self.id)
            .field("active", &self.active.load(Ordering::Relaxed))
            .finish()
    }
}

unsafe extern "C" fn cf_retain_pump(info: Ptr) -> Ptr {
    if !info.is_null() {
        unsafe { Arc::increment_strong_count(info.cast::<MacPumpShared>()) };
    }
    info
}

unsafe extern "C" fn cf_release_pump(info: Ptr) {
    if !info.is_null() {
        unsafe { Arc::decrement_strong_count(info.cast::<MacPumpShared>()) };
    }
}

unsafe extern "C" fn pump_source_perform(info: Ptr) {
    if !info.is_null() {
        let p = info.cast::<MacPumpShared>();
        // SAFETY: `info` is a live `Arc<MacPumpShared>` retained by CoreFoundation for the
        // duration of the callback; retaining a local strong guard keeps `MacPumpShared` alive
        // even if `task.step()` drops the owning `MainThreadPump` and detaches the runloop source.
        unsafe { Arc::increment_strong_count(p) };
        let guard = unsafe { Arc::from_raw(p) };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pump_drive_on_main(&guard)))
            .is_err()
        {
            guard.closing.store(true, Ordering::Release);
            guard.active.store(false, Ordering::Release);
            pump_detach_cf(&guard);
        }
    }
}

unsafe extern "C" fn pump_timer_callout(_timer: Ptr, info: Ptr) {
    // Both contexts retain the same MacPumpShared through cf_retain_pump.
    unsafe { pump_source_perform(info) }
}

fn pump_detach_cf(shared: &MacPumpShared) {
    let stale_init = shared
        .pending_init
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    drop(stale_init);
    if let Some(refs) = shared.refs.get() {
        // Invalidating removes both from the run loop and drops their hold on `shared`; doing it
        // again does nothing.
        // SAFETY: `refs` are live until `shared` drops.
        unsafe {
            CFRunLoopSourceInvalidate(refs.source);
            CFRunLoopTimerInvalidate(refs.timer);
        }
    }
}

fn pump_drive_on_main(shared: &MacPumpShared) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    autoreleasepool(|_| {
        if shared.closing.load(Ordering::Acquire) {
            let removed = MAIN_PUMPS
                .try_with(|m| m.borrow_mut().remove(&shared.id))
                .ok()
                .flatten();
            drop(removed);
            shared.active.store(false, Ordering::Release);
            pump_detach_cf(shared);
            return;
        }
        let init_fn = shared
            .pending_init
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(init) = init_fn {
            let task = init();
            MAIN_PUMPS.with_borrow_mut(|m| {
                m.insert(shared.id, task);
            });
        }
        let Some(mut task) = MAIN_PUMPS
            .try_with(|m| m.borrow_mut().remove(&shared.id))
            .ok()
            .flatten()
        else {
            return;
        };
        let step_res = if shared.closing.load(Ordering::Acquire) {
            super::MainThreadStep::Close
        } else {
            task.step()
        };
        if shared.closing.load(Ordering::Acquire)
            || matches!(step_res, super::MainThreadStep::Close)
        {
            shared.closing.store(true, Ordering::Release);
            shared.active.store(false, Ordering::Release);
            drop(task);
            pump_detach_cf(shared);
            return;
        }
        MAIN_PUMPS.with_borrow_mut(|m| {
            m.insert(shared.id, task);
        });
        if shared.closing.load(Ordering::Acquire) {
            let raced = MAIN_PUMPS.with_borrow_mut(|m| m.remove(&shared.id));
            drop(raced);
            shared.active.store(false, Ordering::Release);
            pump_detach_cf(shared);
            return;
        }
        let outcome = match step_res {
            super::MainThreadStep::After(delay) => super::EmbeddedWakeOutcome::ActiveAfter(delay),
            _ => super::EmbeddedWakeOutcome::Idle,
        };
        shared.update_timer(super::PumpDeadline(None).after_work(outcome).0, false);
    });
}

impl MacPumpShared {
    pub(super) fn spawn<S: 'static>(
        init: impl FnOnce(super::MainThreadWaker) -> S + Send + 'static,
        step: impl FnMut(&mut S) -> super::MainThreadStep + Send + 'static,
    ) -> Result<Arc<Self>, super::MainThreadError> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let rl = unsafe { CFRunLoopGetMain() };
        if rl.is_null() {
            return Err(super::MainThreadError::RunLoopUnavailable);
        }
        unsafe { CFRetain(rl) };
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(Self {
            id,
            active: AtomicBool::new(true),
            closing: AtomicBool::new(false),
            occluded: AtomicBool::new(false),
            refs: OnceLock::new(),
            pending_init: Mutex::new(None),
        });
        let waker = super::MainThreadWaker::from_mac(Arc::clone(&shared));
        let info_ptr = Arc::as_ptr(&shared) as Ptr;
        let mut src_ctx = CfRunLoopSourceContext {
            version: 0,
            info: info_ptr,
            retain: Some(cf_retain_pump),
            release: Some(cf_release_pump),
            copy_description: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(pump_source_perform),
        };
        let source = unsafe { CFRunLoopSourceCreate(null_mut(), 0, &mut src_ctx) };
        if source.is_null() {
            unsafe { CFRelease(rl) };
            return Err(super::MainThreadError::RunLoopUnavailable);
        }
        let mut tmr_ctx = CfRunLoopTimerContext {
            version: 0,
            info: info_ptr,
            retain: Some(cf_retain_pump),
            release: Some(cf_release_pump),
            copy_description: None,
        };
        let timer = unsafe {
            CFRunLoopTimerCreate(
                null_mut(),
                FAR_FUTURE_CFA,
                FAR_FUTURE_CFA,
                0,
                0,
                pump_timer_callout,
                &mut tmr_ctx,
            )
        };
        if timer.is_null() {
            unsafe {
                CFRunLoopSourceInvalidate(source);
                CFRelease(source);
                CFRelease(rl);
            }
            return Err(super::MainThreadError::RunLoopUnavailable);
        }
        let _ = shared.refs.set(MacPumpRefs { rl, source, timer });
        if MainThreadMarker::new().is_some() {
            let task: Box<dyn MainPumpTask> = Box::new(TypedPumpTask {
                state: autoreleasepool(|_| init(waker)),
                step,
            });
            MAIN_PUMPS.with_borrow_mut(|m| {
                m.insert(id, task);
            });
            unsafe {
                let mode = common_runloop_mode();
                CFRunLoopAddSource(rl, source, mode);
                CFRunLoopAddTimer(rl, timer, mode);
                CFRunLoopSourceSignal(source);
                CFRunLoopWakeUp(rl);
            }
        } else {
            let init_box: Box<dyn FnOnce() -> Box<dyn MainPumpTask> + Send> = Box::new(move || {
                Box::new(TypedPumpTask {
                    state: init(waker),
                    step,
                })
            });
            *shared
                .pending_init
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(init_box);
            unsafe {
                let mode = common_runloop_mode();
                CFRunLoopAddSource(rl, source, mode);
                CFRunLoopAddTimer(rl, timer, mode);
                CFRunLoopSourceSignal(source);
                CFRunLoopWakeUp(rl);
            }
        }
        Ok(shared)
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire) && !self.closing.load(Ordering::Acquire)
    }

    /// Runs the pump soon. It takes no lock: the audio thread calls it.
    pub(super) fn wake(&self) {
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        self.signal();
    }

    fn signal(&self) {
        if let Some(refs) = self.refs.get() {
            // SAFETY: `refs` are live until `self` drops; signalling an invalidated source does
            // nothing.
            unsafe {
                CFRunLoopSourceSignal(refs.source);
                CFRunLoopWakeUp(refs.rl);
            }
        }
    }

    #[inline]
    pub(super) fn id(&self) -> u64 {
        self.id
    }

    pub(super) fn set_occluded(&self, occluded: bool) {
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        let was_occluded = self.occluded.swap(occluded, Ordering::AcqRel);
        if occluded {
            if let Some(refs) = self.refs.get() {
                // SAFETY: `refs` are live until `self` drops; disarming pauses 60-120 Hz wakes.
                unsafe {
                    CFRunLoopTimerSetNextFireDate(refs.timer, FAR_FUTURE_CFA);
                }
            }
        } else if was_occluded {
            // Immediately wake the run loop so the newly visible window repaints without delay.
            self.signal();
        }
    }

    pub(super) fn set_next_fire(&self, after: Option<Duration>) {
        self.update_timer(after, true);
    }
    fn update_timer(&self, after: Option<Duration>, wake: bool) {
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        let fire = if self.occluded.load(Ordering::Acquire) {
            FAR_FUTURE_CFA
        } else {
            after.map_or(FAR_FUTURE_CFA, |d| unsafe {
                CFAbsoluteTimeGetCurrent() + d.as_secs_f64().max(0.0)
            })
        };
        if let Some(refs) = self.refs.get() {
            unsafe {
                CFRunLoopTimerSetNextFireDate(refs.timer, fire);
                if wake {
                    CFRunLoopWakeUp(refs.rl);
                }
            }
        }
    }

    pub(super) fn close(self: &Arc<Self>) {
        self.closing.store(true, Ordering::Release);
        if MainThreadMarker::new().is_some() {
            pump_drive_on_main(self);
            return;
        }
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        let me = Arc::clone(self);
        if run_on_main(Some(Duration::from_secs(2)), move || {
            pump_drive_on_main(&me);
        })
        .is_err()
        {
            self.signal();
        }
    }
}

fn query_screen_names(mtm: MainThreadMarker) -> Vec<String> {
    autoreleasepool(|_| {
        let mut names = Vec::new();
        for scr in NSScreen::screens(mtm).iter() {
            let name = scr.localizedName().to_string();
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        names
    })
}

pub(super) fn dock_outputs() -> Vec<String> {
    if let Some(mtm) = MainThreadMarker::new() {
        return query_screen_names(mtm);
    }
    run_on_main(Some(Duration::from_millis(50)), || {
        MainThreadMarker::new()
            .map(query_screen_names)
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

/// Whether "Reduce motion" is on in the macOS settings.
pub(crate) fn reduced_motion() -> bool {
    let Some(class) = AnyClass::get(c"NSWorkspace") else {
        return false;
    };
    // SAFETY: both are documented `NSWorkspace` methods without arguments.
    unsafe {
        let workspace: Option<Retained<AnyObject>> = msg_send![class, sharedWorkspace];
        workspace.is_some_and(|w| {
            let on: Bool = msg_send![&*w, accessibilityDisplayShouldReduceMotion];
            on.as_bool()
        })
    }
}

/// Whether "Increase contrast" is on.
pub(crate) fn high_contrast() -> bool {
    let Some(class) = AnyClass::get(c"NSWorkspace") else {
        return false;
    };
    // SAFETY: both are documented `NSWorkspace` methods without arguments.
    unsafe {
        let workspace: Option<Retained<AnyObject>> = msg_send![class, sharedWorkspace];
        workspace.is_some_and(|w| {
            let on: Bool = msg_send![&*w, accessibilityDisplayShouldIncreaseContrast];
            on.as_bool()
        })
    }
}

use super::modifiers_changed as macos_modifiers_changed;

/// Returns `true` when `layer.contentsScale()` diverges from the target backing `scale`.
#[inline]
fn should_sync_layer_scale(layer_scale: f64, target_scale: f64) -> bool {
    target_scale.is_finite()
        && target_scale > 0.0
        && (!layer_scale.is_finite() || (layer_scale - target_scale).abs() > 1e-4)
}

/// Whether `keyDown:` / `performKeyEquivalent:` should be routed through AppKit's
/// `NSTextInputContext` for dead keys, press-and-hold accents, and IME.
/// Command shortcuts (`mods.meta`) always bypass IME so host DAW shortcuts (`Cmd+S`, `Cmd+Q`)
/// are never swallowed during composition.
#[inline]
const fn should_route_keydown_to_ime(
    field_claim: crate::FieldClaim,
    has_ime_rect: bool,
    has_marked_text: bool,
    mods: NativeMods,
) -> bool {
    if mods.meta {
        return false;
    }
    if has_marked_text {
        return true;
    }
    (matches!(field_claim, crate::FieldClaim::Text) || has_ime_rect) && !mods.ctrl
}

/// Whether `set_cursor` should invoke `NSCursor::set()` immediately rather than relying solely on
/// `invalidateCursorRectsForView:` (only when the pointer is inside this view or a mouse drag
/// originating in this view is active, so an unfocused/outside view never clobbers the host cursor).
#[inline]
const fn should_apply_cursor_immediately(pointer_inside: bool, active_drag: bool) -> bool {
    pointer_inside || active_drag
}

/// RAII `CATransaction` scope disabling implicit CoreAnimation animations during live resize
/// and backing-layer geometry updates (`[CATransaction begin]; [CATransaction setDisableActions:YES];
/// ... [CATransaction commit];`).
struct DisableActionsTransaction;

impl DisableActionsTransaction {
    #[inline]
    fn begin() -> Self {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        Self
    }
}

impl Drop for DisableActionsTransaction {
    #[inline]
    fn drop(&mut self) {
        CATransaction::commit();
    }
}

const CPU_FALLBACK_LAYER_NAME: &str = "morf.cpu_fallback";

struct MacosProcessHostIdentity {
    process_name: String,
    bundle_path: String,
    activation_policy_prohibited: bool,
    process_out_of_process: bool,
}

fn cached_macos_process_identity() -> &'static MacosProcessHostIdentity {
    static IDENTITY: std::sync::OnceLock<MacosProcessHostIdentity> = std::sync::OnceLock::new();
    IDENTITY.get_or_init(|| {
        let mtm = MainThreadMarker::new();
        let activation_policy_prohibited = mtm.is_some_and(|mtm| {
            NSApplication::sharedApplication(mtm).activationPolicy()
                == NSApplicationActivationPolicy::Prohibited
        });
        let process_name = NSProcessInfo::processInfo().processName().to_string();
        let bundle_path = NSBundle::mainBundle().bundlePath().to_string();
        let process_out_of_process = is_out_of_process_macos_host(
            true,
            activation_policy_prohibited,
            None,
            Some(process_name.as_str()),
            &bundle_path,
        );
        MacosProcessHostIdentity {
            process_name,
            bundle_path,
            activation_policy_prohibited,
            process_out_of_process,
        }
    })
}

fn detect_out_of_process_for_view(view: &NSView, hosted: bool) -> bool {
    if !hosted {
        return false;
    }
    let proc_id = cached_macos_process_identity();
    if proc_id.process_out_of_process {
        return true;
    }
    let parent_window = view.window();
    let parent_window_class = parent_window
        .as_deref()
        .and_then(|win| win.class().name().to_str().ok());
    is_out_of_process_macos_host(
        true,
        proc_id.activation_policy_prohibited,
        parent_window_class,
        Some(proc_id.process_name.as_str()),
        &proc_id.bundle_path,
    )
}

fn find_cpu_fallback_sublayer(layer: &CALayer) -> Option<Retained<CALayer>> {
    // SAFETY: `sublayers` returns an optional `NSArray<CALayer>` owned by `layer`.
    let sublayers = unsafe { layer.sublayers() }?;
    sublayers.iter().find(|sub| {
        sub.name()
            .is_some_and(|n| n.to_string() == CPU_FALLBACK_LAYER_NAME)
    })
}

/// Synchronizes `view.layer()` `frame`, backing `contentsScale`, and (when backed by a
/// `CAMetalLayer` and `phys_size` is supplied) `drawableSize` atomically inside a non-animated
/// `CATransaction`. Also keeps any active CPU-fallback sublayer in sync.
fn sync_view_layer_geometry(view: &NSView, scale: f64, phys_size: Option<(u32, u32)>) {
    let Some(layer) = view.layer() else {
        return;
    };
    let bounds = view.bounds();
    let lf = layer.frame();
    let need_frame = should_sync_layer_frame(
        (lf.origin.x, lf.origin.y),
        (lf.size.width, lf.size.height),
        (bounds.origin.x, bounds.origin.y),
        (bounds.size.width, bounds.size.height),
    );
    let need_scale = should_sync_layer_scale(layer.contentsScale(), scale);
    let need_drawable = phys_size.and_then(|(pw, ph)| {
        if !layer.respondsToSelector(sel!(setDrawableSize:))
            || !layer.respondsToSelector(sel!(drawableSize))
        {
            return None;
        }
        let obj: &AnyObject = &layer;
        // SAFETY: `layer` confirmed it responds to `drawableSize` (e.g. `CAMetalLayer`).
        let cur: NSSize = unsafe { msg_send![obj, drawableSize] };
        should_sync_drawable_size(cur.width, cur.height, pw, ph).then_some((pw, ph))
    });
    let cpu_sublayer = find_cpu_fallback_sublayer(&layer);
    if !need_frame && !need_scale && need_drawable.is_none() && cpu_sublayer.is_none() {
        return;
    }
    let _tx = DisableActionsTransaction::begin();
    if need_frame {
        layer.setFrame(bounds);
    }
    if need_scale {
        layer.setContentsScale(scale);
    }
    if let Some((pw, ph)) = need_drawable {
        let obj: &AnyObject = &layer;
        let sz = NSSize::new(f64::from(pw.max(1)), f64::from(ph.max(1)));
        // SAFETY: `layer` confirmed it responds to `setDrawableSize:`.
        let _: () = unsafe { msg_send![obj, setDrawableSize: sz] };
    }
    if let Some(sub) = cpu_sublayer {
        let root_bounds = layer.bounds();
        let sf = sub.frame();
        if should_sync_layer_frame(
            (sf.origin.x, sf.origin.y),
            (sf.size.width, sf.size.height),
            (root_bounds.origin.x, root_bounds.origin.y),
            (root_bounds.size.width, root_bounds.size.height),
        ) {
            sub.setFrame(root_bounds);
        }
        if should_sync_layer_scale(sub.contentsScale(), scale) {
            sub.setContentsScale(scale);
        }
    }
}

pub(super) struct AppKitEventQueue {
    access: super::macos_access::ViewAccess,
    pub(super) events: NativeInputQueue,
    event_waker: Option<super::MainThreadWaker>,
    scale: super::ScaleState,
    last_phys_size: (u32, u32),
    dragging: bool,
    family: usize,
    cursor: NativeCursor,
    pointer_inside: bool,
    pointer_buttons_down: NativeButtons,
    drag_event: Option<Retained<NSEvent>>,
    last_pos: (f32, f32),
    last_input_ms: u32,
    keys: crate::keys::KeyGate,
    key_equiv_dedup: KeyEquivDedup,
    field_claim: crate::FieldClaim,
    last_mods: NativeMods,
    ime_rect: Option<crate::LogicalRect>,
    marked_text: String,
    ime_shadow: MacImeShadowBuffer,
    interpret_keydown_text: Option<String>,
    ime_handled_keydown: bool,
    ime_deferred_to_keydown: bool,
    ime_did_command: bool,
    hosted: bool,
    is_out_of_process: bool,
    has_been_visible: bool,
    occlusion: OcclusionState,
    has_presented_once: bool,
    dock: Option<crate::shell::DockOptions>,
    owned_panel: Option<*mut NSWindow>,
    observing_screen_params: bool,
    observing_window_resign_key: bool,
    observing_window_occlusion: bool,
    observing_window_screen: bool,
    last_refresh_hz: f64,
}

impl AppKitEventQueue {
    /// Applies a reasoned input reset. Returns `true` if `PointerCancel` was emitted.
    fn reset_input(&mut self, reason: ResetReason) -> bool {
        let mut cancelled = false;
        if self.keys.reset_for(reason) {
            self.key_equiv_dedup.clear();
            self.last_mods = NativeMods::default();
            self.ime_shadow.clear();
            self.interpret_keydown_text = None;
            self.ime_handled_keydown = false;
            self.ime_deferred_to_keydown = false;
            self.ime_did_command = false;
            if !self.marked_text.is_empty() {
                self.marked_text.clear();
                self.events.push_ime(NativeImeEvent::Clear);
            }
        }
        if reason.cancels_pointer() {
            self.pointer_inside = false;
            self.drag_event = None;
            cancelled = apply_pointer_reset(
                reason,
                &mut self.pointer_buttons_down,
                false,
                &mut self.events,
            );
        }
        cancelled
    }
}

thread_local! {
    static VIEWS: RefCell<HashMap<usize, std::rc::Rc<RefCell<AppKitEventQueue>>>> = RefCell::default();
}

#[inline]
fn view_key(view: &NSView) -> usize {
    std::ptr::from_ref(view) as usize
}

pub(super) fn with_view<T>(view: &NSView, f: impl FnOnce(&mut AppKitEventQueue) -> T) -> Option<T> {
    // Release the registry before running code that can synchronously call AppKit.
    let queue = VIEWS
        .try_with(|views| views.borrow().get(&view_key(view)).cloned())
        .ok()??;
    let mut q = queue.try_borrow_mut().ok()?;
    let before = q.events.len();
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut q))).ok()?;
    let waker = if q.events.len() > before {
        q.event_waker.clone()
    } else {
        None
    };
    drop(q);
    if let Some(w) = waker {
        w.wake();
    }
    Some(out)
}

/// The screen reader state of `view`, for as short as possible: AppKit calls back into it.
pub(super) fn with_view_access<T>(
    view: &NSView,
    f: impl FnOnce(&mut super::macos_access::ViewAccess) -> T,
) -> Option<T> {
    with_view(view, |q| f(&mut q.access))
}

/// The live view that an accessibility element belongs to.
pub(super) fn view_of_access_element(element: &AnyObject) -> Option<Retained<NSView>> {
    // SAFETY: `accessibilityParent` is a weak property: the view, or nil after it is gone.
    let parent: Option<Retained<AnyObject>> = unsafe { msg_send![element, accessibilityParent] };
    parent?.downcast::<NSView>().ok()
}

/// A rect in physical pixels from the view's top-left corner, as AppKit screen coordinates.
pub(super) fn screen_rect(view: &NSView, [x, y, w, h]: [f32; 4]) -> NSRect {
    let scale = view_scale(view).max(f64::EPSILON);
    let px = |v: f32| f64::from(v) / scale;
    let local = NSRect::new(NSPoint::new(px(x), px(y)), NSSize::new(px(w), px(h)));
    let in_window = view.convertRect_toView(local, None);
    view.window()
        .map_or(in_window, |win| win.convertRectToScreen(in_window))
}

extern "C-unwind" fn access_children_imp(view: *const NSView, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: AppKit passes a valid `NSView` receiver; guard against null across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return null_mut();
    };
    let children = super::macos_access::children(view);
    wake_view(view);
    Retained::autorelease_ptr(children).cast()
}

extern "C-unwind" fn access_hit_test_imp(
    view: *const NSView,
    _cmd: Sel,
    at: NSPoint,
) -> *mut AnyObject {
    // SAFETY: AppKit passes a valid `NSView` receiver; guard against null across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return null_mut();
    };
    let (hit, newly_requested) = super::macos_access::hit(view, at);
    if newly_requested {
        wake_view(view);
    }
    hit.map_or_else(
        || std::ptr::from_ref(view).cast_mut().cast(),
        Retained::autorelease_ptr,
    )
}

extern "C-unwind" fn access_focused_imp(view: *const NSView, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: AppKit passes a valid `NSView` receiver; guard against null across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return null_mut();
    };
    let focused = super::macos_access::focused(view);
    focused.map_or_else(
        || std::ptr::from_ref(view).cast_mut().cast(),
        Retained::autorelease_ptr,
    )
}

/// Asks for a frame without an input event.
fn wake_view(view: &NSView) {
    if let Some(waker) = with_view(view, |q| q.event_waker.clone()).flatten() {
        waker.wake();
    }
}

fn push_view_event(view: &NSView, ev: NativeEvent) {
    with_view(view, |q| q.events.push(ev));
}

fn view_scale(view: &NSView) -> f64 {
    with_view(view, |q| q.scale.effective()).unwrap_or(1.0)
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
    ns.map_or_else(String::new, |s| filter_macos_event_chars(&s.to_string()))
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
        if q.pointer_buttons_down.is_empty() {
            q.pointer_inside = true;
        }
        q.last_mods = mods;
        q.last_pos = (x, y);
        q.events.push(NativeEvent::PointerMove(x, y, mods));
    });
}

fn handle_pointer_button(view: &NSView, ev: &NSEvent, btn: NativeButton, down: bool) {
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.last_mods = mods;
        q.last_pos = (x, y);
        if down {
            q.ime_shadow.clear();
            q.pointer_inside = true;
            q.pointer_buttons_down.insert(btn);
            if btn == NativeButton::Primary {
                q.drag_event = Some(ev.retain());
            }
            q.events.push(NativeEvent::PointerDown(btn, x, y, mods));
        } else {
            q.pointer_buttons_down.remove(btn);
            if btn == NativeButton::Primary {
                q.drag_event = None;
            }
            q.events.push(NativeEvent::PointerUp(btn, x, y, mods));
        }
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
        q.events.push_file_drop(InboundDropEvent::Hover { x, y });
        NSDragOperation::Copy
    })
    .unwrap_or(NSDragOperation::None)
}

/// Layer-backed `NSView` override (`-[NSView makeBackingLayer]`): returns an autoreleased
/// `CAMetalLayer` configured for top-left anchored, bounds-following Metal presentation.
///
/// Returned via `Retained::autorelease_return` in the caller's autorelease pool (NEVER inside a
/// nested `autoreleasepool`) to match Objective-C's non-owning `make*` convention.
extern "C-unwind" fn make_backing_layer_imp(view: *const NSView, _cmd: Sel) -> *mut CALayer {
    let layer: Retained<CALayer> = Retained::into_super(CAMetalLayer::layer());
    layer.setNeedsDisplayOnBoundsChange(true);
    layer.setAutoresizingMask(
        CAAutoresizingMask::LayerWidthSizable | CAAutoresizingMask::LayerHeightSizable,
    );
    layer.setMasksToBounds(true);
    // SAFETY: `kCAGravityTopLeft` is an immutable QuartzCore framework constant.
    unsafe { layer.setContentsGravity(objc2_quartz_core::kCAGravityTopLeft) };
    // SAFETY: Guard against null receiver across FFI.
    if let Some(view) = unsafe { view.as_ref() } {
        layer.setContentsScale(view_scale(view));
    }
    Retained::autorelease_return(layer)
}

extern "C-unwind" fn yes_imp(_view: *const NSView, _cmd: Sel) -> Bool {
    Bool::YES
}

extern "C-unwind" fn accepts_first_mouse_imp(
    _view: *const NSView,
    _cmd: Sel,
    _ev: *const NSEvent,
) -> Bool {
    Bool::YES
}

extern "C-unwind" fn flags_changed_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    let mods = ns_mods(ev);
    let emitted = with_view(view, |q| {
        if let Some(next) = macos_modifiers_changed(&mut q.last_mods, mods) {
            q.events.push(NativeEvent::ModifiersChanged(next));
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if emitted {
        record_event_time(view, ev);
    }
    // SAFETY: `view` is a subclass of `NSView`; forwarding `flagsChanged:` lets host DAWs observe modifier state.
    let _: () = unsafe { msg_send![super(view, NSView::class()), flagsChanged: ev] };
}

extern "C-unwind" fn mouse_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    handle_pointer_button(view, ev, NativeButton::Primary, true);
}

extern "C-unwind" fn mouse_dragged_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.last_mods = mods;
        q.drag_event = Some(ev.retain());
        q.last_pos = (x, y);
        q.events.push(NativeEvent::PointerMove(x, y, mods));
    });
}

extern "C-unwind" fn mouse_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    handle_pointer_button(view, ev, NativeButton::Primary, false);
}

extern "C-unwind" fn right_mouse_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    handle_pointer_button(view, ev, NativeButton::Secondary, true);
}

extern "C-unwind" fn right_mouse_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    handle_pointer_button(view, ev, NativeButton::Secondary, false);
}

extern "C-unwind" fn other_mouse_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    if let Some(btn) = macos_other_button(ev.buttonNumber()) {
        handle_pointer_button(view, ev, btn, true);
    }
}

extern "C-unwind" fn other_mouse_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    if let Some(btn) = macos_other_button(ev.buttonNumber()) {
        handle_pointer_button(view, ev, btn, false);
    }
}

extern "C-unwind" fn mouse_moved_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    handle_mouse_moved(view, ev);
}

extern "C-unwind" fn scroll_wheel_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    let scroll_ev = macos_scroll_event(
        ev.scrollingDeltaX(),
        ev.scrollingDeltaY(),
        ev.hasPreciseScrollingDeltas(),
        ev.phase().0,
        ev.momentumPhase().0,
        ev.isDirectionInvertedFromDevice(),
        ns_mods(ev),
    );
    push_view_event(view, scroll_ev);
}

/// A trackpad pinch zooms like Ctrl with the wheel, as Windows sends it by itself.
extern "C-unwind" fn magnify_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    /// Wheel steps in a pinch that doubles the size.
    const STEPS_PER_DOUBLING: f32 = 10.0;
    let mods = NativeMods {
        ctrl: true,
        ..ns_mods(ev)
    };
    let steps = ev.magnification() as f32 * STEPS_PER_DOUBLING;
    push_view_event(view, NativeEvent::Wheel(0.0, steps, mods));
}

extern "C-unwind" fn resize_with_old_superview_size_imp(
    view: *const NSView,
    _cmd: Sel,
    old_size: NSSize,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: AppKit invokes `resizeWithOldSuperviewSize:` on the main thread with a live `NSView`.
    if let Some(sv) = unsafe { view.superview() } {
        let cur = view.frame().size;
        let new_sv = sv.bounds().size;
        if super::macos_should_skip_autoresize(
            (cur.width, cur.height),
            (new_sv.width, new_sv.height),
            (old_size.width, old_size.height),
        ) {
            return;
        }
    }
    // SAFETY: `view` is a subclass of `NSView`; forwarding `resizeWithOldSuperviewSize:` to superclass.
    let _: () =
        unsafe { msg_send![super(view, NSView::class()), resizeWithOldSuperviewSize: old_size] };
}

extern "C-unwind" fn set_frame_size_imp(view: *const NSView, _cmd: Sel, size: NSSize) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    let s = view_scale(view);
    let (pw, ph) = (
        (size.width * s).round().max(1.0) as u32,
        (size.height * s).round().max(1.0) as u32,
    );
    {
        let _tx = DisableActionsTransaction::begin();
        // SAFETY: `view` is a subclass of `NSView`; forwarding `setFrameSize:` to `NSView` superclass.
        let _: () = unsafe { msg_send![super(view, NSView::class()), setFrameSize: size] };
        // Always synchronize `layer.frame`, `contentsScale`, and `drawableSize` on every frame size
        // change — including programmatic host attach/resize frames outside `inLiveResize`.
        sync_view_layer_geometry(view, s, Some((pw, ph)));
    }
    with_view(view, |q| {
        q.last_phys_size = (pw, ph);
        q.events.push(NativeEvent::Resize(pw, ph));
    });
}

fn observe_backing(view: &NSView, backing: f64) -> f64 {
    with_view(view, |q| {
        if let Some(scale) = q.scale.on_os_scale(backing, 1e-4) {
            q.events.push(NativeEvent::ScaleChanged(scale));
            q.last_phys_size = (0, 0);
        }
        q.scale.effective()
    })
    .unwrap_or(backing)
}

fn query_screen_refresh_hz(scr: Option<&NSScreen>) -> f64 {
    if let Some(scr) = scr
        && scr.respondsToSelector(sel!(maximumFramesPerSecond))
    {
        let fps = scr.maximumFramesPerSecond();
        if (20..=1000).contains(&fps) {
            return fps as f64;
        }
    }
    // SAFETY: `CGMainDisplayID` is a thread-safe CoreGraphics display query.
    let mut display_id = unsafe { CGMainDisplayID() };
    if let Some(scr) = scr {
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
}

fn sync_display_refresh(view: &NSView) {
    let mtm = view.mtm();
    let scr = view
        .window()
        .and_then(|w| w.screen())
        .or_else(|| NSScreen::mainScreen(mtm));
    let hz = query_screen_refresh_hz(scr.as_deref());
    let waker = with_view(view, |q| {
        if (hz - q.last_refresh_hz).abs() > 0.05 {
            q.last_refresh_hz = hz;
            q.events.push(NativeEvent::DisplayMetricsChanged {
                refresh_hz: hz,
                scale: q.scale.effective(),
            });
            q.event_waker.clone()
        } else {
            None
        }
    })
    .flatten();
    if let Some(waker) = waker {
        waker.wake();
    }
}

extern "C-unwind" fn backing_changed_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `view` is a subclass of `NSView`; forwarding `viewDidChangeBackingProperties` to superclass.
    let _: () = unsafe { msg_send![super(view, NSView::class()), viewDidChangeBackingProperties] };
    let backing = query_scale(view);
    let scale = observe_backing(view, backing);
    sync_display_refresh(view);
    let r = view.bounds();
    let (pw, ph) = (
        (r.size.width * scale).round().max(1.0) as u32,
        (r.size.height * scale).round().max(1.0) as u32,
    );
    let _ = with_view(view, |q| {
        if q.last_phys_size == (pw, ph) {
            return;
        }
        q.last_phys_size = (pw, ph);
        q.events.push(NativeEvent::Resize(pw, ph));
    });
    sync_view_layer_geometry(view, scale, Some((pw, ph)));
}

/// Synchronizes a `MacPumpShared`'s occlusion state from all live views sharing that pump.
fn sync_pump_occlusion_for_waker(waker: &super::MainThreadWaker) {
    let Some(pump) = waker.mac_pump_shared() else {
        return;
    };
    let pump_id = pump.id();
    let states: Vec<PumpOcclusionView> = VIEWS
        .try_with(|views| {
            views
                .borrow()
                .values()
                .filter_map(|q| q.try_borrow().ok())
                .filter(|q| {
                    q.event_waker
                        .as_ref()
                        .and_then(|w| w.mac_pump_shared())
                        .is_some_and(|p| p.id() == pump_id)
                })
                .map(|q| PumpOcclusionView {
                    occluded: q.occlusion.is_occluded(),
                    has_presented_once: q.has_presented_once,
                    has_been_visible: q.has_been_visible,
                    is_out_of_process: q.is_out_of_process,
                })
                .collect()
        })
        .unwrap_or_default();
    pump.set_occluded(should_pause_pump_for_occlusion_gated(&states));
}

/// Updates occlusion state for `view`, pauses/resumes any attached `MainThreadPump`, and emits
/// `NativeEvent::Expose` on occluded -> visible transitions so the window repaints immediately.
fn apply_window_occlusion(view: &NSView, raw_occlusion_bits: u64) {
    let hosted = with_view(view, |q| q.hosted).unwrap_or(false);
    let is_out_of_process = detect_out_of_process_for_view(view, hosted);
    let outcome = with_view(view, |q| {
        q.is_out_of_process = is_out_of_process;
        let now_occluded = macos_view_is_occluded(
            true,
            raw_occlusion_bits,
            q.is_out_of_process,
            &mut q.has_been_visible,
        );
        let transition = q.occlusion.update(now_occluded);
        if matches!(transition, OcclusionTransition::BecameVisible) {
            q.events.push(NativeEvent::Expose);
        }
        (transition, q.event_waker.clone())
    });
    if let Some((transition, Some(waker))) = outcome {
        sync_pump_occlusion_for_waker(&waker);
        if matches!(transition, OcclusionTransition::BecameVisible) {
            waker.wake();
        }
    }
}

extern "C-unwind" fn view_will_move_to_window_imp(
    view: *const NSView,
    _cmd: Sel,
    new_window: *const NSWindow,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    unregister_window_resign_key_observer(view);
    unregister_window_occlusion_observer(view);
    unregister_window_screen_observer(view);
    let detached_waker = with_view(view, |q| {
        q.observing_window_resign_key = false;
        q.observing_window_occlusion = false;
        q.observing_window_screen = false;
        if new_window.is_null() {
            let _ = q.occlusion.update(false);
            q.event_waker.clone()
        } else {
            None
        }
    })
    .flatten();
    if let Some(waker) = detached_waker {
        sync_pump_occlusion_for_waker(&waker);
    }
    // SAFETY: `view` is a subclass of `NSView`; forwarding `viewWillMoveToWindow:` to superclass.
    let _: () =
        unsafe { msg_send![super(view, NSView::class()), viewWillMoveToWindow: new_window] };
}

extern "C-unwind" fn view_did_move_to_window_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `view` is a subclass of `NSView`; forwarding `viewDidMoveToWindow` to superclass.
    let _: () = unsafe { msg_send![super(view, NSView::class()), viewDidMoveToWindow] };
    unregister_window_resign_key_observer(view);
    unregister_window_occlusion_observer(view);
    unregister_window_screen_observer(view);
    let Some(win) = view.window() else {
        let detached_waker = with_view(view, |q| {
            q.observing_window_resign_key = false;
            q.observing_window_occlusion = false;
            q.observing_window_screen = false;
            let _ = q.occlusion.update(false);
            let _ = q.reset_input(ResetReason::Unmapped);
            q.event_waker.clone()
        })
        .flatten();
        if let Some(waker) = detached_waker {
            sync_pump_occlusion_for_waker(&waker);
        }
        return;
    };
    let observing_resign = register_window_resign_key_observer(view, &win);
    let observing_occlusion = register_window_occlusion_observer(view, &win);
    let observing_screen = register_window_screen_observer(view, &win);
    let raw_occlusion_bits = win.occlusionState().0 as u64;
    let hosted = with_view(view, |q| q.hosted).unwrap_or(false);
    // Refresh out-of-process / `parent_window_class` detection now that `view.window()` is non-nil.
    let is_out_of_process = detect_out_of_process_for_view(view, hosted);
    let backing = query_scale(view);
    let scale = observe_backing(view, backing);
    sync_display_refresh(view);
    let r = view.bounds();
    let (pw, ph) = (
        (r.size.width * scale).round().max(1.0) as u32,
        (r.size.height * scale).round().max(1.0) as u32,
    );
    let move_outcome = with_view(view, |q| {
        q.observing_window_resign_key = observing_resign;
        q.observing_window_occlusion = observing_occlusion;
        q.observing_window_screen = observing_screen;
        q.is_out_of_process = is_out_of_process;
        let is_occluded = macos_view_is_occluded(
            true,
            raw_occlusion_bits,
            q.is_out_of_process,
            &mut q.has_been_visible,
        );
        if q.last_phys_size != (pw, ph) {
            q.last_phys_size = (pw, ph);
            q.events.push(NativeEvent::Resize(pw, ph));
        }
        let plan = plan_view_did_move_to_window(&mut q.occlusion, is_occluded);
        if plan.emit_expose {
            q.events.push(NativeEvent::Expose);
        }
        (plan, q.event_waker.clone())
    });
    if let Some((plan, Some(waker))) = move_outcome {
        if plan.sync_pump_occlusion {
            sync_pump_occlusion_for_waker(&waker);
        }
        if plan.wake_event_loop {
            waker.wake();
        }
    }
    sync_view_layer_geometry(view, scale, Some((pw, ph)));
    win.invalidateCursorRectsForView(view);
}

extern "C-unwind" fn window_did_change_occlusion_state_imp(
    view: *const NSView,
    _cmd: Sel,
    _notif: *const AnyObject,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    let Some(win) = view.window() else {
        return;
    };
    let raw_occlusion_bits = win.occlusionState().0 as u64;
    apply_window_occlusion(view, raw_occlusion_bits);
}

extern "C-unwind" fn dealloc_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: AppKit invokes `dealloc` on our `NSView` subclass when its last strong reference drops.
    {
        let key = view_key(view);
        let removed_waker = VIEWS
            .try_with(|views| views.borrow_mut().remove(&key))
            .ok()
            .flatten();
        unregister_all_notification_observers(view);
        if let Some(waker) = removed_waker.and_then(|q| q.try_borrow().ok()?.event_waker.clone()) {
            sync_pump_occlusion_for_waker(&waker);
        }
        // SAFETY: `view` is a live `NSView` subclass being deallocated; forwarding to superclass.
        let _: () = unsafe { msg_send![super(view, NSView::class()), dealloc] };
    }
}

extern "C-unwind" fn window_did_change_screen_imp(
    view: *const NSView,
    _cmd: Sel,
    _notif: *const AnyObject,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    let backing = query_scale(view);
    let _ = observe_backing(view, backing);
    sync_display_refresh(view);
}

extern "C-unwind" fn screen_params_changed_imp(
    view: *const NSView,
    _cmd: Sel,
    _notif: *const AnyObject,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    sync_display_refresh(view);
    let Some((opts, panel_ptr)) =
        with_view(view, |q| Some((q.dock.clone()?, q.owned_panel?))).flatten()
    else {
        return;
    };
    if panel_ptr.is_null() {
        return;
    }
    let mtm = view.mtm();
    autoreleasepool(|_| {
        // SAFETY: `owned_panel` is cleared before `panel.close()` in `AppKitWindow::destroy`.
        let panel = unsafe { &*panel_ptr };
        let scr = if opts.output.is_some() {
            find_screen(mtm, opts.output.as_deref()).or_else(|| panel.screen())
        } else {
            panel.screen().or_else(|| NSScreen::mainScreen(mtm))
        };
        let Some(scr) = scr else { return };
        let vf = scr.visibleFrame();
        let (fx, fy, fw, fh) = super::dock::macos_dock_frame(
            opts.edge,
            opts.thickness_px,
            (vf.origin.x, vf.origin.y, vf.size.width, vf.size.height),
        );
        let old_scale = view_scale(view);
        let new_scale = observe_backing(view, scr.backingScaleFactor());
        let scale_changed = (old_scale - new_scale).abs() > 1e-4;
        if scale_changed {
            sync_view_layer_geometry(view, new_scale, None);
        }
        let target = NSRect::new(NSPoint::new(fx, fy), NSSize::new(fw, fh));
        if panel.frame() != target {
            panel.setFrame_display(target, true);
        }
        let target_size = NSSize::new(fw, fh);
        if view.bounds().size != target_size {
            view.setFrameSize(target_size);
        } else if scale_changed {
            let (pw, ph) = (
                (fw * new_scale).round().max(1.0) as u32,
                (fh * new_scale).round().max(1.0) as u32,
            );
            with_view(view, |q| {
                q.last_phys_size = (pw, ph);
                q.events.push(NativeEvent::Resize(pw, ph));
            });
        }
    });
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
    // SAFETY: Guard against null receiver across FFI.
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
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    with_view(view, |q| {
        q.pointer_inside = true;
        q.events.push(NativeEvent::PointerEnter);
    });
    handle_mouse_moved(view, ev);
}

extern "C-unwind" fn mouse_exited_imp(view: *const NSView, _cmd: Sel, _ev: *const NSEvent) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    with_view(view, |q| {
        q.pointer_inside = false;
        q.events.push(NativeEvent::PointerLeave);
    });
}

extern "C-unwind" fn gain_focus_imp(view: *const NSView, _cmd: Sel) -> Bool {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return Bool::NO;
    };
    push_view_event(view, NativeEvent::FocusChanged(true));
    Bool::YES
}

extern "C-unwind" fn lose_focus_imp(view: *const NSView, _cmd: Sel) -> Bool {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return Bool::YES;
    };
    {
        with_view(view, |q| {
            let _ = q.reset_input(ResetReason::FocusLost);
            q.events.push(NativeEvent::FocusChanged(false));
        });
    }
    Bool::YES
}

extern "C-unwind" fn window_did_resign_key_imp(
    view: *const NSView,
    _cmd: Sel,
    _notification: *const AnyObject,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    {
        with_view(view, |q| {
            let cancelled = q.reset_input(ResetReason::CaptureCancelled);
            if std::mem::take(&mut q.dragging) {
                q.events.push_file_drop(InboundDropEvent::Leave);
            }
            // macOS exception: emit `PointerCancel` unconditionally on `windowDidResignKey:`
            // (matching AppKit sheet/modal teardown where capture can drop without a button bit).
            if !cancelled {
                q.events.push(NativeEvent::PointerCancel);
            }
            q.events.push(NativeEvent::FocusChanged(false));
        });
        // Invoke AppKit after releasing the `VIEWS` borrow so re-entrant `unmarkText` is safe.
        if let Some(ic) = view.inputContext() {
            ic.discardMarkedText();
        }
    }
}

extern "C-unwind" fn request_close_imp(
    view: *const NSView,
    _cmd: Sel,
    _sender: *const NSWindow,
) -> Bool {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return Bool::NO;
    };
    push_view_event(view, NativeEvent::CloseRequested);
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
    // SAFETY: AppKit invokes `draggingEntered:` with `NSView` and `id<NSDraggingInfo>`; guard null.
    let (Some(view), Some(drag)) = (unsafe { (view.as_ref(), drag.as_ref()) }) else {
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
            q.events
                .push_file_drop(InboundDropEvent::Enter(DropData::Files(paths)));
        }
    });
    handle_drag_updated(view, drag)
}

extern "C-unwind" fn drag_updated_imp(
    view: *const NSView,
    _cmd: Sel,
    drag: *const ProtocolObject<dyn NSDraggingInfo>,
) -> NSDragOperation {
    // SAFETY: AppKit invokes `draggingUpdated:` with `NSView` and `id<NSDraggingInfo>`; guard null.
    let (Some(view), Some(drag)) = (unsafe { (view.as_ref(), drag.as_ref()) }) else {
        return NSDragOperation::None;
    };
    handle_drag_updated(view, drag)
}

extern "C-unwind" fn drag_exited_imp(
    view: *const NSView,
    _cmd: Sel,
    _drag: *const ProtocolObject<dyn NSDraggingInfo>,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    with_view(view, |q| {
        if std::mem::take(&mut q.dragging) {
            q.events.push_file_drop(InboundDropEvent::Leave);
        }
    });
}

extern "C-unwind" fn drag_performed_imp(
    view: *const NSView,
    _cmd: Sel,
    drag: *const ProtocolObject<dyn NSDraggingInfo>,
) -> Bool {
    // SAFETY: AppKit invokes `performDragOperation:` with `NSView` and `id<NSDraggingInfo>`; guard null.
    let (Some(view), Some(drag)) = (unsafe { (view.as_ref(), drag.as_ref()) }) else {
        return Bool::NO;
    };
    let paths = file_paths(drag);
    Bool::new(
        with_view(view, |q| {
            q.dragging = false;
            let valid = !paths.is_empty();
            q.events.push_file_drop(if valid {
                InboundDropEvent::Drop(DropData::Files(paths))
            } else {
                InboundDropEvent::Leave
            });
            valid
        })
        .unwrap_or(false),
    )
}

/// Intercepts claimed Cmd/Ctrl shortcuts AND unmodified special keys (`Backspace`, `Delete`,
/// arrows, `Home`/`End`, `PageUp`/`PageDown`, `Return`, `Escape`, `Tab`) when this view is first
/// responder and `KeyClaims` (or active IME composition) claims them, preventing the host DAW's
/// menu bar (e.g. `Edit -> Delete`) from stealing them while deduplicating any re-dispatched
/// `keyDown:` for the exact same `NSEvent`.
extern "C-unwind" fn perform_key_equivalent_imp(
    view: *const NSView,
    _cmd: Sel,
    ev: *const NSEvent,
) -> Bool {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return Bool::NO;
    };
    if ev.r#type() == NSEventType::KeyDown {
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
        let code = ev.keyCode();
        let unmodified = ns_event_chars_ignoring_mods(ev);
        let typed = ns_event_chars(ev);
        let raw_key = macos_key_from_parts(code, &unmodified, &typed);
        let is_repeat = ev.isARepeat();
        let timestamp = ev.timestamp();

        let initial = with_view(view, |q| {
            let marked = !q.marked_text.is_empty();
            let route =
                should_route_keydown_to_ime(q.field_claim, q.ime_rect.is_some(), marked, mods);
            let plan = plan_perform_key_equivalent(
                is_first,
                raw_key,
                code,
                &typed,
                mods,
                is_repeat,
                timestamp,
                route,
                marked,
                &mut q.keys,
                &mut q.key_equiv_dedup,
            );
            if !matches!(plan, PerformKeyEquivPlan::ForwardToSuper) {
                q.last_mods = mods;
            }
            (plan, route, marked)
        });

        if let Some((mut plan, route_to_ime, was_marked)) = initial {
            let mut already_interpreted = false;
            if matches!(plan, PerformKeyEquivPlan::RouteToImeFirst) {
                already_interpreted = true;
                if interpret_keydown_with_ime(view, ev, was_marked, raw_key, &typed) {
                    with_view(view, |q| {
                        q.last_mods = mods;
                        let _ = q.keys.admit_composing(u32::from(code), is_repeat);
                        q.key_equiv_dedup.record(timestamp, code, mods);
                    });
                    record_event_time(view, ev);
                    return Bool::YES;
                }
                // IME did not consume the key; fall back to `KeyGate` via the shared planner.
                plan = with_view(view, |q| {
                    q.last_mods = mods;
                    plan_perform_key_equivalent(
                        is_first,
                        raw_key,
                        code,
                        &typed,
                        mods,
                        is_repeat,
                        timestamp,
                        false,
                        false,
                        &mut q.keys,
                        &mut q.key_equiv_dedup,
                    )
                })
                .unwrap_or(PerformKeyEquivPlan::ForwardToSuper);
            }

            if let PerformKeyEquivPlan::HandleKeyDown(key) = plan {
                record_event_time(view, ev);
                if route_to_ime
                    && !already_interpreted
                    && interpret_keydown_with_ime(view, ev, was_marked, key, &typed)
                {
                    return Bool::YES;
                }
                with_view(view, |q| {
                    if matches!(q.field_claim, crate::FieldClaim::Text) || q.ime_rect.is_some() {
                        q.ime_shadow.note_keydown(key, &typed, mods);
                    }
                    q.events.push(NativeEvent::KeyDown {
                        key,
                        code: crate::keys::physical_key_from_macos_keycode(code),
                        text: typed,
                        mods,
                        repeat: is_repeat,
                    });
                });
                return Bool::YES;
            }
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
) -> Option<(
    NativeKey,
    Option<crate::PhysicalKey>,
    String,
    NativeMods,
    bool,
)> {
    let code = ev.keyCode();
    let unmodified = ns_event_chars_ignoring_mods(ev);
    let text = ns_event_chars(ev);
    let (raw_key, mods) = (macos_key_from_parts(code, &unmodified, &text), ns_mods(ev));
    // `NSEvent::isARepeat` is only valid on `NSEventType::KeyDown` (AppKit raises otherwise).
    let is_repeat = pressed && ev.r#type() == NSEventType::KeyDown && ev.isARepeat();
    let (kept, key) = with_view(view, |q| {
        q.last_mods = mods;
        q.keys.admit_and_resolve_key(
            Some(u32::from(code)),
            raw_key,
            &text,
            mods,
            pressed,
            is_repeat,
        )
    })
    .unwrap_or((true, raw_key));
    if kept {
        record_event_time(view, ev);
        return Some((
            key,
            crate::keys::physical_key_from_macos_keycode(code),
            text,
            mods,
            is_repeat,
        ));
    }
    with_view(view, |q| q.events.pass_key(key, mods, pressed, None));
    if pressed {
        // SAFETY: `view` is a subclass of `NSView`; forwarding `keyDown:` up the responder chain.
        let _: () = unsafe { msg_send![super(view, NSView::class()), keyDown: ev] };
    } else {
        // SAFETY: `view` is a subclass of `NSView`; forwarding `keyUp:` up the responder chain.
        let _: () = unsafe { msg_send![super(view, NSView::class()), keyUp: ev] };
    }
    None
}

struct InterpretKeyEventsGuard<'a>(&'a NSView);

impl Drop for InterpretKeyEventsGuard<'_> {
    fn drop(&mut self) {
        let _ = with_view(self.0, |q| {
            q.interpret_keydown_text = None;
        });
    }
}

fn interpret_keydown_with_ime(
    view: &NSView,
    ev: &NSEvent,
    was_marked: bool,
    key: NativeKey,
    raw_text: &str,
) -> bool {
    with_view(view, |q| {
        q.ime_handled_keydown = false;
        q.ime_deferred_to_keydown = false;
        q.ime_did_command = false;
        q.interpret_keydown_text = Some(raw_text.to_owned());
    });
    let _guard = InterpretKeyEventsGuard(view);
    let handle_event_returned_yes = if let Some(ic) = view.inputContext() {
        ic.handleEvent(ev)
    } else {
        let arr = NSArray::from_slice(&[ev]);
        view.interpretKeyEvents(&arr);
        false
    };
    drop(_guard);
    let (handled, deferred, did_command, has_marked_now) = with_view(view, |q| {
        (
            std::mem::take(&mut q.ime_handled_keydown),
            std::mem::take(&mut q.ime_deferred_to_keydown),
            std::mem::take(&mut q.ime_did_command),
            !q.marked_text.is_empty(),
        )
    })
    .unwrap_or((false, false, false, false));
    ime_consumed_keydown_after_handle_event(
        was_marked,
        handle_event_returned_yes,
        handled,
        deferred,
        did_command,
        has_marked_now,
        key,
    )
}

extern "C-unwind" fn key_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    let raw_code = ev.keyCode();
    let raw_mods = ns_mods(ev);
    let already_handled = with_view(view, |q| {
        q.key_equiv_dedup
            .take_if_matches(ev.timestamp(), raw_code, raw_mods)
    })
    .unwrap_or(false);
    if already_handled {
        return;
    }
    let unmodified = ns_event_chars_ignoring_mods(ev);
    let raw_text = ns_event_chars(ev);
    let raw_key = macos_key_from_parts(raw_code, &unmodified, &raw_text);
    let (route_to_ime, was_marked) = with_view(view, |q| {
        let marked = !q.marked_text.is_empty();
        let route =
            should_route_keydown_to_ime(q.field_claim, q.ime_rect.is_some(), marked, raw_mods);
        (route, marked)
    })
    .unwrap_or((false, false));

    // Route dead keys (`Unknown`) and active IME composition through `interpretKeyEvents:` BEFORE
    // `KeyGate` can reject `Unknown` or leak candidate-navigation keys (Arrow/Space/Tab/Esc/Enter).
    let mut already_interpreted = false;
    if route_to_ime && (was_marked || matches!(raw_key, NativeKey::Unknown(_))) {
        already_interpreted = true;
        if interpret_keydown_with_ime(view, ev, was_marked, raw_key, &raw_text) {
            let is_repeat = ev.r#type() == NSEventType::KeyDown && ev.isARepeat();
            with_view(view, |q| {
                q.last_mods = raw_mods;
                let _ = q.keys.admit_composing(u32::from(raw_code), is_repeat);
            });
            record_event_time(view, ev);
            return;
        }
    }

    let Some((key, code, text, mods, repeat)) = admit_key(view, ev, true) else {
        return;
    };
    if route_to_ime
        && !already_interpreted
        && interpret_keydown_with_ime(view, ev, was_marked, key, &text)
    {
        return;
    }
    with_view(view, |q| {
        if matches!(q.field_claim, crate::FieldClaim::Text) || q.ime_rect.is_some() {
            q.ime_shadow.note_keydown(key, &text, mods);
        }
        q.events.kept_key(key, code, text, mods, true, repeat);
    });
}

extern "C-unwind" fn key_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: Guard against null FFI arguments from host/AppKit callers.
    let (Some(view), Some(ev)) = (unsafe { (view.as_ref(), ev.as_ref()) }) else {
        return;
    };
    if let Some((key, code, _, mods, _)) = admit_key(view, ev, false) {
        with_view(view, |q| {
            q.events
                .kept_key(key, code, String::new(), mods, false, false)
        });
    }
}

// ---- NSTextInputClient protocol callbacks ----

extern "C-unwind" fn insert_text_imp(
    view: *const NSView,
    _cmd: Sel,
    text_obj: *const AnyObject,
    replacement: NSRange,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `text_obj` is either null or a live `NSString`/`NSAttributedString`.
    let text = filter_macos_event_chars(&ns_string_or_attributed_to_rust(unsafe {
        text_obj.as_ref()
    }));
    let replacement_range = (replacement.location != NSNotFound as usize && replacement.length > 0)
        .then_some((replacement.location, replacement.length));
    with_view(view, |q| {
        let was_marked = !q.marked_text.is_empty();
        q.marked_text.clear();
        let plan = plan_insert_text(
            &text,
            replacement_range,
            was_marked,
            q.interpret_keydown_text.as_deref(),
            &mut q.ime_shadow,
        );
        if plan.clear_marked {
            q.events.push_ime(NativeImeEvent::Clear);
        }
        q.events.ime_delete(plan.delete_chars, 0);
        if let Some(commit) = plan.commit {
            q.events.push_ime(NativeImeEvent::Commit(commit));
        }
        if plan.ime_handled_keydown {
            q.ime_handled_keydown = true;
        }
        if plan.deferred_to_keydown {
            q.ime_deferred_to_keydown = true;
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
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `text_obj` is either null or a live `NSString`/`NSAttributedString`.
    let text = filter_macos_event_chars(&ns_string_or_attributed_to_rust(unsafe {
        text_obj.as_ref()
    }));
    with_view(view, |q| {
        q.marked_text = text.clone();
        q.ime_handled_keydown = true;
        if text.is_empty() {
            q.events.push_ime(NativeImeEvent::Clear);
        } else {
            q.events.push_ime(NativeImeEvent::Preedit(text));
        }
    });
}

extern "C-unwind" fn unmark_text_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    with_view(view, |q| {
        if !q.marked_text.is_empty() {
            q.marked_text.clear();
            q.events.push_ime(NativeImeEvent::Clear);
            q.ime_handled_keydown = true;
        }
    });
}

extern "C-unwind" fn has_marked_text_imp(view: *const NSView, _cmd: Sel) -> Bool {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return Bool::NO;
    };
    Bool::new(with_view(view, |q| !q.marked_text.is_empty()).unwrap_or(false))
}

extern "C-unwind" fn marked_range_imp(view: *const NSView, _cmd: Sel) -> NSRange {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return NSRange {
            location: NSNotFound as usize,
            length: 0,
        };
    };
    let range = with_view(view, |q| {
        q.ime_shadow
            .marked_range(q.marked_text.encode_utf16().count())
    })
    .flatten();
    match range {
        Some((location, length)) => NSRange { location, length },
        None => NSRange {
            location: NSNotFound as usize,
            length: 0,
        },
    }
}

extern "C-unwind" fn selected_range_imp(view: *const NSView, _cmd: Sel) -> NSRange {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return NSRange {
            location: 0,
            length: 0,
        };
    };
    let (location, length) = with_view(view, |q| q.ime_shadow.selected_range()).unwrap_or((0, 0));
    NSRange { location, length }
}

extern "C-unwind" fn valid_attrs_imp(
    _view: *const NSView,
    _cmd: Sel,
) -> *mut NSArray<NSAttributedStringKey> {
    Retained::autorelease_return(NSArray::new())
}

extern "C-unwind" fn attr_substring_imp(
    view: *const NSView,
    _cmd: Sel,
    range: NSRange,
    actual: NSRangePointer,
) -> *mut NSAttributedString {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return null_mut();
    };
    if range.location == NSNotFound as usize || range.length == 0 {
        return null_mut();
    }
    let Some((sub, act_loc, act_len)) = with_view(view, |q| {
        q.ime_shadow
            .substring_for_utf16_range(range.location, range.length)
    })
    .flatten() else {
        return null_mut();
    };
    if !actual.is_null() {
        // SAFETY: `actual` is a valid non-null `NSRangePointer` out-parameter provided by AppKit.
        unsafe {
            *actual = NSRange {
                location: act_loc,
                length: act_len,
            };
        }
    }
    let ns_str = NSString::from_str(&sub);
    Retained::autorelease_return(NSAttributedString::from_nsstring(&ns_str))
}

extern "C-unwind" fn first_rect_for_range_imp(
    view: *const NSView,
    _cmd: Sel,
    _range: NSRange,
    _actual: NSRangePointer,
) -> NSRect {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return NSRect::ZERO;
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

extern "C-unwind" fn do_command_by_sel_imp(view: *const NSView, _cmd: Sel, _sel: Sel) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    {
        with_view(view, |q| {
            q.ime_did_command = true;
        });
    }
}

extern "C-unwind" fn cancel_operation_imp(
    view: *const NSView,
    _cmd: Sel,
    _sender: *const AnyObject,
) {
    // SAFETY: Guard against null receiver across FFI.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    {
        with_view(view, |q| {
            if !q.marked_text.is_empty() {
                q.marked_text.clear();
                q.ime_handled_keydown = true;
                q.events.push_ime(NativeImeEvent::Clear);
            }
            if std::mem::take(&mut q.dragging) {
                q.events.push_file_drop(InboundDropEvent::Leave);
            }
        });
    }
}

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
/// Registers a class whose name is unique to this plugin image, or returns it when it exists. Two
/// plugins in one host then never share a class. Also keeps the image loaded, because Objective-C
/// cannot forget a class.
pub(super) fn ensure_unique_class(
    base: &str,
    superclass: &'static AnyClass,
    image_address: usize,
    methods: impl FnOnce(&mut ClassBuilder),
) -> Option<&'static AnyClass> {
    pin_current_dylib_once();
    let name = CString::new(macos_unique_objc_class_name(
        base,
        env!("CARGO_PKG_VERSION"),
        image_address,
    ))
    .ok()?;
    if let Some(existing) = AnyClass::get(&name) {
        return Some(existing);
    }
    let mut builder = ClassBuilder::new(&name, superclass)?;
    methods(&mut builder);
    Some(builder.register())
}

fn ensure_view_class() -> Option<&'static AnyClass> {
    static VIEW_CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *VIEW_CLASS.get_or_init(|| {
        pin_current_dylib_once();
        let name = CString::new(macos_unique_objc_class_name(
            "MorfNativeView",
            env!("CARGO_PKG_VERSION"),
            yes_imp as *const () as usize,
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
        macro_rules! methods {
            ($( [$($sel:tt)+] $imp:ident ($($arg:ty),*) $(-> $ret:ty)?; )+) => {
                $(unsafe { builder.add_method(sel!($($sel)+), $imp as extern "C-unwind" fn(*const NSView, Sel, $($arg),*) $(-> $ret)?); })+
            }
        }
        methods! {
            [makeBackingLayer] make_backing_layer_imp() -> *mut CALayer;
            [acceptsFirstResponder] yes_imp() -> Bool;
            [acceptsFirstMouse:] accepts_first_mouse_imp(*const NSEvent) -> Bool;
            [accessibilityChildren] access_children_imp() -> *mut AnyObject;
            [accessibilityHitTest:] access_hit_test_imp(NSPoint) -> *mut AnyObject;
            [accessibilityFocusedUIElement] access_focused_imp() -> *mut AnyObject;
            [isFlipped] yes_imp() -> Bool;
            [mouseDown:] mouse_down_imp(*const NSEvent);
            [mouseUp:] mouse_up_imp(*const NSEvent);
            [rightMouseDown:] right_mouse_down_imp(*const NSEvent);
            [rightMouseUp:] right_mouse_up_imp(*const NSEvent);
            [otherMouseDown:] other_mouse_down_imp(*const NSEvent);
            [otherMouseUp:] other_mouse_up_imp(*const NSEvent);
            [mouseMoved:] mouse_moved_imp(*const NSEvent);
            [mouseDragged:] mouse_dragged_imp(*const NSEvent);
            [rightMouseDragged:] mouse_moved_imp(*const NSEvent);
            [otherMouseDragged:] mouse_moved_imp(*const NSEvent);
            [scrollWheel:] scroll_wheel_imp(*const NSEvent);
            [magnifyWithEvent:] magnify_imp(*const NSEvent);
            [performKeyEquivalent:] perform_key_equivalent_imp(*const NSEvent) -> Bool;
            [keyDown:] key_down_imp(*const NSEvent);
            [keyUp:] key_up_imp(*const NSEvent);
            [flagsChanged:] flags_changed_imp(*const NSEvent);
            [resizeWithOldSuperviewSize:] resize_with_old_superview_size_imp(NSSize);
            [setFrameSize:] set_frame_size_imp(NSSize);
            [viewDidChangeBackingProperties] backing_changed_imp();
            [viewWillMoveToWindow:] view_will_move_to_window_imp(*const NSWindow);
            [viewDidMoveToWindow] view_did_move_to_window_imp();
            [morfWindowDidChangeOcclusionState:] window_did_change_occlusion_state_imp(*const AnyObject);
            [morfWindowDidChangeScreen:] window_did_change_screen_imp(*const AnyObject);
            [windowDidChangeScreen:] window_did_change_screen_imp(*const AnyObject);
            [dealloc] dealloc_imp();
            [morfScreenParamsChanged:] screen_params_changed_imp(*const AnyObject);
            [becomeFirstResponder] gain_focus_imp() -> Bool;
            [resignFirstResponder] lose_focus_imp() -> Bool;
            [resetCursorRects] reset_cursor_rects_imp();
            [mouseEntered:] mouse_entered_imp(*const NSEvent);
            [mouseExited:] mouse_exited_imp(*const NSEvent);
            [windowShouldClose:] request_close_imp(*const NSWindow) -> Bool;
            [windowDidResignKey:] window_did_resign_key_imp(*const AnyObject);
            [morfWindowDidResignKey:] window_did_resign_key_imp(*const AnyObject);
            [draggingEntered:] drag_entered_imp(*const ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation;
            [draggingUpdated:] drag_updated_imp(*const ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation;
            [draggingExited:] drag_exited_imp(*const ProtocolObject<dyn NSDraggingInfo>);
            [performDragOperation:] drag_performed_imp(*const ProtocolObject<dyn NSDraggingInfo>) -> Bool;
            [insertText:replacementRange:] insert_text_imp(*const AnyObject, NSRange);
            [setMarkedText:selectedRange:replacementRange:] set_marked_text_imp(*const AnyObject, NSRange, NSRange);
            [unmarkText] unmark_text_imp();
            [hasMarkedText] has_marked_text_imp() -> Bool;
            [markedRange] marked_range_imp() -> NSRange;
            [selectedRange] selected_range_imp() -> NSRange;
            [validAttributesForMarkedText] valid_attrs_imp() -> *mut NSArray<NSAttributedStringKey>;
            [attributedSubstringForProposedRange:actualRange:] attr_substring_imp(NSRange, NSRangePointer) -> *mut NSAttributedString;
            [firstRectForCharacterRange:actualRange:] first_rect_for_range_imp(NSRange, NSRangePointer) -> NSRect;
            [characterIndexForPoint:] char_index_for_point_imp(NSPoint) -> usize;
            [doCommandBySelector:] do_command_by_sel_imp(Sel);
            [cancelOperation:] cancel_operation_imp(*const AnyObject);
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

extern "C-unwind" fn yes_panel_imp(_panel: *const NSPanel, _cmd: Sel) -> Bool {
    Bool::YES
}

extern "C-unwind" fn no_panel_imp(_panel: *const NSPanel, _cmd: Sel) -> Bool {
    Bool::NO
}

/// Registers a per-dylib-unique borderless non-activating `NSPanel` subclass overriding
/// `canBecomeKeyWindow -> YES` and `canBecomeMainWindow -> NO` so docked panels accept keyboard
/// input on click without stealing active-app or main-window status from the host DAW.
fn ensure_dock_panel_class() -> Option<&'static AnyClass> {
    ensure_unique_class(
        "MorfDockPanel",
        NSPanel::class(),
        yes_panel_imp as *const () as usize,
        |builder| {
            // SAFETY: `canBecomeKeyWindow` and `canBecomeMainWindow` take no extra arguments and return `BOOL`.
            unsafe {
                builder.add_method(
                    sel!(canBecomeKeyWindow),
                    yes_panel_imp as extern "C-unwind" fn(*const NSPanel, Sel) -> Bool,
                );
                builder.add_method(
                    sel!(canBecomeMainWindow),
                    no_panel_imp as extern "C-unwind" fn(*const NSPanel, Sel) -> Bool,
                );
            }
        },
    )
}

fn alloc_dock_panel(
    cls: &'static AnyClass,
    rect: NSRect,
    mask: NSWindowStyleMask,
    _mtm: MainThreadMarker,
) -> Option<Retained<NSPanel>> {
    // SAFETY: `cls` is a registered `NSPanel` subclass and we hold `MainThreadMarker`.
    let alloc: Allocated<NSPanel> = unsafe { msg_send![cls, alloc] };
    // SAFETY: `initWithContentRect:styleMask:backing:defer:` is `NSPanel`'s designated initializer.
    unsafe {
        msg_send![
            alloc,
            initWithContentRect: rect,
            styleMask: mask,
            backing: NSBackingStoreType::Buffered,
            defer: Bool::NO
        ]
    }
}

fn register_screen_params_observer(view: &NSView) -> bool {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return false;
    };
    let notif_name = NSString::from_str("NSApplicationDidChangeScreenParametersNotification");
    // SAFETY: `NSNotificationCenter.defaultCenter` is valid on main thread; observer is removed in `destroy`.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if center.is_null() {
            return false;
        }
        let _: () = msg_send![
            center,
            addObserver: view,
            selector: sel!(morfScreenParamsChanged:),
            name: &*notif_name,
            object: null::<AnyObject>()
        ];
    }
    true
}

fn unregister_screen_params_observer(view: &NSView) {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return;
    };
    let notif_name = NSString::from_str("NSApplicationDidChangeScreenParametersNotification");
    // SAFETY: Removes our `NSApplicationDidChangeScreenParametersNotification` observer before view teardown.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if !center.is_null() {
            let _: () = msg_send![
                center,
                removeObserver: view,
                name: &*notif_name,
                object: null::<AnyObject>()
            ];
        }
    }
}

fn register_window_resign_key_observer(view: &NSView, win: &NSWindow) -> bool {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return false;
    };
    let notif_name = NSString::from_str("NSWindowDidResignKeyNotification");
    // SAFETY: `NSNotificationCenter.defaultCenter` is valid on main thread; observer is removed on window change and in `destroy`.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if center.is_null() {
            return false;
        }
        let _: () = msg_send![
            center,
            addObserver: view,
            selector: sel!(morfWindowDidResignKey:),
            name: &*notif_name,
            object: win
        ];
    }
    true
}

fn unregister_window_resign_key_observer(view: &NSView) {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return;
    };
    let notif_name = NSString::from_str("NSWindowDidResignKeyNotification");
    // SAFETY: Passing `object: nil` removes any `NSWindowDidResignKeyNotification` observation for `view` across window changes and teardown.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if !center.is_null() {
            let _: () = msg_send![
                center,
                removeObserver: view,
                name: &*notif_name,
                object: null::<AnyObject>()
            ];
        }
    }
}

fn register_window_occlusion_observer(view: &NSView, win: &NSWindow) -> bool {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return false;
    };
    let notif_name = NSString::from_str("NSWindowDidChangeOcclusionStateNotification");
    // SAFETY: `NSNotificationCenter.defaultCenter` is valid on main thread; observer is removed in
    // `viewWillMoveToWindow:`, `viewDidMoveToWindow`, `teardown_appkit_on_main`, and `dealloc`.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if center.is_null() {
            return false;
        }
        let _: () = msg_send![
            center,
            addObserver: view,
            selector: sel!(morfWindowDidChangeOcclusionState:),
            name: &*notif_name,
            object: win
        ];
    }
    true
}

fn unregister_window_occlusion_observer(view: &NSView) {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return;
    };
    let notif_name = NSString::from_str("NSWindowDidChangeOcclusionStateNotification");
    // SAFETY: Passing `object: nil` removes any `NSWindowDidChangeOcclusionStateNotification` observation for `view`.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if !center.is_null() {
            let _: () = msg_send![
                center,
                removeObserver: view,
                name: &*notif_name,
                object: null::<AnyObject>()
            ];
        }
    }
}

fn register_window_screen_observer(view: &NSView, win: &NSWindow) -> bool {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return false;
    };
    let notif_name = NSString::from_str("NSWindowDidChangeScreenNotification");
    // SAFETY: `NSNotificationCenter.defaultCenter` is valid on main thread; observer is removed on window change and teardown.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if center.is_null() {
            return false;
        }
        let _: () = msg_send![
            center,
            addObserver: view,
            selector: sel!(morfWindowDidChangeScreen:),
            name: &*notif_name,
            object: win
        ];
    }
    true
}

fn unregister_window_screen_observer(view: &NSView) {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return;
    };
    let notif_name = NSString::from_str("NSWindowDidChangeScreenNotification");
    // SAFETY: Passing `object: nil` removes any `NSWindowDidChangeScreenNotification` observation for `view`.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if !center.is_null() {
            let _: () = msg_send![
                center,
                removeObserver: view,
                name: &*notif_name,
                object: null::<AnyObject>()
            ];
        }
    }
}

fn unregister_all_notification_observers(view: &NSView) {
    let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return;
    };
    // SAFETY: Removes all `NSNotificationCenter` observations for `view` before `dealloc`.
    unsafe {
        let center: *mut AnyObject = msg_send![nc_cls, defaultCenter];
        if !center.is_null() {
            let _: () = msg_send![center, removeObserver: view];
        }
    }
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
        s.clamp(0.25, 8.0)
    } else {
        1.0
    }
}

fn setup_view(view: &NSView, scale: f64, family: usize, hosted: bool) {
    let r = view.bounds();
    let init_phys = (
        (r.size.width * scale).round().max(1.0) as u32,
        (r.size.height * scale).round().max(1.0) as u32,
    );
    VIEWS.with_borrow_mut(|views| {
        views.insert(
            view_key(view),
            std::rc::Rc::new(RefCell::new(AppKitEventQueue {
                access: super::macos_access::ViewAccess::default(),
                events: NativeInputQueue::new(),
                event_waker: None,
                scale: super::ScaleState::new(scale),
                last_phys_size: init_phys,
                dragging: false,
                family,
                cursor: NativeCursor::Default,
                pointer_inside: false,
                pointer_buttons_down: NativeButtons::EMPTY,
                drag_event: None,
                last_pos: (0.0, 0.0),
                last_input_ms: 0,
                keys: if hosted {
                    crate::keys::KeyGate::new_hosted()
                } else {
                    crate::keys::KeyGate::default()
                },
                key_equiv_dedup: KeyEquivDedup::default(),
                field_claim: crate::FieldClaim::None,
                last_mods: NativeMods::default(),
                ime_rect: None,
                marked_text: String::new(),
                ime_shadow: MacImeShadowBuffer::default(),
                interpret_keydown_text: None,
                ime_handled_keydown: false,
                ime_deferred_to_keydown: false,
                ime_did_command: false,
                hosted,
                is_out_of_process: detect_out_of_process_for_view(view, hosted),
                has_been_visible: false,
                occlusion: OcclusionState::default(),
                has_presented_once: false,
                dock: None,
                owned_panel: None,
                observing_screen_params: false,
                observing_window_resign_key: false,
                observing_window_occlusion: false,
                observing_window_screen: false,
                last_refresh_hz: 60.0,
            })),
        );
    });
    // macOS 14+ flipped `NSView.clipsToBounds` default from YES to NO; restore explicit clipping
    // so plugin subviews never draw outside host container bounds.
    if view.respondsToSelector(sel!(setClipsToBounds:)) {
        // SAFETY: `view` confirmed it responds to `setClipsToBounds:`.
        unsafe {
            let _: () = msg_send![view, setClipsToBounds: true];
        }
    }
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    // Standard Apple AppKit layer-backed `NSView`: AppKit calls our `makeBackingLayer`
    // override (returning a configured `CAMetalLayer`) when `wantsLayer = YES` is set.
    view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::DuringViewResize);
    view.setLayerContentsPlacement(NSViewLayerContentsPlacement::TopLeft);
    view.setWantsLayer(true);
    sync_view_layer_geometry(view, scale, Some(init_phys));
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

/// Exclusive ownership transfer of AppKit UI objects from an off-main-thread `Drop`/`destroy`
/// onto the GCD main queue so `Retained<NSWindow>` / `Retained<NSView>` never drop off-main.
struct MainThreadTeardown {
    key: usize,
    view: *mut NSView,
    panel: Option<*mut NSWindow>,
    effect_view: Option<*mut NSVisualEffectView>,
}

// SAFETY: Every pointer was produced by `Retained::into_raw` on exclusive ownership and is
// reconstructed exactly once via `Retained::from_raw` on the AppKit main thread.
unsafe impl Send for MainThreadTeardown {}

impl MainThreadTeardown {
    fn run(self) {
        autoreleasepool(|_| {
            let Self {
                key,
                view,
                panel,
                effect_view,
            } = self;
            // SAFETY: Called via `dispatch_on_main` on the AppKit main thread; each raw pointer
            // came from `Retained::into_raw` with exclusive ownership.
            let view = unsafe { Retained::from_raw(view) };
            let panel = panel.and_then(|p| unsafe { Retained::from_raw(p) });
            let effect_view = effect_view.and_then(|e| unsafe { Retained::from_raw(e) });
            if let Some(view) = view {
                teardown_appkit_on_main(key, view, panel, effect_view);
            } else {
                let _ = VIEWS.try_with(|views| {
                    views.borrow_mut().remove(&key);
                });
            }
        });
    }
}

fn teardown_appkit_on_main(
    key: usize,
    view: Retained<NSView>,
    panel: Option<Retained<NSWindow>>,
    effect_view: Option<Retained<NSVisualEffectView>>,
) {
    autoreleasepool(|_| {
        // Invalidate Rust callback state first so no nested AppKit notification during
        // close/removeFromSuperview can observe half-torn-down state.
        let (
            was_observing_screen,
            was_observing_resign,
            was_observing_occlusion,
            was_observing_win_screen,
            old_waker,
        ) = VIEWS
            .try_with(|views| views.borrow_mut().remove(&key))
            .ok()
            .flatten()
            .and_then(|queue| {
                let q = queue.try_borrow().ok()?;
                Some((
                    q.observing_screen_params,
                    q.observing_window_resign_key,
                    q.observing_window_occlusion,
                    q.observing_window_screen,
                    q.event_waker.clone(),
                ))
            })
            .unwrap_or((false, false, false, false, None));
        if was_observing_screen {
            unregister_screen_params_observer(&view);
        }
        if was_observing_resign {
            unregister_window_resign_key_observer(&view);
        }
        if was_observing_occlusion {
            unregister_window_occlusion_observer(&view);
        }
        if was_observing_win_screen {
            unregister_window_screen_observer(&view);
        }
        if let Some(waker) = old_waker {
            sync_pump_occlusion_for_waker(&waker);
        }
        view.unregisterDraggedTypes();
        let areas = view.trackingAreas();
        for area in areas.iter() {
            view.removeTrackingArea(&area);
        }
        drop(effect_view);
        if let Some(panel) = panel {
            if let Some(pwin) = panel.parentWindow() {
                pwin.removeChildWindow(&panel);
            }
            panel.setDelegate(None);
            panel.close();
        }
        view.removeFromSuperview();
        drop(view);
    });
}

enum AppKitPlacement {
    Embedded(NonNull<NSView>),
    Dock {
        panel: Retained<NSWindow>,
        options: crate::shell::DockOptions,
    },
    Standalone {
        window: Retained<NSWindow>,
        resizable: bool,
    },
    Floating(Retained<NSWindow>),
}

#[derive(Debug)]
pub(super) struct AppKitWindow {
    view: Option<Retained<NSView>>,
    parent: Option<NonNull<NSView>>,
    panel: Option<Retained<NSWindow>>,
    family: usize,
    wake: Arc<MacWake>,
    pump_waker_token: Option<u64>,
    dock_options: Option<crate::shell::DockOptions>,
    dock_reserved: bool,
    granted_backdrop: crate::Backdrop,
    bg_color: Option<[u8; 4]>,
    effect_view: Option<Retained<NSVisualEffectView>>,
    standalone: bool,
    resizable: bool,
    launched_app: bool,
    destroyed: bool,
}

impl AppKitWindow {
    fn from_parts(view: Retained<NSView>, family: usize, placement: AppKitPlacement) -> Self {
        let (parent, panel, dock_options, standalone, resizable) = match placement {
            AppKitPlacement::Embedded(p) => (Some(p), None, None, false, true),
            AppKitPlacement::Dock { panel, options } => {
                (None, Some(panel), Some(options), false, true)
            }
            AppKitPlacement::Standalone { window, resizable } => {
                (None, Some(window), None, true, resizable)
            }
            AppKitPlacement::Floating(panel) => (None, Some(panel), None, false, true),
        };
        if let Some(win) = panel.as_deref() {
            // SAFETY: `Retained<NSWindow>` owns the window/panel lifetime; disable AppKit release-on-close.
            unsafe { win.setReleasedWhenClosed(false) };
            win.setDelegate(Some(view_as_window_delegate(&view)));
            win.setContentView(Some(&view));
        }
        Self {
            view: Some(view),
            parent,
            panel,
            family,
            wake: Arc::new(MacWake::current()),
            pump_waker_token: None,
            dock_options,
            dock_reserved: false,
            granted_backdrop: crate::Backdrop::Opaque,
            bg_color: None,
            effect_view: None,
            standalone,
            resizable,
            launched_app: false,
            destroyed: false,
        }
    }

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
            let view_cls = ensure_view_class().ok_or(WindowError::LibraryUnavailable("AppKit"))?;
            if parent == 0
                && let Some(opts) = &options.dock
            {
                let mut clamped = crate::shell::DockOptions::new(
                    opts.edge,
                    opts.thickness_px,
                    opts.output.clone(),
                );
                clamped.namespace = opts.namespace.clone();
                let panel_cls =
                    ensure_dock_panel_class().ok_or(WindowError::LibraryUnavailable("AppKit"))?;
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
                let mask = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
                let panel = alloc_dock_panel(panel_cls, win_rect, mask, mtm)
                    .ok_or(WindowError::WindowCreateFailed)?;
                panel.setFloatingPanel(true);
                panel.setHidesOnDeactivate(false);
                panel.setBecomesKeyOnlyIfNeeded(true);
                let win: Retained<NSWindow> = Retained::into_super(panel);
                let scale = scr
                    .as_deref()
                    .map_or(1.0, |s| s.backingScaleFactor().clamp(0.25, 8.0));
                let view_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(fw, fh));
                let view = alloc_custom_view(view_cls, view_rect, mtm)
                    .ok_or(WindowError::WindowCreateFailed)?;
                let family = view_key(&view);
                setup_view(&view, scale, family, false);
                win.setLevel(3);
                win.setCollectionBehavior(
                    NSWindowCollectionBehavior::CanJoinAllSpaces
                        | NSWindowCollectionBehavior::Stationary
                        | NSWindowCollectionBehavior::IgnoresCycle
                        | NSWindowCollectionBehavior::FullScreenAuxiliary,
                );
                let observing = register_screen_params_observer(&view);
                let panel_ptr = Retained::as_ptr(&win) as *mut NSWindow;
                with_view(&view, |q| {
                    q.dock = Some(clamped.clone());
                    q.owned_panel = Some(panel_ptr);
                    q.observing_screen_params = observing;
                });
                let mut docked = Self::from_parts(
                    view,
                    family,
                    AppKitPlacement::Dock {
                        panel: win,
                        options: clamped,
                    },
                );
                let _ = docked.set_backdrop(options.backdrop);
                docked.set_title(title);
                docked.set_visible(true);
                return Ok(docked);
            }
            if parent == 0 {
                let scr = NSScreen::mainScreen(mtm);
                let scale = scr
                    .as_deref()
                    .map_or(1.0, |s| s.backingScaleFactor().clamp(0.25, 8.0));
                let lw = f64::from(w.max(1));
                let lh = f64::from(h.max(1));
                let (fx, fy) = scr.as_deref().map_or((100.0, 100.0), |s| {
                    let vf = s.visibleFrame();
                    (
                        vf.origin.x + ((vf.size.width - lw) * 0.5).max(0.0),
                        vf.origin.y + ((vf.size.height - lh) * 0.5).max(0.0),
                    )
                });
                let win_rect = NSRect::new(NSPoint::new(fx, fy), NSSize::new(lw, lh));
                let view_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(lw, lh));
                let is_standalone = options.kind == super::TopLevelKind::Standalone;
                let placement = if is_standalone {
                    let app = NSApplication::sharedApplication(mtm);
                    let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
                    let mut mask = NSWindowStyleMask::Titled
                        | NSWindowStyleMask::Closable
                        | NSWindowStyleMask::Miniaturizable;
                    if options.resizable {
                        mask |= NSWindowStyleMask::Resizable;
                    }
                    // SAFETY: `NSWindow::initWithContentRect_styleMask_backing_defer` is safe on main thread.
                    let win = unsafe {
                        NSWindow::initWithContentRect_styleMask_backing_defer(
                            NSWindow::alloc(mtm),
                            win_rect,
                            mask,
                            NSBackingStoreType::Buffered,
                            false,
                        )
                    };
                    if !options.resizable || !options.maximizable {
                        if let Some(zoom) = win.standardWindowButton(NSWindowButton::ZoomButton) {
                            zoom.setEnabled(false);
                        }
                        win.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenNone);
                    }
                    AppKitPlacement::Standalone {
                        window: win,
                        resizable: options.resizable,
                    }
                } else {
                    let mask = NSWindowStyleMask::Titled
                        | NSWindowStyleMask::Closable
                        | NSWindowStyleMask::Resizable
                        | NSWindowStyleMask::UtilityWindow;
                    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
                        NSPanel::alloc(mtm),
                        win_rect,
                        mask,
                        NSBackingStoreType::Buffered,
                        false,
                    );
                    panel.setFloatingPanel(true);
                    panel.setHidesOnDeactivate(false);
                    AppKitPlacement::Floating(Retained::into_super(panel))
                };
                let view = alloc_custom_view(view_cls, view_rect, mtm)
                    .ok_or(WindowError::WindowCreateFailed)?;
                let family = view_key(&view);
                setup_view(&view, scale, family, false);
                let mut top = Self::from_parts(view, family, placement);
                let _ = top.set_backdrop(options.backdrop);
                top.set_title(title);
                if is_standalone {
                    top.set_resize_limits(options.limits);
                }
                let _ = top.focus();
                return Ok(top);
            }
            let parent_ptr =
                NonNull::new(parent as *mut NSView).ok_or(WindowError::WindowCreateFailed)?;
            // SAFETY: caller supplied a live parent `NSView` handle on the main thread.
            let parent_view = unsafe { parent_ptr.as_ref() };
            let scale = query_scale(parent_view);
            let pb = parent_view.bounds();
            let (lw, lh) =
                embedded_initial_logical_size((pb.size.width, pb.size.height), (w, h), scale);
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(lw, lh));
            let view =
                alloc_custom_view(view_cls, frame, mtm).ok_or(WindowError::WindowCreateFailed)?;
            let family = view_key(&view);
            setup_view(&view, scale, family, true);
            parent_view.addSubview(&view);
            Ok(Self::from_parts(
                view,
                family,
                AppKitPlacement::Embedded(parent_ptr),
            ))
        })
    }

    pub(super) fn granted_backdrop(&self) -> crate::Backdrop {
        self.granted_backdrop
    }

    fn apply_opaque_background_color(panel: &NSWindow, bg_color: Option<[u8; 4]>) {
        panel.setOpaque(true);
        if let Some([r, g, b, _]) = bg_color {
            let color = NSColor::colorWithSRGBRed_green_blue_alpha(
                f64::from(r) / 255.0,
                f64::from(g) / 255.0,
                f64::from(b) / 255.0,
                1.0,
            );
            panel.setBackgroundColor(Some(&color));
        } else {
            panel.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
        }
    }

    fn apply_layer_background_color(view: &NSView, bg_color: Option<[u8; 4]>) {
        let Some(layer) = view.layer() else {
            return;
        };
        let color = if let Some([r, g, b, _]) = bg_color {
            NSColor::colorWithSRGBRed_green_blue_alpha(
                f64::from(r) / 255.0,
                f64::from(g) / 255.0,
                f64::from(b) / 255.0,
                1.0,
            )
        } else {
            NSColor::windowBackgroundColor()
        };
        // SAFETY: `NSColor::CGColor` returns a `CGColorRef` (`^{CGColor=}`) valid for the enclosing
        // autoreleasepool and `CALayer.setBackgroundColor:` retains it (zero leaks).
        unsafe {
            let cg_color: *const CGColor = msg_send![&*color, CGColor];
            let _: () = msg_send![&*layer, setBackgroundColor: cg_color];
        }
    }

    pub(super) fn set_background_color(&mut self, rgba: [u8; 4]) {
        if self.bg_color == Some(rgba) {
            return;
        }
        self.bg_color = Some(rgba);
        if self.granted_backdrop != crate::Backdrop::Opaque {
            return;
        }
        if require_main_thread("set_background_color").is_none() {
            return;
        }
        let bg_color = self.bg_color;
        let panel = self.panel.as_deref();
        let view = self.view.as_deref();
        autoreleasepool(|_| {
            if let Some(panel) = panel {
                Self::apply_opaque_background_color(panel, bg_color);
            }
            if let Some(view) = view {
                Self::apply_layer_background_color(view, bg_color);
            }
        });
    }

    pub(super) fn mark_first_frame_shown(&mut self) {
        if require_main_thread("mark_first_frame_shown").is_none() {
            return;
        }
        let Some(view) = self.view.as_deref() else {
            return;
        };
        let waker = with_view(view, |q| {
            q.has_presented_once = true;
            q.event_waker.clone()
        })
        .flatten();
        if let Some(waker) = waker {
            sync_pump_occlusion_for_waker(&waker);
        }
    }

    pub(super) fn surface_visibility_snapshot(&self) -> Option<super::WindowVisibilitySnapshot> {
        require_main_thread("surface_visibility_snapshot")?;
        let view = self.view.as_deref()?;
        autoreleasepool(|_| {
            // SAFETY: `isHiddenOrHasHiddenAncestor` is a standard `NSView` method.
            let view_hidden: bool = unsafe {
                let responds: bool =
                    msg_send![view, respondsToSelector: sel!(isHiddenOrHasHiddenAncestor)];
                responds && msg_send![view, isHiddenOrHasHiddenAncestor]
            };
            let win = view.window();
            let has_window = win.is_some();
            let raw_occlusion_bits = win.as_deref().map_or(0, |w| w.occlusionState().0 as u64);
            let hosted = self.parent.is_some();
            let is_out_of_process = if has_window {
                detect_out_of_process_for_view(view, hosted)
            } else {
                with_view(view, |q| q.is_out_of_process).unwrap_or(false)
            };
            let has_been_visible = with_view(view, |q| {
                if has_window {
                    q.is_out_of_process = is_out_of_process;
                    if (raw_occlusion_bits & NS_WINDOW_OCCLUSION_STATE_VISIBLE) != 0 {
                        q.has_been_visible = true;
                    }
                }
                q.has_been_visible
            })
            .unwrap_or(false);
            let occlusion_bits = effective_macos_occlusion_bits(
                has_window,
                raw_occlusion_bits,
                is_out_of_process,
                has_been_visible,
            );
            let bounds = view.bounds();
            let dim = |v: f64| -> u32 {
                if v.is_finite() && v > 0.0 {
                    v.round().min(f64::from(u32::MAX)) as u32
                } else {
                    0
                }
            };
            let (layer_w, layer_h, drawable_w, drawable_h) = if let Some(layer) = view.layer() {
                let lb = layer.bounds();
                let (dw, dh) = if layer.respondsToSelector(sel!(drawableSize)) {
                    // SAFETY: `layer` confirmed it responds to `drawableSize` (`CAMetalLayer`).
                    let ds: NSSize = unsafe { msg_send![&*layer, drawableSize] };
                    (dim(ds.width), dim(ds.height))
                } else {
                    (0, 0)
                };
                (dim(lb.size.width), dim(lb.size.height), dw, dh)
            } else {
                (0, 0, 0, 0)
            };
            Some(super::WindowVisibilitySnapshot {
                view_hidden,
                has_window,
                occlusion_bits,
                view_w: dim(bounds.size.width),
                view_h: dim(bounds.size.height),
                layer_w,
                layer_h,
                drawable_w,
                drawable_h,
            })
        })
    }

    pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
        if require_main_thread("set_backdrop").is_none() {
            return self.granted_backdrop;
        }
        let Some(panel) = self.panel.as_deref() else {
            self.granted_backdrop = crate::Backdrop::Opaque;
            return crate::Backdrop::Opaque;
        };
        let Some(view) = self.view.as_deref() else {
            return self.granted_backdrop;
        };
        let granted = crate::Backdrop::grant(requested, self.window_caps());
        let bg_color = self.bg_color;
        let mtm = view.mtm();
        autoreleasepool(|_| {
            if self.effect_view.take().is_some() {
                view.removeFromSuperview();
                panel.setContentView(Some(view));
            }
            if granted == crate::Backdrop::Opaque {
                Self::apply_opaque_background_color(panel, bg_color);
            } else {
                panel.setOpaque(false);
                panel.setBackgroundColor(Some(&NSColor::clearColor()));
                if granted == crate::Backdrop::Frosted {
                    let bounds = view.bounds();
                    let vev =
                        NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
                    vev.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
                    vev.setState(NSVisualEffectState::Active);
                    let mask = NSAutoresizingMaskOptions::ViewWidthSizable
                        | NSAutoresizingMaskOptions::ViewHeightSizable;
                    vev.setAutoresizingMask(mask);
                    view.setAutoresizingMask(mask);
                    view.removeFromSuperview();
                    panel.setContentView(Some(&vev));
                    vev.addSubview(view);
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
        require_main_thread("set_dock_thickness")?;
        let view = self.view.as_deref()?;
        let panel = self.panel.as_deref()?;
        let opts = self.dock_options.as_mut()?;
        opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
        let updated = opts.clone();
        let (edge, clamped_px, output) =
            (updated.edge, updated.thickness_px, updated.output.clone());
        with_view(view, |q| q.dock = Some(updated));
        let mtm = view.mtm();
        let s = view_scale(view);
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
            view.setFrameSize(NSSize::new(fw, fh));
            Some((
                (fw * s).round().max(1.0) as u32,
                (fh * s).round().max(1.0) as u32,
            ))
        })
    }

    pub(super) fn wake(&self) -> Arc<MacWake> {
        Arc::clone(&self.wake)
    }

    pub(super) fn set_event_waker(&mut self, waker: Option<super::MainThreadWaker>) {
        if let Some(waker) = &waker {
            self.pump_waker_token = Some(self.wake.set_pump_waker(waker.clone()));
        } else if let Some(tok) = self.pump_waker_token.take() {
            self.wake.clear_pump_waker(tok);
        }
        if let Some(view) = self.view.as_deref() {
            let new_id = waker
                .as_ref()
                .and_then(|w| w.mac_pump_shared())
                .map(|p| p.id());
            let changed = with_view(view, |q| {
                let prev_id = q
                    .event_waker
                    .as_ref()
                    .and_then(|w| w.mac_pump_shared())
                    .map(|p| p.id());
                if prev_id == new_id {
                    return None;
                }
                Some(std::mem::replace(&mut q.event_waker, waker.clone()))
            })
            .flatten();
            if let Some(prev) = changed {
                if let Some(prev_waker) = prev {
                    sync_pump_occlusion_for_waker(&prev_waker);
                }
                if let Some(new_waker) = &waker {
                    sync_pump_occlusion_for_waker(new_waker);
                }
            }
        }
    }

    pub(super) fn scale_factor(&self) -> f64 {
        if require_main_thread("scale_factor").is_none() {
            return 1.0;
        }
        let Some(view) = self.view.as_deref() else {
            return 1.0;
        };
        view_scale(view)
    }

    pub(super) fn set_scale(&mut self, scale: f64) {
        if require_main_thread("set_scale").is_none() {
            return;
        }
        let Some(view) = self.view.as_deref() else {
            return;
        };
        if scale.is_finite() && scale > 0.0 {
            let clamped = scale.clamp(0.25, 8.0);
            with_view(view, |q| q.scale.set_manual_scale(clamped));
            sync_view_layer_geometry(view, clamped, None);
        }
    }

    pub(super) fn set_host_scale_override(&mut self, scale: Option<f64>) {
        if require_main_thread("set_host_scale_override").is_some()
            && let Some(view) = self.view.as_deref()
            && let Some(effective) = with_view(view, |q| q.scale.set_host_override(scale))
        {
            sync_view_layer_geometry(view, effective, None);
        }
    }

    pub(super) fn sync_configured_size(&mut self, w: u32, h: u32) {
        if require_main_thread("sync_configured_size").is_none() {
            return;
        }
        let scale = self.scale_factor().max(1.0);
        if let Some(view) = self.view.as_deref() {
            sync_view_layer_geometry(view, scale, Some((w.max(1), h.max(1))));
        }
    }

    pub(super) fn last_input_stamp(&self) -> (u32, u32) {
        (
            0,
            self.view
                .as_deref()
                .and_then(|v| with_view(v, |q| q.last_input_ms))
                .unwrap_or(0),
        )
    }

    pub(super) fn refresh_hz(&self) -> f64 {
        let Some(mtm) = require_main_thread("refresh_hz") else {
            return 60.0;
        };
        autoreleasepool(|_| {
            let scr = self
                .panel
                .as_deref()
                .and_then(|p| p.screen())
                .or_else(|| {
                    self.view
                        .as_deref()
                        .and_then(|v| v.window())
                        .and_then(|w| w.screen())
                })
                .or_else(|| NSScreen::mainScreen(mtm));
            query_screen_refresh_hz(scr.as_deref())
        })
    }

    pub(super) fn initial_size(&self) -> (u32, u32) {
        if require_main_thread("initial_size").is_none() {
            return (1, 1);
        }
        let Some(view) = self.view.as_deref() else {
            return (1, 1);
        };
        let r = view.bounds();
        let s = self.scale_factor();
        (
            (r.size.width * s).round().max(1.0) as u32,
            (r.size.height * s).round().max(1.0) as u32,
        )
    }

    pub(super) fn set_title(&mut self, title: &str) {
        if require_main_thread("set_title").is_none() {
            return;
        }
        let Some(panel) = self.panel.as_deref() else {
            return;
        };
        autoreleasepool(|_| {
            let s = NSString::from_str(title);
            panel.setTitle(&s);
        });
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        if require_main_thread("set_visible").is_none() {
            return;
        }
        if let Some(panel) = self.panel.as_deref() {
            if visible {
                panel.orderFront(None);
            } else {
                panel.orderOut(None);
            }
        } else if let Some(view) = self.view.as_deref() {
            view.setHidden(!visible);
        }
    }

    pub(super) fn focus(&mut self) -> bool {
        if require_main_thread("focus").is_none() {
            return false;
        }
        let Some(panel) = self.panel.as_deref() else {
            return false;
        };
        panel.makeKeyAndOrderFront(None);
        true
    }

    /// Returns the work area in cross-platform top-left logical coordinates.
    pub(super) fn work_area(&self) -> Option<(i32, i32, u32, u32)> {
        let mtm = require_main_thread("work_area")?;
        autoreleasepool(|_| {
            let scr = self
                .panel
                .as_deref()
                .and_then(|p| p.screen())
                .or_else(|| {
                    self.view
                        .as_deref()
                        .and_then(|v| v.window())
                        .and_then(|w| w.screen())
                })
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
        let hosted = self.parent.is_some();
        if hosted {
            let out_of_process = autoreleasepool(|_| {
                let mtm = MainThreadMarker::new();
                if let Some(view) = mtm.and_then(|_| self.view.as_deref()) {
                    let detected = detect_out_of_process_for_view(view, hosted);
                    let _ = with_view(view, |q| {
                        q.is_out_of_process = detected;
                    });
                    return detected;
                }
                let activation_policy_prohibited = mtm.is_some_and(|mtm| {
                    NSApplication::sharedApplication(mtm).activationPolicy()
                        == NSApplicationActivationPolicy::Prohibited
                });
                let process_name = NSProcessInfo::processInfo().processName().to_string();
                is_out_of_process_macos_host(
                    hosted,
                    activation_policy_prohibited,
                    None,
                    Some(process_name.as_str()),
                    &NSBundle::mainBundle().bundlePath().to_string(),
                )
            });
            if out_of_process {
                return crate::WindowCaps {
                    windows: false,
                    transient: false,
                    positioning: false,
                    backdrop: crate::Backdrop::Opaque,
                };
            }
        }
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
        let Some(mtm) = require_main_thread("open_top_level") else {
            return Err(WindowError::WindowCreateFailed);
        };
        let Some(self_view) = self.view.as_deref() else {
            return Err(WindowError::WindowCreateFailed);
        };
        autoreleasepool(|_| {
            let caps = self.window_caps();
            if !caps.windows {
                return Err(WindowError::WindowCreateFailed);
            }
            let granted = crate::Backdrop::grant(req.backdrop, caps);
            let sh = primary_screen_height(mtm);
            let wa = self.work_area().unwrap_or((
                0,
                0,
                crate::FALLBACK_WORK_AREA.0,
                crate::FALLBACK_WORK_AREA.1,
            ));
            let editor = if let Some(win) = self_view.window() {
                let rect = self_view.bounds();
                let origin = self_view.convertPoint_toView(
                    NSPoint::new(rect.origin.x, rect.origin.y + rect.size.height),
                    None,
                );
                let pt = win.convertPointToScreen(origin);
                macos_screen_rect_to_top_left((pt.x, pt.y, rect.size.width, rect.size.height), sh)
            } else {
                wa
            };
            let (lx, ly, lw, lh) = req.popup_rect(editor, wa);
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
            panel.setHidesOnDeactivate(false);
            panel.setWorksWhenModal(true);
            let panel: Retained<NSWindow> = Retained::into_super(panel);
            panel.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenAuxiliary);
            let scale = query_scale(self_view);
            let view_rect = NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(f64::from(lw), f64::from(lh)),
            );
            let view = alloc_custom_view(view_cls, view_rect, mtm)
                .ok_or(WindowError::WindowCreateFailed)?;
            setup_view(&view, scale, self.family, false);
            panel.setContentMinSize(NSSize::new(
                f64::from(req.min_size.0.max(1)),
                f64::from(req.min_size.1.max(1)),
            ));
            let mut child = Self::from_parts(view, self.family, AppKitPlacement::Floating(panel));
            if let (Some(parent_win), Some(child_panel)) =
                (self_view.window(), child.panel.as_deref())
            {
                // SAFETY: both `parent_win` and `child_panel` are live main-thread `NSWindow`s.
                unsafe {
                    parent_win.addChildWindow_ordered(child_panel, NSWindowOrderingMode::Above)
                };
            }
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
        let view = self.view.as_ref()?;
        Some(RawSurfaceHandle::Metal {
            ns_view: Retained::as_ptr(view) as usize,
        })
    }

    pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        let Some(view) = self.view.as_deref() else {
            return;
        };
        let hosted = self.parent.is_some();
        with_view(view, |q| {
            if q.field_claim != claims.field {
                q.ime_shadow.clear();
            }
            q.field_claim = claims.field;
            q.keys.set(claims, hosted);
        });
    }

    pub(super) fn set_keyboard_focus(&mut self, focused: bool) -> bool {
        if require_main_thread("set_keyboard_focus").is_none() {
            return false;
        }
        let Some(view) = self.view.as_deref() else {
            return false;
        };
        let view_is_first_responder = |win: &NSWindow, view: &NSView| -> bool {
            win.firstResponder().is_some_and(|fr| {
                std::ptr::eq(
                    Retained::as_ptr(&fr).cast::<AnyObject>(),
                    std::ptr::from_ref(view).cast::<AnyObject>(),
                )
            })
        };
        let Some(win) = view.window() else {
            if !focused {
                with_view(view, |q| {
                    let _ = q.reset_input(ResetReason::FocusLost);
                });
            }
            return false;
        };
        if focused {
            win.makeFirstResponder(Some(view)) && view_is_first_responder(&win, view)
        } else {
            // SAFETY: `view` is a live main-thread `NSView`; `superview()` returns a retained
            // reference to its current live superview (avoiding stale raw host view pointers).
            let resigned = if let Some(superview) = unsafe { view.superview() } {
                win.makeFirstResponder(Some(&superview)) || win.makeFirstResponder(None)
            } else {
                win.makeFirstResponder(None)
            };
            let still_focused = !resigned && view_is_first_responder(&win, view);
            if !still_focused {
                with_view(view, |q| {
                    let _ = q.reset_input(ResetReason::FocusLost);
                });
            }
            still_focused
        }
    }

    pub(super) fn clipboard_get(&self) -> Option<String> {
        require_main_thread("clipboard_get")?;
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

    pub(super) fn clipboard_image_get(&self, max_bytes: usize) -> morf_core::ClipboardImageOutcome {
        use morf_core::{ClipboardImage, ClipboardImageOutcome};
        const MAX_ATTEMPTS: usize = 3;

        if require_main_thread("clipboard_image_get").is_none() {
            return ClipboardImageOutcome::Failed("AppKit clipboard requires main thread".into());
        }
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            let png_ty = NSString::from_str("public.png");
            let tiff_ty = NSString::from_str("public.tiff");

            for _attempt in 0..MAX_ATTEMPTS {
                let change_before = pb.changeCount();
                let has_any_types = pb.types().is_some_and(|t| !t.is_empty());
                if !has_any_types {
                    if pb.changeCount() != change_before {
                        continue;
                    }
                    return ClipboardImageOutcome::Empty;
                }

                let mut candidate: Option<ClipboardImageOutcome> = None;
                for (ty, is_png) in [(&png_ty, true), (&tiff_ty, false)] {
                    if let Some(data) = pb.dataForType(ty) {
                        let len = data.len();
                        if len == 0 {
                            continue;
                        }
                        if len > max_bytes {
                            candidate = Some(ClipboardImageOutcome::Oversized {
                                limit_bytes: max_bytes,
                            });
                            break;
                        }
                        let bytes = data.to_vec();
                        candidate = Some(ClipboardImageOutcome::Image(if is_png {
                            ClipboardImage::Png(bytes)
                        } else {
                            ClipboardImage::Tiff(bytes)
                        }));
                        break;
                    }
                }

                // Re-verify `changeCount` after reading/copying so a mid-read pasteboard mutation
                // cannot return torn or mismatched data; retry up to `MAX_ATTEMPTS`.
                if pb.changeCount() != change_before {
                    continue;
                }
                return candidate.unwrap_or(ClipboardImageOutcome::Unsupported);
            }
            ClipboardImageOutcome::Failed(
                "macOS pasteboard changed concurrently during image read".into(),
            )
        })
    }

    pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
        if require_main_thread("clipboard_set").is_none() {
            return false;
        }
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            let ns_str = NSString::from_str(text);
            let ns_ty = NSString::from_str("public.utf8-plain-text");
            let _ = pb.clearContents();
            pb.setString_forType(&ns_str, &ns_ty)
        })
    }

    pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        let Some(mtm) = require_main_thread("wait_events_timeout") else {
            return false;
        };
        if self.standalone {
            return autoreleasepool(|_| {
                let app = NSApplication::sharedApplication(mtm);
                if !self.launched_app {
                    self.launched_app = true;
                    app.finishLaunching();
                    #[allow(deprecated)]
                    app.activateIgnoringOtherApps(true);
                }
                let has_queued = VIEWS.with_borrow(|views| {
                    views
                        .values()
                        .filter_map(|q| q.try_borrow().ok())
                        .any(|q| q.family == self.family && !q.events.is_empty())
                });
                let until = if has_queued {
                    NSDate::distantPast()
                } else if let Some(ms) = timeout_ms {
                    NSDate::dateWithTimeIntervalSinceNow(f64::from(ms) / 1000.0)
                } else {
                    NSDate::distantFuture()
                };
                let mut got_event = has_queued;
                // SAFETY: `NSDefaultRunLoopMode` is an immutable system Foundation constant.
                let mode = unsafe { NSDefaultRunLoopMode };
                if let Some(ev) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&until),
                    mode,
                    true,
                ) {
                    app.sendEvent(&ev);
                    got_event = true;
                }
                let past = NSDate::distantPast();
                while let Some(ev) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&past),
                    mode,
                    true,
                ) {
                    app.sendEvent(&ev);
                    got_event = true;
                }
                app.updateWindows();
                got_event
            });
        }
        if VIEWS.with_borrow(|views| {
            views
                .values()
                .filter_map(|q| q.try_borrow().ok())
                .any(|q| q.family == self.family && !q.events.is_empty())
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
        if require_main_thread("poll_events").is_none() {
            return;
        }
        if let Some(view) = self.view.as_deref() {
            with_view(view, |q| q.events.drain_into(out));
        }
    }

    pub(super) fn access_requested(&self) -> bool {
        self.view
            .as_deref()
            .and_then(|v| with_view_access(v, |a| a.requested))
            .unwrap_or(false)
    }

    pub(super) fn set_access_nodes(&mut self, nodes: Vec<crate::AccessNode>) {
        if let Some(view) = self.view.as_deref() {
            super::macos_access::set_nodes(view, nodes);
        }
    }

    pub(super) fn set_ime_cursor_rect(&mut self, rect: Option<crate::LogicalRect>) {
        if require_main_thread("set_ime_cursor_rect").is_none() {
            return;
        }
        let Some(view) = self.view.as_deref() else {
            return;
        };
        with_view(view, |q| {
            q.ime_rect = rect;
            if rect.is_none() {
                q.ime_shadow.clear();
                if !q.marked_text.is_empty() {
                    q.marked_text.clear();
                    q.events.push_ime(NativeImeEvent::Clear);
                }
            }
        });
        if let Some(ic) = view.inputContext() {
            if rect.is_none() {
                ic.discardMarkedText();
            }
            ic.invalidateCharacterCoordinates();
        }
    }

    #[allow(dead_code)]
    pub(super) fn present_rgba8(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), WindowError> {
        self.present_rgba8_damage_with_alpha(
            width,
            height,
            rgba,
            super::CpuAlphaMode::Straight,
            None,
        )
    }

    pub(super) fn present_rgba8_damage_with_alpha(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        alpha: super::CpuAlphaMode,
        damage: Option<&[[u32; 4]]>,
    ) -> Result<(), WindowError> {
        if matches!(
            super::normalize_cpu_damage(width, height, damage),
            super::CpuDamagePlan::Empty
        ) {
            return Ok(());
        }
        self.present_rgba8_with_alpha(width, height, rgba, alpha)
    }

    pub(super) fn present_rgba8_with_alpha(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        alpha: super::CpuAlphaMode,
    ) -> Result<(), WindowError> {
        if require_main_thread("present_rgba8").is_none() {
            return Err(WindowError::PresentFailed);
        }
        autoreleasepool(|_| {
            // SAFETY: `kCGColorSpaceSRGB` is an immutable CoreGraphics CFStringRef;
            // `CGColorSpaceCreateWithName` (and fallback `CGColorSpaceCreateDeviceRGB`) returns an
            // owned `CGColorSpaceRef` released below.
            let cs = unsafe {
                let srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
                if !srgb.is_null() {
                    srgb
                } else {
                    CGColorSpaceCreateDeviceRGB()
                }
            };
            if cs.is_null() {
                return Err(WindowError::PresentFailed);
            }
            let owned = super::rgba8_to_premul_rgba8(rgba, alpha).into_boxed_slice();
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
            // SAFETY: `cs` and `provider` are valid CoreGraphics objects matching RGBA8
            // `kCGImageAlphaPremultipliedLast` (`CG_IMAGE_ALPHA_PREMULTIPLIED_LAST == 1`).
            let cg_image = unsafe {
                CGImageCreate(
                    width as usize,
                    height as usize,
                    8,
                    32,
                    (width as usize) * 4,
                    cs,
                    super::CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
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
            let res = if let Some(view) = self.view.as_deref() {
                let scale = view_scale(view);
                let bounds = view.bounds();
                let _tx = DisableActionsTransaction::begin();
                let root_layer = view.layer().unwrap_or_else(|| {
                    view.setWantsLayer(true);
                    view.layer().unwrap_or_else(|| {
                        let backing = CALayer::layer();
                        backing.setAutoresizingMask(
                            CAAutoresizingMask::LayerWidthSizable
                                | CAAutoresizingMask::LayerHeightSizable,
                        );
                        backing.setMasksToBounds(true);
                        // SAFETY: `kCAGravityTopLeft` is an immutable QuartzCore constant.
                        unsafe { backing.setContentsGravity(objc2_quartz_core::kCAGravityTopLeft) };
                        view.setLayer(Some(&backing));
                        backing
                    })
                });
                let lf = root_layer.frame();
                if should_sync_layer_frame(
                    (lf.origin.x, lf.origin.y),
                    (lf.size.width, lf.size.height),
                    (bounds.origin.x, bounds.origin.y),
                    (bounds.size.width, bounds.size.height),
                ) {
                    root_layer.setFrame(bounds);
                }
                if should_sync_layer_scale(root_layer.contentsScale(), scale) {
                    root_layer.setContentsScale(scale);
                }
                // Apple Core Animation invariant: assigning a `CGImageRef` directly to
                // `CAMetalLayer.contents` can be ignored by Core Animation. When `view.layer()` is
                // a `CAMetalLayer` (from `makeBackingLayer`), composite CPU fallback frames onto a
                // dedicated plain `CALayer` sublayer (`morf.cpu_fallback`) inside this disabled-
                // actions `CATransaction` so the view stays layer-backed without thrashing
                // `wantsLayer`, remains immune to host `setNeedsDisplay:YES`, and stays crisp at
                // Retina scale.
                let target_layer = if root_layer.isKindOfClass(CAMetalLayer::class()) {
                    let sub = find_cpu_fallback_sublayer(&root_layer).unwrap_or_else(|| {
                        let cpu = CALayer::layer();
                        let name = NSString::from_str(CPU_FALLBACK_LAYER_NAME);
                        cpu.setName(Some(&name));
                        cpu.setAutoresizingMask(
                            CAAutoresizingMask::LayerWidthSizable
                                | CAAutoresizingMask::LayerHeightSizable,
                        );
                        cpu.setMasksToBounds(true);
                        // SAFETY: `kCAGravityTopLeft` is an immutable QuartzCore constant.
                        unsafe { cpu.setContentsGravity(objc2_quartz_core::kCAGravityTopLeft) };
                        root_layer.addSublayer(&cpu);
                        cpu
                    });
                    let rb = root_layer.bounds();
                    let sf = sub.frame();
                    if should_sync_layer_frame(
                        (sf.origin.x, sf.origin.y),
                        (sf.size.width, sf.size.height),
                        (rb.origin.x, rb.origin.y),
                        (rb.size.width, rb.size.height),
                    ) {
                        sub.setFrame(rb);
                    }
                    if should_sync_layer_scale(sub.contentsScale(), scale) {
                        sub.setContentsScale(scale);
                    }
                    sub
                } else {
                    root_layer
                };
                // SAFETY: `CGImageRef` is toll-free bridged to `id` (`AnyObject`) for `CALayer.contents`;
                // `CALayer` retains the image on assignment. Do NOT call `setNeedsDisplay` afterward,
                // which tells Core Animation to discard directly assigned `.contents`.
                unsafe {
                    let img_obj = &*cg_image.cast::<AnyObject>();
                    target_layer.setContents(Some(img_obj));
                }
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

    pub(super) fn set_resize_limits(&mut self, limits: super::WindowResizeLimits) {
        if require_main_thread("set_resize_limits").is_none() {
            return;
        }
        let Some(panel) = self.panel.as_deref() else {
            return;
        };
        if !self.resizable {
            let (lw, lh) = self.content_logical_size();
            let sz = NSSize::new(f64::from(lw.max(1)), f64::from(lh.max(1)));
            panel.setContentMinSize(sz);
            panel.setContentMaxSize(sz);
            return;
        }
        if let Some((min_w, min_h)) = limits.min_size {
            panel.setContentMinSize(NSSize::new(
                f64::from(min_w.max(1)),
                f64::from(min_h.max(1)),
            ));
        } else {
            panel.setContentMinSize(NSSize::new(1.0, 1.0));
        }
        if let Some((max_w, max_h)) = limits.max_size {
            let mw = if max_w == 0 || max_w == u32::MAX {
                f64::from(f32::MAX)
            } else {
                f64::from(max_w)
            };
            let mh = if max_h == 0 || max_h == u32::MAX {
                f64::from(f32::MAX)
            } else {
                f64::from(max_h)
            };
            panel.setContentMaxSize(NSSize::new(mw, mh));
        } else {
            panel.setContentMaxSize(NSSize::new(f64::from(f32::MAX), f64::from(f32::MAX)));
        }
        if let Some((aw, ah)) = limits.aspect_ratio
            && aw > 0
            && ah > 0
        {
            panel.setContentAspectRatio(NSSize::new(f64::from(aw), f64::from(ah)));
        }
        if let Some((iw, ih)) = limits.size_increment
            && (iw > 0 || ih > 0)
        {
            panel.setContentResizeIncrements(NSSize::new(
                f64::from(iw.max(1)),
                f64::from(ih.max(1)),
            ));
        }
    }

    pub(super) fn content_logical_size(&self) -> (u32, u32) {
        if require_main_thread("content_logical_size").is_none() {
            return (1, 1);
        }
        let Some(view) = self.view.as_deref() else {
            return (1, 1);
        };
        let sz = view.bounds().size;
        (
            sz.width.round().max(1.0) as u32,
            sz.height.round().max(1.0) as u32,
        )
    }

    pub(super) fn center_child(&mut self, child_logical_size: (u32, u32)) {
        if require_main_thread("center_child").is_none() {
            return;
        }
        let Some(view) = self.view.as_deref() else {
            return;
        };
        let subviews = view.subviews();
        let Some(child) = subviews.iter().next() else {
            return;
        };
        let mask = NSAutoresizingMaskOptions::ViewMinXMargin
            | NSAutoresizingMaskOptions::ViewMaxXMargin
            | NSAutoresizingMaskOptions::ViewMinYMargin
            | NSAutoresizingMaskOptions::ViewMaxYMargin;
        child.setAutoresizingMask(mask);
        let bounds = view.bounds();
        let cw = f64::from(child_logical_size.0.max(1));
        let ch = f64::from(child_logical_size.1.max(1));
        let x = ((bounds.size.width - cw) * 0.5).max(0.0).floor();
        let y = ((bounds.size.height - ch) * 0.5).max(0.0).floor();
        let cur = child.frame();
        if (cur.origin.x - x).abs() > 0.5
            || (cur.origin.y - y).abs() > 0.5
            || (cur.size.width - cw).abs() > 0.5
            || (cur.size.height - ch).abs() > 0.5
        {
            child.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(cw, ch)));
        }
    }

    pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        if require_main_thread("set_min_size").is_none() {
            return;
        }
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
        if require_main_thread("resize").is_none() {
            return;
        }
        let scale = self.scale_factor().max(0.25);
        let size = NSSize::new(f64::from(w) / scale, f64::from(h) / scale);
        let _tx = DisableActionsTransaction::begin();
        if let Some(panel) = self.panel.as_deref() {
            panel.setContentSize(size);
        } else if let Some(view) = self.view.as_deref() {
            if view.frame().origin != NSPoint::ZERO {
                view.setFrameOrigin(NSPoint::ZERO);
            }
            view.setFrameSize(size);
        }
        if let Some(view) = self.view.as_deref() {
            sync_view_layer_geometry(view, scale, Some((w.max(1), h.max(1))));
        }
    }

    pub(super) fn set_cursor(&mut self, cursor: NativeCursor) {
        if require_main_thread("set_cursor").is_none() {
            return;
        }
        let Some(view) = self.view.as_deref() else {
            return;
        };
        let apply_now = with_view(view, |q| {
            q.cursor = cursor;
            should_apply_cursor_immediately(
                q.pointer_inside,
                q.drag_event.is_some() || !q.pointer_buttons_down.is_empty(),
            )
        })
        .unwrap_or(false);
        if apply_now {
            // Apply immediately while hovered or actively dragging (when AppKit suppresses
            // cursor-rect updates), without clobbering the host DAW's cursor when outside.
            appkit_cursor(cursor).set();
        }
        if let Some(window) = view.window() {
            window.invalidateCursorRectsForView(view);
        }
    }

    pub(super) fn start_outbound_drag(
        &mut self,
        proxy: &super::dnd_outbound::RawHandleProxy,
        ticket: matari_audio_drag_and_drop::StartTicket,
    ) -> Result<(), super::dnd_outbound::OutboundStartErr> {
        use super::dnd_outbound::OutboundStartErr;
        if require_main_thread("start_outbound_drag").is_none() {
            return Err(OutboundStartErr::Rejected(ticket.reject(
                std::io::Error::other("AppKit outbound drag must start on the main thread"),
            )));
        }
        let Some(view) = self.view.as_deref() else {
            return Err(OutboundStartErr::Rejected(
                ticket.reject(std::io::Error::other("AppKit window has been destroyed")),
            ));
        };
        let mtm = view.mtm();
        autoreleasepool(|_| {
            let ev = with_view(view, |q| {
                q.pointer_buttons_down.clear();
                q.drag_event.take()
            })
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
            with_view(view, |q| {
                q.drag_event = None;
                let (lx, ly) = q.last_pos;
                q.events.extend([
                    NativeEvent::PointerUp(NativeButton::Primary, lx, ly, NativeMods::default()),
                    NativeEvent::PointerLeave,
                ]);
            });
            self.wake.wake();
            result.map_err(|err| OutboundStartErr::Failed(format!("{err:?}")))
        })
    }

    pub(super) fn destroy(&mut self) {
        if self.destroyed {
            return;
        }
        self.destroyed = true;
        self.wake.detach();
        self.parent = None;
        let panel = self.panel.take();
        let effect_view = self.effect_view.take();
        let Some(view) = self.view.take() else {
            return;
        };
        let key = view_key(&view);
        if MainThreadMarker::new().is_none() {
            // Move AppKit view/panel/effect_view ownership onto the main queue so `Retained<NSWindow>`
            // and `Retained<NSView>` never release on a background thread (and avoid debug_assert in
            // `require_main_thread`).
            let teardown = MainThreadTeardown {
                key,
                view: Retained::into_raw(view),
                panel: panel.map(Retained::into_raw),
                effect_view: effect_view.map(Retained::into_raw),
            };
            // If the main runloop is unavailable (process teardown), deliberately leak the raw
            // pointers rather than releasing `NSWindow`/`NSView` off the AppKit main thread.
            let _ = dispatch_on_main(move || teardown.run());
            return;
        }
        teardown_appkit_on_main(key, view, panel, effect_view);
    }
}

impl Drop for AppKitWindow {
    fn drop(&mut self) {
        self.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_modifiers_changed_deduplicates_unchanged_flags() {
        let mut last = NativeMods::default();
        let shift = NativeMods {
            shift: true,
            ..NativeMods::default()
        };
        let shift_cmd = NativeMods {
            shift: true,
            meta: true,
            ..NativeMods::default()
        };
        assert_eq!(
            macos_modifiers_changed(&mut last, NativeMods::default()),
            None
        );
        assert_eq!(macos_modifiers_changed(&mut last, shift), Some(shift));
        // Duplicate flagsChanged (e.g. CapsLock toggle or second Shift key) emits nothing.
        assert_eq!(macos_modifiers_changed(&mut last, shift), None);
        assert_eq!(
            macos_modifiers_changed(&mut last, shift_cmd),
            Some(shift_cmd)
        );
        assert_eq!(
            macos_modifiers_changed(&mut last, NativeMods::default()),
            Some(NativeMods::default())
        );
    }

    #[test]
    fn dead_key_and_ime_gating_rules() {
        let none = NativeMods::default();
        let opt = NativeMods {
            alt: true,
            ..NativeMods::default()
        };
        let cmd = NativeMods {
            meta: true,
            ..NativeMods::default()
        };
        let ctrl = NativeMods {
            ctrl: true,
            ..NativeMods::default()
        };

        assert!(should_route_keydown_to_ime(
            crate::FieldClaim::Text,
            false,
            false,
            none
        ));
        assert!(should_route_keydown_to_ime(
            crate::FieldClaim::Text,
            false,
            false,
            opt
        ));
        assert!(!should_route_keydown_to_ime(
            crate::FieldClaim::Text,
            false,
            false,
            cmd
        ));
        assert!(!should_route_keydown_to_ime(
            crate::FieldClaim::Text,
            false,
            false,
            ctrl
        ));
        // Active marked text routes unmodified / Option keys to IME, but Cmd shortcuts still
        // bypass IME so host DAW shortcuts (`Cmd+S`, `Cmd+Q`) are never swallowed.
        assert!(should_route_keydown_to_ime(
            crate::FieldClaim::None,
            false,
            true,
            none
        ));
        assert!(!should_route_keydown_to_ime(
            crate::FieldClaim::None,
            false,
            true,
            cmd
        ));
        assert!(!should_route_keydown_to_ime(
            crate::FieldClaim::None,
            false,
            false,
            none
        ));

        // When marked text was active, Arrow/Space/Tab/Esc/Enter are consumed even if callbacks didn't mutate.
        for k in [
            NativeKey::Left,
            NativeKey::Right,
            NativeKey::Up,
            NativeKey::Down,
            NativeKey::Space,
            NativeKey::Tab,
            NativeKey::Escape,
            NativeKey::Enter,
        ] {
            assert!(ime_consumed_keydown_after_handle_event(
                true, false, false, false, false, false, k
            ));
            assert!(!ime_consumed_keydown_after_handle_event(
                false, false, false, false, false, false, k
            ));
        }
        assert!(ime_consumed_keydown_after_handle_event(
            false,
            true,
            true,
            false,
            false,
            false,
            NativeKey::Unknown(0)
        ));
        assert!(ime_consumed_keydown_after_handle_event(
            true,
            false,
            false,
            false,
            false,
            true,
            NativeKey::Char('a')
        ));
        // Press-and-hold / IME silent intercept: `handleEvent:` returned YES without `doCommandBySelector:`
        // or deferred single-ASCII `insertText:`.
        assert!(ime_consumed_keydown_after_handle_event(
            false,
            true,
            false,
            false,
            false,
            false,
            NativeKey::Left
        ));
        assert!(!ime_consumed_keydown_after_handle_event(
            false,
            true,
            false,
            false,
            true,
            false,
            NativeKey::Left
        ));
        assert!(!ime_consumed_keydown_after_handle_event(
            false,
            true,
            false,
            true,
            false,
            false,
            NativeKey::Char('a')
        ));
    }

    #[test]
    fn layer_scale_sync_and_middle_button_helpers() {
        assert!(should_sync_layer_scale(1.0, 2.0));
        assert!(should_sync_layer_scale(2.0, 1.0));
        assert!(!should_sync_layer_scale(2.0, 2.0));
        assert!(!should_sync_layer_scale(1.0, 0.0));
        assert!(!should_sync_layer_scale(1.0, f64::NAN));
        assert!(should_sync_layer_scale(f64::NAN, 2.0));

        assert_eq!(macos_other_button(0), None);
        assert_eq!(macos_other_button(1), None);
        assert_eq!(macos_other_button(2), Some(NativeButton::Middle));
        assert_eq!(macos_other_button(3), Some(NativeButton::Back));
        assert_eq!(macos_other_button(4), Some(NativeButton::Forward));
        assert_eq!(macos_other_button(5), None);

        assert!(!should_apply_cursor_immediately(false, false));
        assert!(should_apply_cursor_immediately(true, false));
        assert!(should_apply_cursor_immediately(false, true));
        assert!(should_apply_cursor_immediately(true, true));
    }
}
