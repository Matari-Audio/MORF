//! Native Windows Win32 window backend (`windows-sys`, dynamic `dwmapi`/`ole32`/`imm32`/`ntdll`).

use super::{
    CpuDamagePlan, CpuSlotDamageTracker, CpuSurfaceAlpha, MA_ACTIVATE, NativeButton, NativeButtons,
    NativeCursor, NativeEvent, NativeImeEvent, NativeInputQueue, NativeKey, NativeMods,
    RawSurfaceHandle, ResetReason, ScaleState, ScopeRestore, Win32UniChar, WindowError,
    apply_pointer_reset, decode_win32_unicode_clipboard, is_win_modifier_vk,
    rgba8_to_bgra8_for_surface_plan, win32_apply_char_queue, win32_backdrop_cap, win32_button,
    win32_dark_mode_attr, win32_decode_unichar, win32_decode_utf16_char, win32_dib_subrect_params,
    win32_dlg_code, win32_embedded_window_styles, win32_forwarded_key_lparam,
    win32_is_embedded_child_flags, win32_scale_for_dpi, win32_supports_system_backdrop,
};
use crate::dnd::{DropData, InboundDropEvent};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

type Ptr = *mut c_void;

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, FreeLibrary, GetLastError, GlobalFree, LPARAM, POINT, RECT, WAIT_ABANDONED,
        WAIT_OBJECT_0,
    },
    Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateSolidBrush, DEVMODEW, DeleteObject,
        ENUM_CURRENT_SETTINGS, EndPaint, EnumDisplayMonitors, EnumDisplaySettingsW, FillRect,
        GetDC, GetDeviceCaps, GetMonitorInfoW, HDC, HMONITOR, LOGPIXELSX, MONITOR_DEFAULTTONEAREST,
        MONITORINFO, MONITORINFOEXW, MonitorFromWindow, PAINTSTRUCT, ReleaseDC, ScreenToClient,
        StretchDIBits,
    },
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
            IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
        },
        LibraryLoader::{
            GetModuleHandleExW, GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32,
            LoadLibraryExW,
        },
        Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Threading::{
            CreateEventW, CreateMutexW, GetCurrentThreadId, ReleaseMutex, SetEvent,
            WaitForSingleObject,
        },
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetCapture, GetFocus, GetKeyState, GetKeyboardLayout, MAPVK_VK_TO_CHAR, MapVirtualKeyW,
            ReleaseCapture, SetCapture, SetFocus, TRACKMOUSEEVENT, TrackMouseEvent, VkKeyScanExW,
        },
        Shell::{
            ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED,
            ABN_FULLSCREENAPP, ABN_POSCHANGED, APPBARDATA, DragAcceptFiles, DragFinish,
            DragQueryFileW, DragQueryPoint, SHAppBarMessage,
        },
        WindowsAndMessaging::{
            AdjustWindowRectEx, CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow,
            DispatchMessageW, GA_ROOT, GetAncestor, GetClientRect, GetMenu, GetMessageTime,
            GetQueueStatus, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, HWND_BOTTOM,
            HWND_TOPMOST, ICON_BIG, ICON_SMALL, IMAGE_ICON, IsIconic, IsWindow, KillTimer,
            LR_DEFAULTSIZE, LR_SHARED, LoadCursorW, LoadImageW, MINMAXINFO, MSG,
            MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PeekMessageW, PostMessageW,
            QS_ALLINPUT, QS_KEY, QS_MOUSEBUTTON, RegisterClassW, RegisterWindowMessageW,
            SM_CXSMICON, SM_CYSMICON, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
            SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
            SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, UnregisterClassW,
            WINDOWPOS, WM_SETICON, WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_POPUP, WS_SYSMENU,
            WS_THICKFRAME, WS_VISIBLE,
        },
    },
};

#[repr(C)]
struct Margins {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}

#[repr(C, packed(1))]
struct DwmTimingInfo {
    cb_size: u32,
    rate_refresh_num: u32,
    rate_refresh_den: u32,
    _rest: [u8; 280],
}
const _: () = assert!(std::mem::size_of::<DwmTimingInfo>() == 292);

#[repr(C)]
struct OsVersionInfoW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
}

/// Queries the true Windows `(major, build)` via `ntdll.dll!RtlGetVersion` (unaffected by
/// unmanifested DAW host version lies in `GetVersionExW`).
fn windows_os_version() -> (u32, u32) {
    static VER: OnceLock<(u32, u32)> = OnceLock::new();
    *VER.get_or_init(|| unsafe {
        let h = GetModuleHandleW(windows_sys::w!("ntdll.dll"));
        if h.is_null() {
            return (10, 0);
        }
        let Some(f) = GetProcAddress(h, c"RtlGetVersion".as_ptr().cast()) else {
            return (10, 0);
        };
        let rtl_get_version: unsafe extern "system" fn(*mut OsVersionInfoW) -> i32 =
            std::mem::transmute(f);
        let mut info: OsVersionInfoW = std::mem::zeroed();
        info.dw_os_version_info_size = std::mem::size_of::<OsVersionInfoW>() as u32;
        if rtl_get_version(&mut info) == 0 {
            (info.dw_major_version, info.dw_build_number)
        } else {
            (10, 0)
        }
    })
}

// ---- Dynamic IMM32 IME wrapper ----

const WM_IME_STARTCOMPOSITION: u32 = 0x010D;
const WM_IME_ENDCOMPOSITION: u32 = 0x010E;
const WM_IME_COMPOSITION: u32 = 0x010F;
const GCS_COMPSTR: u32 = 0x0008;
const GCS_RESULTSTR: u32 = 0x0800;
const CFS_POINT: u32 = 0x0002;
const CFS_EXCLUDE: u32 = 0x0080;

#[repr(C)]
struct CompositionForm {
    dw_style: u32,
    pt_current_pos: POINT,
    rc_area: RECT,
}

#[repr(C)]
struct CandidateForm {
    dw_index: u32,
    dw_style: u32,
    pt_current_pos: POINT,
    rc_area: RECT,
}

const NI_COMPOSITIONSTR: u32 = 0x0015;
const CPS_CANCEL: u32 = 0x0004;

struct Imm32 {
    get_context: unsafe extern "system" fn(Ptr) -> Ptr,
    release_context: unsafe extern "system" fn(Ptr, Ptr) -> i32,
    get_comp_string: unsafe extern "system" fn(Ptr, u32, Ptr, u32) -> i32,
    set_comp_window: Option<unsafe extern "system" fn(Ptr, *const CompositionForm) -> i32>,
    set_cand_window: Option<unsafe extern "system" fn(Ptr, *const CandidateForm) -> i32>,
    notify_ime: Option<unsafe extern "system" fn(Ptr, u32, u32, u32) -> i32>,
}

fn imm32() -> Option<&'static Imm32> {
    static IMM: OnceLock<Option<Imm32>> = OnceLock::new();
    IMM.get_or_init(|| unsafe {
        let h = LoadLibraryExW(
            windows_sys::w!("imm32.dll"),
            null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if h.is_null() {
            return None;
        }
        let gc = GetProcAddress(h, c"ImmGetContext".as_ptr().cast())?;
        let rc = GetProcAddress(h, c"ImmReleaseContext".as_ptr().cast())?;
        let gcs = GetProcAddress(h, c"ImmGetCompositionStringW".as_ptr().cast())?;
        type FarProc = unsafe extern "system" fn() -> isize;
        Some(Imm32 {
            get_context: std::mem::transmute::<FarProc, unsafe extern "system" fn(Ptr) -> Ptr>(gc),
            release_context: std::mem::transmute::<
                FarProc,
                unsafe extern "system" fn(Ptr, Ptr) -> i32,
            >(rc),
            get_comp_string: std::mem::transmute::<
                FarProc,
                unsafe extern "system" fn(Ptr, u32, Ptr, u32) -> i32,
            >(gcs),
            set_comp_window: GetProcAddress(h, c"ImmSetCompositionWindow".as_ptr().cast()).map(
                |f| {
                    std::mem::transmute::<
                        FarProc,
                        unsafe extern "system" fn(Ptr, *const CompositionForm) -> i32,
                    >(f)
                },
            ),
            set_cand_window: GetProcAddress(h, c"ImmSetCandidateWindow".as_ptr().cast()).map(|f| {
                std::mem::transmute::<
                    FarProc,
                    unsafe extern "system" fn(Ptr, *const CandidateForm) -> i32,
                >(f)
            }),
            notify_ime:
                GetProcAddress(h, c"ImmNotifyIME".as_ptr().cast()).map(|f| {
                    std::mem::transmute::<
                        FarProc,
                        unsafe extern "system" fn(Ptr, u32, u32, u32) -> i32,
                    >(f)
                }),
        })
    })
    .as_ref()
}

fn read_imm_string(hwnd: Ptr, gcs_flag: u32) -> Option<String> {
    let imm = imm32()?;
    unsafe {
        let himc = (imm.get_context)(hwnd);
        if himc.is_null() {
            return None;
        }
        let byte_len = (imm.get_comp_string)(himc, gcs_flag, null_mut(), 0);
        let out = if (0..=65_536).contains(&byte_len) {
            let word_len = (byte_len as usize) / 2;
            if word_len == 0 {
                Some(String::new())
            } else {
                let mut buf = vec![0u16; word_len];
                let got = (imm.get_comp_string)(
                    himc,
                    gcs_flag,
                    buf.as_mut_ptr().cast(),
                    (word_len * 2) as u32,
                );
                if got > 0 {
                    let words = (got as usize / 2).min(buf.len());
                    Some(String::from_utf16_lossy(&buf[..words]))
                } else {
                    Some(String::new())
                }
            }
        } else {
            None
        };
        (imm.release_context)(hwnd, himc);
        out
    }
}

fn cancel_imm_composition(hwnd: Ptr) {
    let Some(imm) = imm32() else {
        return;
    };
    let Some(notify) = imm.notify_ime else {
        return;
    };
    unsafe {
        let himc = (imm.get_context)(hwnd);
        if himc.is_null() {
            return;
        }
        let _ = notify(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
        let _ = (imm.release_context)(hwnd, himc);
    }
}

fn update_imm_position(hwnd: Ptr, rect: crate::LogicalRect, scale: f64) {
    let Some(imm) = imm32() else {
        return;
    };
    let s = scale.clamp(0.25, 8.0);
    let x = (f64::from(rect.x) * s).round() as i32;
    let y = (f64::from(rect.y) * s).round() as i32;
    let r = (f64::from(rect.right()) * s).round() as i32;
    let b = (f64::from(rect.bottom()) * s).round() as i32;
    unsafe {
        let himc = (imm.get_context)(hwnd);
        if himc.is_null() {
            return;
        }
        if let Some(scw) = imm.set_comp_window {
            let cf = CompositionForm {
                dw_style: CFS_POINT,
                pt_current_pos: POINT { x, y: b },
                rc_area: RECT {
                    left: x,
                    top: y,
                    right: r,
                    bottom: b,
                },
            };
            let _ = scw(himc, &cf);
        }
        if let Some(scand) = imm.set_cand_window {
            let cand = CandidateForm {
                dw_index: 0,
                dw_style: CFS_EXCLUDE,
                pt_current_pos: POINT { x, y: b },
                rc_area: RECT {
                    left: x,
                    top: y,
                    right: r,
                    bottom: b,
                },
            };
            let _ = scand(himc, &cand);
        }
        (imm.release_context)(hwnd, himc);
    }
}

// ---- Dynamic OLE32 COM IDropTarget ----

#[repr(C)]
#[derive(Copy, Clone, PartialEq, Eq)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const IID_IUNKNOWN: Guid = Guid {
    d1: 0x0000_0000,
    d2: 0x0000,
    d3: 0x0000,
    d4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_IDROPTARGET: Guid = Guid {
    d1: 0x0000_0122,
    d2: 0x0000,
    d3: 0x0000,
    d4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_NOINTERFACE: i32 = -2_147_467_262; // 0x80004002
const E_POINTER: i32 = -2_147_467_261; // 0x80004003
const E_UNEXPECTED: i32 = -2_147_418_113; // 0x8000FFFF
const DROPEFFECT_NONE: u32 = 0;
const DROPEFFECT_COPY: u32 = 1;
const CF_HDROP: u16 = 15;
const DVASPECT_CONTENT: u32 = 1;
const TYMED_HGLOBAL: u32 = 1;

#[repr(C)]
#[derive(Copy, Clone)]
struct PointL {
    x: i32,
    y: i32,
}

#[repr(C)]
struct FormatEtc {
    cf_format: u16,
    ptd: Ptr,
    dw_aspect: u32,
    lindex: i32,
    tymed: u32,
}

#[repr(C)]
struct StgMedium {
    tymed: u32,
    data: Ptr,
    p_unk_for_release: Ptr,
}

#[repr(C)]
struct IDataObjectVtbl {
    query_interface: unsafe extern "system" fn(Ptr, *const Guid, *mut Ptr) -> i32,
    add_ref: unsafe extern "system" fn(Ptr) -> u32,
    release: unsafe extern "system" fn(Ptr) -> u32,
    get_data: unsafe extern "system" fn(Ptr, *const FormatEtc, *mut StgMedium) -> i32,
    get_data_here: Ptr,
    query_get_data: unsafe extern "system" fn(Ptr, *const FormatEtc) -> i32,
}

#[repr(C)]
struct IDataObjectRaw {
    vtbl: *const IDataObjectVtbl,
}

#[repr(C)]
struct IDropTargetVtbl {
    query_interface: unsafe extern "system" fn(*mut Win32DropTarget, *const Guid, *mut Ptr) -> i32,
    add_ref: unsafe extern "system" fn(*mut Win32DropTarget) -> u32,
    release: unsafe extern "system" fn(*mut Win32DropTarget) -> u32,
    drag_enter: unsafe extern "system" fn(*mut Win32DropTarget, Ptr, u32, PointL, *mut u32) -> i32,
    drag_over: unsafe extern "system" fn(*mut Win32DropTarget, u32, PointL, *mut u32) -> i32,
    drag_leave: unsafe extern "system" fn(*mut Win32DropTarget) -> i32,
    drop_fn: unsafe extern "system" fn(*mut Win32DropTarget, Ptr, u32, PointL, *mut u32) -> i32,
}

#[repr(C)]
struct Win32DropTarget {
    vtbl: *const IDropTargetVtbl,
    refs: AtomicU32,
    hwnd: Ptr,
    slot: super::OleDropSlot<Win32State>,
}

/// RAII COM reference guard keeping `Win32DropTarget` alive across foreign COM calls
/// (`IDataObject::QueryGetData`, `IDataObject::GetData`, `ReleaseStgMedium`) that may
/// pump Win32 messages and trigger reentrant `WM_DESTROY` / `RevokeDragDrop` / `Release`.
struct DropTargetRefGuard(*mut Win32DropTarget);

const WS_CHILD: u32 = 0x4000_0000;

thread_local! {
    /// Embedded windows alive on this thread. Above zero, the host owns the message loop.
    static EMBEDDED_WINDOWS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

impl DropTargetRefGuard {
    unsafe fn acquire(this: *mut Win32DropTarget) -> Self {
        unsafe { dt_add_ref(this) };
        Self(this)
    }
}

impl Drop for DropTargetRefGuard {
    fn drop(&mut self) {
        unsafe { dt_release(self.0) };
    }
}

struct Ole32 {
    ole_initialize: unsafe extern "system" fn(Ptr) -> i32,
    ole_uninitialize: unsafe extern "system" fn(),
    register_drag_drop: unsafe extern "system" fn(Ptr, Ptr) -> i32,
    revoke_drag_drop: unsafe extern "system" fn(Ptr) -> i32,
    release_stg_medium: unsafe extern "system" fn(*mut StgMedium),
}

fn ole32() -> Option<&'static Ole32> {
    static OLE: OnceLock<Option<Ole32>> = OnceLock::new();
    OLE.get_or_init(|| unsafe {
        let h = LoadLibraryExW(
            windows_sys::w!("ole32.dll"),
            null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if h.is_null() {
            return None;
        }
        type FarProc = unsafe extern "system" fn() -> isize;
        Some(Ole32 {
            ole_initialize: std::mem::transmute::<FarProc, unsafe extern "system" fn(Ptr) -> i32>(
                GetProcAddress(h, c"OleInitialize".as_ptr().cast())?,
            ),
            ole_uninitialize: std::mem::transmute::<FarProc, unsafe extern "system" fn()>(
                GetProcAddress(h, c"OleUninitialize".as_ptr().cast())?,
            ),
            register_drag_drop: std::mem::transmute::<
                FarProc,
                unsafe extern "system" fn(Ptr, Ptr) -> i32,
            >(GetProcAddress(
                h,
                c"RegisterDragDrop".as_ptr().cast(),
            )?),
            revoke_drag_drop: std::mem::transmute::<FarProc, unsafe extern "system" fn(Ptr) -> i32>(
                GetProcAddress(h, c"RevokeDragDrop".as_ptr().cast())?,
            ),
            release_stg_medium: std::mem::transmute::<
                FarProc,
                unsafe extern "system" fn(*mut StgMedium),
            >(GetProcAddress(
                h,
                c"ReleaseStgMedium".as_ptr().cast(),
            )?),
        })
    })
    .as_ref()
}

fn hdrop_format_etc() -> FormatEtc {
    FormatEtc {
        cf_format: CF_HDROP,
        ptd: null_mut(),
        dw_aspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL,
    }
}

unsafe fn query_hdrop_paths(hdrop: Ptr) -> Vec<String> {
    let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, null_mut(), 0) };
    let mut paths = Vec::with_capacity(count as usize);
    for i in 0..count {
        let len = unsafe { DragQueryFileW(hdrop, i, null_mut(), 0) } as usize;
        let mut buf = vec![0u16; len + 1];
        let got = unsafe { DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if let Ok(s) = String::from_utf16(&buf[..got])
            && !s.is_empty()
        {
            paths.push(s);
        }
    }
    paths
}

/// Reads `CF_HDROP` file paths from an OLE `IDataObject` and releases its `STGMEDIUM`.
///
/// # Safety
/// `data_obj` must be either null or a valid `IDataObject` COM pointer for the duration of the call.
unsafe fn extract_hdrop_paths(data_obj: Ptr) -> Vec<String> {
    if data_obj.is_null() {
        return Vec::new();
    }
    let fmt = hdrop_format_etc();
    let mut medium = StgMedium {
        tymed: 0,
        data: null_mut(),
        p_unk_for_release: null_mut(),
    };
    let hr = {
        let obj = unsafe { &*data_obj.cast::<IDataObjectRaw>() };
        if obj.vtbl.is_null() {
            E_UNEXPECTED
        } else {
            unsafe { ((*obj.vtbl).get_data)(data_obj, &fmt, &mut medium) }
        }
    };
    let mut paths = Vec::new();
    if hr == S_OK {
        if medium.tymed == TYMED_HGLOBAL && !medium.data.is_null() {
            paths = unsafe { query_hdrop_paths(medium.data) };
        }
        if let Some(ole) = ole32() {
            unsafe { (ole.release_stg_medium)(&mut medium) };
        }
    }
    paths
}

unsafe fn screen_to_client_pt(hwnd: Ptr, pt: PointL) -> (f32, f32) {
    let mut cpt = POINT { x: pt.x, y: pt.y };
    unsafe { ScreenToClient(hwnd, &mut cpt) };
    (cpt.x as f32, cpt.y as f32)
}

unsafe extern "system" fn dt_qi(
    this: *mut Win32DropTarget,
    riid: *const Guid,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() };
    if this.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *riid };
    if id == IID_IUNKNOWN || id == IID_IDROPTARGET {
        unsafe {
            (*this).refs.fetch_add(1, Ordering::Relaxed);
            *out = this.cast();
        }
        S_OK
    } else {
        E_NOINTERFACE
    }
}
unsafe extern "system" fn dt_add_ref(this: *mut Win32DropTarget) -> u32 {
    if this.is_null() {
        return 0;
    }
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}
unsafe extern "system" fn dt_release(this: *mut Win32DropTarget) -> u32 {
    if this.is_null() {
        return 0;
    }
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        unsafe { drop(Box::from_raw(this)) };
        0
    } else {
        prev - 1
    }
}

// SAFETY: effect is either the writable OLE output pointer or null for DragLeave.
unsafe fn catch_drop_callback(effect: *mut u32, run: impl FnOnce() -> i32) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| {
        if !effect.is_null() {
            unsafe { *effect = DROPEFFECT_NONE };
        }
        E_UNEXPECTED
    })
}

unsafe extern "system" fn dt_drag_enter(
    this: *mut Win32DropTarget,
    data_obj: Ptr,
    _keys: u32,
    pt: PointL,
    effect: *mut u32,
) -> i32 {
    if this.is_null() || effect.is_null() {
        return E_POINTER;
    }
    let run = || {
        let _pin = unsafe { DropTargetRefGuard::acquire(this) };
        let hwnd = unsafe { (*this).hwnd };
        let applied = unsafe {
            super::OleDropSlot::run_after_foreign_call(
                &raw const (*this).slot,
                || {
                    let fmt = hdrop_format_etc();
                    let has_hdrop = !data_obj.is_null() && {
                        let obj = &*data_obj.cast::<IDataObjectRaw>();
                        !obj.vtbl.is_null() && ((*obj.vtbl).query_get_data)(data_obj, &fmt) == S_OK
                    };
                    // Eagerly peek CF_HDROP paths on DragEnter so hover drop targets can inspect
                    // dragged filenames/extensions before Drop (matching macOS and X11). Delayed-render
                    // sources that reject GetData until Drop gracefully fall back to `Vec::new()`.
                    has_hdrop.then(|| extract_hdrop_paths(data_obj))
                },
                |slot, st_ptr, maybe_paths| {
                    let ok = maybe_paths.is_some();
                    slot.has_files.set(ok);
                    if let Some(paths) = maybe_paths {
                        let (x, y) = screen_to_client_pt(hwnd, pt);
                        let st = &mut *st_ptr;
                        st.events
                            .push_file_drop(InboundDropEvent::Enter(DropData::Files(paths)));
                        st.events.push_file_drop(InboundDropEvent::Hover { x, y });
                        post_win32_embedded_wake(hwnd, st);
                        *effect &= DROPEFFECT_COPY;
                    } else {
                        *effect = DROPEFFECT_NONE;
                    }
                },
            )
        };
        if applied.is_some() {
            S_OK
        } else {
            unsafe { *effect = DROPEFFECT_NONE };
            E_UNEXPECTED
        }
    };
    unsafe { catch_drop_callback(effect, run) }
}
unsafe extern "system" fn dt_drag_over(
    this: *mut Win32DropTarget,
    _keys: u32,
    pt: PointL,
    effect: *mut u32,
) -> i32 {
    if this.is_null() || effect.is_null() {
        return E_POINTER;
    }
    let run = || {
        let _pin = unsafe { DropTargetRefGuard::acquire(this) };
        let dt = unsafe { &*this };
        let Some(st_ptr) = dt.slot.state_ptr() else {
            unsafe { *effect = DROPEFFECT_NONE };
            return E_UNEXPECTED;
        };
        if dt.slot.has_files.get() {
            let (x, y) = unsafe { screen_to_client_pt(dt.hwnd, pt) };
            let st = unsafe { &mut *st_ptr };
            st.events.push_file_drop(InboundDropEvent::Hover { x, y });
            post_win32_embedded_wake(dt.hwnd, st);
            unsafe { *effect &= DROPEFFECT_COPY };
        } else {
            unsafe { *effect = DROPEFFECT_NONE };
        }
        S_OK
    };
    unsafe { catch_drop_callback(effect, run) }
}
unsafe extern "system" fn dt_drag_leave(this: *mut Win32DropTarget) -> i32 {
    if this.is_null() {
        return E_POINTER;
    }
    let run = || {
        let _pin = unsafe { DropTargetRefGuard::acquire(this) };
        let dt = unsafe { &*this };
        if let Some(st_ptr) = dt.slot.state_ptr()
            && dt.slot.has_files.replace(false)
        {
            let st = unsafe { &mut *st_ptr };
            st.events.push_file_drop(InboundDropEvent::Leave);
            post_win32_embedded_wake(dt.hwnd, st);
        }
        S_OK
    };
    unsafe { catch_drop_callback(null_mut(), run) }
}
unsafe extern "system" fn dt_drop(
    this: *mut Win32DropTarget,
    data_obj: Ptr,
    _keys: u32,
    pt: PointL,
    effect: *mut u32,
) -> i32 {
    if this.is_null() || effect.is_null() {
        return E_POINTER;
    }
    let run = || {
        let _pin = unsafe { DropTargetRefGuard::acquire(this) };
        let hwnd = unsafe { (*this).hwnd };
        let applied = unsafe {
            (*this).slot.has_files.set(false);
            super::OleDropSlot::run_after_foreign_call(
                &raw const (*this).slot,
                || extract_hdrop_paths(data_obj),
                |_slot, st_ptr, paths| {
                    let st = &mut *st_ptr;
                    if !paths.is_empty() {
                        let (x, y) = screen_to_client_pt(hwnd, pt);
                        st.events.push_file_drop(InboundDropEvent::Hover { x, y });
                        st.events
                            .push_file_drop(InboundDropEvent::Drop(DropData::Files(paths)));
                        post_win32_embedded_wake(hwnd, st);
                        *effect &= DROPEFFECT_COPY;
                    } else {
                        st.events.push_file_drop(InboundDropEvent::Leave);
                        post_win32_embedded_wake(hwnd, st);
                        *effect = DROPEFFECT_NONE;
                    }
                },
            )
        };
        if applied.is_some() {
            S_OK
        } else {
            unsafe { *effect = DROPEFFECT_NONE };
            E_UNEXPECTED
        }
    };
    unsafe { catch_drop_callback(effect, run) }
}

static DROP_TARGET_VTBL: IDropTargetVtbl = IDropTargetVtbl {
    query_interface: dt_qi,
    add_ref: dt_add_ref,
    release: dt_release,
    drag_enter: dt_drag_enter,
    drag_over: dt_drag_over,
    drag_leave: dt_drag_leave,
    drop_fn: dt_drop,
};

/// Creating-thread-pinned OLE `IDropTarget` registration guard.
///
/// Windows `RegisterDragDrop` / `RevokeDragDrop` and `OleInitialize` / `OleUninitialize` are
/// strictly STA-thread-affine. `DropTargetPin` records the creating thread ID and enforces that
/// revocation and OLE teardown only execute on that thread while always detaching the Rust
/// `Win32State` pointer atomically to prevent UAF on any late COM callback.
struct DropTargetPin {
    hwnd: Ptr,
    drop_target: *mut Win32DropTarget,
    owner_thread_id: u32,
    ole_inited: bool,
}

impl DropTargetPin {
    fn register(hwnd: Ptr, state: *mut Win32State) -> Self {
        let owner_thread_id = unsafe { GetCurrentThreadId() };
        let mut drop_target: *mut Win32DropTarget = null_mut();
        let mut ole_inited = false;
        if let Some(ole) = ole32() {
            let hr = unsafe { (ole.ole_initialize)(null_mut()) };
            if hr == S_OK || hr == S_FALSE {
                ole_inited = true;
                let dt = Box::into_raw(Box::new(Win32DropTarget {
                    vtbl: &DROP_TARGET_VTBL,
                    refs: AtomicU32::new(1),
                    hwnd,
                    slot: super::OleDropSlot::new(state),
                }));
                if unsafe { (ole.register_drag_drop)(hwnd, dt.cast()) } == S_OK {
                    drop_target = dt;
                    unsafe {
                        (*state).drop_target = dt;
                        (*state).drag_drop_registered = true;
                    }
                } else {
                    unsafe { dt_release(dt) };
                }
            }
        }
        if drop_target.is_null() {
            unsafe { DragAcceptFiles(hwnd, 1) };
        }
        Self {
            hwnd,
            drop_target,
            owner_thread_id,
            ole_inited,
        }
    }

    fn revoke_and_detach(&mut self, state: *mut Win32State) {
        let current_tid = unsafe { GetCurrentThreadId() };
        let on_owner_thread = current_tid == self.owner_thread_id;
        debug_assert!(
            on_owner_thread,
            "Win32 OLE DropTarget must be torn down on its creating thread (owner={}, current={})",
            self.owner_thread_id, current_tid
        );
        unsafe {
            if !self.drop_target.is_null() {
                (*self.drop_target).slot.detach();
                if !state.is_null() {
                    (*state).drop_target = null_mut();
                    if (*state).drag_drop_registered {
                        (*state).drag_drop_registered = false;
                        if on_owner_thread
                            && (*state).alive
                            && let Some(ole) = ole32()
                        {
                            let _ = (ole.revoke_drag_drop)(self.hwnd);
                        }
                    }
                }
                dt_release(self.drop_target);
                self.drop_target = null_mut();
            }
        }
    }

    fn uninit_ole(&mut self) {
        if self.ole_inited {
            let current_tid = unsafe { GetCurrentThreadId() };
            let on_owner_thread = current_tid == self.owner_thread_id;
            debug_assert!(
                on_owner_thread,
                "Win32 OleUninitialize must run on the OleInitialize thread (owner={}, current={})",
                self.owner_thread_id, current_tid
            );
            if on_owner_thread && let Some(ole) = ole32() {
                unsafe { (ole.ole_uninitialize)() };
            }
            self.ole_inited = false;
        }
    }
}

/// Thread-affine Win32 named mutex handle (`CreateMutexW` / `ReleaseMutex`).
///
/// Intentionally `!Send` and `!Sync`: Windows `ReleaseMutex` fails with `ERROR_NOT_OWNER` if
/// invoked from a thread other than the acquiring thread, which would leave the mutex permanently
/// locked until thread exit.
#[derive(Debug)]
pub(super) struct Win32NamedMutex {
    handle: Ptr,
    owned: bool,
    owner_thread_id: u32,
}

impl Win32NamedMutex {
    pub(super) fn acquire(name: &str, timeout_ms: u32) -> Self {
        let owner_thread_id = unsafe { GetCurrentThreadId() };
        let wide_name = wide(name);
        let handle = unsafe { CreateMutexW(null(), 0, wide_name.as_ptr()) };
        if handle.is_null() {
            return Self {
                handle: null_mut(),
                owned: false,
                owner_thread_id,
            };
        }
        let wait = unsafe { WaitForSingleObject(handle, timeout_ms) };
        let owned = wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED;
        Self {
            handle,
            owned,
            owner_thread_id,
        }
    }
}

impl Drop for Win32NamedMutex {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            let current_tid = unsafe { GetCurrentThreadId() };
            debug_assert_eq!(
                current_tid, self.owner_thread_id,
                "Win32NamedMutex dropped on wrong thread (owner={}, current={})",
                self.owner_thread_id, current_tid
            );
            unsafe {
                if self.owned && current_tid == self.owner_thread_id {
                    let _ = ReleaseMutex(self.handle);
                }
                let _ = CloseHandle(self.handle);
            }
            self.handle = null_mut();
            self.owned = false;
        }
    }
}

#[derive(Debug)]
pub(super) struct Win32Wake {
    event: Ptr,
    wake_hwnd: AtomicUsize,
    targets: Mutex<super::Win32WakeTargets>,
    wake_posted: AtomicBool,
    wake_missed: AtomicBool,
}
unsafe impl Send for Win32Wake {}
unsafe impl Sync for Win32Wake {}
impl Win32Wake {
    fn new() -> Self {
        Self {
            event: unsafe { CreateEventW(null_mut(), 0, 0, null()) },
            wake_hwnd: AtomicUsize::new(0),
            targets: Mutex::new(super::Win32WakeTargets::default()),
            wake_posted: AtomicBool::new(false),
            wake_missed: AtomicBool::new(false),
        }
    }
    fn raw(&self) -> Ptr {
        self.event
    }
    fn sync_active_hwnd(&self, prev: usize, next: usize) {
        self.wake_hwnd.store(next, Ordering::Release);
        if next == 0 {
            self.wake_posted.store(false, Ordering::SeqCst);
            self.wake_missed.store(false, Ordering::SeqCst);
        } else if prev != next {
            // Switching active HWND (e.g. parent detached while popup stays live): clear any
            // latched posted flag from the previous HWND so wakes can fire immediately on `next`.
            self.wake_posted.store(false, Ordering::SeqCst);
        }
    }
    fn register_wake_hwnd(&self, hwnd: Ptr, is_primary: bool) {
        let mut targets = self.targets.lock().unwrap_or_else(PoisonError::into_inner);
        let prev = targets.active();
        let next = targets.register(hwnd as usize, is_primary);
        self.sync_active_hwnd(prev, next);
    }
    fn unregister_wake_hwnd(&self, hwnd: Ptr) {
        let mut targets = self.targets.lock().unwrap_or_else(PoisonError::into_inner);
        let prev = targets.active();
        let next = targets.unregister(hwnd as usize);
        self.sync_active_hwnd(prev, next);
    }
    fn mark_posted(&self) {
        self.wake_posted.store(true, Ordering::SeqCst);
    }
    fn clear_posted(&self) {
        self.wake_posted.store(false, Ordering::SeqCst);
    }
    fn clear_missed(&self) {
        self.wake_missed.store(false, Ordering::SeqCst);
    }
    fn take_missed(&self) -> bool {
        self.wake_missed.swap(false, Ordering::SeqCst)
    }
    pub(super) fn wake(&self) {
        if !self.event.is_null() {
            unsafe { SetEvent(self.event) };
        }
        let hwnd = self.wake_hwnd.load(Ordering::Acquire) as Ptr;
        if !hwnd.is_null() {
            if self.wake_posted.swap(true, Ordering::SeqCst) {
                self.wake_missed.store(true, Ordering::SeqCst);
                // Dekker re-check: if the UI thread just unlatched `wake_posted` and already read
                // `wake_missed == false`, post `WM_MORF_WAKE` now so this wake can never be lost.
                if self.wake_posted.swap(true, Ordering::SeqCst) {
                    return;
                }
            }
            for attempt in 0..2 {
                if unsafe { PostMessageW(hwnd, WM_MORF_WAKE, 0, 0) } != 0 {
                    return;
                }
                self.clear_posted();
                if attempt != 0 || self.wake_posted.swap(true, Ordering::SeqCst) {
                    break;
                }
            }
        }
    }
}
impl Drop for Win32Wake {
    fn drop(&mut self) {
        if !self.event.is_null() {
            unsafe { CloseHandle(self.event) };
            self.event = null_mut();
        }
    }
}

/// Whether `ntdll.dll` exports `wine_get_version`.
pub(crate) fn under_wine() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    // SAFETY: `ntdll.dll` is loaded in every process, and both names are static C strings.
    unsafe {
        let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
    }
}

/// Whether a Windows contrast theme is on.
pub(crate) fn high_contrast() -> bool {
    const SPI_GETHIGHCONTRAST: u32 = 0x0042;
    const HCF_HIGHCONTRASTON: u32 = 1;
    #[repr(C)]
    struct HighContrastW {
        size: u32,
        flags: u32,
        scheme: *mut u16,
    }
    let mut info = HighContrastW {
        size: size_of::<HighContrastW>() as u32,
        flags: 0,
        scheme: null_mut(),
    };
    // SAFETY: this action fills one `HIGHCONTRASTW` whose size field is set; the system keeps the
    // scheme string, which is not read here.
    let ok = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.size,
            (&raw mut info).cast(),
            0,
        )
    };
    ok != 0 && info.flags & HCF_HIGHCONTRASTON != 0
}

/// Whether "Animation effects" is off in the Windows settings.
pub(crate) fn reduced_motion() -> bool {
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    let mut animations = 1_i32;
    // SAFETY: this action writes one `BOOL` to the pointer.
    let ok = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&raw mut animations).cast(),
            0,
        )
    };
    ok != 0 && animations == 0
}

const APPBAR_CALLBACK_MSG: u32 = 0x042A;
const WM_MORF_WAKE: u32 = 0x042B;
const WM_TIMER_MSG: u32 = 0x0113;
const EMBEDDED_PUMP_TIMER_ID: usize = 0x4D4F_5246;
const MODAL_SIZEMOVE_TIMER_ID: usize = 0x4D4F_5247;
const WM_NCCREATE_MSG: u32 = 0x0081;
const WM_ENTERSIZEMOVE_MSG: u32 = 0x0231;
const WM_EXITSIZEMOVE_MSG: u32 = 0x0232;

struct Win32AppBarState {
    options: crate::shell::DockOptions,
    registered: bool,
    in_sync: bool,
    fullscreen_obscured: bool,
    visible: bool,
    taskbar_created_msg: u32,
}

struct Win32State {
    events: NativeInputQueue,
    scale: ScaleState,
    refresh_hz: f64,
    last_monitor: HMONITOR,
    tracking_mouse: bool,
    buttons_down: NativeButtons,
    last_pos: (f32, f32),
    last_input_time: u32,
    lbutton_up_seq: u64,
    high_surrogate: Option<u16>,
    cursor: Ptr,
    alive: bool,
    style: u32,
    ex_style: u32,
    standalone: bool,
    resizable: bool,
    configured_size: (u32, u32),
    min_logical: Option<(u32, u32)>,
    resize_limits: super::WindowResizeLimits,
    parent: Ptr,
    keys: crate::keys::KeyGate,
    skip_char: bool,
    last_keydown_vk: Option<u32>,
    ime_composing: bool,
    ime_rect: Option<crate::LogicalRect>,
    drop_target: *mut Win32DropTarget,
    drag_drop_registered: bool,
    appbar: Option<Win32AppBarState>,
    wake_signal: Arc<Win32Wake>,
    embedded_wake: Option<super::EmbeddedWakeCallback>,
    wake_posted: bool,
    wake_timer_ms: Option<u32>,
    in_size_move: bool,
    modal_timer_armed: bool,
    modal_tick_active: bool,
    wake_fairness: super::Win32WakeFairness,
    granted_backdrop: crate::Backdrop,
    bg_color: Option<[u8; 4]>,
    gpu_owned: bool,
    access: super::win32_access::WindowAccess,
}

impl Win32State {
    /// Applies a reasoned input reset. Returns `true` if `PointerCancel` was emitted.
    ///
    /// Preserves `skip_char` on focus loss so a queued `WM_CHAR` from a host-forwarded key
    /// cannot leak in; the next keydown resets `skip_char`.
    fn reset_input(&mut self, reason: ResetReason) -> bool {
        if self.keys.reset_for(reason) {
            self.high_surrogate = None;
            self.last_keydown_vk = None;
            if std::mem::take(&mut self.ime_composing) {
                self.events.push_ime(NativeImeEvent::Clear);
            }
        }
        apply_pointer_reset(reason, &mut self.buttons_down, false, &mut self.events)
    }
}

/// Panic-safe RAII guard that keeps `wake_posted` and `Win32Wake::wake_posted` latched across
/// `cb.invoke()` so re-entrant `wake()` calls during rendering cannot self-requeue 0 ms
/// `WM_MORF_WAKE` messages and starve the host UI thread.
struct WakePostedGuard {
    hwnd: Ptr,
    signal: Arc<Win32Wake>,
}

impl Drop for WakePostedGuard {
    fn drop(&mut self) {
        self.signal.clear_posted();
        // SAFETY: Re-verify the HWND is still alive and holds a live `Win32State` because
        // `cb.invoke()` may destroy this child window.
        if unsafe { IsWindow(self.hwnd) } != 0 {
            let live_ptr = unsafe { GetWindowLongPtrW(self.hwnd, -21) } as *mut Win32State;
            if !live_ptr.is_null() {
                unsafe { (*live_ptr).wake_posted = false };
            }
        }
    }
}

/// Panic-safe RAII guard that prevents re-entrant modal size/move timer ticks while Windows runs
/// its nested modal drag loop inside `DefWindowProcW`.
struct ModalTickGuard {
    hwnd: Ptr,
}

impl Drop for ModalTickGuard {
    fn drop(&mut self) {
        // SAFETY: Re-verify the HWND is still alive and holds a live `Win32State` because
        // pumping during modal drag may close and destroy the window.
        if unsafe { IsWindow(self.hwnd) } != 0 {
            let live_ptr = unsafe { GetWindowLongPtrW(self.hwnd, -21) } as *mut Win32State;
            if !live_ptr.is_null() {
                unsafe { (*live_ptr).modal_tick_active = false };
            }
        }
    }
}

fn arm_win32_wake_timer_ms(hwnd: Ptr, st: &mut Win32State, ms: u32) {
    if st.wake_timer_ms == Some(ms) {
        return;
    }
    if unsafe { SetTimer(hwnd, EMBEDDED_PUMP_TIMER_ID, ms, None) } != 0 {
        st.wake_timer_ms = Some(ms);
    } else if st.wake_timer_ms.is_none() {
        st.wake_signal.wake();
    }
}

fn post_win32_embedded_wake(hwnd: Ptr, st: &mut Win32State) {
    if !st.alive || st.embedded_wake.is_none() {
        return;
    }
    // During an overload cooldown, defer passive wakes (e.g. `WM_PAINT` / `Expose`) onto the
    // lower-priority `WM_TIMER` instead of posting a 0 ms `WM_MORF_WAKE` that preempts host
    // `WM_TIMER` / `WM_PAINT` inside `PeekMessageW`.
    if !st.events.has_user_input()
        && let Some(delay_ms) = st.wake_fairness.cooldown_remaining_ms(Instant::now())
    {
        arm_win32_wake_timer_ms(hwnd, st, delay_ms);
        return;
    }
    if !st.wake_posted {
        st.wake_posted = true;
        // SAFETY: `hwnd` is a live window handle on this thread; posting `WM_MORF_WAKE` is async.
        if unsafe { PostMessageW(hwnd, WM_MORF_WAKE, 0, 0) } == 0 {
            st.wake_posted = false;
            arm_win32_wake_timer_ms(hwnd, st, 1);
        }
    }
}

fn sync_win32_wake_timer(hwnd: Ptr, outcome: super::EmbeddedWakeOutcome) {
    sync_win32_wake_timer_with_elapsed(hwnd, outcome, None, false);
}

fn sync_win32_wake_timer_with_elapsed(
    hwnd: Ptr,
    outcome: super::EmbeddedWakeOutcome,
    elapsed: Option<std::time::Duration>,
    wake_missed: bool,
) {
    if matches!(outcome, super::EmbeddedWakeOutcome::Reentrant) {
        return;
    }
    // Re-query `GWLP_USERDATA` after invoking `embedded_wake` because the pump callback may have
    // closed and destroyed this child window, freeing its `Win32State`.
    // SAFETY: `IsWindow` and `GetWindowLongPtrW` are valid on the owning UI thread.
    if unsafe { IsWindow(hwnd) } == 0 {
        return;
    }
    let live_ptr = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
    if live_ptr.is_null() {
        return;
    }
    let st = unsafe { &mut *live_ptr };
    let now = Instant::now();
    if let Some(dur) = elapsed {
        st.wake_fairness.record_invoke_duration(now, dur);
    }
    let effective = if !st.alive || st.embedded_wake.is_none() {
        super::EmbeddedWakeOutcome::Idle
    } else {
        let (resolved, post_now) = super::win32_resolve_wake_outcome(
            outcome,
            wake_missed,
            !st.events.is_empty(),
            st.events.has_user_input(),
        );
        if post_now {
            post_win32_embedded_wake(hwnd, st);
        }
        resolved
    };
    match st
        .wake_fairness
        .next_timer_action(st.wake_timer_ms, effective, now)
    {
        super::Win32TimerAction::Arm(ms) => {
            arm_win32_wake_timer_ms(hwnd, st, ms);
        }
        super::Win32TimerAction::Disarm => {
            st.wake_timer_ms = None;
            unsafe { KillTimer(hwnd, EMBEDDED_PUMP_TIMER_ID) };
        }
        super::Win32TimerAction::NoChange => {}
    }
}

/// Dispatches all queued Win32 messages on the calling UI thread without borrowing any
/// `NativeWindow`, allowing top-level standalone hosts to safely handle re-entrant `WM_SIZE` /
/// `MODAL_SIZEMOVE_TIMER_ID` wake callbacks during Windows' modal drag-resize loop.
pub(super) fn pump_standalone_thread_messages() {
    let mut m = MSG::default();
    // SAFETY: `PeekMessageW` / `TranslateMessage` / `DispatchMessageW` operate strictly on the
    // calling thread's Win32 message queue.
    while unsafe { PeekMessageW(&mut m, null_mut(), 0, 0, 1) } != 0 {
        unsafe {
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

fn run_win32_embedded_wake(hwnd: Ptr, ptr: *mut Win32State, from_wake_msg: bool) {
    let (cb, wake_signal, decision) = {
        // SAFETY: `ptr` is valid on entry to `wnd_proc` before any foreign callback runs.
        let st = unsafe { &mut *ptr };
        let cb = st.embedded_wake.clone();
        let wake_signal = Arc::clone(&st.wake_signal);
        if cb.is_none() {
            if from_wake_msg {
                st.wake_posted = false;
                wake_signal.clear_posted();
            } else if st.wake_timer_ms.take().is_some() {
                // SAFETY: `hwnd` is live and owns `EMBEDDED_PUMP_TIMER_ID`.
                unsafe { KillTimer(hwnd, EMBEDDED_PUMP_TIMER_ID) };
            }
            return;
        }
        let has_local_user_input = st.events.has_user_input();
        // SAFETY: `GetQueueStatus` inspects the calling UI thread's input queue without mutating it.
        let host_input_queued =
            !has_local_user_input && unsafe { GetQueueStatus(QS_KEY | QS_MOUSEBUTTON) } != 0;
        let decision = st.wake_fairness.decide_before_invoke(
            Instant::now(),
            has_local_user_input,
            host_input_queued,
        );
        match decision {
            super::Win32WakeDecision::Defer(delay_ms) => {
                if from_wake_msg {
                    st.wake_posted = false;
                    wake_signal.clear_posted();
                }
                arm_win32_wake_timer_ms(hwnd, st, delay_ms);
            }
            super::Win32WakeDecision::Invoke => {
                // Keep both wake flags latched through `cb.invoke()` so self-wakes during
                // rendering cannot enqueue a 0 ms `WM_MORF_WAKE` storm, while recording any
                // missed wakes for post-invoke upgrade.
                st.wake_posted = true;
                wake_signal.mark_posted();
                wake_signal.clear_missed();
            }
        }
        (cb, wake_signal, decision)
    };
    if matches!(decision, super::Win32WakeDecision::Defer(_)) {
        return;
    }
    if let Some(cb) = cb {
        let wake_signal_after = Arc::clone(&wake_signal);
        let wake_guard = WakePostedGuard {
            hwnd,
            signal: wake_signal,
        };
        let t0 = Instant::now();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb.invoke()))
            .unwrap_or(super::EmbeddedWakeOutcome::Idle);
        let elapsed = t0.elapsed();
        drop(wake_guard);
        let wake_missed = wake_signal_after.take_missed();
        sync_win32_wake_timer_with_elapsed(hwnd, outcome, Some(elapsed), wake_missed);
    }
}

fn enumerate_win32_monitors() -> Vec<(HMONITOR, String, RECT)> {
    unsafe extern "system" fn visit(mon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        let out = unsafe { &mut *(data as *mut Vec<(HMONITOR, String, RECT)>) };
        let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe {
            GetMonitorInfoW(
                mon,
                (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>(),
            )
        } != 0
        {
            let len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..len]);
            if !name.is_empty() {
                out.push((mon, name, info.monitorInfo.rcMonitor));
            }
        }
        1
    }
    let mut monitors = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(visit),
            (&mut monitors as *mut Vec<(HMONITOR, String, RECT)>) as LPARAM,
        );
    }
    monitors
}

pub(super) fn dock_outputs() -> Vec<String> {
    enumerate_win32_monitors()
        .into_iter()
        .map(|(_, name, _)| name)
        .collect()
}

fn resolve_appbar_monitor_rect(hwnd: Ptr, output: Option<&str>) -> (i32, i32, i32, i32) {
    if let Some(want) = output
        && let Some((_, _, rc)) = enumerate_win32_monitors()
            .into_iter()
            .find(|(_, name, _)| name == want)
    {
        return (rc.left, rc.top, rc.right, rc.bottom);
    }
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            (
                mi.rcMonitor.left,
                mi.rcMonitor.top,
                mi.rcMonitor.right,
                mi.rcMonitor.bottom,
            )
        } else {
            (0, 0, 1920, 1080)
        }
    }
}

struct AppBarSyncGuard(*mut Win32State);
impl Drop for AppBarSyncGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                if let Some(ab) = (*self.0).appbar.as_mut() {
                    ab.in_sync = false;
                }
            }
        }
    }
}

fn appbar_data(hwnd: Ptr) -> APPBARDATA {
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: APPBAR_CALLBACK_MSG,
        ..Default::default()
    }
}

fn remove_appbar(hwnd: Ptr, state_ptr: *mut Win32State) {
    if hwnd.is_null() || state_ptr.is_null() {
        return;
    }
    let was_registered = unsafe {
        (*state_ptr)
            .appbar
            .as_mut()
            .is_some_and(|ab| std::mem::replace(&mut ab.registered, false))
    };
    if was_registered {
        let mut abd = appbar_data(hwnd);
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
    }
}

fn apply_appbar(hwnd: Ptr, state_ptr: *mut Win32State) -> Option<(u32, u32)> {
    if hwnd.is_null() || state_ptr.is_null() {
        return None;
    }
    let (opts, mut registered, obscured) = unsafe {
        let ab = (*state_ptr).appbar.as_mut()?;
        if ab.in_sync || !ab.visible {
            return None;
        }
        ab.in_sync = true;
        (ab.options.clone(), ab.registered, ab.fullscreen_obscured)
    };
    let _sync_guard = AppBarSyncGuard(state_ptr);
    if !registered {
        let mut reg_abd = appbar_data(hwnd);
        registered = unsafe { SHAppBarMessage(ABM_NEW, &mut reg_abd) } != 0;
        unsafe {
            if let Some(ab) = (*state_ptr).appbar.as_mut() {
                ab.registered = registered;
            }
        }
    }
    let mon_rect = resolve_appbar_monitor_rect(hwnd, opts.output.as_deref());
    let scale = scale_for_dpi(dpi_for_window(hwnd));
    let (u_edge, (mut rl, mut rt, mut rr, mut rb)) =
        super::dock::win32_appbar_edge_and_rect(opts.edge, opts.thickness_px, scale, mon_rect);
    if registered {
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            uCallbackMessage: APPBAR_CALLBACK_MSG,
            uEdge: u_edge,
            rc: RECT {
                left: rl,
                top: rt,
                right: rr,
                bottom: rb,
            },
            ..Default::default()
        };
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        }
        let mw = mon_rect.2.saturating_sub(mon_rect.0).max(1);
        let mh = mon_rect.3.saturating_sub(mon_rect.1).max(1);
        let span = match opts.edge {
            crate::shell::DockEdge::Left | crate::shell::DockEdge::Right => mw,
            crate::shell::DockEdge::Top | crate::shell::DockEdge::Bottom => mh,
        };
        let thick = (super::dock::scale_dock_thickness_px(opts.thickness_px, scale) as i32)
            .min((span.max(2) / 2).max(1));
        match opts.edge {
            crate::shell::DockEdge::Left => abd.rc.right = abd.rc.left.saturating_add(thick),
            crate::shell::DockEdge::Right => abd.rc.left = abd.rc.right.saturating_sub(thick),
            crate::shell::DockEdge::Top => abd.rc.bottom = abd.rc.top.saturating_add(thick),
            crate::shell::DockEdge::Bottom => abd.rc.top = abd.rc.bottom.saturating_sub(thick),
        }
        unsafe {
            SHAppBarMessage(ABM_SETPOS, &mut abd);
        }
        (rl, rt, rr, rb) = (abd.rc.left, abd.rc.top, abd.rc.right, abd.rc.bottom);
    }
    let (pw, ph) = (rr.saturating_sub(rl).max(1), rb.saturating_sub(rt).max(1));
    let mut cur = RECT::default();
    let have_rect = unsafe { GetWindowRect(hwnd, &mut cur) } != 0;
    if !have_rect || cur.left != rl || cur.top != rt || cur.right != rr || cur.bottom != rb {
        unsafe {
            SetWindowPos(
                hwnd,
                if obscured { HWND_BOTTOM } else { HWND_TOPMOST },
                rl,
                rt,
                pw,
                ph,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
    }
    let size = (pw as u32, ph as u32);
    unsafe {
        (*state_ptr).configured_size = size;
    }
    Some(size)
}

fn win32_decode_pending_char(wparam: usize) -> String {
    let unit = (wparam & 0xFFFF) as u16;
    // UTF-16 surrogates from `VK_PACKET` / supplementary Unicode input must read as non-empty
    // non-numeric text so `FieldClaim::Text` admits both halves and `FieldClaim::Numeric` rejects them.
    if (0xD800..=0xDFFF).contains(&unit) {
        return String::from("\u{FFFD}");
    }
    char::from_u32(u32::from(unit))
        .filter(|c| !c.is_control())
        .map_or_else(String::new, |c| c.to_string())
}

/// Peeks a queued `WM_CHAR` (`0x0102`) or `WM_DEADCHAR` (`0x0103`) message for `hwnd`.
///
/// Returns `None` when no character/dead-character message is queued, or `Some(text)` when one is
/// present (including European dead keys so `FieldClaim::Text` admits them).
fn pending_char(hwnd: Ptr) -> Option<String> {
    let mut m = MSG::default();
    if unsafe { PeekMessageW(&mut m, hwnd, 0x0102, 0x0103, 0) } == 0 {
        return None;
    }
    Some(win32_decode_pending_char(m.wParam))
}

#[inline]
const fn win32_next_skip_char(pressed: bool, kept: bool, has_pending_char: bool) -> bool {
    pressed && !kept && has_pending_char
}

#[inline]
const fn win32_lparam_is_repeat(pressed: bool, lp: isize) -> bool {
    pressed && ((lp as usize) & (1usize << 30)) != 0
}

#[inline]
fn win32_is_embedded_child(parent: Ptr, style: u32) -> bool {
    win32_is_embedded_child_flags(!parent.is_null(), style)
}

#[inline]
fn win32_should_focus_on_lbutton_down(parent: Ptr, style: u32, wants_any_key: bool) -> bool {
    !win32_is_embedded_child(parent, style) || wants_any_key
}

#[inline]
fn win32_should_return_focus_to_parent(parent: Ptr, style: u32) -> bool {
    win32_is_embedded_child(parent, style)
}

/// Style and extended style for floating plugin popups (`open_top_level`).
///
/// Always includes `WS_CLIPCHILDREN` for D3D11/child-control hygiene. Owned popups omit global
/// `WS_EX_TOPMOST` because Win32 ownership already keeps them above the owner DAW window without
/// covering unrelated applications; only unowned tool windows request `WS_EX_TOPMOST`.
#[inline]
const fn win32_popup_window_styles(resizable: bool, has_owner: bool) -> (u32, u32) {
    let style =
        WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN | if resizable { WS_THICKFRAME } else { 0 };
    let ex_style = if has_owner {
        WS_EX_TOOLWINDOW
    } else {
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST
    };
    (style, ex_style)
}

/// Initial `(x, y)` passed to `CreateWindowExW`: standalone top-level windows use `CW_USEDEFAULT`
/// so Windows cascades them naturally instead of pinning them to `(0, 0)`.
#[inline]
const fn win32_initial_window_pos(is_standalone: bool) -> (i32, i32) {
    const CW_USEDEFAULT_I32: i32 = 0x8000_0000_u32 as i32;
    if is_standalone {
        (CW_USEDEFAULT_I32, CW_USEDEFAULT_I32)
    } else {
        (0, 0)
    }
}

/// Returns `true` when `StretchDIBits` succeeded (`> 0` scan lines copied, or empty `h == 0`).
#[inline]
const fn win32_stretch_dibits_succeeded(result: i32, height: u32) -> bool {
    !(result <= 0 && height > 0)
}

/// Whether `WM_SYSKEYDOWN` (`0x0104`) / `WM_SYSKEYUP` (`0x0105`) should be forwarded to
/// `DefWindowProcW`. Only `Alt+F4` (`0x73`) and top-level `Alt+Space` (`0x20`) are forwarded; all
/// other `Alt` / `Alt+<key>` combinations return `0` to prevent `SC_KEYMENU` menu-bar hijack and
/// system error beeps.
#[inline]
const fn win32_should_forward_syskey(vk: u32, is_embedded_child: bool) -> bool {
    vk == 0x73 || (!is_embedded_child && vk == 0x20)
}

/// Whether `WM_SYSCHAR` (`0x0106`) should be forwarded to `DefWindowProcW`.
///
/// Only top-level `Alt+Space` (`0x20`) opens the system menu; other `WM_SYSCHAR` messages return
/// `0` so Windows does not emit the menu-mnemonic error beep.
#[inline]
const fn win32_should_forward_syschar(wparam: usize, is_embedded_child: bool) -> bool {
    !is_embedded_child && wparam == 0x20
}

/// Whether `WM_SYSCOMMAND` (`0x0112`) should be suppressed (`return 0`).
///
/// Suppresses `SC_KEYMENU` (`0xF100`, masked by `0xFFF0` per MSDN) unless `lparam == VK_SPACE`
/// (`0x20`) on a top-level window.
#[inline]
const fn win32_should_suppress_syscommand(
    wparam: usize,
    lparam: isize,
    is_embedded_child: bool,
) -> bool {
    const SC_KEYMENU: usize = 0xF100;
    const VK_SPACE: isize = 0x20;
    (wparam & 0xFFF0) == SC_KEYMENU && (is_embedded_child || lparam != VK_SPACE)
}

fn admit_key(
    st: &mut Win32State,
    msg: u32,
    wp: usize,
    lp: isize,
    pending: Option<String>,
) -> Option<NativeKey> {
    let pressed = matches!(msg, 0x0100 | 0x0104);
    let (key, mods) = (win_vk(wp as u32), win_mods());
    let has_pending_char = pending.is_some();
    let text = pending.unwrap_or_default();
    let is_repeat = win32_lparam_is_repeat(pressed, lp);
    let phys = crate::keys::win32_physical_code(lp);
    let (kept, resolved) = st
        .keys
        .admit_and_resolve_key(phys, key, &text, mods, pressed, is_repeat);
    if pressed {
        st.skip_char = win32_next_skip_char(pressed, kept, has_pending_char);
    }
    if !kept {
        unsafe { PostMessageW(st.parent, msg, wp, lp) };
        st.events.pass_key(resolved, mods, pressed, None);
        return None;
    }
    Some(resolved)
}

fn win32_key_to_vk(key: NativeKey) -> Option<u32> {
    match key {
        NativeKey::Backspace => Some(0x08),
        NativeKey::Tab => Some(0x09),
        NativeKey::Enter => Some(0x0D),
        NativeKey::Escape => Some(0x1B),
        NativeKey::Space => Some(0x20),
        NativeKey::PageUp => Some(0x21),
        NativeKey::PageDown => Some(0x22),
        NativeKey::End => Some(0x23),
        NativeKey::Home => Some(0x24),
        NativeKey::Left => Some(0x25),
        NativeKey::Up => Some(0x26),
        NativeKey::Right => Some(0x27),
        NativeKey::Down => Some(0x28),
        NativeKey::Insert => Some(0x2D),
        NativeKey::Delete => Some(0x2E),
        NativeKey::F(n @ 1..=24) => Some(0x6F + u32::from(n)),
        NativeKey::Char(c) if c.is_ascii_alphanumeric() => {
            Some(u32::from(c.to_ascii_uppercase() as u8))
        }
        NativeKey::Unknown(vk) if vk != 0 && vk <= 0xFF => Some(vk),
        _ => None,
    }
}

fn scale_for_dpi(dpi: u32) -> f64 {
    win32_scale_for_dpi(dpi)
}

fn user32_proc(name: &std::ffi::CStr) -> Option<unsafe extern "system" fn() -> isize> {
    let h = unsafe { GetModuleHandleW(windows_sys::w!("user32.dll")) };
    if h.is_null() {
        None
    } else {
        unsafe { GetProcAddress(h, name.as_ptr().cast()) }
    }
}

/// RAII scope that temporarily switches the calling thread's DPI awareness context to match a
/// parent HWND (Windows 10 1607+ mixed-mode DPI hosting) and unconditionally restores the
/// previous context on drop (including early returns or unwinds).
struct ParentDpiScope {
    _restore: ScopeRestore<Box<dyn FnOnce()>>,
}

impl ParentDpiScope {
    fn enter(parent: Ptr) -> Self {
        if parent.is_null() {
            return Self {
                _restore: ScopeRestore::new(None),
            };
        }
        let Some(get_ctx) = user32_proc(c"GetWindowDpiAwarenessContext") else {
            return Self {
                _restore: ScopeRestore::new(None),
            };
        };
        let Some(set_ctx) = user32_proc(c"SetThreadDpiAwarenessContext") else {
            return Self {
                _restore: ScopeRestore::new(None),
            };
        };
        let get_ctx: unsafe extern "system" fn(Ptr) -> Ptr =
            unsafe { std::mem::transmute(get_ctx) };
        let set_ctx: unsafe extern "system" fn(Ptr) -> Ptr =
            unsafe { std::mem::transmute(set_ctx) };
        let parent_ctx = unsafe { get_ctx(parent) };
        if parent_ctx.is_null() {
            return Self {
                _restore: ScopeRestore::new(None),
            };
        }
        let prev_ctx = unsafe { set_ctx(parent_ctx) };
        if prev_ctx.is_null() {
            return Self {
                _restore: ScopeRestore::new(None),
            };
        }
        let prev_addr = prev_ctx as usize;
        Self {
            _restore: ScopeRestore::new(Some(Box::new(move || {
                // SAFETY: `prev_addr` was returned by `SetThreadDpiAwarenessContext` on this thread.
                let _ = unsafe { set_ctx(prev_addr as Ptr) };
            }))),
        }
    }
}
/// Enables Per-Monitor V1 non-client (titlebar/border) DPI scaling on a top-level HWND during
/// `WM_NCCREATE`. Dynamically resolved from `user32.dll` so older Windows builds ignore it safely.
fn enable_non_client_dpi_scaling(hwnd: Ptr) {
    if let Some(f) = user32_proc(c"EnableNonClientDpiScaling") {
        // SAFETY: `EnableNonClientDpiScaling` has signature `BOOL WINAPI(HWND)` in `user32.dll`.
        let f: unsafe extern "system" fn(Ptr) -> i32 = unsafe { std::mem::transmute(f) };
        let _ = unsafe { f(hwnd) };
    }
}

struct WindowDc(Ptr, HDC);
impl WindowDc {
    fn acquire(hwnd: Ptr) -> Option<Self> {
        let dc = unsafe { GetDC(hwnd) };
        (!dc.is_null()).then(|| Self(hwnd, dc))
    }
}
impl Drop for WindowDc {
    fn drop(&mut self) {
        unsafe { ReleaseDC(self.0, self.1) };
    }
}

struct Clipboard;
impl Clipboard {
    fn open(hwnd: Ptr) -> Option<Self> {
        (unsafe { OpenClipboard(hwnd) } != 0).then(|| Self)
    }

    fn open_with_retries(hwnd: Ptr) -> Option<Self> {
        const MAX_ATTEMPTS: usize = 5;
        for attempt in 0..MAX_ATTEMPTS {
            if let Some(guard) = Self::open(hwnd) {
                return Some(guard);
            }
            if attempt + 1 < MAX_ATTEMPTS {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        None
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}
struct GlobalMemory(Ptr);
impl Drop for GlobalMemory {
    fn drop(&mut self) {
        unsafe { GlobalFree(self.0) };
    }
}
struct GlobalLockGuard(Ptr, *mut u16);
impl GlobalLockGuard {
    fn lock(handle: Ptr) -> Option<Self> {
        let ptr = unsafe { GlobalLock(handle) }.cast::<u16>();
        (!ptr.is_null()).then(|| Self(handle, ptr))
    }
}
impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe { GlobalUnlock(self.0) };
    }
}

/// RAII lock guard for read-only Win32 clipboard `HGLOBAL` handles (`GlobalLock` / `GlobalUnlock`).
/// Never calls `GlobalFree`, because the OS clipboard retains ownership of the handle.
struct GlobalBytesLockGuard(Ptr, *const u8);
impl GlobalBytesLockGuard {
    fn lock(handle: Ptr) -> Option<Self> {
        // SAFETY: `handle` is a non-null `HGLOBAL` returned by `GetClipboardData` while the
        // clipboard is open.
        let ptr = unsafe { GlobalLock(handle) }.cast::<u8>();
        (!ptr.is_null()).then(|| Self(handle, ptr))
    }
}
impl Drop for GlobalBytesLockGuard {
    fn drop(&mut self) {
        // SAFETY: paired with the successful `GlobalLock` in `Self::lock`; never frees `self.0`.
        unsafe { GlobalUnlock(self.0) };
    }
}

const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;

fn win32_png_clipboard_format() -> u32 {
    static CF_PNG: OnceLock<u32> = OnceLock::new();
    *CF_PNG.get_or_init(|| {
        const PNG_WIDE: [u16; 4] = [b'P' as u16, b'N' as u16, b'G' as u16, 0];
        // SAFETY: `PNG_WIDE` is a valid NUL-terminated UTF-16 string.
        unsafe { RegisterClipboardFormatW(PNG_WIDE.as_ptr()) }
    })
}

/// Reads bounded raw bytes from an open Win32 clipboard format without freeing the OS handle.
fn read_open_win32_clipboard_bytes(
    fmt: u32,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, morf_core::ClipboardImageOutcome> {
    use morf_core::ClipboardImageOutcome;
    // SAFETY: caller holds an open `Clipboard` RAII guard on this thread.
    let h = unsafe { GetClipboardData(fmt) };
    if h.is_null() {
        return Ok(None);
    }
    // SAFETY: `h` is a valid clipboard global memory handle while the clipboard is open.
    let size = unsafe { GlobalSize(h) };
    if size == 0 {
        return Ok(None);
    }
    if size > max_bytes {
        return Err(ClipboardImageOutcome::Oversized {
            limit_bytes: max_bytes,
        });
    }
    let Some(lock) = GlobalBytesLockGuard::lock(h) else {
        return Err(ClipboardImageOutcome::Failed(
            "Win32 GlobalLock failed on clipboard image handle".into(),
        ));
    };
    // SAFETY: `lock.1` is valid for `size` readable bytes until `lock` drops (`GlobalUnlock`).
    let bytes = unsafe { std::slice::from_raw_parts(lock.1, size) }.to_vec();
    drop(lock);
    Ok(Some(bytes))
}

fn try_dpi_for_window(hwnd: Ptr) -> Option<u32> {
    static GET_DPI_FOR_WINDOW: OnceLock<Option<unsafe extern "system" fn(Ptr) -> u32>> =
        OnceLock::new();
    let get_dpi = *GET_DPI_FOR_WINDOW.get_or_init(|| {
        user32_proc(c"GetDpiForWindow").map(|f| {
            // SAFETY: `GetDpiForWindow` has signature `UINT WINAPI(HWND)` in `user32.dll`.
            unsafe {
                std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(Ptr) -> u32,
                >(f)
            }
        })
    });
    if let Some(f) = get_dpi {
        // SAFETY: `GetDpiForWindow` accepts any HWND (and returns 0 if invalid).
        let dpi = unsafe { f(hwnd) };
        if dpi > 0 {
            return Some(dpi);
        }
    }
    let dc = WindowDc::acquire(hwnd)?;
    let dpi = unsafe { GetDeviceCaps(dc.1, LOGPIXELSX as i32) };
    (dpi > 0).then_some(dpi as u32)
}

fn dpi_for_window(hwnd: Ptr) -> u32 {
    try_dpi_for_window(hwnd).unwrap_or(96)
}
fn adjust_window_rect_for_dpi(
    rect: *mut RECT,
    style: u32,
    menu: i32,
    ex_style: u32,
    dpi: u32,
) -> i32 {
    if let Some(f) = user32_proc(c"AdjustWindowRectExForDpi") {
        let f: unsafe extern "system" fn(*mut RECT, u32, i32, u32, u32) -> i32 =
            unsafe { std::mem::transmute(f) };
        return unsafe { f(rect, style, menu, ex_style, dpi) };
    }
    unsafe { AdjustWindowRectEx(rect, style, menu, ex_style) }
}

fn outer_bounds(style: u32, ex_style: u32, dpi: u32, width: u32, height: u32) -> RECT {
    outer_bounds_with_menu(style, ex_style, false, dpi, width, height)
}

fn outer_bounds_with_menu(
    style: u32,
    ex_style: u32,
    has_menu: bool,
    dpi: u32,
    width: u32,
    height: u32,
) -> RECT {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width.min(i32::MAX as u32) as i32,
        bottom: height.min(i32::MAX as u32) as i32,
    };
    let _ =
        adjust_window_rect_for_dpi(&mut rect, style, i32::from(has_menu), ex_style, dpi.max(96));
    rect
}

fn chrome_extents_for_hwnd(hwnd: Ptr, style: u32, ex_style: u32, dpi: u32) -> (i32, i32) {
    let has_menu = !unsafe { GetMenu(hwnd) }.is_null();
    let r = outer_bounds_with_menu(style, ex_style, has_menu, dpi, 0, 0);
    (r.right - r.left, r.bottom - r.top)
}

/// Opts a standalone Windows process into Per-Monitor V2 DPI awareness once.
fn set_process_dpi_awareness_once() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
        if let Some(f) = user32_proc(c"SetProcessDpiAwarenessContext") {
            let f: unsafe extern "system" fn(isize) -> i32 = unsafe { std::mem::transmute(f) };
            if unsafe { f(-4) } != 0 {
                return;
            }
        }
        let shcore = unsafe {
            LoadLibraryExW(
                windows_sys::w!("shcore.dll"),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if !shcore.is_null() {
            if let Some(f) =
                unsafe { GetProcAddress(shcore, c"SetProcessDpiAwareness".as_ptr().cast()) }
            {
                let f: unsafe extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(f) };
                // PROCESS_PER_MONITOR_DPI_AWARE = 2
                let hr = unsafe { f(2) };
                unsafe { FreeLibrary(shcore) };
                if hr >= 0 {
                    return;
                }
            } else {
                unsafe { FreeLibrary(shcore) };
            }
        }
        if let Some(f) = user32_proc(c"SetProcessDPIAware") {
            let f: unsafe extern "system" fn() -> i32 = unsafe { std::mem::transmute(f) };
            let _ = unsafe { f() };
        }
    });
}

/// Loads the embedded `.exe` icon (`IDI_ICON1 = 1`) onto a standalone top-level window.
fn apply_exe_icon(hwnd: Ptr) {
    const APP_ICON_ID: usize = 1;
    unsafe {
        let hinst = GetModuleHandleW(null());
        let big = LoadImageW(
            hinst,
            APP_ICON_ID as *const u16,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        );
        if !big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, big as isize);
        }
        let small = LoadImageW(
            hinst,
            APP_ICON_ID as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        );
        if !small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small as isize);
        }
    }
}
fn physical(size: (u32, u32), scale: f64) -> (u32, u32) {
    (
        (f64::from(size.0) * scale).round() as u32,
        (f64::from(size.1) * scale).round() as u32,
    )
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
static CLASS_USERS: Mutex<usize> = Mutex::new(0);

fn register_window_class(inst: Ptr, cls: &[u16]) -> Result<(), WindowError> {
    let mut users = CLASS_USERS.lock().unwrap_or_else(PoisonError::into_inner);
    if *users == 0 {
        let wc = WNDCLASSW {
            style: 0x0003,
            lpfnWndProc: Some(wnd_proc),
            hInstance: inst,
            lpszClassName: cls.as_ptr(),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wc) } == 0
            && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
        {
            return Err(WindowError::WindowCreateFailed);
        }
    }
    *users += 1;
    Ok(())
}

fn unregister_window_class(inst: Ptr) {
    let mut users = CLASS_USERS.lock().unwrap_or_else(PoisonError::into_inner);
    if *users > 0 {
        *users -= 1;
        if *users == 0 {
            let cls = class_name();
            unsafe { UnregisterClassW(cls.as_ptr(), inst) };
        }
    }
}

/// Synchronizes monitor refresh rate and effective DPI when the window moves to another monitor
/// (including child HWNDs inside PMv1 DAW hosts whose parent-relative rect never changes and
/// therefore never receive `WM_WINDOWPOSCHANGED` or `WM_DPICHANGED_AFTERPARENT`).
///
/// Returns `true` when a new `NativeEvent::ScaleChanged` event was queued.
fn sync_monitor_metrics(hwnd: Ptr, st: &mut Win32State, always_check_dpi: bool) -> bool {
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut last_mon = st.last_monitor as usize;
    let (mon_changed, scale_changed) = super::win32_poll_monitor_dpi(
        &mut last_mon,
        mon as usize,
        &mut st.scale,
        always_check_dpi,
        || try_dpi_for_window(hwnd),
    );
    let mut refresh_changed = false;
    if mon_changed {
        let prev_hz = st.refresh_hz;
        st.last_monitor = mon;
        st.refresh_hz = query_refresh_hz(hwnd);
        refresh_changed = (st.refresh_hz - prev_hz).abs() > 0.05;
    }
    if let Some(changed) = scale_changed {
        st.events.push(NativeEvent::ScaleChanged(changed));
        true
    } else {
        if refresh_changed {
            st.events.push(NativeEvent::DisplayMetricsChanged {
                refresh_hz: st.refresh_hz,
                scale: st.scale.effective(),
            });
        }
        false
    }
}

fn query_refresh_hz(hwnd: Ptr) -> f64 {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !mon.is_null() {
            let mut mi: MONITORINFOEXW = std::mem::zeroed();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(mon, (&mut mi as *mut MONITORINFOEXW).cast::<MONITORINFO>()) != 0 {
                let mut dm: DEVMODEW = std::mem::zeroed();
                dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(mi.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) != 0
                    && (20..=1000).contains(&dm.dmDisplayFrequency)
                {
                    return f64::from(dm.dmDisplayFrequency);
                }
            }
        }
    }
    Dwm::load().composition_refresh_hz().unwrap_or(60.0)
}

fn class_name() -> Vec<u16> {
    wide(&format!(
        "MorfNativeWindow_{:x}",
        wnd_proc as *const () as usize
    ))
}
fn client_size(hwnd: Ptr, fallback: (u32, u32)) -> (u32, u32) {
    let mut rect = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rect) } != 0 && rect.right > 0 && rect.bottom > 0 {
        (rect.right as u32, rect.bottom as u32)
    } else {
        fallback
    }
}

struct Dwm(Ptr);
impl Dwm {
    fn load() -> Self {
        Self(unsafe {
            LoadLibraryExW(
                wide("dwmapi.dll").as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        })
    }

    fn composition_refresh_hz(&self) -> Option<f64> {
        if self.0.is_null() {
            return None;
        }
        unsafe {
            let f = GetProcAddress(self.0, c"DwmGetCompositionTimingInfo".as_ptr().cast())?;
            let get_timing: unsafe extern "system" fn(Ptr, *mut DwmTimingInfo) -> i32 =
                std::mem::transmute(f);
            let mut info: DwmTimingInfo = std::mem::zeroed();
            info.cb_size = std::mem::size_of::<DwmTimingInfo>() as u32;
            if get_timing(null_mut(), &mut info) < 0 {
                return None;
            }
            let num = info.rate_refresh_num;
            let den = info.rate_refresh_den;
            if den == 0 {
                return None;
            }
            let hz = f64::from(num) / f64::from(den);
            (hz.is_finite() && (20.0..=1000.0).contains(&hz)).then_some(hz)
        }
    }

    fn apply_dark_titlebar(&self, hwnd: Ptr) {
        if self.0.is_null() {
            return;
        }
        let (major, build) = windows_os_version();
        let Some(attr) = win32_dark_mode_attr(major, build) else {
            return;
        };
        unsafe {
            let Some(f) = GetProcAddress(self.0, c"DwmSetWindowAttribute".as_ptr().cast()) else {
                return;
            };
            let set_attr: unsafe extern "system" fn(Ptr, u32, *const u32, u32) -> i32 =
                std::mem::transmute(f);
            let enabled: u32 = 1;
            let _ = set_attr(hwnd, attr, &enabled, 4);
        }
    }

    fn apply(&self, hwnd: Ptr, requested: crate::Backdrop) -> crate::Backdrop {
        use crate::Backdrop::{Frosted, Opaque, Translucent};
        if self.0.is_null() {
            return Opaque;
        }
        let (major, build) = windows_os_version();
        if !win32_supports_system_backdrop(major, build) {
            return Opaque;
        }
        unsafe {
            let Some(extend) =
                GetProcAddress(self.0, c"DwmExtendFrameIntoClientArea".as_ptr().cast())
            else {
                return Opaque;
            };
            let extend: unsafe extern "system" fn(Ptr, *const Margins) -> i32 =
                std::mem::transmute(extend);
            let set_attr =
                GetProcAddress(self.0, c"DwmSetWindowAttribute".as_ptr().cast()).map(|f| {
                    std::mem::transmute::<
                        _,
                        unsafe extern "system" fn(Ptr, u32, *const u32, u32) -> i32,
                    >(f)
                });
            // Only touch DWMWA_SYSTEMBACKDROP_TYPE (attr 38) on Windows 11 22H2 (build 22621+).
            if requested != Frosted
                && let Some(sa) = set_attr
            {
                let _ = sa(hwnd, 38, &1, 4);
            }
            if requested == Opaque {
                let _ = extend(
                    hwnd,
                    &Margins {
                        left: 0,
                        right: 0,
                        top: 0,
                        bottom: 0,
                    },
                );
                return Opaque;
            }
            if extend(
                hwnd,
                &Margins {
                    left: -1,
                    right: -1,
                    top: -1,
                    bottom: -1,
                },
            ) < 0
            {
                return Opaque;
            }
            if requested == Frosted
                && let Some(sa) = set_attr
                && sa(hwnd, 38, &3, 4) >= 0
            {
                return Frosted;
            }
        }
        Translucent
    }
}
impl Drop for Dwm {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { FreeLibrary(self.0) };
        }
    }
}

/// Returns whether the active thread's Win32 keyboard layout exposes an `AltGr` (`Ctrl+Alt`)
/// layer, cached per `HKL` handle so keyboard-layout switches update immediately without per-key
/// scans. Scans printable ASCII, Latin-1 Supplement, Latin Extended-A (covering Polish
/// Programmers and Central/Eastern European layouts), and the Euro sign (`U+20AC`).
fn current_layout_has_altgr() -> bool {
    thread_local! {
        static CACHE: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((0, false)) };
    }
    let hkl = unsafe { GetKeyboardLayout(0) };
    let hkl_key = hkl as usize;
    if hkl_key == 0 {
        return false;
    }
    CACHE.with(|cache| {
        let (cached_hkl, cached_val) = cache.get();
        if cached_hkl == hkl_key {
            return cached_val;
        }
        let mut has = false;
        for ch in (0x0020u16..=0x00FF)
            .chain(0x0100u16..=0x017F)
            .chain(std::iter::once(0x20ACu16))
        {
            let scan = unsafe { VkKeyScanExW(ch, hkl) };
            if super::win32_vk_key_scan_indicates_altgr(scan) {
                has = true;
                break;
            }
        }
        cache.set((hkl_key, has));
        has
    })
}

fn win_key_states() -> super::Win32KeyStates {
    let down = |vk: i32| (unsafe { GetKeyState(vk) } as u16 & 0x8000) != 0;
    super::Win32KeyStates {
        shift: down(0x10),
        ctrl: down(0x11),
        lctrl: down(0xA2),
        rctrl: down(0xA3),
        alt: down(0x12),
        lalt: down(0xA4),
        ralt: down(0xA5),
        meta: down(0x5B) || down(0x5C),
        has_altgr_layout: current_layout_has_altgr(),
    }
}

fn win_mods() -> NativeMods {
    win_key_states().to_native_mods()
}

fn is_synthetic_altgr_lctrl_message(hwnd: Ptr, msg: u32, vk: u32, lp: isize, time: u32) -> bool {
    if vk != 0x11 || ((lp as usize) & (1usize << 24)) != 0 || !current_layout_has_altgr() {
        return false;
    }
    let mut next = MSG::default();
    if unsafe { PeekMessageW(&mut next, hwnd, 0x0100, 0x0105, 0) } == 0 {
        return false;
    }
    super::win32_is_synthetic_altgr_lctrl_pair(
        msg,
        vk,
        lp,
        time,
        next.message,
        next.wParam as u32,
        next.lParam,
        next.time,
    )
}
#[inline]
const fn win32_is_oem_vk(vk: u32) -> bool {
    matches!(vk, 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2)
}

fn win_vk_with_mapped_char(vk: u32, mapped_char_raw: u32) -> NativeKey {
    match vk {
        0x08 => NativeKey::Backspace,
        0x09 => NativeKey::Tab,
        0x0D => NativeKey::Enter,
        0x1B => NativeKey::Escape,
        0x20 => NativeKey::Space,
        0x21 => NativeKey::PageUp,
        0x22 => NativeKey::PageDown,
        0x23 => NativeKey::End,
        0x24 => NativeKey::Home,
        0x25 => NativeKey::Left,
        0x26 => NativeKey::Up,
        0x27 => NativeKey::Right,
        0x28 => NativeKey::Down,
        0x2D => NativeKey::Insert,
        0x2E => NativeKey::Delete,
        0x30..=0x39 | 0x41..=0x5A => NativeKey::Char((vk as u8 as char).to_ascii_lowercase()),
        0x60..=0x69 => NativeKey::Char((b'0' + (vk - 0x60) as u8) as char),
        0x6A => NativeKey::Char('*'),
        0x6B => NativeKey::Char('+'),
        0x6C => NativeKey::Char(','),
        0x6D => NativeKey::Char('-'),
        0x6E => NativeKey::Char('.'),
        0x6F => NativeKey::Char('/'),
        0x70..=0x87 => NativeKey::F((vk - 0x70 + 1) as u8),
        _ if win32_is_oem_vk(vk) => {
            // `MapVirtualKeyW(vk, MAPVK_VK_TO_CHAR)` sets bit 31 (`0x8000_0000`) for dead keys
            // and stores the unshifted character code in the low bits.
            let code = mapped_char_raw & 0x7FFF_FFFF;
            if code == 0 {
                return NativeKey::Unknown(vk);
            }
            match char::from_u32(code).filter(|c| !c.is_control()) {
                Some(ch) if ch.is_ascii() => NativeKey::Char(ch.to_ascii_lowercase()),
                Some(ch) => {
                    let mut lower = ch.to_lowercase();
                    let folded = match (lower.next(), lower.next()) {
                        (Some(c), None) => c,
                        _ => ch,
                    };
                    NativeKey::Char(folded)
                }
                None => NativeKey::Unknown(vk),
            }
        }
        _ => NativeKey::Unknown(vk),
    }
}

fn win_vk(vk: u32) -> NativeKey {
    let mapped = if win32_is_oem_vk(vk) {
        unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_CHAR) }
    } else {
        0
    };
    win_vk_with_mapped_char(vk, mapped)
}

unsafe extern "system" fn wnd_proc(hwnd: Ptr, msg: u32, wp: usize, lp: isize) -> isize {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch_message(hwnd, msg, wp, lp)
    }))
    .unwrap_or(0)
}

fn dispatch_message(hwnd: Ptr, msg: u32, wp: usize, lp: isize) -> isize {
    // Forward the original OS-supplied message unchanged.
    let default_proc = || unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    if msg == WM_NCCREATE_MSG {
        if lp != 0 {
            // SAFETY: Win32 passes a valid `CREATESTRUCTW` pointer in `lParam` for `WM_NCCREATE`.
            let cs = unsafe { &*(lp as *const CREATESTRUCTW) };
            if super::win32_should_enable_non_client_dpi_scaling(cs.style as u32) {
                enable_non_client_dpi_scaling(hwnd);
            }
        }
        return default_proc();
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
    if ptr.is_null() {
        return default_proc();
    }
    if msg == WM_MORF_WAKE {
        run_win32_embedded_wake(hwnd, ptr, true);
        return 0;
    }
    if msg == WM_TIMER_MSG && wp == EMBEDDED_PUMP_TIMER_ID {
        run_win32_embedded_wake(hwnd, ptr, false);
        return 0;
    }
    if msg == WM_TIMER_MSG && wp == MODAL_SIZEMOVE_TIMER_ID {
        let should_tick = {
            // SAFETY: `ptr` is valid on entry to `wnd_proc`.
            let st = unsafe { &mut *ptr };
            if !st.alive || !st.in_size_move || st.modal_tick_active {
                false
            } else {
                st.modal_tick_active = true;
                true
            }
        };
        if should_tick {
            let _guard = ModalTickGuard { hwnd };
            run_win32_embedded_wake(hwnd, ptr, false);
        }
        return 0;
    }
    let (x, y) = ((lp as i16) as f32, ((lp >> 16) as i16) as f32);
    let result = match msg {
        // WM_GETOBJECT: a screen reader asks what is in the window.
        0x003D => {
            let answer = {
                // SAFETY: `ptr` is this window's live state. The borrow ends before the answer is
                // converted, which can send this window more messages.
                let st = unsafe { &mut *ptr };
                let focused = unsafe { GetFocus() } == hwnd;
                st.access
                    .get_object(hwnd, focused, (wp, lp), &st.wake_signal)
            };
            match answer {
                Some(answer) => {
                    let answer: accesskit_windows::LRESULT = answer.into();
                    answer.0
                }
                None => default_proc(),
            }
        }
        0x0002 => unsafe {
            remove_appbar(hwnd, ptr);
            let st = &mut *ptr;
            let _ = st.reset_input(ResetReason::Destroyed);
            st.wake_signal.unregister_wake_hwnd(hwnd);
            st.embedded_wake = None;
            st.in_size_move = false;
            if st.wake_timer_ms.take().is_some() {
                KillTimer(hwnd, EMBEDDED_PUMP_TIMER_ID);
            }
            if std::mem::take(&mut st.modal_timer_armed) {
                KillTimer(hwnd, MODAL_SIZEMOVE_TIMER_ID);
            }
            if !st.drop_target.is_null() {
                (*st.drop_target).slot.detach();
                st.drop_target = null_mut();
            }
            if st.drag_drop_registered {
                st.drag_drop_registered = false;
                if let Some(ole) = ole32() {
                    let _ = (ole.revoke_drag_drop)(hwnd);
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        },
        WM_ENTERSIZEMOVE_MSG => {
            let st = unsafe { &mut *ptr };
            if st.alive && (st.style & WS_CHILD) == 0 {
                st.in_size_move = true;
                let interval_ms = super::win32_modal_sizemove_interval_ms(st.refresh_hz);
                if !st.modal_timer_armed
                    && unsafe { SetTimer(hwnd, MODAL_SIZEMOVE_TIMER_ID, interval_ms, None) } != 0
                {
                    st.modal_timer_armed = true;
                }
            }
            0
        }
        WM_EXITSIZEMOVE_MSG => {
            let st = unsafe { &mut *ptr };
            st.in_size_move = false;
            if std::mem::take(&mut st.modal_timer_armed) {
                unsafe { KillTimer(hwnd, MODAL_SIZEMOVE_TIMER_ID) };
            }
            0
        }
        0x0005 if wp != 1 => {
            let mut rect = RECT::default();
            unsafe { GetClientRect(hwnd, &mut rect) };
            if rect.right > 0 && rect.bottom > 0 {
                let (w, h) = (rect.right as u32, rect.bottom as u32);
                let st = unsafe { &mut *ptr };
                st.configured_size = (w, h);
                st.events.push(NativeEvent::Resize(w, h));
                if !st.parent.is_null() || st.in_size_move {
                    post_win32_embedded_wake(hwnd, st);
                }
            }
            0
        }
        0x0006 => {
            if (wp & 0xFFFF) == 0 {
                let _ = unsafe { &mut *ptr }.reset_input(ResetReason::FocusLost);
            }
            let registered = unsafe { (*ptr).appbar.as_ref().is_some_and(|ab| ab.registered) };
            if registered {
                let mut abd = appbar_data(hwnd);
                unsafe {
                    SHAppBarMessage(ABM_ACTIVATE, &mut abd);
                }
            }
            default_proc()
        }
        0x001C => {
            // WM_ACTIVATEAPP: clear held-key/char/IME state when our process loses activation.
            if wp == 0 {
                let _ = unsafe { &mut *ptr }.reset_input(ResetReason::FocusLost);
            }
            default_proc()
        }
        0x0018 => {
            let show = wp != 0;
            let has_appbar = unsafe {
                if let Some(ab) = (*ptr).appbar.as_mut() {
                    ab.visible = show;
                    true
                } else {
                    false
                }
            };
            if has_appbar {
                if show {
                    let _ = apply_appbar(hwnd, ptr);
                } else {
                    remove_appbar(hwnd, ptr);
                }
            }
            default_proc()
        }
        0x0047 => {
            let registered = {
                let st = unsafe { &mut *ptr };
                let _ = sync_monitor_metrics(hwnd, st, true);
                st.appbar.as_ref().is_some_and(|ab| ab.registered)
            };
            if registered {
                let mut abd = appbar_data(hwnd);
                unsafe {
                    SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut abd);
                }
            }
            default_proc()
        }
        0x007E => {
            let dpi = try_dpi_for_window(hwnd);
            let has_appbar = unsafe {
                let st = &mut *ptr;
                let prev_hz = st.refresh_hz;
                st.last_monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                st.refresh_hz = query_refresh_hz(hwnd);
                if let Some(changed) = super::win32_sync_dpi_change(&mut st.scale, dpi) {
                    st.events.push(NativeEvent::ScaleChanged(changed));
                } else if (st.refresh_hz - prev_hz).abs() > 0.05 {
                    st.events.push(NativeEvent::DisplayMetricsChanged {
                        refresh_hz: st.refresh_hz,
                        scale: st.scale.effective(),
                    });
                }
                st.appbar.is_some()
            };
            if has_appbar {
                let _ = apply_appbar(hwnd, ptr);
            }
            default_proc()
        }
        APPBAR_CALLBACK_MSG => {
            match wp as u32 {
                ABN_POSCHANGED => {
                    let _ = apply_appbar(hwnd, ptr);
                }
                ABN_FULLSCREENAPP => {
                    let obscured = lp != 0;
                    let registered = unsafe {
                        if let Some(ab) = (*ptr).appbar.as_mut() {
                            ab.fullscreen_obscured = obscured;
                            ab.registered
                        } else {
                            false
                        }
                    };
                    if registered {
                        unsafe {
                            SetWindowPos(
                                hwnd,
                                if obscured { HWND_BOTTOM } else { HWND_TOPMOST },
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                            );
                        }
                    }
                }
                _ => {}
            }
            0
        }
        0x0020 if lp & 0xFFFF == 1 => {
            unsafe { SetCursor((*ptr).cursor) };
            1
        }
        0x0021 => MA_ACTIVATE,
        0x0087 => {
            let st = unsafe { &*ptr };
            win32_dlg_code(
                !win32_is_embedded_child(st.parent, st.style),
                st.keys.wants_any_key(),
            )
        }
        0x0024 => {
            let st = unsafe { &*ptr };
            let dpi = dpi_for_window(hwnd);
            let scale = scale_for_dpi(dpi);
            let (chrome_w, chrome_h) = chrome_extents_for_hwnd(hwnd, st.style, st.ex_style, dpi);
            let info = unsafe { &mut *(lp as *mut MINMAXINFO) };
            if !st.resizable && st.standalone {
                let (pw, ph) = st.configured_size;
                let ow = (pw.min(i32::MAX as u32) as i32).saturating_add(chrome_w);
                let oh = (ph.min(i32::MAX as u32) as i32).saturating_add(chrome_h);
                info.ptMinTrackSize.x = ow;
                info.ptMinTrackSize.y = oh;
                info.ptMaxTrackSize.x = ow;
                info.ptMaxTrackSize.y = oh;
            } else {
                let min_logical = st.resize_limits.min_size.or(st.min_logical);
                if let Some((mw, mh)) = min_logical {
                    let (w, h) = physical((mw, mh), scale);
                    info.ptMinTrackSize.x = info
                        .ptMinTrackSize
                        .x
                        .max((w as i32).saturating_add(chrome_w));
                    info.ptMinTrackSize.y = info
                        .ptMinTrackSize
                        .y
                        .max((h as i32).saturating_add(chrome_h));
                }
                if let Some((mw, mh)) = st.resize_limits.max_size {
                    if mw > 0 && mw != u32::MAX {
                        let w = (f64::from(mw) * scale).round() as i32;
                        info.ptMaxTrackSize.x = w.saturating_add(chrome_w);
                    }
                    if mh > 0 && mh != u32::MAX {
                        let h = (f64::from(mh) * scale).round() as i32;
                        info.ptMaxTrackSize.y = h.saturating_add(chrome_h);
                    }
                }
            }
            0
        }
        0x0046 if lp != 0 => {
            // WM_WINDOWPOSCHANGING: enforce standalone min/max bounds on programmatic resizes too.
            let st = unsafe { &*ptr };
            let wp_struct = unsafe { &mut *(lp as *mut WINDOWPOS) };
            if st.standalone
                && (wp_struct.flags & SWP_NOSIZE) == 0
                && (st.resize_limits.min_size.is_some() || st.resize_limits.max_size.is_some())
            {
                let dpi = dpi_for_window(hwnd);
                let scale = scale_for_dpi(dpi);
                let (chrome_w, chrome_h) =
                    chrome_extents_for_hwnd(hwnd, st.style, st.ex_style, dpi);
                if let Some((mw, mh)) = st.resize_limits.min_size {
                    let (w, h) = physical((mw, mh), scale);
                    wp_struct.cx = wp_struct.cx.max((w as i32).saturating_add(chrome_w));
                    wp_struct.cy = wp_struct.cy.max((h as i32).saturating_add(chrome_h));
                }
                if let Some((mw, mh)) = st.resize_limits.max_size {
                    if mw > 0 && mw != u32::MAX {
                        let w = (f64::from(mw) * scale).round() as i32;
                        wp_struct.cx = wp_struct.cx.min(w.saturating_add(chrome_w));
                    }
                    if mh > 0 && mh != u32::MAX {
                        let h = (f64::from(mh) * scale).round() as i32;
                        wp_struct.cy = wp_struct.cy.min(h.saturating_add(chrome_h));
                    }
                }
            }
            default_proc()
        }
        0x0214 if lp != 0 => {
            // WM_SIZING: keep client area on aspect ratio during interactive edge drags.
            let st = unsafe { &*ptr };
            if let Some((aw, ah)) = st.resize_limits.aspect_ratio
                && aw > 0
                && ah > 0
            {
                let dpi = dpi_for_window(hwnd);
                let (chrome_w, chrome_h) =
                    chrome_extents_for_hwnd(hwnd, st.style, st.ex_style, dpi);
                let r = unsafe { &mut *(lp as *mut RECT) };
                let cw = (r.right - r.left - chrome_w).max(1) as f64;
                let ch = (r.bottom - r.top - chrome_h).max(1) as f64;
                let ratio = f64::from(aw) / f64::from(ah);
                match wp as u32 {
                    // WMSZ_TOP (3) | WMSZ_BOTTOM (6) -> drive width from height
                    3 | 6 => {
                        let new_w = (ch * ratio).round().max(1.0) as i32 + chrome_w;
                        r.right = r.left + new_w;
                    }
                    // WMSZ_TOPLEFT (4) | WMSZ_TOPRIGHT (5) -> adjust top from width
                    4 | 5 => {
                        let new_h = (cw / ratio).round().max(1.0) as i32 + chrome_h;
                        r.top = r.bottom - new_h;
                    }
                    // Left/Right/BottomLeft/BottomRight -> adjust bottom from width
                    _ => {
                        let new_h = (cw / ratio).round().max(1.0) as i32 + chrome_h;
                        r.bottom = r.top + new_h;
                    }
                }
                return 1;
            }
            default_proc()
        }
        0x0082 => unsafe {
            (*ptr).alive = false;
            (*ptr).events.push(NativeEvent::CloseRequested);
            SetWindowLongPtrW(hwnd, -21, 0);
            DefWindowProcW(hwnd, msg, wp, lp)
        },
        0x02E0 | 0x02E3 => {
            let dpi = if msg == 0x02E0 {
                let d = (wp & 0xFFFF) as u32;
                (d > 0).then_some(d)
            } else {
                try_dpi_for_window(hwnd)
            };
            let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let hz = query_refresh_hz(hwnd);
            let (top_level, is_docked) = {
                let st = unsafe { &mut *ptr };
                let prev_hz = st.refresh_hz;
                st.last_monitor = mon;
                st.refresh_hz = hz;
                if let Some(changed) = super::win32_sync_dpi_change(&mut st.scale, dpi) {
                    st.events.push(NativeEvent::ScaleChanged(changed));
                } else if (hz - prev_hz).abs() > 0.05 {
                    st.events.push(NativeEvent::DisplayMetricsChanged {
                        refresh_hz: hz,
                        scale: st.scale.effective(),
                    });
                }
                (st.style & 0x4000_0000 == 0, st.appbar.is_some())
            };
            if is_docked {
                let _ = apply_appbar(hwnd, ptr);
            } else if msg == 0x02E0 && top_level && lp != 0 {
                let rc = unsafe { &*(lp as *const RECT) };
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        0x0014,
                    )
                };
            }
            0
        }
        0x0200 => {
            let need_track = {
                let st = unsafe { &mut *ptr };
                st.last_pos = (x, y);
                if !st.tracking_mouse {
                    st.tracking_mouse = true;
                    true
                } else {
                    false
                }
            };
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: 2,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut tme) };
                unsafe { &mut *ptr }.events.push(NativeEvent::PointerEnter);
            }
            let mods = super::win32_merge_mouse_mods_from_keys(win_key_states(), wp);
            unsafe { &mut *ptr }
                .events
                .push(NativeEvent::PointerMove(x, y, mods));
            0
        }
        0x02A3 => {
            {
                let st = unsafe { &mut *ptr };
                st.tracking_mouse = false;
                st.events.push(NativeEvent::PointerLeave);
            }
            0
        }
        0x0215 => {
            // WM_CAPTURECHANGED: emit PointerCancel when capture was stolen externally while
            // buttons were held (normal button-up clears buttons_down before ReleaseCapture).
            let st = unsafe { &mut *ptr };
            let _ = apply_pointer_reset(
                ResetReason::CaptureCancelled,
                &mut st.buttons_down,
                false,
                &mut st.events,
            );
            0
        }
        0x001F | 0x024C => {
            // WM_CANCELMODE (0x001F) / WM_POINTERCAPTURECHANGED (0x024C): release capture,
            // cancel active pointer gesture & IME composition cleanly.
            let had_capture = unsafe { GetCapture() } == hwnd;
            let st = unsafe { &mut *ptr };
            if !st.reset_input(ResetReason::CaptureCancelled) {
                st.events.push(NativeEvent::PointerCancel);
            }
            if had_capture {
                unsafe { ReleaseCapture() };
            }
            if msg == 0x001F { default_proc() } else { 0 }
        }
        0x0201 | 0x0202 | 0x0204 | 0x0205 | 0x0207 | 0x0208 | 0x020B | 0x020C => {
            let Some((btn, down)) = win32_button(msg, wp) else {
                return 0;
            };
            let ts = unsafe { GetMessageTime() as u32 };
            if down {
                let (need_cap, need_focus) = {
                    let st = unsafe { &mut *ptr };
                    st.last_pos = (x, y);
                    st.last_input_time = ts;
                    let was_zero = st.buttons_down.is_empty();
                    st.buttons_down.insert(btn);
                    let want_focus = btn == NativeButton::Primary
                        && win32_should_focus_on_lbutton_down(
                            st.parent,
                            st.style,
                            st.keys.wants_any_key(),
                        );
                    (was_zero, want_focus)
                };
                if need_focus && unsafe { GetFocus() } != hwnd {
                    let _ = unsafe { SetFocus(hwnd) };
                }
                // Reload `GWLP_USERDATA` after synchronous `SetFocus` / `SetCapture` because host
                // focus/capture handlers can synchronously destroy this plugin window (`WM_NCDESTROY`).
                if need_cap && unsafe { IsWindow(hwnd) } != 0 {
                    let live = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
                    if !live.is_null() {
                        unsafe { SetCapture(hwnd) };
                    }
                }
            } else {
                let need_rel = {
                    let st = unsafe { &mut *ptr };
                    st.last_pos = (x, y);
                    st.last_input_time = ts;
                    if btn == NativeButton::Primary {
                        st.lbutton_up_seq = st.lbutton_up_seq.wrapping_add(1);
                    }
                    let had_cap = !st.buttons_down.is_empty();
                    st.buttons_down.remove(btn);
                    had_cap && st.buttons_down.is_empty()
                };
                if need_rel {
                    unsafe { ReleaseCapture() };
                }
            }
            if unsafe { IsWindow(hwnd) } != 0 {
                let live = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
                if !live.is_null() {
                    let mods = super::win32_merge_mouse_mods_from_keys(win_key_states(), wp);
                    let ev = if down {
                        NativeEvent::PointerDown(btn, x, y, mods)
                    } else {
                        NativeEvent::PointerUp(btn, x, y, mods)
                    };
                    unsafe { &mut *live }.events.push(ev);
                }
            }
            if matches!(msg, 0x020B | 0x020C) { 1 } else { 0 }
        }
        0x020A | 0x020E => {
            let mods = super::win32_merge_mouse_mods_from_keys(win_key_states(), wp);
            // `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` carry screen coordinates in `lParam`.
            // Refresh pointer position before emitting `Wheel` when `WM_MOUSELEAVE` cleared
            // hover (e.g. headless runners where the physical cursor sits outside the window)
            // or when wheel arrives over a new point without a preceding `WM_MOUSEMOVE`.
            let (sx, sy) = super::win32_unpack_point(lp);
            let mut cpt = POINT { x: sx, y: sy };
            let ok = unsafe { ScreenToClient(hwnd, &mut cpt) } != 0;
            let st = unsafe { &mut *ptr };
            if ok {
                let cpos = (cpt.x as f32, cpt.y as f32);
                if super::win32_wheel_needs_pointer_move(
                    st.tracking_mouse,
                    st.buttons_down.bits(),
                    st.last_pos,
                    cpos,
                ) {
                    st.last_pos = cpos;
                    st.events
                        .push(NativeEvent::PointerMove(cpos.0, cpos.1, mods));
                }
            }
            let delta = f32::from((wp >> 16) as i16) / 120.0;
            let (dx, dy) = if msg == 0x020A {
                (0.0, delta)
            } else {
                (delta, 0.0)
            };
            st.events.push(NativeEvent::Wheel(dx, dy, mods));
            0
        }
        0x0100 | 0x0104 => {
            let msg_time = unsafe { GetMessageTime() as u32 };
            let vk = wp as u32;
            let code = crate::keys::physical_key_from_win32_lparam(lp);
            let repeat = win32_lparam_is_repeat(true, lp);
            // Run `PeekMessageW` before borrowing `&mut Win32State` because Win32 may dispatch
            // incoming sent messages re-entrantly into `wnd_proc` during `PeekMessageW`.
            let skip_synthetic_altgr = is_win_modifier_vk(vk)
                && !repeat
                && is_synthetic_altgr_lctrl_message(hwnd, msg, vk, lp, msg_time);
            let pending = if !crate::keys::is_ime_process_key(vk) && !is_win_modifier_vk(vk) {
                pending_char(hwnd)
            } else {
                None
            };
            let live_ptr = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
            if live_ptr.is_null() {
                return 0;
            }
            let st = unsafe { &mut *live_ptr };
            st.last_input_time = msg_time;
            let is_embedded = win32_is_embedded_child(st.parent, st.style);
            if crate::keys::is_ime_process_key(vk) {
                st.skip_char = false;
                if let Some(phys) = crate::keys::win32_physical_code(lp) {
                    let _ = st.keys.admit_composing(phys, repeat);
                }
                0
            } else if is_win_modifier_vk(vk) {
                if !repeat && !skip_synthetic_altgr {
                    st.events.push(NativeEvent::ModifiersChanged(win_mods()));
                }
                // Never forward modifier `WM_SYSKEYDOWN` to `DefWindowProcW` (`SC_KEYMENU` hijack),
                // and never early-return so `post_win32_embedded_wake` runs below.
                0
            } else if let Some(key) = admit_key(st, msg, wp, lp, pending) {
                st.last_keydown_vk = Some(vk);
                st.events
                    .kept_key(key, code, String::new(), win_mods(), true, repeat);
                if msg == 0x0104 && win32_should_forward_syskey(vk, is_embedded) {
                    default_proc()
                } else {
                    0
                }
            } else {
                0
            }
        }
        0x0102 => {
            let code = (wp & 0xFFFF) as u16;
            let st = unsafe { &mut *ptr };
            if std::mem::take(&mut st.skip_char) {
                st.high_surrogate = None;
            } else if let Some(ch) = win32_decode_utf16_char(&mut st.high_surrogate, code) {
                let mods = win_mods();
                win32_apply_char_queue(&mut st.events, &mut st.last_keydown_vk, ch, mods);
            }
            0
        }
        0x0103 | 0x0107 => {
            // WM_DEADCHAR / WM_SYSDEADCHAR: clear any `skip_char` armed by the triggering keydown
            // so a rejected dead key cannot swallow the following `WM_CHAR`.
            unsafe { &mut *ptr }.skip_char = false;
            0
        }
        0x0106 => {
            // WM_SYSCHAR: forward only top-level `Alt+Space` for the system menu; consume all
            // other `Alt+<key>` chars so Windows never triggers the menu-mnemonic error beep.
            let st = unsafe { &mut *ptr };
            let is_embedded = win32_is_embedded_child(st.parent, st.style);
            st.skip_char = false;
            if win32_should_forward_syschar(wp, is_embedded) {
                default_proc()
            } else {
                0
            }
        }
        0x0112 => {
            // WM_SYSCOMMAND: suppress `SC_KEYMENU` (except top-level `Alt+Space`) so Alt taps and
            // `Alt+<key>` shortcuts never enter the modal menu-bar loop or beep.
            let st = unsafe { &*ptr };
            let is_embedded = win32_is_embedded_child(st.parent, st.style);
            if win32_should_suppress_syscommand(wp, lp, is_embedded) {
                0
            } else {
                default_proc()
            }
        }
        0x0109 => {
            // WM_UNICHAR: respond TRUE (1) to UNICODE_NOCHAR (0xFFFF) handshake, and deliver
            // UTF-32 Unicode scalar values (including astral characters) directly into the queue.
            match win32_decode_unichar(wp) {
                Win32UniChar::NoCharHandshake => 1,
                Win32UniChar::Scalar(ch) => {
                    let st = unsafe { &mut *ptr };
                    st.high_surrogate = None;
                    if !std::mem::take(&mut st.skip_char) {
                        let mods = win_mods();
                        win32_apply_char_queue(&mut st.events, &mut st.last_keydown_vk, ch, mods);
                    }
                    0
                }
                Win32UniChar::Invalid => {
                    unsafe { &mut *ptr }.high_surrogate = None;
                    0
                }
            }
        }
        0x0101 | 0x0105 => {
            let msg_time = unsafe { GetMessageTime() as u32 };
            let vk = wp as u32;
            let code = crate::keys::physical_key_from_win32_lparam(lp);
            // Run `PeekMessageW` before borrowing `&mut Win32State` so re-entrant sent messages
            // cannot alias `st`.
            let skip_synthetic_altgr = is_win_modifier_vk(vk)
                && is_synthetic_altgr_lctrl_message(hwnd, msg, vk, lp, msg_time);
            let live_ptr = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
            if live_ptr.is_null() {
                return 0;
            }
            let st = unsafe { &mut *live_ptr };
            st.last_input_time = msg_time;
            let is_embedded = win32_is_embedded_child(st.parent, st.style);
            if crate::keys::is_ime_process_key(vk) {
                if let Some(phys) = crate::keys::win32_physical_code(lp) {
                    let (kept, resolved) = st.keys.admit_and_resolve_key(
                        Some(phys),
                        NativeKey::Unknown(vk),
                        "",
                        win_mods(),
                        false,
                        false,
                    );
                    if !kept
                        && is_embedded
                        && resolved != NativeKey::Unknown(vk)
                        && let Some(orig_vk) = win32_key_to_vk(resolved)
                    {
                        unsafe { PostMessageW(st.parent, msg, orig_vk as usize, lp) };
                    }
                }
                0
            } else if is_win_modifier_vk(vk) {
                if !skip_synthetic_altgr {
                    st.events.push(NativeEvent::ModifiersChanged(win_mods()));
                }
                // Never forward modifier `WM_SYSKEYUP` (bare Alt release triggers `SC_KEYMENU`),
                // and never early-return so `post_win32_embedded_wake` runs below.
                0
            } else {
                if st.last_keydown_vk == Some(vk) {
                    st.last_keydown_vk = None;
                }
                if let Some(key) = admit_key(st, msg, wp, lp, None) {
                    st.events
                        .kept_key(key, code, String::new(), win_mods(), false, false);
                    if msg == 0x0105 && win32_should_forward_syskey(vk, is_embedded) {
                        default_proc()
                    } else {
                        0
                    }
                } else {
                    0
                }
            }
        }
        WM_IME_STARTCOMPOSITION => {
            let (rect, scale) = {
                let st = unsafe { &mut *ptr };
                st.ime_composing = true;
                (st.ime_rect, st.scale.effective())
            };
            if let Some(r) = rect {
                update_imm_position(hwnd, r, scale);
            }
            0
        }
        WM_IME_COMPOSITION => {
            let flags = lp as u32;
            let mut consumed_result = false;
            if (flags & GCS_RESULTSTR) != 0
                && let Some(committed) = read_imm_string(hwnd, GCS_RESULTSTR)
                && !committed.is_empty()
            {
                let st = unsafe { &mut *ptr };
                if st.ime_composing {
                    st.events.push_ime(NativeImeEvent::Clear);
                }
                st.events.push_ime(NativeImeEvent::Commit(committed));
                consumed_result = true;
            }
            if (flags & GCS_COMPSTR) != 0
                && let Some(preedit) = read_imm_string(hwnd, GCS_COMPSTR)
            {
                let st = unsafe { &mut *ptr };
                if preedit.is_empty() {
                    st.events.push_ime(NativeImeEvent::Clear);
                } else {
                    st.ime_composing = true;
                    st.events.push_ime(NativeImeEvent::Preedit(preedit));
                }
            }
            if consumed_result { 0 } else { default_proc() }
        }
        WM_IME_ENDCOMPOSITION => {
            let st = unsafe { &mut *ptr };
            if std::mem::take(&mut st.ime_composing) {
                st.events.push_ime(NativeImeEvent::Clear);
            }
            default_proc()
        }
        0x0007 => {
            unsafe { &mut *ptr }
                .events
                .push(NativeEvent::FocusChanged(true));
            0
        }
        0x0008 => {
            {
                let st = unsafe { &mut *ptr };
                let _ = st.reset_input(ResetReason::FocusLost);
                st.events.push(NativeEvent::FocusChanged(false));
            }
            // Cancel IMM composition AFTER dropping `&mut *ptr` because `ImmNotifyIME`
            // synchronously re-enters `wnd_proc` with `WM_IME_ENDCOMPOSITION`.
            cancel_imm_composition(hwnd);
            0
        }
        0x000F => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                BeginPaint(hwnd, &mut ps);
                EndPaint(hwnd, &ps);
            }
            unsafe { &mut *ptr }.events.push(NativeEvent::Expose);
            0
        }
        0x0014 => {
            let st = unsafe { &*ptr };
            if !st.gpu_owned
                && st.granted_backdrop == crate::Backdrop::Opaque
                && let Some([r, g, b, _]) = st.bg_color
            {
                let hdc = wp as HDC;
                if !hdc.is_null() {
                    let mut rect = RECT::default();
                    unsafe {
                        if GetClientRect(hwnd, &mut rect) != 0 {
                            let colorref =
                                u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16);
                            let brush = CreateSolidBrush(colorref);
                            if !brush.is_null() {
                                FillRect(hdc, &rect, brush);
                                DeleteObject(brush.cast());
                            }
                        }
                    }
                }
            }
            1
        }
        0x0233 => {
            let (hdrop, mut pt) = (wp as Ptr, POINT::default());
            unsafe { DragQueryPoint(hdrop, &mut pt) };
            let paths = unsafe { query_hdrop_paths(hdrop) };
            unsafe { DragFinish(hdrop) };
            if !paths.is_empty() {
                let st = unsafe { &mut *ptr };
                st.events.push_file_drop(InboundDropEvent::Hover {
                    x: pt.x as f32,
                    y: pt.y as f32,
                });
                st.events
                    .push_file_drop(InboundDropEvent::Drop(DropData::Files(paths)));
            }
            0
        }
        0x0300 | 0x0301 | 0x0302 => {
            let st = unsafe { &mut *ptr };
            if let Some(pair) =
                super::win32_clipboard_message_events(msg, st.keys.wants_text(), win_mods())
            {
                for ev in pair {
                    st.events.push(ev);
                }
                0
            } else {
                default_proc()
            }
        }
        0x0010 => {
            unsafe { &mut *ptr }
                .events
                .push(NativeEvent::CloseRequested);
            0
        }
        _ => {
            let is_taskbar_created = unsafe {
                msg != 0
                    && (*ptr).appbar.as_ref().is_some_and(|ab| {
                        ab.taskbar_created_msg != 0 && ab.taskbar_created_msg == msg
                    })
            };
            if is_taskbar_created {
                unsafe {
                    if let Some(ab) = (*ptr).appbar.as_mut() {
                        ab.registered = false;
                    }
                }
                let _ = apply_appbar(hwnd, ptr);
            }
            default_proc()
        }
    };
    if msg != 0x0002 && msg != 0x0082 && unsafe { IsWindow(hwnd) } != 0 {
        let live_ptr = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
        if !live_ptr.is_null() {
            let st = unsafe { &mut *live_ptr };
            if !st.events.is_empty() {
                post_win32_embedded_wake(hwnd, st);
            }
        }
    }
    result
}

pub(super) struct Win32Window {
    hinstance: Ptr,
    hwnd: Ptr,
    parent: Ptr,
    state: *mut Win32State,
    wake: Arc<Win32Wake>,
    is_wake_primary: bool,
    bgra: Vec<u8>,
    bgra_size: (u32, u32),
    bgra_damage: CpuSlotDamageTracker<1>,
    granted_backdrop: crate::Backdrop,
    bg_color: Option<[u8; 4]>,
    drop_target_pin: DropTargetPin,
    class_registered: bool,
    destroyed: bool,
}

impl std::fmt::Debug for Win32Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win32Window")
            .field("hwnd", &self.hwnd)
            .finish()
    }
}

impl Win32Window {
    pub(super) fn open_with_options(
        parent: usize,
        w: u32,
        h: u32,
        title: &str,
        options: &super::WindowOpenOptions,
    ) -> Result<Self, WindowError> {
        let cls = class_name();
        let mut inst: Ptr = null_mut();
        if unsafe {
            GetModuleHandleExW(
                0x0000_0004 | 0x0000_0002,
                wnd_proc as *const () as *const u16,
                &mut inst,
            )
        } == 0
            || inst.is_null()
        {
            return Err(WindowError::WindowCreateFailed);
        }
        register_window_class(inst, &cls)?;
        let ttl: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let is_dock = parent == 0 && options.dock.is_some();
        let is_standalone =
            parent == 0 && !is_dock && options.kind == super::TopLevelKind::Standalone;
        if is_standalone {
            set_process_dpi_awareness_once();
        }
        let (style, ex_style) = if is_dock {
            (WS_POPUP | WS_CLIPCHILDREN, WS_EX_TOOLWINDOW | WS_EX_TOPMOST)
        } else if parent != 0 {
            win32_embedded_window_styles()
        } else if is_standalone {
            let mut s = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
            if options.resizable {
                s |= WS_THICKFRAME;
                if options.maximizable {
                    s |= WS_MAXIMIZEBOX;
                }
            }
            (s, 0)
        } else {
            (0x00CF_0000, 0)
        };
        let (init_x, init_y) = win32_initial_window_pos(is_standalone);
        let _dpi_scope = ParentDpiScope::enter(parent as Ptr);
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                cls.as_ptr(),
                ttl.as_ptr(),
                style,
                init_x,
                init_y,
                w as i32,
                h as i32,
                parent as Ptr,
                null_mut(),
                inst,
                null_mut(),
            )
        };
        drop(_dpi_scope);
        if hwnd.is_null() {
            unregister_window_class(inst);
            return Err(WindowError::WindowCreateFailed);
        }
        let mut window = Self::from_hwnd(
            hwnd,
            inst,
            parent as Ptr,
            (style & !WS_VISIBLE, ex_style),
            (w.max(1), h.max(1)),
            None,
            Arc::new(Win32Wake::new()),
            true,
        );
        if is_dock && let Some(opts) = &options.dock {
            let mut clamped =
                crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output.clone());
            clamped.namespace = opts.namespace.clone();
            let taskbar_created_msg =
                unsafe { RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")) };
            unsafe {
                (*window.state).appbar = Some(Win32AppBarState {
                    options: clamped,
                    registered: false,
                    in_sync: false,
                    fullscreen_obscured: false,
                    visible: true,
                    taskbar_created_msg,
                });
            }
            let _ = apply_appbar(hwnd, window.state);
        } else if is_standalone {
            unsafe {
                (*window.state).standalone = true;
                (*window.state).resizable = options.resizable;
                (*window.state).resize_limits = options.limits;
            }
            let scale = window.scale_factor().clamp(0.25, 8.0);
            let pw = (f64::from(w) * scale).round().max(1.0) as u32;
            let ph = (f64::from(h) * scale).round().max(1.0) as u32;
            unsafe {
                (*window.state).configured_size = (pw, ph);
            }
            window.resize(pw, ph);
            apply_exe_icon(hwnd);
        } else if parent == 0 {
            window.resize(w, h);
        }
        if parent == 0 {
            Dwm::load().apply_dark_titlebar(hwnd);
            if options.backdrop != crate::Backdrop::Opaque {
                let _ = window.set_backdrop(options.backdrop);
            }
        }
        unsafe {
            ShowWindow(hwnd, if parent != 0 { 4 } else { 5 });
        }
        Ok(window)
    }

    pub(super) fn granted_backdrop(&self) -> crate::Backdrop {
        self.granted_backdrop
    }
    pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
        let is_top_level = (unsafe { (*self.state).style } & 0x4000_0000) == 0;
        self.granted_backdrop = if is_top_level {
            Dwm::load().apply(self.hwnd, requested)
        } else {
            crate::Backdrop::Opaque
        };
        unsafe {
            (*self.state).granted_backdrop = self.granted_backdrop;
        }
        self.granted_backdrop
    }
    pub(super) fn set_background_color(&mut self, rgba: [u8; 4]) {
        if self.bg_color == Some(rgba) {
            return;
        }
        self.bg_color = Some(rgba);
        unsafe {
            (*self.state).bg_color = Some(rgba);
        }
    }
    pub(super) fn prepare_gpu_present(&mut self, _phys_w: u32, _phys_h: u32) {
        unsafe {
            (*self.state).gpu_owned = true;
        }
    }
    pub(super) fn is_dock_reserved(&self) -> bool {
        unsafe {
            (*self.state)
                .appbar
                .as_ref()
                .is_some_and(|ab| ab.registered)
        }
    }
    pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> {
        unsafe { (*self.state).appbar.as_ref().map(|ab| ab.options.edge) }
    }
    pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) -> Option<(u32, u32)> {
        unsafe {
            let ab = (*self.state).appbar.as_mut()?;
            ab.options.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
        }
        apply_appbar(self.hwnd, self.state)
    }

    fn from_hwnd(
        hwnd: Ptr,
        hinstance: Ptr,
        parent: Ptr,
        (style, ex_style): (u32, u32),
        fallback_size: (u32, u32),
        min_logical: Option<(u32, u32)>,
        wake: Arc<Win32Wake>,
        is_wake_primary: bool,
    ) -> Self {
        let scale = scale_for_dpi(dpi_for_window(hwnd));
        let last_monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let refresh_hz = query_refresh_hz(hwnd);
        let initial = client_size(hwnd, fallback_size);
        let cursor = unsafe { LoadCursorW(null_mut(), 32512 as *const u16) };
        let state = Box::into_raw(Box::new(Win32State {
            events: NativeInputQueue::new(),
            scale: ScaleState::new(scale),
            refresh_hz,
            last_monitor,
            tracking_mouse: false,
            buttons_down: NativeButtons::EMPTY,
            last_pos: (0.0, 0.0),
            last_input_time: 0,
            lbutton_up_seq: 0,
            high_surrogate: None,
            cursor,
            alive: true,
            style,
            ex_style,
            standalone: false,
            resizable: true,
            configured_size: initial,
            min_logical,
            resize_limits: super::WindowResizeLimits::default(),
            parent,
            keys: if win32_is_embedded_child(parent, style) {
                crate::keys::KeyGate::new_hosted()
            } else {
                crate::keys::KeyGate::default()
            },
            skip_char: false,
            last_keydown_vk: None,
            ime_composing: false,
            ime_rect: None,
            drop_target: null_mut(),
            drag_drop_registered: false,
            appbar: None,
            wake_signal: Arc::clone(&wake),
            embedded_wake: None,
            wake_posted: false,
            wake_timer_ms: None,
            in_size_move: false,
            modal_timer_armed: false,
            modal_tick_active: false,
            wake_fairness: super::Win32WakeFairness::default(),
            granted_backdrop: crate::Backdrop::Opaque,
            bg_color: None,
            gpu_owned: false,
            access: super::win32_access::WindowAccess::default(),
        }));
        unsafe {
            SetWindowLongPtrW(hwnd, -21, state as isize);
        }

        if style & WS_CHILD != 0 {
            EMBEDDED_WINDOWS.set(EMBEDDED_WINDOWS.get() + 1);
        }

        // Prefer OLE IDropTarget (creating-thread-pinned) for Enter/Hover/Leave/Drop semantics;
        // fall back to WM_DROPFILES if OLE is unavailable.
        let drop_target_pin = DropTargetPin::register(hwnd, state);

        Self {
            hinstance,
            hwnd,
            parent,
            state,
            wake,
            is_wake_primary,
            bgra: Vec::new(),
            bgra_size: (0, 0),
            bgra_damage: CpuSlotDamageTracker::new(),
            granted_backdrop: crate::Backdrop::Opaque,
            bg_color: None,
            drop_target_pin,
            class_registered: true,
            destroyed: false,
        }
    }

    pub(super) fn prepare_outbound_drag(&mut self) -> u64 {
        let had_cap = {
            let st = unsafe { &mut *self.state };
            let had = !st.buttons_down.is_empty();
            st.buttons_down.clear();
            had
        };
        if had_cap || unsafe { GetCapture() } == self.hwnd {
            unsafe { ReleaseCapture() };
        }
        unsafe { (*self.state).lbutton_up_seq }
    }
    pub(super) fn finish_outbound_drag(&mut self, pre_up_seq: u64) {
        let st = unsafe { &mut *self.state };
        st.buttons_down.remove(NativeButton::Primary);
        if super::dnd_outbound::win32_should_synthesize_lmb_up(
            pre_up_seq,
            st.lbutton_up_seq,
            unsafe { GetKeyState(0x01) },
        ) {
            let (lx, ly) = st.last_pos;
            st.events.push(NativeEvent::PointerUp(
                NativeButton::Primary,
                lx,
                ly,
                win_mods(),
            ));
            self.wake.wake();
        }
    }
    pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        unsafe { (*self.state).alive }.then_some(RawSurfaceHandle::Win32 {
            hinstance: self.hinstance as usize,
            hwnd: self.hwnd as usize,
        })
    }
    pub(super) fn surface_ready(&self) -> bool {
        let alive = unsafe { (*self.state).alive };
        if !alive {
            return false;
        }
        // SAFETY: `IsWindow`, `GetAncestor`, and `IsIconic` are read-only Win32 queries
        // safe to call on any HWND owned by the UI thread.
        let (is_window, root_is_iconic) = unsafe {
            let valid = IsWindow(self.hwnd) != 0;
            if !valid {
                (false, false)
            } else {
                let root = GetAncestor(self.hwnd, GA_ROOT);
                let target = if root.is_null() { self.hwnd } else { root };
                (true, IsIconic(target) != 0)
            }
        };
        super::win32_surface_ready(alive, is_window, root_is_iconic)
    }
    pub(super) fn initial_size(&self) -> (u32, u32) {
        client_size(self.hwnd, unsafe { (*self.state).configured_size })
    }
    pub(super) fn wake(&self) -> Arc<Win32Wake> {
        Arc::clone(&self.wake)
    }
    pub(super) fn scale_factor(&self) -> f64 {
        unsafe { (*self.state).scale.effective() }
    }
    pub(super) fn set_scale(&mut self, scale: f64) {
        unsafe {
            let _ = (*self.state).scale.set_manual_scale(scale);
        }
    }
    pub(super) fn set_host_scale_override(&mut self, scale: Option<f64>) {
        unsafe {
            let _ = (*self.state).scale.set_host_override(scale);
        }
    }
    pub(super) fn sync_configured_size(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        unsafe { (*self.state).configured_size = (w, h) };
        if let Some(bytes) = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            && self.bgra.len() != bytes
        {
            self.bgra.clear();
        }
    }
    pub(super) fn last_input_stamp(&self) -> (u32, u32) {
        (0, unsafe { (*self.state).last_input_time })
    }

    /// Returns the active monitor refresh rate (updated on open, `WM_DISPLAYCHANGE`, DPI changes,
    /// `WM_WINDOWPOSCHANGED`, and whenever `MonitorFromWindow` moves across monitors — also
    /// detecting PMv1 child monitor DPI transitions).
    pub(super) fn refresh_hz(&self) -> f64 {
        if self.state.is_null() {
            return 60.0;
        }
        let st = unsafe { &mut *self.state };
        if st.alive && sync_monitor_metrics(self.hwnd, st, true) {
            self.wake.wake();
        }
        st.refresh_hz
    }

    pub(super) fn set_title(&mut self, title: &str) {
        if !unsafe { (*self.state).alive } {
            return;
        }
        let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        unsafe { SetWindowTextW(self.hwnd, wide.as_ptr()) };
    }
    pub(super) fn set_visible(&mut self, visible: bool) {
        if unsafe { (*self.state).alive } {
            unsafe { ShowWindow(self.hwnd, if visible { 4 } else { 0 }) };
        }
    }
    pub(super) fn focus(&mut self) -> bool {
        unsafe { (*self.state).alive && SetForegroundWindow(self.hwnd) != 0 }
    }
    fn work_area_phys(&self) -> Option<(i32, i32, u32, u32)> {
        let mon = unsafe { MonitorFromWindow(self.hwnd, 2) };
        if mon.is_null() {
            return None;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(mon, &mut mi) } == 0 {
            return None;
        }
        let RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        } = mi.rcWork;
        Some((l, t, (r - l).max(1) as u32, (b - t).max(1) as u32))
    }
    pub(super) fn work_area_for_scale(&self, scale: f64) -> Option<(i32, i32, u32, u32)> {
        let (l, t, pw, ph) = self.work_area_phys()?;
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            self.scale_factor().max(1.0)
        };
        Some((
            (f64::from(l) / s).round() as i32,
            (f64::from(t) / s).round() as i32,
            (f64::from(pw) / s).floor().max(1.0) as u32,
            (f64::from(ph) / s).floor().max(1.0) as u32,
        ))
    }
    pub(super) fn window_caps(&self) -> crate::WindowCaps {
        let dwm = Dwm::load();
        let (major, build) = windows_os_version();
        crate::WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: win32_backdrop_cap(!dwm.0.is_null(), major, build),
        }
    }
    pub(super) fn open_top_level(
        &self,
        req: &crate::WindowRequest,
    ) -> Result<(Self, crate::Backdrop), WindowError> {
        let caps = self.window_caps();
        let granted = crate::Backdrop::grant(req.backdrop, caps);
        let s = self.scale_factor().max(1.0);
        let work_phys = self.work_area_phys().unwrap_or((
            0,
            0,
            (f64::from(crate::FALLBACK_WORK_AREA.0) * s)
                .round()
                .max(1.0) as u32,
            (f64::from(crate::FALLBACK_WORK_AREA.1) * s)
                .round()
                .max(1.0) as u32,
        ));
        let mut rc = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut rc) };
        let editor_phys = (
            rc.left,
            rc.top,
            (rc.right - rc.left).max(1) as u32,
            (rc.bottom - rc.top).max(1) as u32,
        );
        let owner = unsafe {
            let a = GetAncestor(
                if !self.parent.is_null() {
                    self.parent
                } else {
                    self.hwnd
                },
                2,
            );
            if a.is_null() { self.hwnd } else { a }
        };
        let cls = class_name();
        register_window_class(self.hinstance, &cls)?;
        let ttl: Vec<u16> = req.title.encode_utf16().chain(Some(0)).collect();
        let (style, ex_style) = win32_popup_window_styles(req.resizable, !owner.is_null());
        let dpi = dpi_for_window(self.hwnd);
        let chrome = outer_bounds(style, ex_style, dpi, 0, 0);
        let chrome_phys = (
            (chrome.right - chrome.left).max(0) as u32,
            (chrome.bottom - chrome.top).max(0) as u32,
        );
        let placed = super::resolve_win32_popup_bounds(
            req.size,
            req.min_size,
            req.placement,
            s,
            editor_phys,
            work_phys,
            chrome_phys,
        );
        let _dpi_scope = ParentDpiScope::enter(owner);
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                cls.as_ptr(),
                ttl.as_ptr(),
                style,
                placed.x,
                placed.y,
                placed.outer_w as i32,
                placed.outer_h as i32,
                owner,
                null_mut(),
                self.hinstance,
                null_mut(),
            )
        };
        drop(_dpi_scope);
        if hwnd.is_null() {
            unregister_window_class(self.hinstance);
            return Err(WindowError::WindowCreateFailed);
        }
        let mut child = Self::from_hwnd(
            hwnd,
            self.hinstance,
            owner,
            (style, ex_style),
            (placed.client_w, placed.client_h),
            Some((req.min_size.0.max(1), req.min_size.1.max(1))),
            Arc::clone(&self.wake),
            false,
        );
        let dwm = Dwm::load();
        dwm.apply_dark_titlebar(hwnd);
        let granted = dwm.apply(hwnd, granted);
        child.granted_backdrop = granted;
        unsafe {
            ShowWindow(hwnd, if req.focus { 5 } else { 4 });
        }
        Ok((child, granted))
    }
    pub(super) fn forward_key_to_parent(
        &mut self,
        key: NativeKey,
        _mods: NativeMods,
        pressed: bool,
    ) {
        if !unsafe { (*self.state).alive }
            || !win32_is_embedded_child(self.parent, unsafe { (*self.state).style })
        {
            return;
        }
        let Some(vk) = win32_key_to_vk(key) else {
            return;
        };
        let scancode = unsafe { MapVirtualKeyW(vk, 0) } & 0xFF;
        let msg = if pressed { 0x0100u32 } else { 0x0101u32 };
        let lparam = win32_forwarded_key_lparam(key, scancode, pressed);
        unsafe { PostMessageW(self.parent, msg, vk as usize, lparam) };
    }
    pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        if unsafe { (*self.state).alive } {
            let hosted = win32_is_embedded_child(self.parent, unsafe { (*self.state).style });
            unsafe { (*self.state).keys.set(claims, hosted) };
        }
    }
    pub(super) fn set_keyboard_focus(&mut self, focused: bool) -> bool {
        if !unsafe { (*self.state).alive } {
            return false;
        }
        unsafe {
            if focused {
                if GetFocus() != self.hwnd {
                    let _ = SetFocus(self.hwnd);
                }
                GetFocus() == self.hwnd
            } else {
                let return_focus =
                    win32_should_return_focus_to_parent(self.parent, (*self.state).style);
                if GetFocus() == self.hwnd && return_focus {
                    let _ = SetFocus(self.parent);
                }
                GetFocus() == self.hwnd
            }
        }
    }
    pub(super) fn clipboard_get(&self) -> Option<String> {
        if unsafe { IsClipboardFormatAvailable(13) } == 0 {
            return None;
        }
        let _clipboard = Clipboard::open(self.hwnd)?;
        let h = unsafe { GetClipboardData(13) };
        if h.is_null() {
            return None;
        }
        let lock = GlobalLockGuard::lock(h)?;
        let words = (unsafe { GlobalSize(h) } / 2).min(524_288);
        decode_win32_unicode_clipboard(unsafe { std::slice::from_raw_parts(lock.1, words) })
    }

    pub(super) fn clipboard_image_get(&self, max_bytes: usize) -> morf_core::ClipboardImageOutcome {
        use morf_core::{ClipboardImage, ClipboardImageOutcome};
        let Some(_clipboard) = Clipboard::open_with_retries(self.hwnd) else {
            return ClipboardImageOutcome::Failed("Win32 clipboard busy".into());
        };

        let cf_png = win32_png_clipboard_format();
        // 1. Prefer registered "PNG" format when offered.
        // SAFETY: `_clipboard` holds the Win32 clipboard lock for the scope of this function.
        if cf_png != 0 && unsafe { IsClipboardFormatAvailable(cf_png) } != 0 {
            match read_open_win32_clipboard_bytes(cf_png, max_bytes) {
                Ok(Some(bytes)) => return ClipboardImageOutcome::Image(ClipboardImage::Png(bytes)),
                Ok(None) => {}
                Err(err) => return err,
            }
        }

        // 2. Fallback to CF_DIBV5 then CF_DIB, decoded via our pure-Rust checked DIB decoder.
        for dib_fmt in [CF_DIBV5, CF_DIB] {
            // SAFETY: `_clipboard` holds the Win32 clipboard lock.
            if unsafe { IsClipboardFormatAvailable(dib_fmt) } != 0 {
                match read_open_win32_clipboard_bytes(dib_fmt, max_bytes) {
                    Ok(Some(bytes)) => {
                        return super::dib::decode_dib_to_rgba8(&bytes, max_bytes);
                    }
                    Ok(None) => {}
                    Err(err) => return err,
                }
            }
        }

        // 3. Distinguish genuinely empty clipboard from non-image content (e.g. text/files).
        // SAFETY: `_clipboard` holds the Win32 clipboard lock.
        if unsafe { EnumClipboardFormats(0) } == 0 {
            ClipboardImageOutcome::Empty
        } else {
            ClipboardImageOutcome::Unsupported
        }
    }
    pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let h = unsafe { GlobalAlloc(2, wide.len() * 2) };
        if h.is_null() {
            return false;
        }
        let memory = GlobalMemory(h);
        let Some(lock) = GlobalLockGuard::lock(h) else {
            return false;
        };
        unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), lock.1, wide.len()) };
        drop(lock);
        let Some(_clipboard) = Clipboard::open(self.hwnd) else {
            return false;
        };
        if unsafe { EmptyClipboard() } == 0 || unsafe { SetClipboardData(13, h) }.is_null() {
            return false;
        }
        std::mem::forget(memory); // ownership transferred to the system
        true
    }
    pub(super) fn set_embedded_wake_callback(
        &mut self,
        callback: Option<super::EmbeddedWakeCallback>,
    ) {
        let st = unsafe { &mut *self.state };
        let has_cb = callback.is_some();
        st.embedded_wake = callback;
        if has_cb && st.alive {
            st.wake_signal
                .register_wake_hwnd(self.hwnd, self.is_wake_primary);
            if !st.events.is_empty() {
                post_win32_embedded_wake(self.hwnd, st);
            }
        } else {
            st.wake_signal.unregister_wake_hwnd(self.hwnd);
            st.wake_posted = false;
            st.wake_fairness = super::Win32WakeFairness::default();
            if st.wake_timer_ms.take().is_some() && st.alive {
                unsafe { KillTimer(self.hwnd, EMBEDDED_PUMP_TIMER_ID) };
            }
        }
    }
    pub(super) fn set_embedded_wake_delay(&mut self, delay: Option<std::time::Duration>) {
        sync_win32_wake_timer(
            self.hwnd,
            match delay {
                Some(d) => super::EmbeddedWakeOutcome::ActiveAfter(d),
                None => super::EmbeddedWakeOutcome::Idle,
            },
        );
    }
    pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        let state = unsafe { &*self.state };
        if !state.events.is_empty() {
            return true;
        }
        let ms = timeout_ms.map_or(u32::MAX, |t| t.min(u32::MAX - 1));
        let h = self.wake.raw();
        let count = u32::from(!h.is_null());
        let handles = if count == 0 { null() } else { &h };
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(count, handles, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        result <= count
    }
    pub(super) fn wait_many_timeout_detailed(
        &mut self,
        timeout_ms: Option<u32>,
    ) -> super::WaitWake {
        if !self.wait_events_timeout(timeout_ms) {
            return super::WaitWake::Timeout;
        }
        let state = unsafe { &*self.state };
        if state.events.is_empty() && state.alive {
            let mut own_msg = MSG::default();
            let mut any_msg = MSG::default();
            let has_own = unsafe { PeekMessageW(&mut own_msg, self.hwnd, 0, 0, 0) } != 0;
            if !has_own
                && unsafe { PeekMessageW(&mut any_msg, null_mut(), 0, 0, 0) } != 0
                && !any_msg.hwnd.is_null()
                && any_msg.hwnd != self.hwnd
            {
                return super::WaitWake::Extra;
            }
        }
        super::WaitWake::Primary
    }
    pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        // With an embedded window on this thread the host's own loop dispatches every message here,
        // popups included. Dispatching from inside a frame would run the modal move/size loop there
        // and block the host until the button is released.
        let (alive, is_top_level, standalone, in_size_move) = unsafe {
            let st = &*self.state;
            (
                st.alive,
                (st.style & WS_CHILD) == 0,
                st.standalone,
                st.in_size_move,
            )
        };
        if is_top_level && alive && !in_size_move && (standalone || EMBEDDED_WINDOWS.get() == 0) {
            let filter_hwnd = if standalone { null_mut() } else { self.hwnd };
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, filter_hwnd, 0, 0, 1) } != 0 {
                unsafe {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
        // SAFETY: `self.state` lives as long as this window, on this thread.
        let st = unsafe { &mut *self.state };
        if st.alive {
            let _ = sync_monitor_metrics(self.hwnd, st, true);
        }
        st.access.drain_into(&mut st.events);
        st.events.drain_into(out);
    }
    pub(super) fn access_requested(&self) -> bool {
        // SAFETY: as above.
        unsafe { &*self.state }.access.requested()
    }
    pub(super) fn set_access_nodes(&mut self, nodes: Vec<crate::AccessNode>) {
        let events = {
            // SAFETY: as above. The borrow ends before the events are raised, because raising them
            // can send this window more messages.
            let st = unsafe { &mut *self.state };
            let focused = unsafe { GetFocus() } == self.hwnd;
            st.access.update(nodes, focused)
        };
        for event in events.into_iter().flatten() {
            // AccessKit unwraps the system's answer. A system without a working UI Automation must
            // not take the plugin down.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| event.raise()));
        }
    }
    pub(super) fn set_ime_cursor_rect(&mut self, rect: Option<crate::LogicalRect>) {
        let (alive, scale) = {
            let st = unsafe { &mut *self.state };
            st.ime_rect = rect;
            if rect.is_none() && std::mem::take(&mut st.ime_composing) {
                st.events.push_ime(NativeImeEvent::Clear);
            }
            (st.alive, st.scale.effective())
        };
        if alive {
            if let Some(r) = rect {
                update_imm_position(self.hwnd, r, scale);
            } else {
                cancel_imm_composition(self.hwnd);
            }
        }
    }
    #[allow(dead_code)]
    pub(super) fn present_rgba8(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), WindowError> {
        self.present_rgba8_damage_with_alpha(w, h, rgba, super::CpuAlphaMode::Straight, None)
    }

    #[allow(dead_code)]
    pub(super) fn present_rgba8_with_alpha(
        &mut self,
        w: u32,
        h: u32,
        rgba: &[u8],
        alpha: super::CpuAlphaMode,
    ) -> Result<(), WindowError> {
        self.present_rgba8_damage_with_alpha(w, h, rgba, alpha, None)
    }

    pub(super) fn present_rgba8_damage_with_alpha(
        &mut self,
        w: u32,
        h: u32,
        rgba: &[u8],
        alpha: super::CpuAlphaMode,
        damage: Option<&[[u32; 4]]>,
    ) -> Result<(), WindowError> {
        if !unsafe { (*self.state).alive } {
            return Err(WindowError::PresentFailed);
        }
        let was_gpu_owned = unsafe { std::mem::replace(&mut (*self.state).gpu_owned, false) };
        if was_gpu_owned || self.bgra_size != (w, h) || self.bgra.len() != rgba.len() {
            self.bgra.resize(rgba.len(), 0);
            self.bgra_size = (w, h);
            self.bgra_damage.invalidate_all();
        }
        let (copy_plan, surface_plan) = self.bgra_damage.plan_slot(0, w, h, alpha, damage);
        if surface_plan.is_empty() {
            return Ok(());
        }
        // `StretchDIBits` with `SRCCOPY` ignores the alpha channel, so preserve straight RGB
        // without darkening translucent pixels against black.
        let _ = rgba8_to_bgra8_for_surface_plan(
            rgba,
            (w, h),
            &mut self.bgra,
            (w as usize).saturating_mul(4),
            &copy_plan,
            alpha,
            CpuSurfaceAlpha::Opaque,
        );
        let dc = WindowDc::acquire(self.hwnd).ok_or(WindowError::PresentFailed)?;
        let full_rect = [[0, 0, w, h]];
        let blit_rects: &[[u32; 4]] = match &surface_plan {
            CpuDamagePlan::Full => &full_rect,
            CpuDamagePlan::Rects(rects) => rects.as_slice(),
            CpuDamagePlan::Empty => &[],
        };
        for &rect in blit_rects {
            let Some(sub) = win32_dib_subrect_params(w, h, rect) else {
                continue;
            };
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: 40,
                    biWidth: sub.bmi_width,
                    biHeight: sub.bmi_height,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: `sub.byte_offset` points to row `ry` of the tight-pitch `w x h` BGRA8 DIB,
            // and `ry + sub.height <= h` so `StretchDIBits` reads strictly inside `self.bgra`.
            let bits = unsafe { self.bgra.as_ptr().add(sub.byte_offset) };
            let r = unsafe {
                StretchDIBits(
                    dc.1,
                    sub.dest_x,
                    sub.dest_y,
                    sub.width,
                    sub.height,
                    sub.src_x,
                    sub.src_y,
                    sub.width,
                    sub.height,
                    bits.cast(),
                    &bmi,
                    0,
                    0x00CC_0020,
                )
            };
            if !win32_stretch_dibits_succeeded(r, rect[3]) {
                return Err(WindowError::PresentFailed);
            }
        }
        self.bgra_damage
            .mark_presented(0, w, h, alpha, &surface_plan);
        Ok(())
    }
    pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        let state = unsafe { &mut *self.state };
        state.min_logical = min.map(|(w, h)| {
            let scale = state.scale.effective();
            (
                (f64::from(w) / scale).ceil() as u32,
                (f64::from(h) / scale).ceil() as u32,
            )
        });
    }
    pub(super) fn set_resize_limits(&mut self, limits: super::WindowResizeLimits) {
        let state = unsafe { &mut *self.state };
        state.resize_limits = limits;
        state.min_logical = limits.min_size;
    }

    pub(super) fn content_logical_size(&self) -> (u32, u32) {
        let st = unsafe { &*self.state };
        let (pw, ph) = client_size(self.hwnd, st.configured_size);
        let s = st.scale.effective();
        (
            (f64::from(pw.max(1)) / s).round().max(1.0) as u32,
            (f64::from(ph.max(1)) / s).round().max(1.0) as u32,
        )
    }

    pub(super) fn resize(&mut self, w: u32, h: u32) {
        let state = unsafe { &mut *self.state };
        if !state.alive {
            return;
        }
        state.configured_size = (w.max(1), h.max(1));
        let has_menu = !unsafe { GetMenu(self.hwnd) }.is_null();
        let bounds = outer_bounds_with_menu(
            state.style,
            state.ex_style,
            has_menu,
            dpi_for_window(self.hwnd),
            w,
            h,
        );
        unsafe {
            SetWindowPos(
                self.hwnd,
                null_mut(),
                0,
                0,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                0x0016,
            );
        }
    }
    pub(super) fn set_cursor(&mut self, c: NativeCursor) {
        let id: usize = match c {
            NativeCursor::Default => 32512,
            NativeCursor::Pointer => 32649,
            NativeCursor::Text => 32513,
            NativeCursor::Grab | NativeCursor::Grabbing | NativeCursor::Move => 32646,
            NativeCursor::EwResize => 32644,
            NativeCursor::NsResize => 32645,
            NativeCursor::NwseResize => 32642,
            NativeCursor::NeswResize => 32643,
            NativeCursor::Crosshair => 32515,
            NativeCursor::NotAllowed => 32648,
        };
        let h = unsafe { LoadCursorW(null_mut(), id as *const u16) };
        if !h.is_null() {
            let st = unsafe { &mut *self.state };
            st.cursor = h;
            if st.tracking_mouse || !st.buttons_down.is_empty() {
                unsafe { SetCursor(h) };
            }
        }
    }
    pub(super) fn destroy(&mut self) {
        if self.destroyed {
            return;
        }
        self.destroyed = true;
        self.drop_target_pin.revoke_and_detach(self.state);
        unsafe {
            if !self.state.is_null() {
                if (*self.state).style & WS_CHILD != 0 {
                    EMBEDDED_WINDOWS.set(EMBEDDED_WINDOWS.get().saturating_sub(1));
                }
                (*self.state).wake_signal.unregister_wake_hwnd(self.hwnd);
                (*self.state).embedded_wake = None;
                (*self.state).in_size_move = false;
                if (*self.state).alive {
                    if (*self.state).wake_timer_ms.take().is_some() {
                        KillTimer(self.hwnd, EMBEDDED_PUMP_TIMER_ID);
                    }
                    if std::mem::take(&mut (*self.state).modal_timer_armed) {
                        KillTimer(self.hwnd, MODAL_SIZEMOVE_TIMER_ID);
                    }
                    remove_appbar(self.hwnd, self.state);
                    SetWindowLongPtrW(self.hwnd, -21, 0);
                    DestroyWindow(self.hwnd);
                } else if let Some(ab) = (*self.state).appbar.as_mut() {
                    ab.registered = false;
                }
                drop(Box::from_raw(self.state));
                self.state = null_mut();
            }
        }
        self.drop_target_pin.uninit_ole();
        if self.class_registered {
            self.class_registered = false;
            unregister_window_class(self.hinstance);
        }
    }
}

impl Drop for Win32Window {
    fn drop(&mut self) {
        self.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ole_panic_rejects_drop_with_or_without_effect() {
        let mut effect = DROPEFFECT_COPY;
        for out in [&raw mut effect, null_mut()] {
            assert_eq!(
                unsafe { catch_drop_callback(out, || panic!("drop callback")) },
                E_UNEXPECTED
            );
        }
        assert_eq!(effect, DROPEFFECT_NONE);
    }

    #[test]
    fn win32_lparam_is_repeat_checks_bit_30_on_press_only() {
        assert!(!win32_lparam_is_repeat(true, 0));
        assert!(win32_lparam_is_repeat(true, 1isize << 30));
        assert!(!win32_lparam_is_repeat(false, 1isize << 30));
        assert!(!win32_lparam_is_repeat(false, 0));
    }

    #[test]
    fn win32_is_embedded_child_requires_non_null_parent_and_ws_child() {
        const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
        let owner = 0x1234usize as Ptr;
        assert!(!win32_is_embedded_child(null_mut(), WS_CHILD));
        assert!(
            !win32_is_embedded_child(owner, WS_OVERLAPPEDWINDOW),
            "owned top-level floating window must not be treated as embedded hosted child"
        );
        assert!(win32_is_embedded_child(owner, WS_CHILD));
    }

    #[test]
    fn win32_popup_focus_and_styles_avoid_focus_bounce_and_global_topmost() {
        let owner = 0x1234usize as Ptr;
        let (owned_style, owned_ex) = win32_popup_window_styles(true, true);
        assert_ne!(
            owned_style & WS_CLIPCHILDREN,
            0,
            "floating popup must set WS_CLIPCHILDREN"
        );
        assert_ne!(owned_style & WS_THICKFRAME, 0);
        assert_eq!(owned_style & WS_CHILD, 0);
        assert_ne!(owned_ex & WS_EX_TOOLWINDOW, 0);
        assert_eq!(
            owned_ex & WS_EX_TOPMOST,
            0,
            "owned popup relies on owner Z-order instead of global WS_EX_TOPMOST"
        );

        let (unowned_style, unowned_ex) = win32_popup_window_styles(false, false);
        assert_ne!(unowned_style & WS_CLIPCHILDREN, 0);
        assert_eq!(unowned_style & WS_THICKFRAME, 0);
        assert_ne!(
            unowned_ex & WS_EX_TOPMOST,
            0,
            "unowned tool window preserves WS_EX_TOPMOST"
        );

        // Owned floating popup (non-null owner, no WS_CHILD) takes focus on click even when
        // wants_any_key is false and does NOT bounce focus back to its owner on blur/focus(false).
        assert!(win32_should_focus_on_lbutton_down(
            owner,
            owned_style,
            false
        ));
        assert!(!win32_should_return_focus_to_parent(owner, owned_style));
        assert_ne!(
            win32_dlg_code(!win32_is_embedded_child(owner, owned_style), false),
            0
        );

        // Embedded WS_CHILD only takes focus when claiming keys and returns focus to host parent.
        assert!(!win32_should_focus_on_lbutton_down(owner, WS_CHILD, false));
        assert!(win32_should_focus_on_lbutton_down(owner, WS_CHILD, true));
        assert!(win32_should_return_focus_to_parent(owner, WS_CHILD));
    }

    #[test]
    fn win32_syskey_syschar_and_sc_keymenu_policy_prevents_alt_hijack_and_beep() {
        // Alt+F4 always forwards to DefWindowProcW so window close works.
        assert!(win32_should_forward_syskey(0x73, false));
        assert!(win32_should_forward_syskey(0x73, true));
        // Alt+Space forwards only on top-level windows (opens system menu).
        assert!(win32_should_forward_syskey(0x20, false));
        assert!(!win32_should_forward_syskey(0x20, true));
        assert!(win32_should_forward_syschar(0x20, false));
        assert!(!win32_should_forward_syschar(0x20, true));
        // Bare Alt, Alt+Z, and other Alt+key shortcuts never forward to DefWindowProcW.
        assert!(!win32_should_forward_syskey(0x12, false));
        assert!(!win32_should_forward_syskey(0xA4, false));
        assert!(!win32_should_forward_syskey(b'Z' as u32, false));
        assert!(!win32_should_forward_syskey(b'Z' as u32, true));
        assert!(!win32_should_forward_syschar(b'z' as usize, false));
        assert!(!win32_should_forward_syschar(b'z' as usize, true));

        // WM_SYSCOMMAND: suppress SC_KEYMENU (0xF100 masked with 0xFFF0) unless top-level Alt+Space.
        assert!(win32_should_suppress_syscommand(0xF100, 0, false));
        assert!(win32_should_suppress_syscommand(0xF104, 0, false));
        assert!(win32_should_suppress_syscommand(
            0xF100,
            b'z' as isize,
            false
        ));
        assert!(!win32_should_suppress_syscommand(0xF100, 0x20, false));
        assert!(win32_should_suppress_syscommand(0xF100, 0x20, true));
        // Non-SC_KEYMENU commands (SC_CLOSE = 0xF060, SC_MINIMIZE = 0xF020) are never suppressed.
        assert!(!win32_should_suppress_syscommand(0xF060, 0, false));
        assert!(!win32_should_suppress_syscommand(0xF020, 0, false));
    }

    #[test]
    fn win_vk_maps_numpad_f1_to_f24_oem_and_dead_keys() {
        // Numpad 0..=9 and arithmetic operators.
        for d in 0..=9u32 {
            assert_eq!(
                win_vk_with_mapped_char(0x60 + d, 0),
                NativeKey::Char((b'0' + d as u8) as char)
            );
        }
        assert_eq!(win_vk_with_mapped_char(0x6A, 0), NativeKey::Char('*'));
        assert_eq!(win_vk_with_mapped_char(0x6B, 0), NativeKey::Char('+'));
        assert_eq!(win_vk_with_mapped_char(0x6C, 0), NativeKey::Char(','));
        assert_eq!(win_vk_with_mapped_char(0x6D, 0), NativeKey::Char('-'));
        assert_eq!(win_vk_with_mapped_char(0x6E, 0), NativeKey::Char('.'));
        assert_eq!(win_vk_with_mapped_char(0x6F, 0), NativeKey::Char('/'));

        // F1..=F24.
        for f in 1..=24u8 {
            assert_eq!(
                win_vk_with_mapped_char(0x70 + u32::from(f - 1), 0),
                NativeKey::F(f)
            );
        }

        // OEM punctuation (US layout examples + ISO OEM_102).
        for &(vk, ch) in &[
            (0xBA, ';'),
            (0xBB, '='),
            (0xBC, ','),
            (0xBD, '-'),
            (0xBE, '.'),
            (0xBF, '/'),
            (0xC0, '`'),
            (0xDB, '['),
            (0xDC, '\\'),
            (0xDD, ']'),
            (0xDE, '\''),
            (0xE2, '<'),
        ] {
            assert!(win32_is_oem_vk(vk));
            assert_eq!(
                win_vk_with_mapped_char(vk, ch as u32),
                NativeKey::Char(ch),
                "OEM vk 0x{vk:02X}"
            );
        }

        // Dead key high bit (0x8000_0000) stripped cleanly for European layouts (´, `, ^, ~).
        assert_eq!(
            win_vk_with_mapped_char(0xDD, 0x8000_0000 | ('\u{00B4}' as u32)),
            NativeKey::Char('\u{00B4}')
        );
        assert_eq!(
            win_vk_with_mapped_char(0xDC, 0x8000_0000 | ('^' as u32)),
            NativeKey::Char('^')
        );
        // Non-ASCII uppercase OEM letter folds to lowercase (e.g. German 'Ü' -> 'ü').
        assert_eq!(
            win_vk_with_mapped_char(0xBA, 'Ü' as u32),
            NativeKey::Char('ü')
        );
        // Unmapped or control char falls back to Unknown(vk).
        assert_eq!(win_vk_with_mapped_char(0xDF, 0), NativeKey::Unknown(0xDF));
        assert_eq!(
            win_vk_with_mapped_char(0xDF, 0x07),
            NativeKey::Unknown(0xDF)
        );
    }

    #[test]
    fn win32_pending_char_and_skip_char_guard_dead_keys_and_non_char_presses() {
        // Dead key acute accent (´) decodes as non-empty text so FieldClaim::Text admits it.
        assert_eq!(win32_decode_pending_char(0x00B4), "\u{00B4}");
        assert_eq!(win32_decode_pending_char('^' as usize), "^");
        assert_eq!(win32_decode_pending_char(0x001B), "");

        // UTF-16 surrogates from VK_PACKET / supplementary Unicode decode as non-empty non-numeric.
        assert_eq!(win32_decode_pending_char(0xD83C), "\u{FFFD}");
        assert_eq!(win32_decode_pending_char(0xDFB5), "\u{FFFD}");

        // Only arm skip_char when a pressed key was rejected AND a WM_CHAR/WM_DEADCHAR is queued.
        assert!(!win32_next_skip_char(true, false, false));
        assert!(win32_next_skip_char(true, false, true));
        assert!(!win32_next_skip_char(true, true, true));
        assert!(!win32_next_skip_char(false, false, true));

        // Verify KeyGate admits European dead keys and AltGr (Ctrl+Alt) text in FieldClaim::Text.
        let mut gate = crate::keys::KeyGate::new_hosted();
        gate.set(
            &crate::KeyClaims {
                field: crate::FieldClaim::Text,
                ..crate::KeyClaims::default()
            },
            true,
        );
        assert!(
            gate.admit_and_resolve_key(
                Some(0x1A),
                win_vk_with_mapped_char(0xDD, 0x8000_0000 | ('\u{00B4}' as u32)),
                "\u{00B4}",
                NativeMods::default(),
                true,
                false
            )
            .0
        );
        let altgr = NativeMods {
            ctrl: true,
            alt: true,
            ..NativeMods::default()
        };
        assert!(
            gate.admit_and_resolve_key(Some(0x10), NativeKey::Char('q'), "@", altgr, true, false)
                .0
        );
    }

    #[test]
    fn win32_standalone_cw_usedefault_and_stretch_dibits_checks() {
        const CW_USEDEFAULT_I32: i32 = 0x8000_0000_u32 as i32;
        assert_eq!(
            win32_initial_window_pos(true),
            (CW_USEDEFAULT_I32, CW_USEDEFAULT_I32)
        );
        assert_eq!(win32_initial_window_pos(false), (0, 0));

        assert!(win32_stretch_dibits_succeeded(600, 600));
        assert!(win32_stretch_dibits_succeeded(0, 0));
        assert!(!win32_stretch_dibits_succeeded(0, 600));
        assert!(!win32_stretch_dibits_succeeded(-1, 600));
    }
}
