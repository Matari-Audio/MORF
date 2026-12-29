//! Window-protocol integration tests, linked once.
//!
//! Suites that need a fresh process keep their own binary: `external_drag_deny` (sticky denial),
//! `wayland_shm_present` (needs the `WAYLAND_DISPLAY` that the Xvfb bootstrap clears),
//! `x11_dead_key_compose_xvfb` (replaces the display's keymap), `os_tests` (run by name in CI)
//! and `macos_main_thread` (runs on the main thread).

#[path = "../common/mod.rs"]
mod common;
mod win32_hwnd;
mod x11_dnd_xvfb;
mod x11_dock_xvfb;
mod x11_linux_lane_c_xvfb;
mod x11_parity_xvfb;
mod x11_wait_many_xpending;
