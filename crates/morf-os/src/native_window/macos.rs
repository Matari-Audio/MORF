//! Native macOS AppKit / CoreGraphics window backend (typed `objc2` / `objc2-app-kit` / `objc2-foundation` / `objc2-quartz-core`).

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
    NSScreen, NSTrackingArea, NSTrackingAreaOptions, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowButton, NSWindowCollectionBehavior,
    NSWindowDelegate, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSDate, NSDefaultRunLoopMode, NSNotFound,
    NSNumber, NSPoint, NSRange, NSRangePointer, NSRect, NSSize, NSString, NSURL,
};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

type Ptr = *mut c_void;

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
    /// Set at most once for each window; an inactive pump ignores wakes.
    pump_waker: OnceLock<super::MainThreadWaker>,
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
            pump_waker: OnceLock::new(),
        }
    }

    pub(super) fn set_pump_waker(&self, waker: super::MainThreadWaker) {
        let _ = self.pump_waker.set(waker);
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
        if let Some(waker) = self.pump_waker.get() {
            waker.wake();
        }
    }

    /// Stops wakes when the window closes. The refs live on for handles that are still out there.
    fn detach(&self) {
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
            task();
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
        pump_drive_on_main(&guard);
    }
}

unsafe extern "C" fn pump_timer_callout(_timer: Ptr, info: Ptr) {
    if !info.is_null() {
        let p = info.cast::<MacPumpShared>();
        // SAFETY: `info` is a live `Arc<MacPumpShared>` retained by CoreFoundation for the
        // duration of the callback; retaining a local strong guard keeps `MacPumpShared` alive
        // even if `task.step()` drops the owning `MainThreadPump` and detaches the runloop timer.
        unsafe { Arc::increment_strong_count(p) };
        let guard = unsafe { Arc::from_raw(p) };
        pump_drive_on_main(&guard);
    }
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
        let next_fire = match step_res {
            super::MainThreadStep::Idle => FAR_FUTURE_CFA,
            super::MainThreadStep::After(dur) => unsafe {
                CFAbsoluteTimeGetCurrent() + dur.as_secs_f64().max(0.0)
            },
            super::MainThreadStep::Close => FAR_FUTURE_CFA,
        };
        if let Some(refs) = shared.refs.get() {
            unsafe { CFRunLoopTimerSetNextFireDate(refs.timer, next_fire) };
        }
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

    pub(super) fn set_next_fire(&self, after: Option<Duration>) {
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        let fire = after.map_or(FAR_FUTURE_CFA, |d| unsafe {
            CFAbsoluteTimeGetCurrent() + d.as_secs_f64().max(0.0)
        });
        if let Some(refs) = self.refs.get() {
            unsafe {
                CFRunLoopTimerSetNextFireDate(refs.timer, fire);
                CFRunLoopWakeUp(refs.rl);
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

/// macOS device-dependent modifier masks from `<IOKit/hidsystem/IOLLEvent.h>`.
const NX_DEVICELCTLKEYMASK: usize = 0x0001;
const NX_DEVICELSHIFTKEYMASK: usize = 0x0002;
const NX_DEVICERSHIFTKEYMASK: usize = 0x0004;
const NX_DEVICELCMDKEYMASK: usize = 0x0008;
const NX_DEVICERCMDKEYMASK: usize = 0x0010;
const NX_DEVICELALTKEYMASK: usize = 0x0020;
const NX_DEVICERALTKEYMASK: usize = 0x0040;
const NX_DEVICERCTLKEYMASK: usize = 0x2000;

/// Device-independent `NSEventModifierFlags` bit masks.
const NS_MOD_SHIFT_MASK: usize = 1 << 17;
const NS_MOD_CONTROL_MASK: usize = 1 << 18;
const NS_MOD_OPTION_MASK: usize = 1 << 19;
const NS_MOD_COMMAND_MASK: usize = 1 << 20;

/// XKB keysyms emitted for stationary macOS modifier transitions (`0xFFE1..=0xFFEE`).
const XKB_SHIFT_L: u32 = 0xFFE1;
const XKB_SHIFT_R: u32 = 0xFFE2;
const XKB_CONTROL_L: u32 = 0xFFE3;
const XKB_CONTROL_R: u32 = 0xFFE4;
const XKB_ALT_L: u32 = 0xFFE9;
const XKB_ALT_R: u32 = 0xFFEA;
const XKB_SUPER_L: u32 = 0xFFEB;
const XKB_SUPER_R: u32 = 0xFFEC;

/// Stack-allocated list of `(xkb_keysym, pressed)` modifier transitions from one `flagsChanged:`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ModTransitions {
    items: [(u32, bool); 8],
    len: usize,
}

impl ModTransitions {
    #[inline]
    fn push(&mut self, keysym: u32, pressed: bool) {
        if self.len < self.items.len() {
            self.items[self.len] = (keysym, pressed);
            self.len += 1;
        }
    }

    #[inline]
    fn as_slice(&self) -> &[(u32, bool)] {
        &self.items[..self.len]
    }

    #[inline]
    const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Pure-Rust tracker for macOS `flagsChanged:` stationary modifier press/release transitions.
///
/// Tracks left/right Shift, Control, Option, and Command independently using macOS
/// device-dependent modifier bits, falling back to the left key when synthetic events supply
/// only generic device-independent flags, and ignoring CapsLock/Fn/NumPad-only toggles.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct MacModTracker {
    /// Bitmask of currently pressed L/R modifiers (`0..8`: LShift, RShift, LCtrl, RCtrl, LAlt, RAlt, LCmd, RCmd).
    pressed: u8,
}

impl MacModTracker {
    #[inline]
    const fn new() -> Self {
        Self { pressed: 0 }
    }

    #[inline]
    fn reset(&mut self) {
        self.pressed = 0;
    }

    /// Computes `(xkb_keysym, pressed)` transitions from `NSEvent::modifierFlags().0`.
    fn update(&mut self, raw_flags: usize) -> ModTransitions {
        const PAIRS: [(usize, usize, usize, u32, u32); 4] = [
            (
                NS_MOD_SHIFT_MASK,
                NX_DEVICELSHIFTKEYMASK,
                NX_DEVICERSHIFTKEYMASK,
                XKB_SHIFT_L,
                XKB_SHIFT_R,
            ),
            (
                NS_MOD_CONTROL_MASK,
                NX_DEVICELCTLKEYMASK,
                NX_DEVICERCTLKEYMASK,
                XKB_CONTROL_L,
                XKB_CONTROL_R,
            ),
            (
                NS_MOD_OPTION_MASK,
                NX_DEVICELALTKEYMASK,
                NX_DEVICERALTKEYMASK,
                XKB_ALT_L,
                XKB_ALT_R,
            ),
            (
                NS_MOD_COMMAND_MASK,
                NX_DEVICELCMDKEYMASK,
                NX_DEVICERCMDKEYMASK,
                XKB_SUPER_L,
                XKB_SUPER_R,
            ),
        ];

        let mut next: u8 = 0;
        for (i, &(generic_mask, left_mask, right_mask, _, _)) in PAIRS.iter().enumerate() {
            let generic_on = (raw_flags & generic_mask) != 0;
            let dev_left = (raw_flags & left_mask) != 0;
            let dev_right = (raw_flags & right_mask) != 0;
            let (left, right) = if dev_left || dev_right {
                (dev_left, dev_right)
            } else if generic_on {
                (true, false)
            } else {
                (false, false)
            };
            if left {
                next |= 1u8 << (i * 2);
            }
            if right {
                next |= 1u8 << (i * 2 + 1);
            }
        }

        let mut out = ModTransitions::default();
        let diff = self.pressed ^ next;
        if diff == 0 {
            return out;
        }
        self.pressed = next;
        for (i, &(_, _, _, left_sym, right_sym)) in PAIRS.iter().enumerate() {
            let l_bit = 1u8 << (i * 2);
            if (diff & l_bit) != 0 {
                out.push(left_sym, (next & l_bit) != 0);
            }
            let r_bit = 1u8 << (i * 2 + 1);
            if (diff & r_bit) != 0 {
                out.push(right_sym, (next & r_bit) != 0);
            }
        }
        out
    }
}

/// Returns `true` when `layer.contentsScale()` diverges from the target backing `scale`.
#[inline]
fn should_sync_layer_scale(layer_scale: f64, target_scale: f64) -> bool {
    target_scale.is_finite()
        && target_scale > 0.0
        && (!layer_scale.is_finite() || (layer_scale - target_scale).abs() > 1e-4)
}

/// Whether `keyDown:` should be routed through AppKit's `interpretKeyEvents:` for dead keys and IME.
#[inline]
const fn should_route_keydown_to_ime(
    field_claim: crate::FieldClaim,
    has_ime_rect: bool,
    has_marked_text: bool,
    mods: NativeMods,
) -> bool {
    if has_marked_text {
        return true;
    }
    (matches!(field_claim, crate::FieldClaim::Text) || has_ime_rect) && !mods.ctrl && !mods.meta
}

/// Whether a key pressed while IME preedit was active belongs to the candidate window and must not
/// leak as a raw `NativeEvent::KeyDown`.
#[inline]
const fn is_ime_candidate_control_key(key: NativeKey) -> bool {
    matches!(
        key,
        NativeKey::Left
            | NativeKey::Right
            | NativeKey::Up
            | NativeKey::Down
            | NativeKey::Space
            | NativeKey::Tab
            | NativeKey::Escape
            | NativeKey::Enter
    )
}

/// Whether `keyDown:` should be treated as consumed by IME after `interpretKeyEvents:`.
#[inline]
const fn ime_consumed_keydown(
    was_marked: bool,
    ime_handled: bool,
    has_marked_now: bool,
    key: NativeKey,
) -> bool {
    ime_handled || (was_marked && (is_ime_candidate_control_key(key) || has_marked_now))
}

/// Whether `set_cursor` should invoke `NSCursor::set()` immediately rather than relying solely on
/// `invalidateCursorRectsForView:` (only when the pointer is inside this view or a mouse drag
/// originating in this view is active, so an unfocused/outside view never clobbers the host cursor).
#[inline]
const fn should_apply_cursor_immediately(pointer_inside: bool, active_drag: bool) -> bool {
    pointer_inside || active_drag
}

pub(super) struct AppKitEventQueue {
    access: super::macos_access::ViewAccess,
    pub(super) events: NativeInputQueue,
    event_waker: Option<super::MainThreadWaker>,
    scale: f64,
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
    field_claim: crate::FieldClaim,
    mod_tracker: MacModTracker,
    ime_rect: Option<crate::LogicalRect>,
    marked_text: String,
    ime_handled_keydown: bool,
    dock: Option<crate::shell::DockOptions>,
    owned_panel: Option<*mut NSWindow>,
    observing_screen_params: bool,
    observing_window_resign_key: bool,
}

impl AppKitEventQueue {
    /// Applies a reasoned input reset. Returns `true` if `PointerCancel` was emitted.
    fn reset_input(&mut self, reason: ResetReason) -> bool {
        let mut cancelled = false;
        if reason.resets_keyboard() {
            self.keys.clear_held();
            self.mod_tracker.reset();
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
    static VIEWS: RefCell<HashMap<usize, AppKitEventQueue>> = RefCell::default();
}

#[inline]
fn view_key(view: &NSView) -> usize {
    std::ptr::from_ref(view) as usize
}

pub(super) fn with_view<T>(view: &NSView, f: impl FnOnce(&mut AppKitEventQueue) -> T) -> Option<T> {
    let (out, waker) = VIEWS
        .try_with(|views| {
            let mut map = views.borrow_mut();
            let q = map.get_mut(&view_key(view))?;
            let before = q.events.len();
            let res = f(q);
            let grew = q.events.len() > before;
            let wake = if grew { q.event_waker.clone() } else { None };
            Some((res, wake))
        })
        .ok()
        .flatten()?;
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
    // SAFETY: AppKit invokes the method with a live `NSView` receiver.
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
    // SAFETY: AppKit invokes the method with a live `NSView` receiver.
    let Some(view_ref) = (unsafe { view.as_ref() }) else {
        return view.cast_mut().cast();
    };
    let (hit, newly_requested) = super::macos_access::hit(view_ref, at);
    if newly_requested {
        wake_view(view_ref);
    }
    hit.map_or_else(|| view.cast_mut().cast(), Retained::autorelease_ptr)
}

extern "C-unwind" fn access_focused_imp(view: *const NSView, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: AppKit invokes the method with a live `NSView` receiver.
    let focused = unsafe { view.as_ref() }.and_then(super::macos_access::focused);
    focused.map_or_else(|| view.cast_mut().cast(), Retained::autorelease_ptr)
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
        q.events.push_file_drop(InboundDropEvent::Hover { x, y });
        NSDragOperation::Copy
    })
    .unwrap_or(NSDragOperation::None)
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
    // SAFETY: AppKit invokes `flagsChanged:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    let raw_flags = ev.modifierFlags().0;
    let mods = ns_mods(ev);
    let emitted = with_view(view, |q| {
        let transitions = q.mod_tracker.update(raw_flags);
        if transitions.is_empty() {
            return false;
        }
        for &(keysym, pressed) in transitions.as_slice() {
            let key = NativeKey::Unknown(keysym);
            if pressed {
                q.events.push(NativeEvent::KeyDown {
                    key,
                    code: None,
                    text: String::new(),
                    mods,
                    repeat: false,
                });
            } else {
                q.events.push(NativeEvent::KeyUp {
                    key,
                    code: None,
                    mods,
                });
            }
        }
        true
    })
    .unwrap_or(false);
    if emitted {
        record_event_time(view, ev);
    }
    // SAFETY: `view` is a subclass of `NSView`; forwarding `flagsChanged:` lets host DAWs observe modifier state.
    let _: () = unsafe { msg_send![super(view, NSView::class()), flagsChanged: ev] };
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
        q.pointer_inside = true;
        q.pointer_buttons_down.insert(NativeButton::Primary);
        q.drag_event = Some(ev.retain());
        q.last_pos = (x, y);
        q.events
            .push(NativeEvent::PointerDown(NativeButton::Primary, x, y, mods));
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
        q.pointer_buttons_down.remove(NativeButton::Primary);
        q.drag_event = None;
        q.last_pos = (x, y);
        q.events
            .push(NativeEvent::PointerUp(NativeButton::Primary, x, y, mods));
    });
}

extern "C-unwind" fn right_mouse_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `rightMouseDown:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.pointer_inside = true;
        q.pointer_buttons_down.insert(NativeButton::Secondary);
        q.events.push(NativeEvent::PointerDown(
            NativeButton::Secondary,
            x,
            y,
            mods,
        ));
    });
}

extern "C-unwind" fn right_mouse_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `rightMouseUp:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.pointer_buttons_down.remove(NativeButton::Secondary);
        q.events
            .push(NativeEvent::PointerUp(NativeButton::Secondary, x, y, mods));
    });
}

extern "C-unwind" fn other_mouse_down_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `otherMouseDown:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    let Some(btn) = macos_other_button(ev.buttonNumber()) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.pointer_inside = true;
        q.pointer_buttons_down.insert(btn);
        q.events.push(NativeEvent::PointerDown(btn, x, y, mods));
    });
}

extern "C-unwind" fn other_mouse_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `otherMouseUp:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    let Some(btn) = macos_other_button(ev.buttonNumber()) else {
        return;
    };
    record_event_time(view, ev);
    let (x, y) = ns_point_phys(view, ev.locationInWindow());
    let mods = ns_mods(ev);
    with_view(view, |q| {
        q.pointer_buttons_down.remove(btn);
        q.events.push(NativeEvent::PointerUp(btn, x, y, mods));
    });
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

/// A trackpad pinch zooms like Ctrl with the wheel, as Windows sends it by itself.
extern "C-unwind" fn magnify_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    /// Wheel steps in a pinch that doubles the size.
    const STEPS_PER_DOUBLING: f32 = 10.0;
    // SAFETY: AppKit invokes `magnifyWithEvent:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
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
    // SAFETY: AppKit invokes `resizeWithOldSuperviewSize:` with a live `NSView` subclass receiver.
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
    // SAFETY: AppKit invokes `setFrameSize:` with a live `NSView` subclass receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `view` is a subclass of `NSView`; forwarding `setFrameSize:` to `NSView` superclass.
    let _: () = unsafe { msg_send![super(view, NSView::class()), setFrameSize: size] };
    let s = view_scale(view);
    let (pw, ph) = (
        (size.width * s).round().max(1.0) as u32,
        (size.height * s).round().max(1.0) as u32,
    );
    with_view(view, |q| {
        q.last_phys_size = (pw, ph);
        q.events.push(NativeEvent::Resize(pw, ph));
    });
}

extern "C-unwind" fn backing_changed_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: AppKit invokes `viewDidChangeBackingProperties` with a live `NSView` subclass receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `view` is a subclass of `NSView`; forwarding `viewDidChangeBackingProperties` to superclass.
    let _: () = unsafe { msg_send![super(view, NSView::class()), viewDidChangeBackingProperties] };
    let scale = query_scale(view);
    let r = view.bounds();
    let (pw, ph) = (
        (r.size.width * scale).round().max(1.0) as u32,
        (r.size.height * scale).round().max(1.0) as u32,
    );
    let _ = with_view(view, |q| {
        if (q.scale - scale).abs() <= 1e-4 {
            return;
        }
        q.scale = scale;
        q.last_phys_size = (pw, ph);
        q.events.push(NativeEvent::ScaleChanged(scale));
        q.events.push(NativeEvent::Resize(pw, ph));
    });
    if let Some(layer) = view.layer()
        && should_sync_layer_scale(layer.contentsScale(), scale)
    {
        layer.setContentsScale(scale);
    }
}

extern "C-unwind" fn view_did_move_to_window_imp(view: *const NSView, _cmd: Sel) {
    // SAFETY: AppKit invokes `viewDidMoveToWindow` with a live `NSView` subclass receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    // SAFETY: `view` is a subclass of `NSView`; forwarding `viewDidMoveToWindow` to superclass.
    let _: () = unsafe { msg_send![super(view, NSView::class()), viewDidMoveToWindow] };
    unregister_window_resign_key_observer(view);
    let Some(win) = view.window() else {
        with_view(view, |q| {
            q.observing_window_resign_key = false;
            let _ = q.reset_input(ResetReason::Unmapped);
        });
        return;
    };
    let observing_resign = register_window_resign_key_observer(view, &win);
    let scale = query_scale(view);
    let r = view.bounds();
    let (pw, ph) = (
        (r.size.width * scale).round().max(1.0) as u32,
        (r.size.height * scale).round().max(1.0) as u32,
    );
    let _ = with_view(view, |q| {
        q.observing_window_resign_key = observing_resign;
        let sc = (q.scale - scale).abs() > 1e-4;
        if sc {
            q.scale = scale;
            q.events.push(NativeEvent::ScaleChanged(scale));
        }
        if sc || q.last_phys_size != (pw, ph) {
            q.last_phys_size = (pw, ph);
            q.events.push(NativeEvent::Resize(pw, ph));
        }
    });
    if let Some(layer) = view.layer()
        && should_sync_layer_scale(layer.contentsScale(), scale)
    {
        layer.setContentsScale(scale);
    }
    win.invalidateCursorRectsForView(view);
}

extern "C-unwind" fn screen_params_changed_imp(
    view: *const NSView,
    _cmd: Sel,
    _notif: *const AnyObject,
) {
    // SAFETY: `NSNotificationCenter` invokes selector on main thread while observer is registered.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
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
        let new_scale = scr.backingScaleFactor();
        let new_scale = if new_scale.is_finite() && new_scale > 0.0 {
            new_scale.clamp(0.25, 8.0)
        } else {
            1.0
        };
        let scale_changed = with_view(view, |q| {
            if (q.scale - new_scale).abs() <= 1e-4 {
                return false;
            }
            q.scale = new_scale;
            q.events.push(NativeEvent::ScaleChanged(new_scale));
            true
        })
        .unwrap_or(false);
        if scale_changed && let Some(layer) = view.layer() {
            layer.setContentsScale(new_scale);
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
    with_view(view, |q| {
        q.pointer_inside = true;
        q.events.push(NativeEvent::PointerEnter);
    });
    handle_mouse_moved(view, ev);
}

extern "C-unwind" fn mouse_exited_imp(view: *const NSView, _cmd: Sel, _ev: *const NSEvent) {
    // SAFETY: AppKit invokes `mouseExited:` with a live `NSView` receiver.
    let Some(view) = (unsafe { view.as_ref() }) else {
        return;
    };
    with_view(view, |q| {
        q.pointer_inside = false;
        q.events.push(NativeEvent::PointerLeave);
    });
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
    // SAFETY: AppKit invokes `windowDidResignKey:` with our live delegate `NSView`.
    if let Some(view) = unsafe { view.as_ref() } {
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
            q.events.push_file_drop(InboundDropEvent::Leave);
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
        let is_repeat = ev.r#type() == NSEventType::KeyDown && ev.isARepeat();
        let kept = with_view(view, |q| {
            q.keys.admit_key(key, &typed, mods, true, is_repeat)
        })
        .unwrap_or(false);
        if kept {
            record_event_time(view, ev);
            push_view_event(
                view,
                NativeEvent::KeyDown {
                    key,
                    code: crate::keys::physical_key_from_macos_keycode(code),
                    text: typed,
                    mods,
                    repeat: is_repeat,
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
    let (key, mods) = (macos_key_from_parts(code, &unmodified, &text), ns_mods(ev));
    // `NSEvent::isARepeat` is only valid on `NSEventType::KeyDown` (AppKit raises otherwise).
    let is_repeat = pressed && ev.r#type() == NSEventType::KeyDown && ev.isARepeat();
    if with_view(view, |q| {
        q.keys.admit_key(key, &text, mods, pressed, is_repeat)
    })
    .unwrap_or(true)
    {
        record_event_time(view, ev);
        return Some((
            key,
            crate::keys::physical_key_from_macos_keycode(code),
            text,
            mods,
            is_repeat,
        ));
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
    let raw_code = ev.keyCode();
    let unmodified = ns_event_chars_ignoring_mods(ev);
    let raw_text = ns_event_chars(ev);
    let raw_key = macos_key_from_parts(raw_code, &unmodified, &raw_text);
    let raw_mods = ns_mods(ev);
    let (route_to_ime, was_marked) = with_view(view, |q| {
        let marked = !q.marked_text.is_empty();
        let route =
            should_route_keydown_to_ime(q.field_claim, q.ime_rect.is_some(), marked, raw_mods);
        q.ime_handled_keydown = false;
        (route, marked)
    })
    .unwrap_or((false, false));

    let mut already_interpreted = false;
    // Route dead keys (`Unknown`) and active IME composition through `interpretKeyEvents:` BEFORE
    // `KeyGate` can reject `Unknown` or leak candidate-navigation keys (Arrow/Space/Tab/Esc/Enter).
    if route_to_ime && (was_marked || matches!(raw_key, NativeKey::Unknown(_))) {
        let arr = NSArray::from_slice(&[ev]);
        view.interpretKeyEvents(&arr);
        already_interpreted = true;
        let (handled, has_marked_now) = with_view(view, |q| {
            (
                std::mem::take(&mut q.ime_handled_keydown),
                !q.marked_text.is_empty(),
            )
        })
        .unwrap_or((false, false));
        if ime_consumed_keydown(was_marked, handled, has_marked_now, raw_key) {
            record_event_time(view, ev);
            return;
        }
    }

    let Some((key, code, text, mods, repeat)) = admit_key(view, ev, true) else {
        return;
    };
    if route_to_ime && !already_interpreted {
        with_view(view, |q| q.ime_handled_keydown = false);
        let arr = NSArray::from_slice(&[ev]);
        view.interpretKeyEvents(&arr);
        let (handled, has_marked_now) = with_view(view, |q| {
            (
                std::mem::take(&mut q.ime_handled_keydown),
                !q.marked_text.is_empty(),
            )
        })
        .unwrap_or((false, false));
        if ime_consumed_keydown(was_marked, handled, has_marked_now, key) {
            return;
        }
    }
    push_view_event(
        view,
        NativeEvent::KeyDown {
            key,
            code,
            text,
            mods,
            repeat,
        },
    );
}

extern "C-unwind" fn key_up_imp(view: *const NSView, _cmd: Sel, ev: *const NSEvent) {
    // SAFETY: AppKit invokes `keyUp:` with a live `NSView` receiver and `NSEvent`.
    let (Some(view), Some(ev)) = (unsafe { view.as_ref() }, unsafe { ev.as_ref() }) else {
        return;
    };
    if let Some((key, code, _, mods, _)) = admit_key(view, ev, false) {
        push_view_event(view, NativeEvent::KeyUp { key, code, mods });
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
    let text = filter_macos_event_chars(&ns_string_or_attributed_to_rust(unsafe {
        text_obj.as_ref()
    }));
    with_view(view, |q| {
        let was_marked = !q.marked_text.is_empty();
        q.marked_text.clear();
        if was_marked {
            q.events.push_ime(NativeImeEvent::Clear);
        }
        if !text.is_empty() && (was_marked || text.chars().count() > 1 || !text.is_ascii()) {
            q.events.push_ime(NativeImeEvent::Commit(text));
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
    // SAFETY: AppKit invokes `unmarkText` with a live `NSView` receiver.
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

extern "C-unwind" fn cancel_operation_imp(
    view: *const NSView,
    _cmd: Sel,
    _sender: *const AnyObject,
) {
    // SAFETY: AppKit invokes `cancelOperation:` with a live `NSView` receiver.
    if let Some(view) = unsafe { view.as_ref() } {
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
        unsafe {
            builder.add_method(
                sel!(acceptsFirstResponder),
                yes_imp as extern "C-unwind" fn(*const NSView, Sel) -> Bool,
            );
            builder.add_method(
                sel!(acceptsFirstMouse:),
                accepts_first_mouse_imp
                    as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent) -> Bool,
            );
            builder.add_method(
                sel!(accessibilityChildren),
                access_children_imp as extern "C-unwind" fn(*const NSView, Sel) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(accessibilityHitTest:),
                access_hit_test_imp
                    as extern "C-unwind" fn(*const NSView, Sel, NSPoint) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(accessibilityFocusedUIElement),
                access_focused_imp as extern "C-unwind" fn(*const NSView, Sel) -> *mut AnyObject,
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
                sel!(magnifyWithEvent:),
                magnify_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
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
                sel!(flagsChanged:),
                flags_changed_imp as extern "C-unwind" fn(*const NSView, Sel, *const NSEvent),
            );
            builder.add_method(
                sel!(resizeWithOldSuperviewSize:),
                resize_with_old_superview_size_imp
                    as extern "C-unwind" fn(*const NSView, Sel, NSSize),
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
                sel!(viewDidMoveToWindow),
                view_did_move_to_window_imp as extern "C-unwind" fn(*const NSView, Sel),
            );
            builder.add_method(
                sel!(morfScreenParamsChanged:),
                screen_params_changed_imp
                    as extern "C-unwind" fn(*const NSView, Sel, *const AnyObject),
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
                sel!(windowDidResignKey:),
                window_did_resign_key_imp
                    as extern "C-unwind" fn(*const NSView, Sel, *const AnyObject),
            );
            builder.add_method(
                sel!(morfWindowDidResignKey:),
                window_did_resign_key_imp
                    as extern "C-unwind" fn(*const NSView, Sel, *const AnyObject),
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
            builder.add_method(
                sel!(cancelOperation:),
                cancel_operation_imp as extern "C-unwind" fn(*const NSView, Sel, *const AnyObject),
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
            AppKitEventQueue {
                access: super::macos_access::ViewAccess::default(),
                events: NativeInputQueue::new(),
                event_waker: None,
                scale,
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
                field_claim: crate::FieldClaim::None,
                mod_tracker: MacModTracker::new(),
                ime_rect: None,
                marked_text: String::new(),
                ime_handled_keydown: false,
                dock: None,
                owned_panel: None,
                observing_screen_params: false,
                observing_window_resign_key: false,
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
        let (was_observing_screen, was_observing_resign) = VIEWS
            .try_with(|views| {
                views
                    .borrow_mut()
                    .remove(&key)
                    .map_or((false, false), |mut q| {
                        q.owned_panel = None;
                        q.drag_event = None;
                        q.event_waker = None;
                        (q.observing_screen_params, q.observing_window_resign_key)
                    })
            })
            .unwrap_or((false, false));
        if was_observing_screen {
            unregister_screen_params_observer(&view);
        }
        if was_observing_resign {
            unregister_window_resign_key_observer(&view);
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

#[derive(Debug)]
pub(super) struct AppKitWindow {
    view: Option<Retained<NSView>>,
    parent: Option<NonNull<NSView>>,
    panel: Option<Retained<NSWindow>>,
    family: usize,
    wake: Arc<MacWake>,
    dock_options: Option<crate::shell::DockOptions>,
    dock_reserved: bool,
    granted_backdrop: crate::Backdrop,
    effect_view: Option<Retained<NSVisualEffectView>>,
    standalone: bool,
    resizable: bool,
    launched_app: bool,
    destroyed: bool,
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
                let mut clamped = crate::shell::DockOptions::new(
                    opts.edge,
                    opts.thickness_px,
                    opts.output.clone(),
                );
                clamped.namespace = opts.namespace.clone();
                let view_cls =
                    ensure_view_class().ok_or(WindowError::LibraryUnavailable("AppKit"))?;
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
                // SAFETY: `Retained<NSWindow>` owns the panel lifetime; disable AppKit release-on-close.
                unsafe { win.setReleasedWhenClosed(false) };
                win.setDelegate(Some(view_as_window_delegate(&view)));
                win.setContentView(Some(&view));
                let observing = register_screen_params_observer(&view);
                let panel_ptr = Retained::as_ptr(&win) as *mut NSWindow;
                with_view(&view, |q| {
                    q.dock = Some(clamped.clone());
                    q.owned_panel = Some(panel_ptr);
                    q.observing_screen_params = observing;
                });
                let mut docked = Self {
                    view: Some(view),
                    parent: None,
                    panel: Some(win),
                    family,
                    wake: Arc::new(MacWake::current()),
                    dock_options: Some(clamped),
                    dock_reserved: false,
                    granted_backdrop: crate::Backdrop::Opaque,
                    effect_view: None,
                    standalone: false,
                    resizable: true,
                    launched_app: false,
                    destroyed: false,
                };
                let _ = docked.set_backdrop(options.backdrop);
                docked.set_title(title);
                docked.set_visible(true);
                return Ok(docked);
            }
            if parent == 0 && options.kind == super::TopLevelKind::Standalone {
                let app = NSApplication::sharedApplication(mtm);
                let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
                let view_cls =
                    ensure_view_class().ok_or(WindowError::LibraryUnavailable("AppKit"))?;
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
                let mut mask = NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable;
                if options.resizable {
                    mask |= NSWindowStyleMask::Resizable;
                }
                let win_rect = NSRect::new(NSPoint::new(fx, fy), NSSize::new(lw, lh));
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
                let view_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(lw, lh));
                let view = alloc_custom_view(view_cls, view_rect, mtm)
                    .ok_or(WindowError::WindowCreateFailed)?;
                let family = view_key(&view);
                setup_view(&view, scale, family, false);
                // SAFETY: `Retained<NSWindow>` owns the window lifetime; disable AppKit release-on-close.
                unsafe { win.setReleasedWhenClosed(false) };
                win.setDelegate(Some(view_as_window_delegate(&view)));
                win.setContentView(Some(&view));
                let mut standalone_win = Self {
                    view: Some(view),
                    parent: None,
                    panel: Some(win),
                    family,
                    wake: Arc::new(MacWake::current()),
                    dock_options: None,
                    dock_reserved: false,
                    granted_backdrop: crate::Backdrop::Opaque,
                    effect_view: None,
                    standalone: true,
                    resizable: options.resizable,
                    launched_app: false,
                    destroyed: false,
                };
                let _ = standalone_win.set_backdrop(options.backdrop);
                standalone_win.set_title(title);
                standalone_win.set_resize_limits(options.limits);
                let _ = standalone_win.focus();
                return Ok(standalone_win);
            }
            if parent == 0 {
                let view_cls =
                    ensure_view_class().ok_or(WindowError::LibraryUnavailable("AppKit"))?;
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
                let mask = NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::UtilityWindow;
                let win_rect = NSRect::new(NSPoint::new(fx, fy), NSSize::new(lw, lh));
                let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
                    NSPanel::alloc(mtm),
                    win_rect,
                    mask,
                    NSBackingStoreType::Buffered,
                    false,
                );
                panel.setFloatingPanel(true);
                panel.setHidesOnDeactivate(false);
                let win: Retained<NSWindow> = Retained::into_super(panel);
                let view_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(lw, lh));
                let view = alloc_custom_view(view_cls, view_rect, mtm)
                    .ok_or(WindowError::WindowCreateFailed)?;
                let family = view_key(&view);
                setup_view(&view, scale, family, false);
                // SAFETY: `Retained<NSWindow>` owns the panel lifetime; disable AppKit release-on-close.
                unsafe { win.setReleasedWhenClosed(false) };
                win.setDelegate(Some(view_as_window_delegate(&view)));
                win.setContentView(Some(&view));
                let mut floating = Self {
                    view: Some(view),
                    parent: None,
                    panel: Some(win),
                    family,
                    wake: Arc::new(MacWake::current()),
                    dock_options: None,
                    dock_reserved: false,
                    granted_backdrop: crate::Backdrop::Opaque,
                    effect_view: None,
                    standalone: false,
                    resizable: true,
                    launched_app: false,
                    destroyed: false,
                };
                let _ = floating.set_backdrop(options.backdrop);
                floating.set_title(title);
                let _ = floating.focus();
                return Ok(floating);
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
            setup_view(&view, scale, family, true);
            parent_view.addSubview(&view);
            Ok(Self {
                view: Some(view),
                parent: Some(parent_ptr),
                panel: None,
                family,
                wake: Arc::new(MacWake::current()),
                dock_options: None,
                dock_reserved: false,
                granted_backdrop: crate::Backdrop::Opaque,
                effect_view: None,
                standalone: false,
                resizable: true,
                launched_app: false,
                destroyed: false,
            })
        })
    }

    pub(super) fn granted_backdrop(&self) -> crate::Backdrop {
        self.granted_backdrop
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
        let mtm = view.mtm();
        autoreleasepool(|_| {
            if self.effect_view.take().is_some() {
                view.removeFromSuperview();
                panel.setContentView(Some(view));
            }
            if granted == crate::Backdrop::Opaque {
                panel.setOpaque(true);
                panel.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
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
            self.wake.set_pump_waker(waker.clone());
        }
        if let Some(view) = self.view.as_deref() {
            with_view(view, |q| q.event_waker = waker);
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
            with_view(view, |q| q.scale = clamped);
            if let Some(layer) = view.layer() {
                layer.setContentsScale(clamped);
            }
        }
    }

    pub(super) fn sync_configured_size(&mut self, w: u32, h: u32) {
        if require_main_thread("sync_configured_size").is_none() {
            return;
        }
        let scale = self.scale_factor().max(1.0);
        if let Some(layer) = self.view.as_deref().and_then(|v| v.layer()) {
            layer.setContentsScale(scale);
        }
        let _ = (w, h);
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
            panel.setHidesOnDeactivate(false);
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
            // SAFETY: `Retained<NSWindow>` owns the panel lifetime; disable AppKit release-on-close.
            unsafe { panel.setReleasedWhenClosed(false) };
            panel.setDelegate(Some(view_as_window_delegate(&view)));
            panel.setContentMinSize(NSSize::new(
                f64::from(req.min_size.0.max(1)),
                f64::from(req.min_size.1.max(1)),
            ));
            panel.setContentView(Some(&view));
            if let Some(parent_win) = self_view.window() {
                // SAFETY: both `parent_win` and `panel` are live main-thread `NSWindow`s.
                unsafe { parent_win.addChildWindow_ordered(&panel, NSWindowOrderingMode::Above) };
            }
            let mut child = Self {
                view: Some(view),
                parent: None,
                panel: Some(panel),
                family: self.family,
                wake: Arc::new(MacWake::current()),
                dock_options: None,
                dock_reserved: false,
                granted_backdrop: crate::Backdrop::Opaque,
                effect_view: None,
                standalone: false,
                resizable: true,
                launched_app: false,
                destroyed: false,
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
            if rect.is_none() && !q.marked_text.is_empty() {
                q.marked_text.clear();
                q.events.push_ime(NativeImeEvent::Clear);
            }
        });
        if let Some(ic) = view.inputContext() {
            if rect.is_none() {
                ic.discardMarkedText();
            }
            ic.invalidateCharacterCoordinates();
        }
    }

    pub(super) fn present_rgba8(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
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
            let res = if let Some(layer) = self.view.as_deref().and_then(|v| v.layer()) {
                // SAFETY: `CGImageRef` is toll-free bridged to `id` (`AnyObject`) for `CALayer.contents`;
                // `CALayer` retains the image on assignment. Do NOT call `setNeedsDisplay` afterward,
                // which tells Core Animation to discard directly assigned `.contents`.
                unsafe {
                    let img_obj = &*cg_image.cast::<AnyObject>();
                    layer.setContents(Some(img_obj));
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
        if let Some(panel) = self.panel.as_deref() {
            panel.setContentSize(size);
        } else if let Some(view) = self.view.as_deref() {
            if view.frame().origin != NSPoint::ZERO {
                view.setFrameOrigin(NSPoint::ZERO);
            }
            view.setFrameSize(size);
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
    fn mac_mod_tracker_tracks_independent_left_right_and_generic_fallback() {
        let mut t = MacModTracker::new();

        // Press Left Shift (device + generic bits).
        let ev = t.update(NS_MOD_SHIFT_MASK | NX_DEVICELSHIFTKEYMASK);
        assert_eq!(ev.as_slice(), &[(XKB_SHIFT_L, true)]);

        // Also press Right Shift while holding Left Shift.
        let ev = t.update(NS_MOD_SHIFT_MASK | NX_DEVICELSHIFTKEYMASK | NX_DEVICERSHIFTKEYMASK);
        assert_eq!(ev.as_slice(), &[(XKB_SHIFT_R, true)]);

        // Release Left Shift while Right Shift stays held.
        let ev = t.update(NS_MOD_SHIFT_MASK | NX_DEVICERSHIFTKEYMASK);
        assert_eq!(ev.as_slice(), &[(XKB_SHIFT_L, false)]);

        // CapsLock toggle while Right Shift held emits no transitions.
        let ev = t.update((1 << 16) | NS_MOD_SHIFT_MASK | NX_DEVICERSHIFTKEYMASK);
        assert!(ev.is_empty());

        // Release Right Shift (CapsLock still active) emits only Shift_R up.
        let ev = t.update(1 << 16);
        assert_eq!(ev.as_slice(), &[(XKB_SHIFT_R, false)]);

        // Synthetic generic-only Command + Option fall back to Left keysyms.
        let ev = t.update(NS_MOD_OPTION_MASK | NS_MOD_COMMAND_MASK);
        assert_eq!(ev.as_slice(), &[(XKB_ALT_L, true), (XKB_SUPER_L, true)]);

        // Release both.
        let ev = t.update(0);
        assert_eq!(ev.as_slice(), &[(XKB_ALT_L, false), (XKB_SUPER_L, false)]);

        // Control L/R and Command R device bits.
        let ev = t.update(
            NS_MOD_CONTROL_MASK | NX_DEVICERCTLKEYMASK | NS_MOD_COMMAND_MASK | NX_DEVICERCMDKEYMASK,
        );
        assert_eq!(ev.as_slice(), &[(XKB_CONTROL_R, true), (XKB_SUPER_R, true)]);

        t.reset();
        // After focus-loss reset, releasing to 0 emits nothing.
        assert!(t.update(0).is_empty());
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
        assert!(should_route_keydown_to_ime(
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
            assert!(ime_consumed_keydown(true, false, false, k));
            assert!(!ime_consumed_keydown(false, false, false, k));
        }
        assert!(ime_consumed_keydown(
            false,
            true,
            false,
            NativeKey::Unknown(0)
        ));
        assert!(ime_consumed_keydown(
            true,
            false,
            true,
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
