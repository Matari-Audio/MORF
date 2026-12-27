//! The computer's own fonts, for characters that no bundled font has.
//!
//! A file or preset name can be in any language, and a plugin does not ship fonts for all of them.
//! [`crate::FontFace::shape_text_with_fallbacks`] asks here after its own fallback chain. A font
//! loads once per process, when the first character needs it, and stays loaded.
//!
//! Off until [`enable`]: a picture made without a window must be the same on every computer.

use crate::FontFace;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Lets text use the computer's fonts. The bridge calls it when a real window opens.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

#[inline]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// One group of scripts and the fonts that cover it, best first.
struct Slot {
    /// A font without this character does not cover the group.
    probe: char,
    files: &'static [&'static str],
    face: OnceLock<Option<FontFace>>,
}

const fn slot(probe: char, files: &'static [&'static str]) -> Slot {
    Slot {
        probe,
        files,
        face: OnceLock::new(),
    }
}

const TEXT: usize = 0;
const SYMBOLS: usize = 1;
const HEBREW: usize = 2;
const ARABIC: usize = 3;
const DEVANAGARI: usize = 4;
const THAI: usize = 5;
const HAN: usize = 6;
const HANGUL: usize = 7;

#[cfg(target_os = "windows")]
static SLOTS: [Slot; 8] = [
    slot('Я', &["segoeui.ttf", "arial.ttf"]),
    slot('→', &["seguisym.ttf", "segoeui.ttf"]),
    slot('ש', &["segoeui.ttf", "arial.ttf"]),
    slot('\u{FEE1}', &["segoeui.ttf", "arial.ttf"]),
    slot('क', &["Nirmala.ttc", "Nirmala.ttf", "mangal.ttf"]),
    slot('ก', &["LeelawUI.ttf", "tahoma.ttf"]),
    slot(
        '中',
        &[
            "msyh.ttc",
            "YuGothR.ttc",
            "msgothic.ttc",
            "msjh.ttc",
            "simsun.ttc",
        ],
    ),
    slot('한', &["malgun.ttf", "gulim.ttc"]),
];

#[cfg(target_os = "macos")]
static SLOTS: [Slot; 8] = [
    slot('Я', &["Arial Unicode.ttf", "Arial.ttf"]),
    slot('→', &["Apple Symbols.ttf", "Arial Unicode.ttf"]),
    slot('ש', &["ArialHB.ttc", "Arial Unicode.ttf", "Arial.ttf"]),
    slot('\u{FEE1}', &["Arial Unicode.ttf", "Arial.ttf"]),
    slot('क', &["Arial Unicode.ttf", "Kohinoor.ttc"]),
    slot('ก', &["Arial Unicode.ttf", "Ayuthaya.ttf"]),
    slot(
        '中',
        &[
            "Hiragino Sans GB.ttc",
            "STHeiti Light.ttc",
            "Arial Unicode.ttf",
        ],
    ),
    slot(
        '한',
        &[
            "AppleSDGothicNeo.ttc",
            "AppleGothic.ttf",
            "Arial Unicode.ttf",
        ],
    ),
];

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
static SLOTS: [Slot; 8] = [
    slot(
        'Я',
        &[
            "NotoSans-Regular.ttf",
            "DejaVuSans.ttf",
            "LiberationSans-Regular.ttf",
            "FreeSans.ttf",
        ],
    ),
    slot(
        '→',
        &[
            "DejaVuSans.ttf",
            "NotoSansSymbols2-Regular.ttf",
            "NotoSansSymbols-Regular.ttf",
            "FreeSans.ttf",
        ],
    ),
    slot(
        'ש',
        &[
            "NotoSansHebrew-Regular.ttf",
            "DejaVuSans.ttf",
            "LiberationSans-Regular.ttf",
            "FreeSans.ttf",
        ],
    ),
    slot(
        '\u{FEE1}',
        &[
            "NotoSansArabic-Regular.ttf",
            "NotoNaskhArabic-Regular.ttf",
            "DejaVuSans.ttf",
        ],
    ),
    slot(
        'क',
        &[
            "NotoSansDevanagari-Regular.ttf",
            "Lohit-Devanagari.ttf",
            "FreeSans.ttf",
        ],
    ),
    slot('ก', &["NotoSansThai-Regular.ttf", "Loma.ttf", "Garuda.ttf"]),
    slot(
        '中',
        &[
            "NotoSansCJK-Regular.ttc",
            "NotoSansCJKsc-Regular.otf",
            "NotoSansSC-Regular.otf",
            "NotoSansCJK-VF.ttc",
            "NotoSansCJK-VF.otf.ttc",
            "SourceHanSansCN-Regular.otf",
            "SourceHanSans.ttc",
            "NotoSansJP-Regular.otf",
            "wqy-microhei.ttc",
            "wqy-zenhei.ttc",
            "DroidSansFallbackFull.ttf",
            "DroidSansFallback.ttf",
        ],
    ),
    slot(
        '한',
        &[
            "NotoSansKR-Regular.otf",
            "NotoSansCJKkr-Regular.otf",
            "NanumGothic.ttf",
            "UnDotum.ttf",
        ],
    ),
];

/// The groups to try for `ch`, or none when no font may stand in: controls, invisible marks and the
/// private area where icon fonts live.
const fn slots_for(ch: char) -> &'static [usize] {
    match ch as u32 {
        0..=0x9F | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0xE000..=0xF8FF => &[],
        0xFE00..=0xFE0F | 0xFEFF | 0xE0000.. => &[],
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => &[HEBREW],
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFE => {
            &[ARABIC]
        }
        0x0900..=0x097F => &[DEVANAGARI],
        0x0E00..=0x0E7F => &[THAI],
        // On Linux one file usually has both, so do not load a second one first.
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF if cfg!(target_os = "linux") => {
            &[HAN, HANGUL]
        }
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => &[HANGUL],
        0x2E80..=0x9FFF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFFEF
        | 0x20000..=0x3FFFF => &[HAN],
        0x2190..=0x2BFF | 0x1F000..=0x1FAFF => &[SYMBOLS],
        _ => &[TEXT],
    }
}

/// The group whose font has `ch`. Loads that font when this is the first need for it.
pub(crate) fn slot_with(ch: char) -> Option<usize> {
    if !enabled() {
        return None;
    }
    let candidate_slots = slots_for(ch);
    if candidate_slots.is_empty() {
        return None;
    }
    if let Some(found) = candidate_slots.iter().copied().find(|&i| {
        let slot = &SLOTS[i];
        let face = slot.face.get_or_init(|| {
            slot.files
                .iter()
                .filter_map(|name| find(name))
                .find_map(|path| {
                    let face = FontFace::parse_system(&std::fs::read(path).ok()?).ok()?;
                    face.glyph_index(slot.probe).is_some().then_some(face)
                })
                .or_else(|| fontconfig_slot_fallback(slot.probe))
        });
        face.as_ref().is_some_and(|f| f.glyph_index(ch).is_some())
    }) {
        return Some(found);
    }
    fontconfig_dynamic_slot_with(ch)
}

pub(crate) fn face(slot: usize) -> Option<&'static FontFace> {
    if let Some(static_slot) = SLOTS.get(slot) {
        return static_slot.face.get()?.as_ref();
    }
    fontconfig_dynamic_face(slot)
}

/// Every system font in use so far.
pub(crate) fn loaded<'a>() -> impl Iterator<Item = &'a FontFace> {
    SLOTS
        .iter()
        .filter_map(|s| s.face.get()?.as_ref())
        .chain(fontconfig_dynamic_loaded())
}

#[cfg(not(target_os = "linux"))]
fn fontconfig_slot_fallback(_probe: char) -> Option<FontFace> {
    None
}

#[cfg(not(target_os = "linux"))]
fn fontconfig_dynamic_slot_with(_ch: char) -> Option<usize> {
    None
}

#[cfg(not(target_os = "linux"))]
fn fontconfig_dynamic_face(_slot: usize) -> Option<&'static FontFace> {
    None
}

#[cfg(not(target_os = "linux"))]
fn fontconfig_dynamic_loaded<'a>() -> impl Iterator<Item = &'a FontFace> {
    std::iter::empty()
}

#[cfg(target_os = "linux")]
fn fontconfig_slot_fallback(probe: char) -> Option<FontFace> {
    let (path, index) = fontconfig::match_char(probe, Some("sans-serif"))?;
    let bytes = std::fs::read(path).ok()?;
    let face = FontFace::parse_system_at(&bytes, index).ok()?;
    face.glyph_index(probe).is_some().then_some(face)
}

#[cfg(target_os = "linux")]
const MAX_DYNAMIC_FC_SLOTS: usize = 16;

#[cfg(target_os = "linux")]
static DYNAMIC_FC_SLOTS: [OnceLock<FontFace>; MAX_DYNAMIC_FC_SLOTS] =
    [const { OnceLock::new() }; MAX_DYNAMIC_FC_SLOTS];

#[cfg(target_os = "linux")]
#[derive(Default)]
struct DynamicFcRegistry {
    by_file: Vec<(PathBuf, u32, usize)>,
    missed_chars: Vec<char>,
    next_slot: usize,
}

#[cfg(target_os = "linux")]
static DYNAMIC_FC_REG: OnceLock<std::sync::Mutex<DynamicFcRegistry>> = OnceLock::new();

#[cfg(target_os = "linux")]
fn record_fc_miss(reg_lock: &std::sync::Mutex<DynamicFcRegistry>, ch: char) {
    if let Ok(mut reg) = reg_lock.lock()
        && reg.missed_chars.len() < 256
        && !reg.missed_chars.contains(&ch)
    {
        reg.missed_chars.push(ch);
    }
}

#[cfg(target_os = "linux")]
fn fontconfig_dynamic_slot_with_impl<Q, R>(
    reg_lock: &std::sync::Mutex<DynamicFcRegistry>,
    slots: &[OnceLock<FontFace>; MAX_DYNAMIC_FC_SLOTS],
    ch: char,
    query_fn: Q,
    read_fn: R,
) -> Option<usize>
where
    Q: FnOnce(char) -> Option<(PathBuf, u32)>,
    R: FnOnce(&std::path::Path) -> std::io::Result<Vec<u8>>,
{
    // Fast path: check already-cached dynamic faces without locking.
    for (idx, cell) in slots.iter().enumerate() {
        if let Some(face) = cell.get()
            && face.glyph_index(ch).is_some()
        {
            return Some(SLOTS.len() + idx);
        }
    }
    {
        let reg = reg_lock.lock().ok()?;
        if reg.missed_chars.contains(&ch) || reg.next_slot >= MAX_DYNAMIC_FC_SLOTS {
            return None;
        }
    }
    let Some((path, index)) = query_fn(ch) else {
        record_fc_miss(reg_lock, ch);
        return None;
    };
    {
        let reg = reg_lock.lock().ok()?;
        if let Some(&(_, _, slot_idx)) = reg
            .by_file
            .iter()
            .find(|(p, idx, _)| *p == path && *idx == index)
        {
            if slots
                .get(slot_idx)
                .and_then(OnceLock::get)
                .is_some_and(|f| f.glyph_index(ch).is_some())
            {
                return Some(SLOTS.len() + slot_idx);
            }
            drop(reg);
            record_fc_miss(reg_lock, ch);
            return None;
        }
    }
    let Ok(bytes) = read_fn(&path) else {
        record_fc_miss(reg_lock, ch);
        return None;
    };
    let Ok(parsed) = FontFace::parse_system_at(&bytes, index) else {
        record_fc_miss(reg_lock, ch);
        return None;
    };
    if parsed.glyph_index(ch).is_none() {
        record_fc_miss(reg_lock, ch);
        return None;
    }
    let mut reg = reg_lock.lock().ok()?;
    if let Some(&(_, _, slot_idx)) = reg
        .by_file
        .iter()
        .find(|(p, idx, _)| *p == path && *idx == index)
    {
        return Some(SLOTS.len() + slot_idx);
    }
    if reg.next_slot >= MAX_DYNAMIC_FC_SLOTS {
        return None;
    }
    let slot_idx = reg.next_slot;
    let _ = slots[slot_idx].set(parsed);
    reg.by_file.push((path, index, slot_idx));
    reg.next_slot += 1;
    Some(SLOTS.len() + slot_idx)
}

#[cfg(target_os = "linux")]
fn fontconfig_dynamic_slot_with(ch: char) -> Option<usize> {
    let reg_lock =
        DYNAMIC_FC_REG.get_or_init(|| std::sync::Mutex::new(DynamicFcRegistry::default()));
    fontconfig_dynamic_slot_with_impl(
        reg_lock,
        &DYNAMIC_FC_SLOTS,
        ch,
        |c| fontconfig::match_char(c, None),
        |p| std::fs::read(p),
    )
}

#[cfg(target_os = "linux")]
fn fontconfig_dynamic_face(slot: usize) -> Option<&'static FontFace> {
    let idx = slot.checked_sub(SLOTS.len())?;
    DYNAMIC_FC_SLOTS.get(idx)?.get()
}

#[cfg(target_os = "linux")]
fn fontconfig_dynamic_loaded<'a>() -> impl Iterator<Item = &'a FontFace> {
    DYNAMIC_FC_SLOTS.iter().filter_map(OnceLock::get)
}

/// Runtime-loaded (`dlopen("libfontconfig.so.1")`) Linux fontconfig fallback.
///
/// Zero mandatory link-time `libfontconfig` dependency: minimal/static Linux builds link cleanly
/// and degrade gracefully to a no-op when `libfontconfig.so.1` is absent at runtime.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub(crate) mod fontconfig {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::{Mutex, OnceLock};

    type Ptr = *mut c_void;
    const RTLD_LAZY: c_int = 1;
    const FC_MATCH_PATTERN: c_int = 0;
    const FC_RESULT_MATCH: c_int = 0;
    const FC_TRUE: c_int = 1;

    /// Masks Fontconfig's `FC_INDEX` integer to the low 16 bits (TTC face index), stripping the
    /// upper-16-bit variable-font named-instance index (e.g. `0x0001_0002` -> face `2`).
    pub(crate) const fn decode_fc_face_index(raw: c_int) -> u32 {
        if raw >= 0 { (raw as u32) & 0xFFFF } else { 0 }
    }

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> Ptr;
        fn dlsym(handle: Ptr, symbol: *const c_char) -> Ptr;
    }

    struct FontconfigLib {
        init: unsafe extern "C" fn() -> c_int,
        pattern_create: unsafe extern "C" fn() -> Ptr,
        pattern_destroy: unsafe extern "C" fn(Ptr),
        pattern_add_string: unsafe extern "C" fn(Ptr, *const c_char, *const u8) -> c_int,
        pattern_add_bool: unsafe extern "C" fn(Ptr, *const c_char, c_int) -> c_int,
        pattern_add_charset: unsafe extern "C" fn(Ptr, *const c_char, Ptr) -> c_int,
        charset_create: unsafe extern "C" fn() -> Ptr,
        charset_destroy: unsafe extern "C" fn(Ptr),
        charset_add_char: unsafe extern "C" fn(Ptr, u32) -> c_int,
        config_substitute: unsafe extern "C" fn(Ptr, Ptr, c_int) -> c_int,
        default_substitute: unsafe extern "C" fn(Ptr),
        font_match: unsafe extern "C" fn(Ptr, Ptr, *mut c_int) -> Ptr,
        pattern_get_string:
            unsafe extern "C" fn(Ptr, *const c_char, c_int, *mut *const u8) -> c_int,
        pattern_get_integer: unsafe extern "C" fn(Ptr, *const c_char, c_int, *mut c_int) -> c_int,
    }

    // SAFETY: Function pointers resolved from a process-lifetime `dlopen` handle are immutable.
    unsafe impl Send for FontconfigLib {}
    unsafe impl Sync for FontconfigLib {}

    struct PatternGuard<'a> {
        ptr: Ptr,
        destroy: &'a unsafe extern "C" fn(Ptr),
    }
    impl Drop for PatternGuard<'_> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr` is an owned `FcPattern*` returned by fontconfig.
                unsafe { (self.destroy)(self.ptr) };
            }
        }
    }

    struct CharSetGuard<'a> {
        ptr: Ptr,
        destroy: &'a unsafe extern "C" fn(Ptr),
    }
    impl Drop for CharSetGuard<'_> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr` is an owned `FcCharSet*` returned by `FcCharSetCreate`.
                unsafe { (self.destroy)(self.ptr) };
            }
        }
    }

    unsafe fn sym<T: Copy>(lib: Ptr, name: &CStr) -> Option<T> {
        // SAFETY: `lib` is a valid non-null `dlopen` handle and `name` is NUL-terminated.
        let p = unsafe { dlsym(lib, name.as_ptr()) };
        if p.is_null() {
            return None;
        }
        // SAFETY: Caller specifies `T` matching the exact C ABI signature of `name` in `fontconfig.h`.
        Some(unsafe { std::mem::transmute_copy::<Ptr, T>(&p) })
    }

    fn load_from_soname(soname: &CStr) -> Option<FontconfigLib> {
        // Never `dlclose` `libfontconfig.so.1`: fontconfig keeps process-global config state.
        // SAFETY: `soname` is a valid NUL-terminated C string.
        let lib = unsafe { dlopen(soname.as_ptr(), RTLD_LAZY) };
        if lib.is_null() {
            return None;
        }
        // SAFETY: Symbol signatures verified against `/usr/include/fontconfig/fontconfig.h`.
        let fc = unsafe {
            FontconfigLib {
                init: sym(lib, c"FcInit")?,
                pattern_create: sym(lib, c"FcPatternCreate")?,
                pattern_destroy: sym(lib, c"FcPatternDestroy")?,
                pattern_add_string: sym(lib, c"FcPatternAddString")?,
                pattern_add_bool: sym(lib, c"FcPatternAddBool")?,
                pattern_add_charset: sym(lib, c"FcPatternAddCharSet")?,
                charset_create: sym(lib, c"FcCharSetCreate")?,
                charset_destroy: sym(lib, c"FcCharSetDestroy")?,
                charset_add_char: sym(lib, c"FcCharSetAddChar")?,
                config_substitute: sym(lib, c"FcConfigSubstitute")?,
                default_substitute: sym(lib, c"FcDefaultSubstitute")?,
                font_match: sym(lib, c"FcFontMatch")?,
                pattern_get_string: sym(lib, c"FcPatternGetString")?,
                pattern_get_integer: sym(lib, c"FcPatternGetInteger")?,
            }
        };
        // SAFETY: `FcInit` initializes the global fontconfig database once.
        if unsafe { (fc.init)() } == 0 {
            return None;
        }
        Some(fc)
    }

    static FC_LIB: OnceLock<Option<FontconfigLib>> = OnceLock::new();
    static FC_LOCK: Mutex<()> = Mutex::new(());

    fn lib() -> Option<&'static FontconfigLib> {
        FC_LIB
            .get_or_init(|| load_from_soname(c"libfontconfig.so.1"))
            .as_ref()
    }

    fn query(fc: &FontconfigLib, ch: Option<char>, family: Option<&str>) -> Option<(PathBuf, u32)> {
        let _guard = FC_LOCK.lock().ok()?;
        // SAFETY: `FcPatternCreate` returns a fresh `FcPattern*` freed by `PatternGuard`.
        let pat_ptr = unsafe { (fc.pattern_create)() };
        if pat_ptr.is_null() {
            return None;
        }
        let pat = PatternGuard {
            ptr: pat_ptr,
            destroy: &fc.pattern_destroy,
        };
        // Require scalable outline fonts so bitmap/color-only fonts (e.g. `.pcf.gz`) are skipped.
        // SAFETY: `pat.ptr` is a valid `FcPattern*` and `"outline"` / `"scalable"` are NUL-terminated.
        unsafe {
            let _ = (fc.pattern_add_bool)(pat.ptr, c"outline".as_ptr(), FC_TRUE);
            let _ = (fc.pattern_add_bool)(pat.ptr, c"scalable".as_ptr(), FC_TRUE);
        }
        if let Some(fam) = family
            && let Ok(cfam) = CString::new(fam)
        {
            // SAFETY: `pat.ptr` is valid and `cfam` is NUL-terminated.
            unsafe {
                (fc.pattern_add_string)(pat.ptr, c"family".as_ptr(), cfam.as_bytes().as_ptr());
            }
        }
        if let Some(c) = ch {
            // SAFETY: `FcCharSetCreate` returns an owned `FcCharSet*` freed by `CharSetGuard`.
            let cs_ptr = unsafe { (fc.charset_create)() };
            if !cs_ptr.is_null() {
                let cs = CharSetGuard {
                    ptr: cs_ptr,
                    destroy: &fc.charset_destroy,
                };
                // SAFETY: `cs.ptr` and `pat.ptr` are valid fontconfig handles.
                unsafe {
                    if (fc.charset_add_char)(cs.ptr, u32::from(c)) != 0 {
                        let _ = (fc.pattern_add_charset)(pat.ptr, c"charset".as_ptr(), cs.ptr);
                    }
                }
            }
        }
        // SAFETY: Passing NULL config uses the current default fontconfig configuration.
        unsafe {
            let _ = (fc.config_substitute)(null_mut(), pat.ptr, FC_MATCH_PATTERN);
            (fc.default_substitute)(pat.ptr);
        }
        let mut result: c_int = -1;
        // SAFETY: `FcFontMatch` returns a newly allocated `FcPattern*` owned by `matched`.
        let matched_ptr = unsafe { (fc.font_match)(null_mut(), pat.ptr, &raw mut result) };
        if matched_ptr.is_null() || result != FC_RESULT_MATCH {
            if !matched_ptr.is_null() {
                // SAFETY: Free non-matching pattern if returned.
                unsafe { (fc.pattern_destroy)(matched_ptr) };
            }
            return None;
        }
        let matched = PatternGuard {
            ptr: matched_ptr,
            destroy: &fc.pattern_destroy,
        };
        let mut file_ptr: *const u8 = null();
        // SAFETY: `file_ptr` borrows memory owned by `matched` until `matched` drops.
        let file_res =
            unsafe { (fc.pattern_get_string)(matched.ptr, c"file".as_ptr(), 0, &raw mut file_ptr) };
        if file_res != FC_RESULT_MATCH || file_ptr.is_null() {
            return None;
        }
        // SAFETY: `file_ptr` is a NUL-terminated UTF-8/OS path owned by `matched`.
        let path_str = unsafe { CStr::from_ptr(file_ptr.cast::<c_char>()) }
            .to_str()
            .ok()?;
        if path_str.is_empty() {
            return None;
        }
        let path = PathBuf::from(path_str);
        if !path.is_file() {
            return None;
        }
        let mut idx: c_int = 0;
        // SAFETY: `matched.ptr` is valid.
        let idx_res =
            unsafe { (fc.pattern_get_integer)(matched.ptr, c"index".as_ptr(), 0, &raw mut idx) };
        let face_index = if idx_res == FC_RESULT_MATCH {
            decode_fc_face_index(idx)
        } else {
            0
        };
        Some((path, face_index))
    }

    /// Queries `libfontconfig.so.1` for a font file and TTC face index covering `ch`.
    pub(crate) fn match_char(ch: char, family: Option<&str>) -> Option<(PathBuf, u32)> {
        query(lib()?, Some(ch), family)
    }

    /// Queries `libfontconfig.so.1` for a font file and TTC face index matching `family`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn match_family(family: &str) -> Option<(PathBuf, u32)> {
        query(lib()?, None, Some(family))
    }

    #[cfg(test)]
    pub(crate) fn missing_soname_returns_none() -> bool {
        load_from_soname(c"libmorf-nonexistent-fontconfig.so.99").is_none()
    }

    #[cfg(test)]
    pub(crate) fn is_available() -> bool {
        lib().is_some()
    }
}

#[cfg(target_os = "windows")]
fn find(name: &str) -> Option<PathBuf> {
    let windows =
        std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    Some(windows.join("Fonts").join(name)).filter(|p| p.is_file())
}

#[cfg(target_os = "macos")]
fn find(name: &str) -> Option<PathBuf> {
    [
        "/System/Library/Fonts",
        "/System/Library/Fonts/Supplemental",
        "/Library/Fonts",
    ]
    .iter()
    .map(|dir| PathBuf::from(dir).join(name))
    .find(|p| p.is_file())
}

/// Linux puts fonts in folders of any name, so this reads the font folders once.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn find(name: &str) -> Option<PathBuf> {
    use std::collections::HashMap;
    static FILES: OnceLock<HashMap<String, PathBuf>> = OnceLock::new();
    const MAX_DEPTH: usize = 5;
    FILES
        .get_or_init(|| {
            let mut dirs: Vec<(PathBuf, usize)> = [
                "/usr/share/fonts",
                "/usr/local/share/fonts",
                "/run/host/fonts",
                "/run/current-system/sw/share/X11/fonts",
            ]
            .iter()
            .map(PathBuf::from)
            .chain(
                std::env::home_dir()
                    .into_iter()
                    .flat_map(|h| [h.join(".local/share/fonts"), h.join(".fonts")]),
            )
            .map(|d| (d, 0))
            .collect();
            let wanted = |name: &str| SLOTS.iter().any(|s| s.files.contains(&name));
            let mut files = HashMap::new();
            while let Some((dir, depth)) = dirs.pop() {
                for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    match entry.file_name().into_string() {
                        Ok(name) if wanted(&name) => {
                            files.entry(name).or_insert(path);
                        }
                        _ if depth < MAX_DEPTH && entry.file_type().is_ok_and(|t| t.is_dir()) => {
                            dirs.push((path, depth + 1))
                        }
                        _ => {}
                    }
                }
            }
            files
        })
        .get(name)
        .cloned()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn fontconfig_missing_library_is_clean_noop() {
        assert!(
            fontconfig::missing_soname_returns_none(),
            "missing fontconfig shared object must degrade cleanly to None"
        );
    }

    #[test]
    fn fontconfig_decode_face_index_masks_variable_instance_upper_bits() {
        assert_eq!(fontconfig::decode_fc_face_index(0), 0);
        assert_eq!(fontconfig::decode_fc_face_index(3), 3);
        // Variable-font named instance 1 + TTC face index 2 -> face index 2.
        assert_eq!(fontconfig::decode_fc_face_index(0x0001_0002), 2);
        assert_eq!(fontconfig::decode_fc_face_index(0x0005_0000), 0);
        assert_eq!(fontconfig::decode_fc_face_index(-1), 0);
    }

    #[test]
    fn fontconfig_dynamic_cache_records_misses_on_all_failure_paths() {
        let reg = std::sync::Mutex::new(DynamicFcRegistry::default());
        let slots: [OnceLock<FontFace>; MAX_DYNAMIC_FC_SLOTS] =
            [const { OnceLock::new() }; MAX_DYNAMIC_FC_SLOTS];

        // 1. Read failure records miss so repeated lookups do not re-query or re-read.
        let mut query_calls = 0usize;
        let mut read_calls = 0usize;
        for _ in 0..3 {
            let got = fontconfig_dynamic_slot_with_impl(
                &reg,
                &slots,
                '★',
                |_| {
                    query_calls += 1;
                    Some((PathBuf::from("/nonexistent/test.ttf"), 0))
                },
                |_| {
                    read_calls += 1;
                    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"))
                },
            );
            assert_eq!(got, None);
        }
        assert_eq!(query_calls, 1, "read failure must be cached as a miss");
        assert_eq!(read_calls, 1, "read failure must not re-read on repeat");

        // 2. Parse failure (e.g. `.pcf.gz` bitmap font bytes) records miss cleanly.
        let mut parse_query_calls = 0usize;
        let mut parse_read_calls = 0usize;
        for _ in 0..3 {
            let got = fontconfig_dynamic_slot_with_impl(
                &reg,
                &slots,
                '☆',
                |_| {
                    parse_query_calls += 1;
                    Some((PathBuf::from("/usr/share/fonts/misc/fixed.pcf.gz"), 0))
                },
                |_| {
                    parse_read_calls += 1;
                    Ok(b"not-a-valid-sfnt-font".to_vec())
                },
            );
            assert_eq!(got, None);
        }
        assert_eq!(
            parse_query_calls, 1,
            "parse failure must be cached as a miss"
        );
        assert_eq!(
            parse_read_calls, 1,
            "parse failure must not re-read on repeat"
        );
    }

    #[test]
    fn fontconfig_resolves_parseable_font_for_family_and_glyphs_when_present() {
        // anti-slop:allow-silent-return fontconfig may be absent on minimal Linux containers
        if !fontconfig::is_available() {
            return;
        }
        let (path, idx) = fontconfig::match_family("sans-serif")
            .expect("fontconfig sans-serif query should resolve a font file");
        let bytes = std::fs::read(&path).expect("read fontconfig-matched font");
        let face =
            FontFace::parse_system_at(&bytes, idx).expect("parse fontconfig-matched font face");
        assert!(
            face.glyph_index('A').is_some(),
            "sans-serif face {path:?}#{idx} should cover 'A'"
        );

        let (sym_path, sym_idx) = fontconfig::match_char('→', None)
            .expect("fontconfig arrow query should resolve a font file");
        let sym_bytes = std::fs::read(&sym_path).expect("read symbol font");
        let sym_face =
            FontFace::parse_system_at(&sym_bytes, sym_idx).expect("parse fontconfig symbol font");
        assert!(
            sym_face.glyph_index('→').is_some() || sym_face.glyph_index('A').is_some(),
            "resolved font {sym_path:?}#{sym_idx} should be a valid parsed face"
        );
    }
}
