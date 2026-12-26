//! Standalone top-level window backend on top of `morf-os`.
//!
//! Implements [`moose_core::editor::StandaloneWindowHost`] using [`morf_os::NativeWindow`]
//! so `moose-standalone` drives native X11, Win32, and AppKit application windows without
//! `moose` depending on MORF.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::with_exposed_provenance_mut;

use moose_core::editor::{
    HostKeyModifiers, RawWindowHandle, StandaloneKeyCode, StandaloneKeyEvent,
    StandaloneResizeLimits, StandaloneWindowContext, StandaloneWindowEvent,
    StandaloneWindowHandler, StandaloneWindowHost, StandaloneWindowOptions,
};
use morf_os::{
    NativeEvent, NativeKey, NativeMods, NativeWindow, ParentWindow, PhysicalKey, RawSurfaceHandle,
    TopLevelKind, WindowOpenOptions, WindowResizeLimits,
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

        let mut ctx = MorfWindowContext { win };
        let mut handler = build(&mut ctx);
        let mut events = Vec::with_capacity(32);
        let mut running = true;

        while running {
            let _ = ctx.win.wait_events_timeout(Some(STANDALONE_TICK_MS));
            events.clear();
            ctx.win.poll_events(&mut events);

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
fn linux_standalone_parents(wayland_display: Option<&std::ffi::OsStr>) -> &'static [ParentWindow] {
    if wayland_display.is_some_and(|v| !v.is_empty()) {
        &[ParentWindow::Wayland(0), ParentWindow::X11(0)]
    } else {
        &[ParentWindow::X11(0)]
    }
}

fn open_standalone_window(
    width: u32,
    height: u32,
    title: &str,
    win_opts: WindowOpenOptions,
) -> Result<NativeWindow, morf_os::WindowError> {
    #[cfg(target_os = "linux")]
    {
        let wayland_display = std::env::var_os("WAYLAND_DISPLAY");
        let parents = linux_standalone_parents(wayland_display.as_deref());
        let mut last_err = None;
        for &parent in parents {
            match NativeWindow::open_with_options(parent, width, height, title, win_opts.clone()) {
                Ok(win) => return Ok(win),
                Err(err) => last_err = Some(err),
            }
        }
        Err(last_err.unwrap_or(morf_os::WindowError::WindowCreateFailed))
    }
    #[cfg(not(target_os = "linux"))]
    {
        NativeWindow::open_with_options(standalone_parent(), width, height, title, win_opts)
    }
}

#[cfg(not(target_os = "linux"))]
const fn standalone_parent() -> ParentWindow {
    #[cfg(target_os = "windows")]
    {
        ParentWindow::Win32(0)
    }
    #[cfg(target_os = "macos")]
    {
        ParentWindow::AppKit(0)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        ParentWindow::Headless
    }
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
    fn linux_standalone_prefers_wayland_when_wayland_display_is_set_with_x11_fallback() {
        assert_eq!(
            linux_standalone_parents(Some(OsStr::new("wayland-0"))),
            &[ParentWindow::Wayland(0), ParentWindow::X11(0)]
        );
        assert_eq!(
            linux_standalone_parents(Some(OsStr::new(""))),
            &[ParentWindow::X11(0)]
        );
        assert_eq!(linux_standalone_parents(None), &[ParentWindow::X11(0)]);
    }
}
