//! Layer 4 (Windows): real Win32 `HWND` input, popup Z-order, and CPU GDI fallback tests.
#![cfg(target_os = "windows")]
#![allow(unsafe_code)]

use morf_os::{
    Backdrop, NativeEvent, NativeKey, NativeWindow, ParentWindow, Placement, RawSurfaceHandle,
    UserIntent, WindowRequest,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_MENU};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, SC_KEYMENU, SW_HIDE, SendMessageW, ShowWindow, WM_CHAR,
    WM_DEADCHAR, WM_KEYDOWN, WM_KEYUP, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP, WS_EX_TOPMOST,
};

#[test]
fn win32_hwnd_syskey_deadchar_modifier_popup_and_present_contract() {
    let mut win = NativeWindow::open(ParentWindow::Win32(0), 160, 120, "MORF Win32 HWND Test")
        .expect("open top-level Win32 NativeWindow");

    let Some(RawSurfaceHandle::Win32 { hwnd: raw_hwnd, .. }) = win.raw_surface_handle() else {
        panic!("expected RawSurfaceHandle::Win32 from Win32 NativeWindow");
    };
    assert_ne!(raw_hwnd, 0, "Win32 NativeWindow must expose non-null HWND");
    let hwnd = raw_hwnd as HWND;

    // Keep the test window hidden so it never steals focus on interactive desktops or CI.
    // SAFETY: `hwnd` is a live top-level HWND owned by `win`.
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
    }

    // Drain any initial open/focus events before testing message behavior.
    let mut events = Vec::new();
    win.poll_events(&mut events);
    events.clear();

    // 1. WM_SYSKEYDOWN / WM_SYSKEYUP for VK_MENU (Alt) must return 0 (consumed, no SC_KEYMENU).
    // SAFETY: `hwnd` is a live HWND created on this thread; `SendMessageW` invokes its WndProc.
    let alt_down_res = unsafe { SendMessageW(hwnd, WM_SYSKEYDOWN, usize::from(VK_MENU), 1) };
    let alt_up_res = unsafe { SendMessageW(hwnd, WM_SYSKEYUP, usize::from(VK_MENU), 1) };
    assert_eq!(alt_down_res, 0, "WM_SYSKEYDOWN(VK_MENU) must return 0");
    assert_eq!(alt_up_res, 0, "WM_SYSKEYUP(VK_MENU) must return 0");

    // 2. WM_SYSCOMMAND with SC_KEYMENU (non-Alt+Space) must be suppressed (return 0).
    // SAFETY: `hwnd` is a live HWND; `SC_KEYMENU` with `lParam = 0` tests menu-bar hijack guard.
    let keymenu_res = unsafe { SendMessageW(hwnd, WM_SYSCOMMAND, SC_KEYMENU as usize, 0) };
    assert_eq!(
        keymenu_res, 0,
        "WM_SYSCOMMAND(SC_KEYMENU) must be suppressed"
    );

    // 3. WM_DEADCHAR followed by WM_CHAR must not crash or swallow the subsequent char.
    // SAFETY: `hwnd` is a live HWND; sends dead acute (U+00B4) followed by 'e' (U+0065).
    let dead_res = unsafe { SendMessageW(hwnd, WM_DEADCHAR, 0x00B4, 1) };
    let char_res = unsafe { SendMessageW(hwnd, WM_CHAR, usize::from(b'e'), 1) };
    assert_eq!(dead_res, 0, "WM_DEADCHAR must return 0");
    assert_eq!(char_res, 0, "WM_CHAR after WM_DEADCHAR must return 0");

    // 4. Stationary modifier WM_KEYDOWN / WM_KEYUP (VK_CONTROL) must emit KeyDown/KeyUp, not KeyPassed.
    // SAFETY: `hwnd` is a live HWND; `lParam = 1` represents repeat count 1.
    let ctrl_down_res = unsafe { SendMessageW(hwnd, WM_KEYDOWN, usize::from(VK_CONTROL), 1) };
    let ctrl_up_res = unsafe { SendMessageW(hwnd, WM_KEYUP, usize::from(VK_CONTROL), 1) };
    assert_eq!(ctrl_down_res, 0, "WM_KEYDOWN(VK_CONTROL) must return 0");
    assert_eq!(ctrl_up_res, 0, "WM_KEYUP(VK_CONTROL) must return 0");

    win.poll_events(&mut events);
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            NativeEvent::KeyDown {
                key: NativeKey::Unknown(vk),
                ..
            } if *vk == u32::from(VK_CONTROL)
        )),
        "expected KeyDown for VK_CONTROL, got {events:?}"
    );
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            NativeEvent::KeyUp {
                key: NativeKey::Unknown(vk),
                ..
            } if *vk == u32::from(VK_CONTROL)
        )),
        "expected KeyUp for VK_CONTROL, got {events:?}"
    );
    assert!(
        !events.iter().any(|ev| matches!(
            ev,
            NativeEvent::KeyPassed {
                key: NativeKey::Unknown(vk),
                ..
            } if *vk == u32::from(VK_CONTROL) || *vk == u32::from(VK_MENU)
        )),
        "modifier keys must not emit KeyPassed on Win32, got {events:?}"
    );
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            NativeEvent::KeyDown { text, .. } if text == "e"
        )),
        "WM_CHAR after WM_DEADCHAR must deliver 'e', got {events:?}"
    );

    // 5. Owned popup must rely on Win32 owner Z-order instead of global WS_EX_TOPMOST.
    let popup_req = WindowRequest {
        title: "MORF Owned Popup".into(),
        size: (120, 80),
        min_size: (80, 60),
        resizable: false,
        backdrop: Backdrop::Opaque,
        placement: Placement::Centered,
        focus: false,
    };
    let (popup, _) = win
        .open_top_level(&popup_req, &UserIntent::from_input(0, 0))
        .expect("open owned Win32 popup");
    let Some(RawSurfaceHandle::Win32 {
        hwnd: popup_hwnd_raw,
        ..
    }) = popup.raw_surface_handle()
    else {
        panic!("expected RawSurfaceHandle::Win32 from owned popup");
    };
    assert_ne!(popup_hwnd_raw, 0);
    // SAFETY: `popup_hwnd_raw` is a live owned Win32 popup HWND.
    let popup_ex_style = unsafe { GetWindowLongPtrW(popup_hwnd_raw as HWND, GWL_EXSTYLE) };
    assert_eq!(
        popup_ex_style & (WS_EX_TOPMOST as isize),
        0,
        "owned Win32 popup must NOT set WS_EX_TOPMOST (ex_style={popup_ex_style:#x})"
    );
    popup.close();

    // 6. CPU GDI present_rgba8 works initially and after resize (CPU fallback contract).
    let frame_a = vec![0x55u8; 160 * 120 * 4];
    win.present_rgba8(160, 120, &frame_a)
        .expect("initial Win32 present_rgba8");
    win.resize(128, 96);
    let frame_b = vec![0xAAu8; 128 * 96 * 4];
    win.present_rgba8(128, 96, &frame_b)
        .expect("post-resize Win32 present_rgba8");

    win.close();
}
