//! Standalone top-level window backend on top of `morf-os`.
//!
//! Implements [`moose_core::editor::StandaloneWindowHost`] using [`morf_os::NativeWindow`]
//! so `moose-standalone` drives native Wayland, X11, Win32, and AppKit application windows without
//! `moose` depending on MORF.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::with_exposed_provenance_mut;
use std::time::{Duration, Instant};

use moose_core::editor::{
    HostKeyModifiers, RawWindowHandle, StandaloneKeyCode, StandaloneKeyEvent,
    StandaloneResizeLimits, StandaloneWindowContext, StandaloneWindowEvent,
    StandaloneWindowHandler, StandaloneWindowHost, StandaloneWindowOptions,
};
use morf_os::{
    NativeEvent, NativeKey, NativeMods, NativeWindow, ParentWindow, PhysicalKey, RawSurfaceHandle,
    TopLevelKind, WindowError, WindowOpenOptions, WindowResizeLimits,
};

/// Frame tick interval for the standalone outer loop (ms). OS events wake the loop immediately.
const STANDALONE_TICK_MS: u32 = 16;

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
        let win_opts = WindowOpenOptions {
            kind: TopLevelKind::Standalone,
            resizable: options.resizable,
            maximizable: options.maximizable,
            limits: to_morf_limits(options.limits),
            ..WindowOpenOptions::default()
        };
        let win = open_standalone_window(
            options.size.0.max(1),
            options.size.1.max(1),
            &options.title,
            win_opts,
        )
        .map_err(|e| format!("failed to open standalone window: {e}"))?;

        let mut backdrop = matches!(
            win.raw_surface_handle(),
            Some(RawSurfaceHandle::Wayland { .. })
        )
        .then(WaylandBackdrop::default);
        let mut ctx = MorfWindowContext { win };
        let mut handler = build(&mut ctx);
        let mut events = Vec::with_capacity(32);
        let mut running = true;

        while running {
            let _ = ctx.win.wait_events_timeout(Some(STANDALONE_TICK_MS));
            events.clear();
            ctx.win.poll_events(&mut events);

            if let Some(backdrop) = &mut backdrop {
                backdrop
                    .update(&mut ctx.win, &events)
                    .map_err(|e| format!("failed to present Wayland standalone parent: {e}"))?;
            }

            for ev in events.drain(..) {
                let Some(mapped) = map_event(&ctx.win, ev) else {
                    continue;
                };
                let is_close = matches!(mapped, StandaloneWindowEvent::CloseRequested);
                let _ = firewall("on_event", || handler.on_event(&mut ctx, mapped));
                if is_close {
                    running = false;
                    break;
                }
            }

            if running {
                let _ = firewall("on_frame", || handler.on_frame(&mut ctx));
            }
        }

        // Drop the handler (and its embedded plugin Editor) before the outer NativeWindow.
        drop(handler);
        drop(ctx);
        Ok(())
    }
}

/// A subsurface can only be mapped once its parent has a buffer. The editor
/// draws the child independently, so the outer window only needs a transparent
/// backing buffer on first configure and when its physical extent or scale changes.
#[derive(Default)]
struct WaylandBackdrop {
    presented: Option<(u32, u32, f64)>,
    retry_at: Option<Instant>,
    pixels: Vec<u8>,
}

impl WaylandBackdrop {
    fn update(
        &mut self,
        win: &mut NativeWindow,
        events: &[NativeEvent],
    ) -> Result<(), WindowError> {
        self.update_with(win, events, NativeWindow::present_rgba8)
    }

    fn update_with(
        &mut self,
        win: &mut NativeWindow,
        events: &[NativeEvent],
        present: impl FnOnce(&mut NativeWindow, u32, u32, &[u8]) -> Result<(), WindowError>,
    ) -> Result<(), WindowError> {
        // A disconnect can queue a close alongside a resize. Leave the batch
        // intact for the handler and never write to the closing display.
        if events.contains(&NativeEvent::CloseRequested) {
            return Ok(());
        }
        // poll_events updates the Wayland backend, but NativeWindow::size also
        // needs to track compositor resizes as well as resize_logical calls.
        if let Some((w, h)) = events.iter().rev().find_map(|ev| match *ev {
            NativeEvent::Resize(w, h) if w > 0 && h > 0 => Some((w, h)),
            _ => None,
        }) {
            win.sync_configured_size(w, h);
        }
        let (w, h) = win.size();
        let geometry = (w, h, win.scale_factor());
        if !win.surface_ready()
            || self.presented == Some(geometry)
            || self.retry_at.is_some_and(|at| Instant::now() < at)
        {
            return Ok(());
        }

        let len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(WindowError::InvalidDimensions)?;
        self.pixels
            .try_reserve(len.saturating_sub(self.pixels.len()))
            .map_err(|_| WindowError::InvalidDimensions)?;
        self.pixels.resize(len, 0);
        match present(win, w, h, &self.pixels) {
            Err(WindowError::WindowCreateFailed) => {
                // SHM resources may be temporarily exhausted. Keep pumping
                // events and log once per outage. Fatal flush errors propagate.
                if self.retry_at.is_none() {
                    eprintln!("Wayland parent buffer allocation failed, retrying");
                }
                self.retry_at = Some(Instant::now() + Duration::from_millis(250));
            }
            Err(err) => return Err(err),
            Ok(()) if !win.cpu_present_deferred() => {
                self.presented = Some(geometry);
                self.retry_at = None;
            }
            Ok(()) => {}
        }
        Ok(())
    }
}

struct MorfWindowContext {
    win: NativeWindow,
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
        self.win.resize_logical(width, height);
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

fn map_event(win: &NativeWindow, ev: NativeEvent) -> Option<StandaloneWindowEvent> {
    match ev {
        NativeEvent::Resize(w, h) => Some(StandaloneWindowEvent::Resized {
            physical_width: w,
            physical_height: h,
            scale_factor: win.scale_factor(),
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
    fn wayland_backdrop_waits_for_configure_and_retries_deferred_resize() {
        let mut win = NativeWindow::open(ParentWindow::Headless, 12, 8, "parent").unwrap();
        let mut backdrop = WaylandBackdrop::default();
        win.set_headless_surface_ready(false);
        backdrop.update(&mut win, &[]).unwrap();
        assert_eq!(backdrop.presented, None);
        win.set_headless_surface_ready(true);
        backdrop.update(&mut win, &[]).unwrap();
        assert_eq!(backdrop.presented, Some((12, 8, 1.0)));
        assert_eq!(win.headless_pixels().unwrap(), &[0; 12 * 8 * 4]);

        // A steady-state tick must leave the existing buffer alone.
        win.present_rgba8(12, 8, &[42; 12 * 8 * 4]).unwrap();
        backdrop.update(&mut win, &[]).unwrap();
        assert_eq!(win.headless_pixels().unwrap()[0], 42);

        win.set_headless_cpu_present_deferred(true);
        backdrop
            .update(&mut win, &[NativeEvent::Resize(16, 10)])
            .unwrap();
        assert_eq!(backdrop.presented, Some((12, 8, 1.0)));
        win.set_headless_cpu_present_deferred(false);
        backdrop.update(&mut win, &[]).unwrap();
        assert_eq!(backdrop.presented, Some((16, 10, 1.0)));
        assert_eq!(win.headless_pixels().unwrap(), &[0; 16 * 10 * 4]);

        win.resize_logical(20, 15);
        backdrop.update(&mut win, &[]).unwrap();
        assert_eq!(backdrop.presented, Some((20, 15, 1.0)));
    }

    #[test]
    fn pending_close_skips_presentation_and_reaches_the_handler_mapping() {
        let mut win = NativeWindow::open(ParentWindow::Headless, 12, 8, "parent").unwrap();
        let mut backdrop = WaylandBackdrop::default();
        let events = [NativeEvent::Resize(16, 10), NativeEvent::CloseRequested];
        backdrop
            .update_with(&mut win, &events, |_, _, _, _| {
                Err(WindowError::PresentFailed)
            })
            .unwrap();
        assert_eq!(backdrop.presented, None);
        assert!(
            events
                .into_iter()
                .filter_map(|ev| map_event(&win, ev))
                .any(|ev| matches!(ev, StandaloneWindowEvent::CloseRequested))
        );
    }

    #[test]
    fn backdrop_retries_shm_allocation_but_propagates_fatal_flush() {
        let mut win = NativeWindow::open(ParentWindow::Headless, 12, 8, "parent").unwrap();
        let mut backdrop = WaylandBackdrop::default();
        backdrop.update(&mut win, &[]).unwrap();
        backdrop
            .update_with(&mut win, &[NativeEvent::Resize(16, 10)], |_, _, _, _| {
                Err(WindowError::WindowCreateFailed)
            })
            .unwrap();
        assert_eq!(backdrop.presented, Some((12, 8, 1.0)));
        assert!(backdrop.retry_at.is_some());
        backdrop.retry_at = Some(Instant::now());
        backdrop.update(&mut win, &[]).unwrap();
        assert_eq!(backdrop.presented, Some((16, 10, 1.0)));
        assert!(backdrop.retry_at.is_none());
        assert_eq!(
            backdrop.update_with(&mut win, &[NativeEvent::Resize(20, 15)], |_, _, _, _| Err(
                WindowError::PresentFailed
            )),
            Err(WindowError::PresentFailed)
        );
    }

    #[test]
    fn backdrop_commits_new_scale_even_at_unchanged_physical_size() {
        let mut win = NativeWindow::open(ParentWindow::Headless, 12, 8, "parent").unwrap();
        let mut backdrop = WaylandBackdrop::default();
        backdrop.update(&mut win, &[]).unwrap();
        win.set_scale(2.0);
        win.resize_logical(6, 4);
        win.set_headless_cpu_present_deferred(true);
        backdrop
            .update(&mut win, &[NativeEvent::ScaleChanged(2.0)])
            .unwrap();
        assert_eq!(backdrop.presented, Some((12, 8, 1.0)));
        win.set_headless_cpu_present_deferred(false);
        backdrop.update(&mut win, &[]).unwrap();
        assert_eq!(backdrop.presented, Some((12, 8, 2.0)));
    }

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
}
