//! Native Windows Win32 window backend (`windows-sys`, dynamic `dwmapi`/`ole32`/`imm32`/`ntdll`).

use super::{
    MA_ACTIVATE, NativeCursor, NativeEvent, NativeImeEvent, NativeKey, NativeMods,
    RawSurfaceHandle, WindowError, decode_win32_unicode_clipboard, is_win_modifier_vk,
    rgba_to_bgra, win32_apply_char, win32_apply_dpi_change, win32_backdrop_cap,
    win32_dark_mode_attr, win32_dlg_code, win32_embedded_window_styles, win32_scale_for_dpi,
    win32_supports_system_backdrop,
};
use crate::dnd::{DropData, InboundDropEvent};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

type Ptr = *mut c_void;

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, FreeLibrary, GetLastError, GlobalFree, LPARAM, POINT, RECT, WAIT_ABANDONED,
        WAIT_OBJECT_0,
    },
    Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DEVMODEW, ENUM_CURRENT_SETTINGS, EndPaint,
        EnumDisplayMonitors, EnumDisplaySettingsW, GetDC, GetDeviceCaps, GetMonitorInfoW, HDC,
        HMONITOR, LOGPIXELSX, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW,
        MonitorFromWindow, PAINTSTRUCT, ReleaseDC, ScreenToClient, StretchDIBits,
    },
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
            OpenClipboard, SetClipboardData,
        },
        LibraryLoader::{
            GetModuleHandleExW, GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32,
            LoadLibraryExW,
        },
        Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Threading::{CreateEventW, CreateMutexW, ReleaseMutex, SetEvent, WaitForSingleObject},
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus,
            TRACKMOUSEEVENT, TrackMouseEvent,
        },
        Shell::{
            ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED,
            ABN_FULLSCREENAPP, ABN_POSCHANGED, APPBARDATA, DragAcceptFiles, DragFinish,
            DragQueryFileW, DragQueryPoint, SHAppBarMessage,
        },
        WindowsAndMessaging::{
            AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
            GetAncestor, GetClientRect, GetMessageTime, GetWindowLongPtrW, GetWindowRect,
            HWND_BOTTOM, HWND_TOPMOST, LoadCursorW, MINMAXINFO, MSG, MWMO_INPUTAVAILABLE,
            MsgWaitForMultipleObjectsEx, PeekMessageW, PostMessageW, QS_ALLINPUT, RegisterClassW,
            RegisterWindowMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
            SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
            ShowWindow, TranslateMessage, UnregisterClassW, WNDCLASSW, WS_CLIPCHILDREN,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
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

struct Imm32 {
    get_context: unsafe extern "system" fn(Ptr) -> Ptr,
    release_context: unsafe extern "system" fn(Ptr, Ptr) -> i32,
    get_comp_string: unsafe extern "system" fn(Ptr, u32, Ptr, u32) -> i32,
    set_comp_window: Option<unsafe extern "system" fn(Ptr, *const CompositionForm) -> i32>,
    set_cand_window: Option<unsafe extern "system" fn(Ptr, *const CandidateForm) -> i32>,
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
    detached: AtomicBool,
    hwnd: Ptr,
    state: *mut Win32State,
    has_files: bool,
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

// Calls into a foreign IDataObject can pump the STA, destroy our HWND and
// revoke the registration. Pin the COM object, then recheck the window state
// after returning from the source before borrowing it or queuing any event.
struct DropTargetPin(*mut Win32DropTarget);

impl DropTargetPin {
    unsafe fn new(target: *mut Win32DropTarget) -> Self {
        // SAFETY: the caller is in a live IDropTarget callback.
        unsafe { dt_add_ref(target) };
        Self(target)
    }

    fn detached(&self) -> bool {
        // SAFETY: the pin retains the target and callbacks run on its STA.
        unsafe { (*self.0).detached.load(Ordering::Acquire) || (*self.0).state.is_null() }
    }
}

impl Drop for DropTargetPin {
    fn drop(&mut self) {
        // SAFETY: balance the reference acquired by new.
        unsafe { dt_release(self.0) };
    }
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
    // SAFETY: this is the non-null target of the current COM call.
    let pin = unsafe { DropTargetPin::new(this) };
    if pin.detached() {
        unsafe { *effect = DROPEFFECT_NONE };
        return E_UNEXPECTED;
    }
    let fmt = hdrop_format_etc();
    let ok = !data_obj.is_null()
        && unsafe {
            let obj = &*data_obj.cast::<IDataObjectRaw>();
            !obj.vtbl.is_null() && ((*obj.vtbl).query_get_data)(data_obj, &fmt) == S_OK
        };
    if pin.detached() {
        unsafe { *effect = DROPEFFECT_NONE };
        return E_UNEXPECTED;
    }
    let dt = unsafe { &mut *this };
    dt.has_files = ok;
    if ok {
        let (x, y) = unsafe { screen_to_client_pt(dt.hwnd, pt) };
        let st = unsafe { &mut *dt.state };
        st.file_drops
            .push(InboundDropEvent::Enter(DropData::Files(Vec::new())));
        st.file_drops.push(InboundDropEvent::Hover { x, y });
        unsafe { *effect &= DROPEFFECT_COPY };
    } else {
        unsafe { *effect = DROPEFFECT_NONE };
    }
    S_OK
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
    let dt = unsafe { &mut *this };
    if dt.detached.load(Ordering::Acquire) || dt.state.is_null() {
        unsafe { *effect = DROPEFFECT_NONE };
        return E_UNEXPECTED;
    }
    if dt.has_files {
        let (x, y) = unsafe { screen_to_client_pt(dt.hwnd, pt) };
        unsafe { &mut *dt.state }
            .file_drops
            .push(InboundDropEvent::Hover { x, y });
        unsafe { *effect &= DROPEFFECT_COPY };
    } else {
        unsafe { *effect = DROPEFFECT_NONE };
    }
    S_OK
}
unsafe extern "system" fn dt_drag_leave(this: *mut Win32DropTarget) -> i32 {
    if this.is_null() {
        return E_POINTER;
    }
    let dt = unsafe { &mut *this };
    if !dt.detached.load(Ordering::Acquire)
        && !dt.state.is_null()
        && std::mem::take(&mut dt.has_files)
    {
        unsafe { &mut *dt.state }
            .file_drops
            .push(InboundDropEvent::Leave);
    }
    S_OK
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
    // SAFETY: this is the non-null target of the current COM call.
    let pin = unsafe { DropTargetPin::new(this) };
    if pin.detached() {
        unsafe { *effect = DROPEFFECT_NONE };
        return E_UNEXPECTED;
    }
    unsafe { (*this).has_files = false };
    let fmt = hdrop_format_etc();
    let mut medium = StgMedium {
        tymed: 0,
        data: null_mut(),
        p_unk_for_release: null_mut(),
    };
    let mut paths = Vec::new();
    if !data_obj.is_null() {
        let hr = unsafe {
            let obj = &*data_obj.cast::<IDataObjectRaw>();
            if obj.vtbl.is_null() {
                E_UNEXPECTED
            } else {
                ((*obj.vtbl).get_data)(data_obj, &fmt, &mut medium)
            }
        };
        if hr == S_OK {
            if medium.tymed == TYMED_HGLOBAL && !medium.data.is_null() {
                paths = unsafe { query_hdrop_paths(medium.data) };
            }
            if let Some(ole) = ole32() {
                unsafe { (ole.release_stg_medium)(&mut medium) };
            }
        }
    }
    if pin.detached() {
        unsafe { *effect = DROPEFFECT_NONE };
        return E_UNEXPECTED;
    }
    let dt = unsafe { &mut *this };
    let st = unsafe { &mut *dt.state };
    if !paths.is_empty() {
        let (x, y) = unsafe { screen_to_client_pt(dt.hwnd, pt) };
        st.file_drops.push(InboundDropEvent::Hover { x, y });
        st.file_drops
            .push(InboundDropEvent::Drop(DropData::Files(paths)));
        unsafe { *effect &= DROPEFFECT_COPY };
    } else {
        st.file_drops.push(InboundDropEvent::Leave);
        unsafe { *effect = DROPEFFECT_NONE };
    }
    S_OK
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

#[test]
fn ole_source_detaching_during_query_or_read_cancels_the_drop() {
    #[repr(C)]
    struct Source {
        object: IDataObjectRaw,
        target: *mut Win32DropTarget,
    }
    unsafe extern "system" fn qi(_: Ptr, _: *const Guid, _: *mut Ptr) -> i32 {
        E_NOINTERFACE
    }
    unsafe extern "system" fn count(_: Ptr) -> u32 {
        1
    }
    unsafe extern "system" fn query(source: Ptr, _: *const FormatEtc) -> i32 {
        // Simulate WM_DESTROY reentering through the source. Keep the backing
        // state live so even a stale event is observable without freeing memory.
        let target = unsafe { (*source.cast::<Source>()).target };
        unsafe { (*target).detached.store(true, Ordering::Release) };
        S_OK
    }
    unsafe extern "system" fn read(source: Ptr, fmt: *const FormatEtc, _: *mut StgMedium) -> i32 {
        // SAFETY: both callbacks receive the same test source.
        unsafe { query(source, fmt) };
        E_UNEXPECTED
    }
    let table = IDataObjectVtbl {
        query_interface: qi,
        add_ref: count,
        release: count,
        get_data: read,
        get_data_here: null_mut(),
        query_get_data: query,
    };
    let host = crate::NativeWindow::open(crate::ParentWindow::Win32(0), 120, 80, "OLE").unwrap();
    let super::Backend::Win32(window) = &host.backend else {
        panic!("expected Win32 backend");
    };
    let target = window.drop_target;
    assert!(!target.is_null());
    let mut source = Source {
        object: IDataObjectRaw { vtbl: &table },
        target,
    };
    for callback in [dt_drag_enter, dt_drop] {
        let mut effect = DROPEFFECT_COPY;
        // SAFETY: host, target, source and vtable span both synchronous calls.
        let result = unsafe {
            callback(
                target,
                (&raw mut source).cast(),
                0,
                PointL { x: 0, y: 0 },
                &mut effect,
            )
        };
        assert_eq!((result, effect), (E_UNEXPECTED, DROPEFFECT_NONE));
        // SAFETY: only the detached flag was altered by the simulated source.
        unsafe {
            assert!((*window.state).file_drops.is_empty());
            (*target).detached.store(false, Ordering::Release);
        }
    }
}

#[derive(Debug)]
pub(super) struct Win32NamedMutex {
    handle: Ptr,
    pub(super) owned: bool,
}

impl Win32NamedMutex {
    pub(super) fn acquire(name: &str, timeout_ms: u32) -> Self {
        let wide_name = wide(name);
        let handle = unsafe { CreateMutexW(null(), 0, wide_name.as_ptr()) };
        if handle.is_null() {
            return Self {
                handle: null_mut(),
                owned: false,
            };
        }
        let wait = unsafe { WaitForSingleObject(handle, timeout_ms) };
        let owned = wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED;
        Self { handle, owned }
    }
}

impl Drop for Win32NamedMutex {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                if self.owned {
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
pub(super) struct Win32Wake(Ptr);
unsafe impl Send for Win32Wake {}
unsafe impl Sync for Win32Wake {}
impl Win32Wake {
    fn new() -> Self {
        Self(unsafe { CreateEventW(null_mut(), 0, 0, null()) })
    }
    fn raw(&self) -> Ptr {
        self.0
    }
    pub(super) fn wake(&self) {
        if !self.0.is_null() {
            unsafe { SetEvent(self.0) };
        }
    }
}
impl Drop for Win32Wake {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
            self.0 = null_mut();
        }
    }
}

const APPBAR_CALLBACK_MSG: u32 = 0x042A;

struct Win32AppBarState {
    options: crate::shell::DockOptions,
    registered: bool,
    in_sync: bool,
    fullscreen_obscured: bool,
    visible: bool,
    taskbar_created_msg: u32,
}

struct Win32State {
    events: Vec<NativeEvent>,
    ime_events: Vec<NativeImeEvent>,
    file_drops: Vec<InboundDropEvent>,
    scale: f64,
    os_scale: f64,
    host_override: Option<f64>,
    refresh_hz: f64,
    refresh_monitor: HMONITOR,
    tracking_mouse: bool,
    captured_mask: u8,
    last_pos: (f32, f32),
    last_input_time: u32,
    lbutton_up_seq: u64,
    high_surrogate: Option<u16>,
    cursor: Ptr,
    alive: bool,
    style: u32,
    ex_style: u32,
    configured_size: (u32, u32),
    min_logical: Option<(u32, u32)>,
    parent: Ptr,
    keys: crate::keys::KeyGate,
    skip_char: bool,
    last_keydown_vk: Option<u32>,
    ime_composing: bool,
    ime_rect: Option<crate::LogicalRect>,
    drop_target: *mut Win32DropTarget,
    drag_drop_registered: bool,
    appbar: Option<Win32AppBarState>,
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

fn pending_char(hwnd: Ptr) -> String {
    let mut m = MSG::default();
    if unsafe { PeekMessageW(&mut m, hwnd, 0x0102, 0x0102, 0) } == 0 {
        return String::new();
    }
    char::from_u32((m.wParam & 0xFFFF) as u32)
        .filter(|c| !c.is_control())
        .map_or_else(String::new, |c| c.to_string())
}

fn admit_key(hwnd: Ptr, st: &mut Win32State, msg: u32, wp: usize, lp: isize) -> bool {
    let (pressed, key, mods) = (
        matches!(msg, 0x0100 | 0x0104),
        win_vk(wp as u32),
        win_mods(),
    );
    let text = if pressed {
        pending_char(hwnd)
    } else {
        String::new()
    };
    let kept = st.keys.admit(key, &text, mods, pressed);
    if pressed {
        st.skip_char = !kept;
    }
    if !kept {
        unsafe { PostMessageW(st.parent, msg, wp, lp) };
        st.events.push(NativeEvent::KeyPassed {
            key,
            mods,
            pressed,
            xkb: None,
        });
    }
    kept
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
fn dpi_for_window(hwnd: Ptr) -> u32 {
    if let Some(f) = user32_proc(c"GetDpiForWindow") {
        let f: unsafe extern "system" fn(Ptr) -> u32 = unsafe { std::mem::transmute(f) };
        let dpi = unsafe { f(hwnd) };
        if dpi > 0 {
            return dpi;
        }
    }
    let dc = unsafe { GetDC(hwnd) };
    let dpi = if dc.is_null() {
        0
    } else {
        let d = unsafe { GetDeviceCaps(dc, LOGPIXELSX as i32) };
        unsafe { ReleaseDC(hwnd, dc) };
        d
    };
    if dpi > 0 { dpi as u32 } else { 96 }
}

// Windows 10 1607 introduced these exports. Older systems retain their
// existing thread context. A plugin must never change process DPI policy.
struct ParentDpiScope {
    set: unsafe extern "system" fn(Ptr) -> Ptr,
    previous: Ptr,
}

impl ParentDpiScope {
    fn enter(parent: Ptr) -> Option<Self> {
        if parent.is_null() {
            return None;
        }
        let get = user32_proc(c"GetWindowDpiAwarenessContext")?;
        let set = user32_proc(c"SetThreadDpiAwarenessContext")?;
        // SAFETY: these are USER32's SDK signatures. An invalid HWND returns NULL.
        let get: unsafe extern "system" fn(Ptr) -> Ptr = unsafe { std::mem::transmute(get) };
        let set: unsafe extern "system" fn(Ptr) -> Ptr = unsafe { std::mem::transmute(set) };
        let context = unsafe { get(parent) };
        if context.is_null() {
            return None;
        }
        // SAFETY: USER32 supplied this context. The guard is thread-bound.
        let previous = unsafe { set(context) };
        if previous.is_null() {
            return None;
        }
        Some(Self { set, previous })
    }
}

impl Drop for ParentDpiScope {
    fn drop(&mut self) {
        // SAFETY: the successful setter returned this thread's previous context.
        unsafe { (self.set)(self.previous) };
    }
}

#[cfg(test)]
#[test]
fn embedded_child_inherits_parent_dpi_and_restores_caller() {
    use crate::{NativeWindow, ParentWindow};
    let (Some(get), Some(set), Some(current), Some(equal)) = (
        user32_proc(c"GetWindowDpiAwarenessContext"),
        user32_proc(c"SetThreadDpiAwarenessContext"),
        user32_proc(c"GetThreadDpiAwarenessContext"),
        user32_proc(c"AreDpiAwarenessContextsEqual"),
    ) else {
        return; // Windows 10 before 1607.
    };
    // SAFETY: the dynamically resolved USER32 exports have the SDK signatures.
    let get: unsafe extern "system" fn(Ptr) -> Ptr = unsafe { std::mem::transmute(get) };
    let set: unsafe extern "system" fn(Ptr) -> Ptr = unsafe { std::mem::transmute(set) };
    let current: unsafe extern "system" fn() -> Ptr = unsafe { std::mem::transmute(current) };
    let equal: unsafe extern "system" fn(Ptr, Ptr) -> i32 = unsafe { std::mem::transmute(equal) };
    let parent = NativeWindow::open(ParentWindow::Win32(0), 300, 180, "DPI host").unwrap();
    let Some(RawSurfaceHandle::Win32 { hwnd, .. }) = parent.raw_surface_handle() else {
        panic!("expected Win32 parent");
    };
    // SAFETY: the parent stays alive and both pseudo-handles are defined by USER32.
    let parent_context = unsafe { get(hwnd as Ptr) };
    let unaware = -1isize as Ptr;
    let alternate = if unsafe { equal(parent_context, unaware) } != 0 {
        -2isize as Ptr
    } else {
        unaware
    };
    // SAFETY: both pseudo-handles are valid and the guard restores the test thread.
    let previous = unsafe { set(alternate) };
    assert!(!previous.is_null());
    let _restore = ParentDpiScope { set, previous };
    {
        let _scope = ParentDpiScope::enter(hwnd as Ptr).expect("parent DPI scope");
        assert_ne!(unsafe { equal(current(), parent_context) }, 0);
    }
    assert_ne!(unsafe { equal(current(), alternate) }, 0);
    let child = NativeWindow::open(ParentWindow::Win32(hwnd), 120, 80, "DPI child");
    let restored = unsafe { current() };
    assert_ne!(unsafe { equal(restored, alternate) }, 0);
    let child = child.unwrap();
    let super::Backend::Win32(window) = &child.backend else {
        panic!("expected Win32 backend");
    };
    assert!(!window.drop_target.is_null(), "OLE registration on the STA");
    let Some(RawSurfaceHandle::Win32 { hwnd, .. }) = child.raw_surface_handle() else {
        panic!("expected Win32 child");
    };
    assert_ne!(unsafe { equal(get(hwnd as Ptr), parent_context) }, 0);
}

#[test]
fn hiding_a_pressed_editor_releases_its_capture_once() {
    use crate::{NativeWindow, ParentWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONDOWN};
    let mut window = NativeWindow::open(ParentWindow::Win32(0), 160, 90, "Capture").unwrap();
    let Some(RawSurfaceHandle::Win32 { hwnd, .. }) = window.raw_surface_handle() else {
        panic!("expected HWND");
    };
    // SAFETY: the HWND belongs to this thread and the window outlives the call.
    unsafe {
        SendMessageW(hwnd as Ptr, WM_LBUTTONDOWN, 1, 0);
        assert_eq!(GetCapture(), hwnd as Ptr);
    }
    window.set_visible(false);
    assert_ne!(unsafe { GetCapture() }, hwnd as Ptr);
    window.set_visible(true);
    let mut events = Vec::new();
    window.poll_events(&mut events);
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(ev, NativeEvent::PointerCancel))
            .count(),
        1
    );
}

#[test]
fn unicode_input_probe_and_scalar_delivery() {
    use crate::{NativeWindow, ParentWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_CHAR, WM_UNICHAR};

    let mut window = NativeWindow::open(ParentWindow::Win32(0), 160, 90, "Unicode").unwrap();
    let Some(RawSurfaceHandle::Win32 { hwnd, .. }) = window.raw_surface_handle() else {
        panic!("expected HWND");
    };
    // SAFETY: the window is live on this thread and the messages contain only integers.
    unsafe {
        assert_eq!(SendMessageW(hwnd as Ptr, WM_UNICHAR, 0xffff, 0), 1);
        SendMessageW(hwnd as Ptr, WM_CHAR, 0xd83c, 0);
        SendMessageW(hwnd as Ptr, WM_UNICHAR, 0x1f3b9, 0);
        SendMessageW(hwnd as Ptr, WM_CHAR, 0xdfb9, 0);
        SendMessageW(hwnd as Ptr, WM_UNICHAR, 0xd800, 0);
        SendMessageW(hwnd as Ptr, WM_UNICHAR, 0x110000, 0);
        SendMessageW(hwnd as Ptr, WM_CHAR, 0x03bb, 0);
    }
    let mut events = Vec::new();
    window.poll_events(&mut events);
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            NativeEvent::KeyDown { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "🎹λ");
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
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width.min(i32::MAX as u32) as i32,
        bottom: height.min(i32::MAX as u32) as i32,
    };
    let _ = adjust_window_rect_for_dpi(&mut rect, style, 0, ex_style, dpi.max(96));
    rect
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

fn win_mods() -> NativeMods {
    let down = |vk: i32| (unsafe { GetKeyState(vk) } as u16 & 0x8000) != 0;
    NativeMods {
        shift: down(0x10),
        ctrl: down(0x11),
        alt: down(0x12),
        meta: down(0x5B) || down(0x5C),
    }
}
fn win_vk(vk: u32) -> NativeKey {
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
        0x2E => NativeKey::Delete,
        0x30..=0x39 | 0x41..=0x5A => NativeKey::Char((vk as u8 as char).to_ascii_lowercase()),
        _ => NativeKey::Unknown(vk),
    }
}

unsafe extern "system" fn wnd_proc(hwnd: Ptr, msg: u32, wp: usize, lp: isize) -> isize {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let (x, y) = ((lp as i16) as f32, ((lp >> 16) as i16) as f32);
    match msg {
        0x0002 => unsafe {
            remove_appbar(hwnd, ptr);
            let st = &mut *ptr;
            if !st.drop_target.is_null() {
                (*st.drop_target).detached.store(true, Ordering::Release);
                (*st.drop_target).state = null_mut();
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
        0x0005 if wp != 1 => {
            let mut rect = RECT::default();
            unsafe { GetClientRect(hwnd, &mut rect) };
            if rect.right > 0 && rect.bottom > 0 {
                let (w, h) = (rect.right as u32, rect.bottom as u32);
                let st = unsafe { &mut *ptr };
                st.configured_size = (w, h);
                st.events.push(NativeEvent::Resize(w, h));
            }
            0
        }
        0x0006 => {
            let registered = unsafe { (*ptr).appbar.as_ref().is_some_and(|ab| ab.registered) };
            if registered {
                let mut abd = appbar_data(hwnd);
                unsafe {
                    SHAppBarMessage(ABM_ACTIVATE, &mut abd);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        0x0018 => {
            let show = wp != 0;
            // Hiding a window need not release its mouse grab. ReleaseCapture sends
            // WM_CAPTURECHANGED synchronously, which ends the active gesture once.
            if !show && unsafe { GetCapture() } == hwnd {
                unsafe { ReleaseCapture() };
            }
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
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        0x0047 => {
            // Moving between equal-DPI displays need not produce WM_DPICHANGED.
            let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            if monitor != unsafe { (*ptr).refresh_monitor } {
                let hz = query_refresh_hz(hwnd);
                unsafe {
                    (*ptr).refresh_monitor = monitor;
                    (*ptr).refresh_hz = hz;
                }
            }
            let registered = unsafe { (*ptr).appbar.as_ref().is_some_and(|ab| ab.registered) };
            if registered {
                let mut abd = appbar_data(hwnd);
                unsafe {
                    SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut abd);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        0x007E => {
            let has_appbar = unsafe {
                (*ptr).refresh_hz = query_refresh_hz(hwnd);
                (*ptr).appbar.is_some()
            };
            if has_appbar {
                let _ = apply_appbar(hwnd, ptr);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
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
            win32_dlg_code(st.parent.is_null(), st.keys.wants_any_key())
        }
        0x0024 => {
            let st = unsafe { &*ptr };
            if let Some(min) = st.min_logical {
                let (w, h) = physical(min, st.scale);
                let bounds = outer_bounds(
                    st.style,
                    st.ex_style,
                    (st.scale * 96.0).round() as u32,
                    w,
                    h,
                );
                let info = unsafe { &mut *(lp as *mut MINMAXINFO) };
                info.ptMinTrackSize.x = info.ptMinTrackSize.x.max(bounds.right - bounds.left);
                info.ptMinTrackSize.y = info.ptMinTrackSize.y.max(bounds.bottom - bounds.top);
            }
            0
        }
        0x0082 => unsafe {
            (*ptr).alive = false;
            (*ptr).events.push(NativeEvent::CloseRequested);
            SetWindowLongPtrW(hwnd, -21, 0);
            DefWindowProcW(hwnd, msg, wp, lp)
        },
        0x02E0 | 0x02E3 => {
            let scale = scale_for_dpi(if msg == 0x02E0 {
                (wp & 0xFFFF) as u32
            } else {
                dpi_for_window(hwnd)
            });
            let hz = query_refresh_hz(hwnd);
            let (top_level, is_docked) = {
                let st = unsafe { &mut *ptr };
                st.refresh_hz = hz;
                if let Some(changed) =
                    win32_apply_dpi_change(&mut st.os_scale, &mut st.scale, st.host_override, scale)
                {
                    st.events.push(NativeEvent::ScaleChanged(changed));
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
            let mods = win_mods();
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
            let st = unsafe { &mut *ptr };
            // Normal release and outbound drag clear the mask before ReleaseCapture.
            if std::mem::take(&mut st.captured_mask) != 0 {
                st.events.push(NativeEvent::PointerCancel);
            }
            0
        }
        0x0201 | 0x0204 | 0x0207 => {
            let (btn, bit) = match msg {
                0x0201 => (1u8, 1u8),
                0x0204 => (3, 2),
                _ => (2, 4),
            };
            let ts = unsafe { GetMessageTime() as u32 };
            let (need_cap, need_focus) = {
                let st = unsafe { &mut *ptr };
                st.last_pos = (x, y);
                st.last_input_time = ts;
                let was_zero = st.captured_mask == 0;
                st.captured_mask |= bit;
                let want_focus = msg == 0x0201 && (st.parent.is_null() || st.keys.wants_any_key());
                (was_zero, want_focus)
            };
            if need_focus && unsafe { GetFocus() } != hwnd {
                let _ = unsafe { SetFocus(hwnd) };
            }
            if need_cap {
                unsafe { SetCapture(hwnd) };
            }
            let mods = win_mods();
            unsafe { &mut *ptr }
                .events
                .push(NativeEvent::PointerDown(btn, x, y, mods));
            0
        }
        0x0202 | 0x0205 | 0x0208 => {
            let (btn, bit) = match msg {
                0x0202 => (1u8, 1u8),
                0x0205 => (3, 2),
                _ => (2, 4),
            };
            let ts = unsafe { GetMessageTime() as u32 };
            let need_rel = {
                let st = unsafe { &mut *ptr };
                st.last_pos = (x, y);
                st.last_input_time = ts;
                if msg == 0x0202 {
                    st.lbutton_up_seq = st.lbutton_up_seq.wrapping_add(1);
                }
                let had_cap = st.captured_mask != 0;
                st.captured_mask &= !bit;
                had_cap && st.captured_mask == 0
            };
            if need_rel {
                unsafe { ReleaseCapture() };
            }
            let mods = win_mods();
            unsafe { &mut *ptr }
                .events
                .push(NativeEvent::PointerUp(btn, x, y, mods));
            0
        }
        0x020A => {
            let mods = win_mods();
            unsafe { &mut *ptr }.events.push(NativeEvent::Wheel(
                0.0,
                f32::from((wp >> 16) as i16) / 120.0,
                mods,
            ));
            0
        }
        0x020E => {
            let mods = win_mods();
            unsafe { &mut *ptr }.events.push(NativeEvent::Wheel(
                f32::from((wp >> 16) as i16) / 120.0,
                0.0,
                mods,
            ));
            0
        }
        0x0100 | 0x0104 => {
            let st = unsafe { &mut *ptr };
            st.last_input_time = unsafe { GetMessageTime() as u32 };
            let vk = wp as u32;
            if is_win_modifier_vk(vk) {
                st.events.push(NativeEvent::KeyDown {
                    key: NativeKey::Unknown(vk),
                    text: String::new(),
                    mods: win_mods(),
                });
                return if msg == 0x0104 {
                    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
                } else {
                    0
                };
            }
            if !admit_key(hwnd, st, msg, wp, lp) {
                return 0;
            }
            st.last_keydown_vk = Some(vk);
            st.events.push(NativeEvent::KeyDown {
                key: win_vk(vk),
                text: String::new(),
                mods: win_mods(),
            });
            if msg == 0x0104 {
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            } else {
                0
            }
        }
        0x0109 => {
            // WM_UNICHAR carries one UTF-32 scalar. UNICODE_NOCHAR only probes support.
            if wp == 0xffff {
                return 1;
            }
            let st = unsafe { &mut *ptr };
            st.high_surrogate = None;
            if let Ok(code) = u32::try_from(wp)
                && let Some(ch) = char::from_u32(code)
            {
                win32_apply_char(&mut st.events, &mut st.last_keydown_vk, ch, win_mods());
            }
            0
        }
        0x0102 => {
            let code = (wp & 0xFFFF) as u16;
            let st = unsafe { &mut *ptr };
            if std::mem::take(&mut st.skip_char) {
                return 0;
            }
            let ch_opt = if (0xD800..=0xDBFF).contains(&code) {
                st.high_surrogate = Some(code);
                None
            } else if (0xDC00..=0xDFFF).contains(&code) {
                st.high_surrogate
                    .take()
                    .and_then(|hi| String::from_utf16(&[hi, code]).ok())
                    .and_then(|s| s.chars().next())
            } else {
                st.high_surrogate = None;
                char::from_u32(u32::from(code))
            };
            if let Some(ch) = ch_opt {
                let mods = win_mods();
                win32_apply_char(&mut st.events, &mut st.last_keydown_vk, ch, mods);
            }
            0
        }
        0x0101 | 0x0105 => {
            let st = unsafe { &mut *ptr };
            st.last_input_time = unsafe { GetMessageTime() as u32 };
            let vk = wp as u32;
            if is_win_modifier_vk(vk) {
                st.events.push(NativeEvent::KeyUp {
                    key: NativeKey::Unknown(vk),
                    mods: win_mods(),
                });
                return if msg == 0x0105 {
                    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
                } else {
                    0
                };
            }
            if st.last_keydown_vk == Some(vk) {
                st.last_keydown_vk = None;
            }
            if !admit_key(hwnd, st, msg, wp, lp) {
                return 0;
            }
            st.events.push(NativeEvent::KeyUp {
                key: win_vk(vk),
                mods: win_mods(),
            });
            if msg == 0x0105 {
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            } else {
                0
            }
        }
        WM_IME_STARTCOMPOSITION => {
            let (rect, scale) = {
                let st = unsafe { &mut *ptr };
                st.ime_composing = true;
                (st.ime_rect, st.scale)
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
                    st.ime_events.push(NativeImeEvent::Clear);
                }
                st.ime_events.push(NativeImeEvent::Commit(committed));
                consumed_result = true;
            }
            if (flags & GCS_COMPSTR) != 0
                && let Some(preedit) = read_imm_string(hwnd, GCS_COMPSTR)
            {
                let st = unsafe { &mut *ptr };
                if preedit.is_empty() {
                    st.ime_events.push(NativeImeEvent::Clear);
                } else {
                    st.ime_composing = true;
                    st.ime_events.push(NativeImeEvent::Preedit(preedit));
                }
            }
            if consumed_result {
                0
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            }
        }
        WM_IME_ENDCOMPOSITION => {
            let st = unsafe { &mut *ptr };
            if std::mem::take(&mut st.ime_composing) {
                st.ime_events.push(NativeImeEvent::Clear);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        0x0007 => {
            unsafe { &mut *ptr }
                .events
                .push(NativeEvent::FocusChanged(true));
            0
        }
        0x0008 => {
            let st = unsafe { &mut *ptr };
            st.skip_char = false;
            st.high_surrogate = None;
            st.last_keydown_vk = None;
            if std::mem::take(&mut st.ime_composing) {
                st.ime_events.push(NativeImeEvent::Clear);
            }
            st.events.push(NativeEvent::FocusChanged(false));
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
        0x0014 => 1,
        0x0233 => {
            let (hdrop, mut pt) = (wp as Ptr, POINT::default());
            unsafe { DragQueryPoint(hdrop, &mut pt) };
            let paths = unsafe { query_hdrop_paths(hdrop) };
            unsafe { DragFinish(hdrop) };
            if !paths.is_empty() {
                let st = unsafe { &mut *ptr };
                st.file_drops.push(InboundDropEvent::Hover {
                    x: pt.x as f32,
                    y: pt.y as f32,
                });
                st.file_drops
                    .push(InboundDropEvent::Drop(DropData::Files(paths)));
            }
            0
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
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
    }
}

pub(super) struct Win32Window {
    hinstance: Ptr,
    hwnd: Ptr,
    parent: Ptr,
    state: *mut Win32State,
    wake: Arc<Win32Wake>,
    bgra: Vec<u8>,
    granted_backdrop: crate::Backdrop,
    drop_target: *mut Win32DropTarget,
    ole_inited: bool,
    class_registered: bool,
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
        let (style, ex_style) = if is_dock {
            (WS_POPUP | WS_CLIPCHILDREN, WS_EX_TOOLWINDOW | WS_EX_TOPMOST)
        } else if parent != 0 {
            win32_embedded_window_styles()
        } else {
            (0x00CF_0000, 0)
        };
        let parent_dpi = ParentDpiScope::enter(parent as Ptr);
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                cls.as_ptr(),
                ttl.as_ptr(),
                style,
                0,
                0,
                w as i32,
                h as i32,
                parent as Ptr,
                null_mut(),
                inst,
                null_mut(),
            )
        };
        drop(parent_dpi);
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
        self.granted_backdrop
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
    ) -> Self {
        let scale = scale_for_dpi(dpi_for_window(hwnd));
        let refresh_hz = query_refresh_hz(hwnd);
        let initial = client_size(hwnd, fallback_size);
        let cursor = unsafe { LoadCursorW(null_mut(), 32512 as *const u16) };
        let state = Box::into_raw(Box::new(Win32State {
            events: Vec::new(),
            ime_events: Vec::new(),
            file_drops: Vec::new(),
            scale,
            os_scale: scale,
            host_override: None,
            refresh_hz,
            refresh_monitor: unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) },
            tracking_mouse: false,
            captured_mask: 0,
            last_pos: (0.0, 0.0),
            last_input_time: 0,
            lbutton_up_seq: 0,
            high_surrogate: None,
            cursor,
            alive: true,
            style,
            ex_style,
            configured_size: initial,
            min_logical,
            parent,
            keys: crate::keys::KeyGate::default(),
            skip_char: false,
            last_keydown_vk: None,
            ime_composing: false,
            ime_rect: None,
            drop_target: null_mut(),
            drag_drop_registered: false,
            appbar: None,
        }));
        unsafe {
            SetWindowLongPtrW(hwnd, -21, state as isize);
        }

        // Prefer OLE IDropTarget for modern Enter/Hover/Leave/Drop semantics; fall back to WM_DROPFILES if OLE unavailable.
        let mut drop_target: *mut Win32DropTarget = null_mut();
        let mut ole_inited = false;
        if let Some(ole) = ole32() {
            let hr = unsafe { (ole.ole_initialize)(null_mut()) };
            if hr == S_OK || hr == S_FALSE {
                ole_inited = true;
                let dt = Box::into_raw(Box::new(Win32DropTarget {
                    vtbl: &DROP_TARGET_VTBL,
                    refs: AtomicU32::new(1),
                    detached: AtomicBool::new(false),
                    hwnd,
                    state,
                    has_files: false,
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
            hinstance,
            hwnd,
            parent,
            state,
            wake,
            bgra: Vec::new(),
            granted_backdrop: crate::Backdrop::Opaque,
            drop_target,
            ole_inited,
            class_registered: true,
        }
    }

    pub(super) fn prepare_outbound_drag(&mut self) -> u64 {
        let had_cap = {
            let st = unsafe { &mut *self.state };
            let had = st.captured_mask != 0;
            st.captured_mask = 0;
            had
        };
        if had_cap || unsafe { GetCapture() } == self.hwnd {
            unsafe { ReleaseCapture() };
        }
        unsafe { (*self.state).lbutton_up_seq }
    }
    pub(super) fn finish_outbound_drag(&mut self, pre_up_seq: u64) {
        let st = unsafe { &mut *self.state };
        st.captured_mask &= !1;
        if super::dnd_outbound::win32_should_synthesize_lmb_up(
            pre_up_seq,
            st.lbutton_up_seq,
            unsafe { GetKeyState(0x01) },
        ) {
            let (lx, ly) = st.last_pos;
            st.events
                .push(NativeEvent::PointerUp(1, lx, ly, win_mods()));
            self.wake.wake();
        }
    }
    pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        unsafe { (*self.state).alive }.then_some(RawSurfaceHandle::Win32 {
            hinstance: self.hinstance as usize,
            hwnd: self.hwnd as usize,
        })
    }
    pub(super) fn initial_size(&self) -> (u32, u32) {
        client_size(self.hwnd, unsafe { (*self.state).configured_size })
    }
    pub(super) fn wake(&self) -> Arc<Win32Wake> {
        Arc::clone(&self.wake)
    }
    pub(super) fn scale_factor(&self) -> f64 {
        unsafe { (*self.state).scale }
    }
    pub(super) fn set_scale(&mut self, scale: f64) {
        if scale.is_finite() && scale > 0.0 {
            let clamped = scale.clamp(0.25, 8.0);
            unsafe {
                let st = &mut *self.state;
                st.scale = clamped;
                if st.host_override.is_some() {
                    st.host_override = Some(clamped);
                }
            }
        }
    }
    pub(super) fn set_host_scale_override(&mut self, scale: Option<f64>) {
        unsafe {
            let st = &mut *self.state;
            match scale.filter(|s| s.is_finite() && *s > 0.0) {
                Some(s) => {
                    let clamped = s.clamp(0.25, 8.0);
                    st.host_override = Some(clamped);
                    st.scale = clamped;
                }
                None => {
                    st.host_override = None;
                    st.scale = st.os_scale;
                }
            }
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

    /// Returns the cached active monitor refresh rate (updated on open, `WM_DISPLAYCHANGE`, and DPI changes).
    pub(super) fn refresh_hz(&self) -> f64 {
        unsafe { (*self.state).refresh_hz }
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
    pub(super) fn work_area_for_scale(&self, scale: f64) -> Option<(i32, i32, u32, u32)> {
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
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            self.scale_factor().max(1.0)
        };
        let RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        } = mi.rcWork;
        Some((
            (f64::from(l) / s).round() as i32,
            (f64::from(t) / s).round() as i32,
            (f64::from((r - l).max(1)) / s).floor().max(1.0) as u32,
            (f64::from((b - t).max(1)) / s).floor().max(1.0) as u32,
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
        let wa = self.work_area_for_scale(s).unwrap_or((
            0,
            0,
            crate::FALLBACK_WORK_AREA.0,
            crate::FALLBACK_WORK_AREA.1,
        ));
        let (lw, lh) =
            crate::clamp_size_to_bounds(req.size, req.min_size, None, Some((wa.2, wa.3)));
        let mut rc = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut rc) };
        let ed = (
            (f64::from(rc.left) / s).round() as i32,
            (f64::from(rc.top) / s).round() as i32,
            (f64::from((rc.right - rc.left).max(1)) / s).round() as u32,
            (f64::from((rc.bottom - rc.top).max(1)) / s).round() as u32,
        );
        let (lx, ly) = crate::resolve_placement(req.placement, (lw, lh), ed, wa);
        let (px, py, pw, ph) = (
            (f64::from(lx) * s).round() as i32,
            (f64::from(ly) * s).round() as i32,
            (f64::from(lw) * s).round().max(1.0) as u32,
            (f64::from(lh) * s).round().max(1.0) as u32,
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
        let style = 0x00C8_0000 | if req.resizable { 0x0004_0000 } else { 0 };
        let ex_style = 0x0000_0080;
        let bounds = outer_bounds(style, ex_style, dpi_for_window(self.hwnd), pw, ph);
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                cls.as_ptr(),
                ttl.as_ptr(),
                style,
                px,
                py,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                owner,
                null_mut(),
                self.hinstance,
                null_mut(),
            )
        };
        if hwnd.is_null() {
            unregister_window_class(self.hinstance);
            return Err(WindowError::WindowCreateFailed);
        }
        let mut child = Self::from_hwnd(
            hwnd,
            self.hinstance,
            owner,
            (style, ex_style),
            (pw, ph),
            Some((req.min_size.0.max(1), req.min_size.1.max(1))),
            Arc::clone(&self.wake),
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
    pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        if unsafe { (*self.state).alive } {
            unsafe { (*self.state).keys.set(claims, !self.parent.is_null()) };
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
                if GetFocus() == self.hwnd && !self.parent.is_null() {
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
        if unsafe { OpenClipboard(self.hwnd) } == 0 {
            return None;
        }
        let mut res = None;
        let h = unsafe { GetClipboardData(13) };
        if !h.is_null() {
            let max_words = (unsafe { GlobalSize(h) } / 2).min(524_288);
            if max_words > 0 {
                let p = unsafe { GlobalLock(h) }.cast::<u16>();
                if !p.is_null() {
                    let words = unsafe { std::slice::from_raw_parts(p, max_words) };
                    res = decode_win32_unicode_clipboard(words);
                    unsafe { GlobalUnlock(h) };
                }
            }
        }
        unsafe { CloseClipboard() };
        res
    }
    pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        if unsafe { OpenClipboard(self.hwnd) } == 0 {
            return false;
        }
        unsafe { EmptyClipboard() };
        let h = unsafe { GlobalAlloc(2, wide.len() * 2) };
        let ok = if !h.is_null() {
            let dst = unsafe { GlobalLock(h) }.cast::<u16>();
            if !dst.is_null() {
                unsafe {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                    GlobalUnlock(h);
                }
                if !unsafe { SetClipboardData(13, h) }.is_null() {
                    true
                } else {
                    unsafe { GlobalFree(h) };
                    false
                }
            } else {
                unsafe { GlobalFree(h) };
                false
            }
        } else {
            false
        };
        unsafe { CloseClipboard() };
        ok
    }
    pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        let state = unsafe { &*self.state };
        if !state.events.is_empty() || !state.file_drops.is_empty() || !state.ime_events.is_empty()
        {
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
    pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        // Only pump the Win32 message queue on top-level/owned popup windows (non-`WS_CHILD`).
        // Embedded `WS_CHILD` HWNDs live on the DAW host's UI thread where the host already pumps messages.
        let (alive, is_top_level) = unsafe {
            let st = &*self.state;
            (st.alive, (st.style & 0x4000_0000) == 0)
        };
        if is_top_level && alive {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, self.hwnd, 0, 0, 1) } != 0 {
                unsafe {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
        out.append(&mut unsafe { &mut *self.state }.events);
    }
    pub(super) fn poll_ime_events(&mut self, out: &mut Vec<NativeImeEvent>) {
        out.append(&mut unsafe { &mut *self.state }.ime_events);
    }
    pub(super) fn set_ime_cursor_rect(&mut self, rect: Option<crate::LogicalRect>) {
        let (alive, scale) = {
            let st = unsafe { &mut *self.state };
            st.ime_rect = rect;
            (st.alive, st.scale)
        };
        if alive && let Some(r) = rect {
            update_imm_position(self.hwnd, r, scale);
        }
    }
    pub(super) fn poll_file_drops(&mut self, out: &mut Vec<InboundDropEvent>) {
        out.append(&mut unsafe { &mut *self.state }.file_drops);
    }
    pub(super) fn present_rgba8(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), WindowError> {
        if !unsafe { (*self.state).alive } {
            return Err(WindowError::PresentFailed);
        }
        rgba_to_bgra(rgba, &mut self.bgra);
        let dc = unsafe { GetDC(self.hwnd) };
        if dc.is_null() {
            return Err(WindowError::PresentFailed);
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: 40,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let r = unsafe {
            StretchDIBits(
                dc,
                0,
                0,
                w as i32,
                h as i32,
                0,
                0,
                w as i32,
                h as i32,
                self.bgra.as_ptr().cast(),
                &bmi,
                0,
                0x00CC_0020,
            )
        };
        unsafe { ReleaseDC(self.hwnd, dc) };
        if r < 0 {
            Err(WindowError::PresentFailed)
        } else {
            Ok(())
        }
    }
    pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        let state = unsafe { &mut *self.state };
        state.min_logical = min.map(|(w, h)| {
            (
                (f64::from(w) / state.scale).ceil() as u32,
                (f64::from(h) / state.scale).ceil() as u32,
            )
        });
    }
    pub(super) fn resize(&mut self, w: u32, h: u32) {
        let state = unsafe { &*self.state };
        if !state.alive {
            return;
        }
        let bounds = outer_bounds(state.style, state.ex_style, dpi_for_window(self.hwnd), w, h);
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
            if st.tracking_mouse || st.captured_mask != 0 {
                unsafe { SetCursor(h) };
            }
        }
    }
    pub(super) fn destroy(&mut self) {
        unsafe {
            if !self.drop_target.is_null() {
                (*self.drop_target).detached.store(true, Ordering::Release);
                (*self.drop_target).state = null_mut();
                (*self.state).drop_target = null_mut();
                if (*self.state).drag_drop_registered {
                    (*self.state).drag_drop_registered = false;
                    if let Some(ole) = ole32()
                        && (*self.state).alive
                    {
                        let _ = (ole.revoke_drag_drop)(self.hwnd);
                    }
                }
                dt_release(self.drop_target);
                self.drop_target = null_mut();
            }
            if (*self.state).alive {
                remove_appbar(self.hwnd, self.state);
                SetWindowLongPtrW(self.hwnd, -21, 0);
                DestroyWindow(self.hwnd);
            } else if let Some(ab) = (*self.state).appbar.as_mut() {
                ab.registered = false;
            }
            drop(Box::from_raw(self.state));
            if self.ole_inited {
                if let Some(ole) = ole32() {
                    (ole.ole_uninitialize)();
                }
                self.ole_inited = false;
            }
            if self.class_registered {
                self.class_registered = false;
                unregister_window_class(self.hinstance);
            }
        }
    }
}
