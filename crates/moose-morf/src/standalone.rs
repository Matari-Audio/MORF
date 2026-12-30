//! Standalone top-level window backend on top of `morf-os`.
//!
//! Implements [`moose_core::editor::StandaloneWindowHost`] using [`morf_os::NativeWindow`]
//! so `moose-standalone` drives native X11, Win32, and AppKit application windows without
//! `moose` depending on MORF.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::with_exposed_provenance_mut;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use moose_core::editor::{
    HostKeyModifiers, RawWindowHandle, StandaloneKeyCode, StandaloneKeyEvent,
    StandaloneResizeLimits, StandaloneWindowContext, StandaloneWindowEvent,
    StandaloneWindowHandler, StandaloneWindowHost, StandaloneWindowOptions,
};
use morf_os::{
    EmbeddedWakeOutcome, NativeEvent, NativeKey, NativeMods, NativeWindow, ParentWindow,
    PhysicalKey, RawSurfaceHandle, TopLevelKind, WindowOpenOptions, WindowResizeLimits,
};

/// Frame tick interval for the standalone outer loop (ms). OS events wake the loop immediately.
const STANDALONE_TICK_MS: u32 = 16;

thread_local! {
    /// Active standalone loop session on the UI thread, used by Windows' modal drag-resize wake
    /// callback (`WM_ENTERSIZEMOVE` -> `WM_SIZE` / modal timer) to pump live frames safely with
    /// zero `&mut` aliasing.
    static ACTIVE_STANDALONE_SESSION: RefCell<Option<Weak<StandaloneSession>>> =
        const { RefCell::new(None) };
}

struct ActiveSessionGuard;

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        ACTIVE_STANDALONE_SESSION.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

struct StandaloneSession {
    ctx: RefCell<MorfWindowContext>,
    handler: RefCell<Option<Box<dyn StandaloneWindowHandler>>>,
    running: Cell<bool>,
    events: RefCell<Vec<NativeEvent>>,
}

/// [`StandaloneWindowHost`] backed by `morf-os`'s [`NativeWindow`].
#[derive(Debug, Default, Clone, Copy)]
pub struct MorfStandaloneWindowHost;

/// Construct a boxed [`MorfStandaloneWindowHost`] for `moose-standalone`.
#[must_use]
pub fn standalone_window_host() -> Box<dyn StandaloneWindowHost> {
    Box::new(MorfStandaloneWindowHost)
}

impl StandaloneWindowHost for MorfStandaloneWindowHost {
    fn open_and_run(
        &self,
        options: StandaloneWindowOptions,
        build: Box<
            dyn FnOnce(&mut dyn StandaloneWindowContext) -> Box<dyn StandaloneWindowHandler>,
        >,
    ) -> Result<(), String> {
        let initial_logical = (options.size.0.max(1), options.size.1.max(1));
        let win_opts = WindowOpenOptions {
            kind: TopLevelKind::Standalone,
            resizable: options.resizable,
            maximizable: options.maximizable,
            limits: to_morf_limits(options.limits),
            ..WindowOpenOptions::default()
        };
        let mut win = open_standalone_window(
            initial_logical.0,
            initial_logical.1,
            &options.title,
            win_opts,
        )
        .map_err(|e| format!("failed to open standalone window: {e}"))?;

        // Preserve requested logical dimensions when the native backend immediately reports a
        // HiDPI backing scale (e.g. KDE Wayland 150%/200% `preferred_scale` during open).
        sync_standalone_logical_size(&mut win, initial_logical);
        let _ = win.ensure_standalone_host_surface_mapped();

        let initial_scale = win.scale_factor();
        let mut ctx = MorfWindowContext {
            win,
            logical_size: Cell::new(initial_logical),
            last_scale: Cell::new(initial_scale),
        };
        let handler = build(&mut ctx);
        let session = Rc::new(StandaloneSession {
            ctx: RefCell::new(ctx),
            handler: RefCell::new(Some(handler)),
            running: Cell::new(true),
            events: RefCell::new(Vec::with_capacity(32)),
        });

        let _session_guard = install_standalone_modal_wake(&session);

        while session.running.get() {
            let _ = session
                .ctx
                .borrow_mut()
                .win
                .wait_events_timeout(Some(STANDALONE_TICK_MS));
            // Pump thread-level OS messages with zero RefCell borrows held so Windows' modal
            // drag-resize loop (`DefWindowProcW`) can invoke our wake callback safely.
            NativeWindow::pump_standalone_os_messages();
            if session.running.get() {
                let _ = drive_standalone_tick(&session);
            }
        }

        // Detach the modal wake callback and drop the handler (and embedded plugin Editor)
        // before dropping the outer NativeWindow.
        session
            .ctx
            .borrow_mut()
            .win
            .set_embedded_wake_callback(None);
        drop(_session_guard);
        drop(session.handler.borrow_mut().take());
        drop(session);
        Ok(())
    }
}

fn install_standalone_modal_wake(session: &Rc<StandaloneSession>) -> ActiveSessionGuard {
    ACTIVE_STANDALONE_SESSION.with(|slot| {
        *slot.borrow_mut() = Some(Rc::downgrade(session));
    });
    let wake_cb: Arc<dyn Fn() -> EmbeddedWakeOutcome + Send + Sync> = Arc::new(|| {
        let active =
            ACTIVE_STANDALONE_SESSION.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
        match active {
            Some(s) if s.running.get() => drive_standalone_tick(&s),
            _ => EmbeddedWakeOutcome::Idle,
        }
    });
    session
        .ctx
        .borrow_mut()
        .win
        .set_embedded_wake_callback(Some(wake_cb));
    ActiveSessionGuard
}

/// Keeps a standalone window's backing buffer aligned with its tracked logical size when the
/// display scale factor changes (preventing `1/scale` shrinking on HiDPI Wayland compositors).
fn sync_standalone_logical_size(win: &mut NativeWindow, logical: (u32, u32)) {
    let target = (logical.0.max(1), logical.1.max(1));
    if win.content_logical_size() != target {
        win.resize_logical(target.0, target.1);
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn physical_to_logical(pw: u32, ph: u32, scale: f64) -> (u32, u32) {
    if scale.is_finite() && scale > 0.0 {
        (
            (f64::from(pw.max(1)) / scale).round().max(1.0) as u32,
            (f64::from(ph.max(1)) / scale).round().max(1.0) as u32,
        )
    } else {
        (pw.max(1), ph.max(1))
    }
}

fn drive_standalone_tick(session: &StandaloneSession) -> EmbeddedWakeOutcome {
    let Ok(mut handler_slot) = session.handler.try_borrow_mut() else {
        return EmbeddedWakeOutcome::Reentrant;
    };
    let Some(handler) = handler_slot.as_deref_mut() else {
        return EmbeddedWakeOutcome::Idle;
    };
    let Ok(mut ctx) = session.ctx.try_borrow_mut() else {
        return EmbeddedWakeOutcome::Reentrant;
    };
    let Ok(mut events) = session.events.try_borrow_mut() else {
        return EmbeddedWakeOutcome::Reentrant;
    };

    events.clear();
    ctx.win.poll_events(&mut events);

    // Process Resize and ScaleChanged in arrival order with a running scale so `[Resize, ScaleChanged]`
    // computes the Resize's logical dimensions at the pre-change scale and still resyncs the backing
    // buffer to the new scale afterward.
    let has_scale_change = events
        .iter()
        .any(|ev| matches!(ev, NativeEvent::ScaleChanged(_)));
    let initial_batch_scale = if has_scale_change {
        ctx.last_scale.get()
    } else {
        ctx.win.scale_factor()
    };
    let mut running_scale = initial_batch_scale;
    let mut needs_scale_resync = false;
    for ev in events.iter() {
        match *ev {
            NativeEvent::Resize(pw, ph) if pw > 0 && ph > 0 => {
                ctx.logical_size
                    .set(physical_to_logical(pw, ph, running_scale));
                needs_scale_resync = false;
            }
            NativeEvent::ScaleChanged(s) => {
                if s.is_finite() && s > 0.0 {
                    running_scale = s;
                }
                needs_scale_resync = true;
            }
            _ => {}
        }
    }
    ctx.last_scale.set(ctx.win.scale_factor());
    if needs_scale_resync {
        let logical = ctx.logical_size.get();
        sync_standalone_logical_size(&mut ctx.win, logical);
    }
    let _ = ctx.win.ensure_standalone_host_surface_mapped();

    let mut dispatch_scale = initial_batch_scale;
    for ev in events.drain(..) {
        if let NativeEvent::ScaleChanged(s) = ev
            && s.is_finite()
            && s > 0.0
        {
            dispatch_scale = s;
        }
        let Some(mapped) = map_event(dispatch_scale, ev) else {
            continue;
        };
        let is_close = matches!(mapped, StandaloneWindowEvent::CloseRequested);
        let _ = firewall("on_event", || handler.on_event(&mut *ctx, mapped));
        if is_close {
            session.running.set(false);
            break;
        }
    }

    if session.running.get() {
        let _ = firewall("on_frame", || handler.on_frame(&mut *ctx));
    }
    EmbeddedWakeOutcome::Idle
}

struct MorfWindowContext {
    win: NativeWindow,
    logical_size: Cell<(u32, u32)>,
    last_scale: Cell<f64>,
}

impl StandaloneWindowContext for MorfWindowContext {
    fn raw_window_handle(&self) -> RawWindowHandle {
        match self.win.raw_surface_handle() {
            Some(RawSurfaceHandle::Xlib { window, .. }) => RawWindowHandle::X11(window),
            Some(RawSurfaceHandle::Win32 { hwnd, .. }) => {
                RawWindowHandle::Win32(with_exposed_provenance_mut(hwnd))
            }
            Some(RawSurfaceHandle::Metal { ns_view }) => {
                RawWindowHandle::AppKit(with_exposed_provenance_mut(ns_view))
            }
            Some(RawSurfaceHandle::Wayland { display, surface }) => {
                RawWindowHandle::WaylandSurface {
                    display: with_exposed_provenance_mut(display),
                    surface: with_exposed_provenance_mut(surface),
                }
            }
            None => RawWindowHandle::X11(0),
        }
    }

    fn scale_factor(&self) -> f64 {
        self.win.scale_factor()
    }

    fn content_logical_size(&self) -> (u32, u32) {
        self.win.content_logical_size()
    }

    fn resize_logical(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.logical_size.set((width, height));
        }
        self.win.resize_logical(width, height);
        let _ = self.win.ensure_standalone_host_surface_mapped();
    }

    fn set_resize_limits(&mut self, limits: StandaloneResizeLimits) {
        self.win.set_resize_limits(to_morf_limits(limits));
    }

    fn center_child(&mut self, child_logical_size: (u32, u32)) {
        self.win.center_child(child_logical_size);
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_top_level_parents(
    wayland_display: Option<&std::ffi::OsStr>,
) -> &'static [ParentWindow] {
    if wayland_display.is_some_and(|v| !v.is_empty()) {
        &[ParentWindow::Wayland(0), ParentWindow::X11(0)]
    } else {
        &[ParentWindow::X11(0)]
    }
}

/// Ordered native top-level parent window backends for the current OS.
pub(crate) fn native_top_level_parents() -> &'static [ParentWindow] {
    #[cfg(target_os = "linux")]
    {
        let wayland_display = std::env::var_os("WAYLAND_DISPLAY");
        linux_top_level_parents(wayland_display.as_deref())
    }
    #[cfg(target_os = "windows")]
    {
        &[ParentWindow::Win32(0)]
    }
    #[cfg(target_os = "macos")]
    {
        &[ParentWindow::AppKit(0)]
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        &[ParentWindow::Headless]
    }
}

fn open_standalone_window(
    width: u32,
    height: u32,
    title: &str,
    win_opts: WindowOpenOptions,
) -> Result<NativeWindow, morf_os::WindowError> {
    let mut last_err = None;
    for &parent in native_top_level_parents() {
        match NativeWindow::open_with_options(parent, width, height, title, win_opts.clone()) {
            Ok(win) => return Ok(win),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or(morf_os::WindowError::WindowCreateFailed))
}

const fn to_morf_limits(limits: StandaloneResizeLimits) -> WindowResizeLimits {
    WindowResizeLimits {
        min_size: limits.min_size,
        max_size: limits.max_size,
        size_increment: limits.size_increment,
        aspect_ratio: limits.aspect_ratio,
    }
}

fn map_event(scale_factor: f64, ev: NativeEvent) -> Option<StandaloneWindowEvent> {
    match ev {
        NativeEvent::Resize(w, h) => Some(StandaloneWindowEvent::Resized {
            physical_width: w,
            physical_height: h,
            scale_factor,
        }),
        NativeEvent::ScaleChanged(scale) => Some(StandaloneWindowEvent::ScaleChanged(scale)),
        NativeEvent::KeyDown {
            key,
            code,
            mods,
            repeat,
            ..
        } => Some(StandaloneWindowEvent::Key(StandaloneKeyEvent {
            code: map_key_code(code, key),
            pressed: true,
            repeat,
            modifiers: map_mods(mods),
        })),
        NativeEvent::KeyUp { key, code, mods } => {
            Some(StandaloneWindowEvent::Key(StandaloneKeyEvent {
                code: map_key_code(code, key),
                pressed: false,
                repeat: false,
                modifiers: map_mods(mods),
            }))
        }
        NativeEvent::FocusChanged(focused) => Some(StandaloneWindowEvent::FocusChanged(focused)),
        NativeEvent::CloseRequested => Some(StandaloneWindowEvent::CloseRequested),
        _ => None,
    }
}

const fn map_mods(mods: NativeMods) -> HostKeyModifiers {
    HostKeyModifiers {
        shift: mods.shift,
        ctrl: mods.ctrl,
        alt: mods.alt,
        command: mods.meta,
    }
}

const fn map_key_code(code: Option<PhysicalKey>, key: NativeKey) -> StandaloneKeyCode {
    if let Some(p) = code {
        return match p {
            PhysicalKey::KeyA => StandaloneKeyCode::KeyA,
            PhysicalKey::KeyB => StandaloneKeyCode::KeyB,
            PhysicalKey::KeyC => StandaloneKeyCode::KeyC,
            PhysicalKey::KeyD => StandaloneKeyCode::KeyD,
            PhysicalKey::KeyE => StandaloneKeyCode::KeyE,
            PhysicalKey::KeyF => StandaloneKeyCode::KeyF,
            PhysicalKey::KeyG => StandaloneKeyCode::KeyG,
            PhysicalKey::KeyH => StandaloneKeyCode::KeyH,
            PhysicalKey::KeyI => StandaloneKeyCode::KeyI,
            PhysicalKey::KeyJ => StandaloneKeyCode::KeyJ,
            PhysicalKey::KeyK => StandaloneKeyCode::KeyK,
            PhysicalKey::KeyL => StandaloneKeyCode::KeyL,
            PhysicalKey::KeyM => StandaloneKeyCode::KeyM,
            PhysicalKey::KeyN => StandaloneKeyCode::KeyN,
            PhysicalKey::KeyO => StandaloneKeyCode::KeyO,
            PhysicalKey::KeyP => StandaloneKeyCode::KeyP,
            PhysicalKey::KeyQ => StandaloneKeyCode::KeyQ,
            PhysicalKey::KeyR => StandaloneKeyCode::KeyR,
            PhysicalKey::KeyS => StandaloneKeyCode::KeyS,
            PhysicalKey::KeyT => StandaloneKeyCode::KeyT,
            PhysicalKey::KeyU => StandaloneKeyCode::KeyU,
            PhysicalKey::KeyV => StandaloneKeyCode::KeyV,
            PhysicalKey::KeyW => StandaloneKeyCode::KeyW,
            PhysicalKey::KeyX => StandaloneKeyCode::KeyX,
            PhysicalKey::KeyY => StandaloneKeyCode::KeyY,
            PhysicalKey::KeyZ => StandaloneKeyCode::KeyZ,
            PhysicalKey::Semicolon => StandaloneKeyCode::Semicolon,
            PhysicalKey::Space => StandaloneKeyCode::Space,
            _ => StandaloneKeyCode::Other,
        };
    }
    match key {
        NativeKey::Space => StandaloneKeyCode::Space,
        NativeKey::Char('a' | 'A') => StandaloneKeyCode::KeyA,
        NativeKey::Char('b' | 'B') => StandaloneKeyCode::KeyB,
        NativeKey::Char('c' | 'C') => StandaloneKeyCode::KeyC,
        NativeKey::Char('d' | 'D') => StandaloneKeyCode::KeyD,
        NativeKey::Char('e' | 'E') => StandaloneKeyCode::KeyE,
        NativeKey::Char('f' | 'F') => StandaloneKeyCode::KeyF,
        NativeKey::Char('g' | 'G') => StandaloneKeyCode::KeyG,
        NativeKey::Char('h' | 'H') => StandaloneKeyCode::KeyH,
        NativeKey::Char('i' | 'I') => StandaloneKeyCode::KeyI,
        NativeKey::Char('j' | 'J') => StandaloneKeyCode::KeyJ,
        NativeKey::Char('k' | 'K') => StandaloneKeyCode::KeyK,
        NativeKey::Char('l' | 'L') => StandaloneKeyCode::KeyL,
        NativeKey::Char('m' | 'M') => StandaloneKeyCode::KeyM,
        NativeKey::Char('n' | 'N') => StandaloneKeyCode::KeyN,
        NativeKey::Char('o' | 'O') => StandaloneKeyCode::KeyO,
        NativeKey::Char('p' | 'P') => StandaloneKeyCode::KeyP,
        NativeKey::Char('q' | 'Q') => StandaloneKeyCode::KeyQ,
        NativeKey::Char('r' | 'R') => StandaloneKeyCode::KeyR,
        NativeKey::Char('s' | 'S') => StandaloneKeyCode::KeyS,
        NativeKey::Char('t' | 'T') => StandaloneKeyCode::KeyT,
        NativeKey::Char('u' | 'U') => StandaloneKeyCode::KeyU,
        NativeKey::Char('v' | 'V') => StandaloneKeyCode::KeyV,
        NativeKey::Char('w' | 'W') => StandaloneKeyCode::KeyW,
        NativeKey::Char('x' | 'X') => StandaloneKeyCode::KeyX,
        NativeKey::Char('y' | 'Y') => StandaloneKeyCode::KeyY,
        NativeKey::Char('z' | 'Z') => StandaloneKeyCode::KeyZ,
        NativeKey::Char(';' | ':') => StandaloneKeyCode::Semicolon,
        _ => StandaloneKeyCode::Other,
    }
}

fn firewall<R>(what: &str, f: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        Err(e) => {
            let msg = e
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| e.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            eprintln!("moose-morf standalone window {what} panic swallowed: {msg}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn linux_standalone_prefers_wayland_when_wayland_display_is_set_with_x11_fallback() {
        assert_eq!(
            linux_top_level_parents(Some(OsStr::new("wayland-0"))),
            &[ParentWindow::Wayland(0), ParentWindow::X11(0)]
        );
        assert_eq!(
            linux_top_level_parents(Some(OsStr::new(""))),
            &[ParentWindow::X11(0)]
        );
        assert_eq!(linux_top_level_parents(None), &[ParentWindow::X11(0)]);
    }

    #[test]
    fn standalone_modal_wake_drives_resize_and_frame_with_reentrancy_guard() {
        struct RecordingHandler {
            resizes: Rc<RefCell<Vec<(u32, u32)>>>,
            frames: Rc<Cell<usize>>,
        }
        impl StandaloneWindowHandler for RecordingHandler {
            fn on_event(
                &mut self,
                _ctx: &mut dyn StandaloneWindowContext,
                event: StandaloneWindowEvent,
            ) -> bool {
                if let StandaloneWindowEvent::Resized {
                    physical_width,
                    physical_height,
                    ..
                } = event
                {
                    self.resizes
                        .borrow_mut()
                        .push((physical_width, physical_height));
                }
                false
            }
            fn on_frame(&mut self, _ctx: &mut dyn StandaloneWindowContext) {
                self.frames.set(self.frames.get() + 1);
            }
        }

        let win = NativeWindow::open_with_options(
            ParentWindow::Headless,
            800,
            600,
            "standalone-modal-wake",
            WindowOpenOptions {
                kind: TopLevelKind::Standalone,
                ..WindowOpenOptions::default()
            },
        )
        .expect("open headless window");
        let resizes = Rc::new(RefCell::new(Vec::new()));
        let frames = Rc::new(Cell::new(0usize));
        let handler: Box<dyn StandaloneWindowHandler> = Box::new(RecordingHandler {
            resizes: Rc::clone(&resizes),
            frames: Rc::clone(&frames),
        });
        let initial_scale = win.scale_factor();
        let session = Rc::new(StandaloneSession {
            ctx: RefCell::new(MorfWindowContext {
                win,
                logical_size: Cell::new((800, 600)),
                last_scale: Cell::new(initial_scale),
            }),
            handler: RefCell::new(Some(handler)),
            running: Cell::new(true),
            events: RefCell::new(Vec::new()),
        });
        let _guard = install_standalone_modal_wake(&session);

        // Push a resize event as Win32 WM_SIZE does during modal drag-resize.
        session
            .ctx
            .borrow_mut()
            .win
            .push_event(NativeEvent::Resize(960, 720));

        // While ctx is mutably borrowed, re-entrant wake must report Reentrant without panicking.
        let reentrant = session
            .ctx
            .borrow_mut()
            .win
            .trigger_headless_embedded_wake();
        assert_eq!(reentrant, Some(EmbeddedWakeOutcome::Reentrant));
        assert_eq!(frames.get(), 0);

        // When no RefCell borrow is held (as during `pump_standalone_os_messages`), the modal wake
        // callback drives the resize event and renders a live frame immediately.
        let outcome = ACTIVE_STANDALONE_SESSION.with(|slot| {
            let s = slot
                .borrow()
                .as_ref()
                .and_then(Weak::upgrade)
                .expect("active session");
            drive_standalone_tick(&s)
        });
        assert_eq!(outcome, EmbeddedWakeOutcome::Idle);
        assert_eq!(*resizes.borrow(), vec![(960, 720)]);
        assert_eq!(frames.get(), 1);
        assert_eq!(session.ctx.borrow().logical_size.get(), (960, 720));

        session
            .ctx
            .borrow_mut()
            .win
            .set_embedded_wake_callback(None);
    }

    #[test]
    fn standalone_hidpi_scale_change_preserves_logical_size_without_shrinking() {
        struct NoopHandler;
        impl StandaloneWindowHandler for NoopHandler {
            fn on_event(
                &mut self,
                _ctx: &mut dyn StandaloneWindowContext,
                _event: StandaloneWindowEvent,
            ) -> bool {
                false
            }
            fn on_frame(&mut self, _ctx: &mut dyn StandaloneWindowContext) {}
        }

        let mut win = NativeWindow::open_with_options(
            ParentWindow::Headless,
            800,
            600,
            "standalone-hidpi",
            WindowOpenOptions {
                kind: TopLevelKind::Standalone,
                ..WindowOpenOptions::default()
            },
        )
        .expect("open headless window");

        // Simulate KDE Wayland reporting 200% preferred_scale during open without scaling buffer.
        win.set_scale(2.0);
        assert_eq!(
            win.content_logical_size(),
            (400, 300),
            "precondition: unscaled buffer reports halved logical size at 2x"
        );
        sync_standalone_logical_size(&mut win, (800, 600));
        assert_eq!(
            win.content_logical_size(),
            (800, 600),
            "initial HiDPI sync must preserve 800x600 logical size at 2x"
        );

        // Simulate runtime preferred_scale change to 150% without a paired compositor Resize event.
        let initial_scale = win.scale_factor();
        let session = Rc::new(StandaloneSession {
            ctx: RefCell::new(MorfWindowContext {
                win,
                logical_size: Cell::new((800, 600)),
                last_scale: Cell::new(initial_scale),
            }),
            handler: RefCell::new(Some(Box::new(NoopHandler))),
            running: Cell::new(true),
            events: RefCell::new(Vec::new()),
        });
        {
            let mut ctx = session.ctx.borrow_mut();
            ctx.win.set_scale(1.5);
            ctx.win.push_event(NativeEvent::ScaleChanged(1.5));
        }
        let _ = drive_standalone_tick(&session);
        assert_eq!(
            session.ctx.borrow().win.content_logical_size(),
            (800, 600),
            "runtime ScaleChanged(1.5) must rescale backing buffer to keep 800x600 logical size"
        );

        // Simulate `[Resize, ScaleChanged]` arriving in the same batch: Resize is measured at the
        // pre-change 1.5x scale (1350x1050 -> 900x700 logical), then ScaleChanged(2.0) rescales
        // the backing buffer to keep 900x700 logical (1800x1400 physical) instead of shrinking.
        {
            let mut ctx = session.ctx.borrow_mut();
            ctx.win.resize(1350, 1050);
            ctx.win.set_scale(2.0);
            ctx.win.push_event(NativeEvent::Resize(1350, 1050));
            ctx.win.push_event(NativeEvent::ScaleChanged(2.0));
        }
        let _ = drive_standalone_tick(&session);
        assert_eq!(
            session.ctx.borrow().logical_size.get(),
            (900, 700),
            "[Resize, ScaleChanged] must compute Resize logical size using pre-change scale"
        );
        assert_eq!(
            session.ctx.borrow().win.content_logical_size(),
            (900, 700),
            "[Resize, ScaleChanged] must resync backing buffer to preserve 900x700 logical at 2x"
        );
    }

    #[test]
    fn map_event_forwards_focus_and_preserves_window_events() {
        assert_eq!(
            map_event(1.5, NativeEvent::FocusChanged(false)),
            Some(StandaloneWindowEvent::FocusChanged(false)),
            "FocusChanged(false) must forward to StandaloneWindowEvent::FocusChanged(false)"
        );
        assert_eq!(
            map_event(1.5, NativeEvent::FocusChanged(true)),
            Some(StandaloneWindowEvent::FocusChanged(true)),
            "FocusChanged(true) must forward to StandaloneWindowEvent::FocusChanged(true)"
        );

        let mods = NativeMods {
            shift: true,
            ctrl: false,
            alt: true,
            meta: false,
        };
        assert_eq!(
            map_event(
                2.0,
                NativeEvent::KeyDown {
                    key: NativeKey::Char('a'),
                    code: Some(PhysicalKey::KeyA),
                    text: "A".to_owned(),
                    mods,
                    repeat: true,
                },
            ),
            Some(StandaloneWindowEvent::Key(StandaloneKeyEvent {
                code: StandaloneKeyCode::KeyA,
                pressed: true,
                repeat: true,
                modifiers: HostKeyModifiers {
                    shift: true,
                    ctrl: false,
                    alt: true,
                    command: false,
                },
            })),
            "KeyDown translation must remain intact"
        );
        assert_eq!(
            map_event(
                2.0,
                NativeEvent::KeyUp {
                    key: NativeKey::Char('a'),
                    code: Some(PhysicalKey::KeyA),
                    mods: NativeMods::default(),
                },
            ),
            Some(StandaloneWindowEvent::Key(StandaloneKeyEvent {
                code: StandaloneKeyCode::KeyA,
                pressed: false,
                repeat: false,
                modifiers: HostKeyModifiers::default(),
            })),
            "KeyUp translation must remain intact"
        );
        assert_eq!(
            map_event(2.0, NativeEvent::Resize(1600, 1200)),
            Some(StandaloneWindowEvent::Resized {
                physical_width: 1600,
                physical_height: 1200,
                scale_factor: 2.0,
            }),
            "Resize translation must remain intact"
        );
        assert_eq!(
            map_event(1.0, NativeEvent::ScaleChanged(1.5)),
            Some(StandaloneWindowEvent::ScaleChanged(1.5)),
            "ScaleChanged translation must remain intact"
        );
        assert_eq!(
            map_event(1.0, NativeEvent::CloseRequested),
            Some(StandaloneWindowEvent::CloseRequested),
            "CloseRequested translation must remain intact"
        );
        assert_eq!(
            map_event(1.0, NativeEvent::PointerLeave),
            None,
            "Unmapped pointer events must still return None"
        );
    }

    #[test]
    fn standalone_tick_delivers_focus_changed_events_to_handler() {
        struct RecordingEventsHandler {
            received: Rc<RefCell<Vec<StandaloneWindowEvent>>>,
        }
        impl StandaloneWindowHandler for RecordingEventsHandler {
            fn on_event(
                &mut self,
                _ctx: &mut dyn StandaloneWindowContext,
                event: StandaloneWindowEvent,
            ) -> bool {
                self.received.borrow_mut().push(event);
                false
            }
            fn on_frame(&mut self, _ctx: &mut dyn StandaloneWindowContext) {}
        }

        let win = NativeWindow::open_with_options(
            ParentWindow::Headless,
            800,
            600,
            "standalone-focus-forwarding",
            WindowOpenOptions {
                kind: TopLevelKind::Standalone,
                ..WindowOpenOptions::default()
            },
        )
        .expect("open headless window");
        let initial_scale = win.scale_factor();
        let received = Rc::new(RefCell::new(Vec::new()));
        let session = Rc::new(StandaloneSession {
            ctx: RefCell::new(MorfWindowContext {
                win,
                logical_size: Cell::new((800, 600)),
                last_scale: Cell::new(initial_scale),
            }),
            handler: RefCell::new(Some(Box::new(RecordingEventsHandler {
                received: Rc::clone(&received),
            }))),
            running: Cell::new(true),
            events: RefCell::new(Vec::new()),
        });

        {
            let mut ctx = session.ctx.borrow_mut();
            ctx.win.push_event(NativeEvent::KeyDown {
                key: NativeKey::Char('z'),
                code: Some(PhysicalKey::KeyZ),
                text: "z".to_owned(),
                mods: NativeMods::default(),
                repeat: false,
            });
            ctx.win.push_event(NativeEvent::FocusChanged(false));
            ctx.win.push_event(NativeEvent::FocusChanged(true));
            ctx.win.push_event(NativeEvent::Resize(1024, 768));
            ctx.win.push_event(NativeEvent::CloseRequested);
        }

        let outcome = drive_standalone_tick(&session);
        assert_eq!(outcome, EmbeddedWakeOutcome::Idle);
        assert!(
            !session.running.get(),
            "CloseRequested must stop the standalone loop"
        );
        assert_eq!(
            *received.borrow(),
            vec![
                StandaloneWindowEvent::Key(StandaloneKeyEvent {
                    code: StandaloneKeyCode::KeyZ,
                    pressed: true,
                    repeat: false,
                    modifiers: HostKeyModifiers::default(),
                }),
                StandaloneWindowEvent::FocusChanged(false),
                StandaloneWindowEvent::FocusChanged(true),
                StandaloneWindowEvent::Resized {
                    physical_width: 1024,
                    physical_height: 768,
                    scale_factor: initial_scale,
                },
                StandaloneWindowEvent::CloseRequested,
            ],
            "standalone tick must forward FocusChanged alongside key, resize, and close events in arrival order"
        );
    }
}
