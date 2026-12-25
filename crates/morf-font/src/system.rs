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
    slots_for(ch).iter().copied().find(|&i| {
        let slot = &SLOTS[i];
        let face = slot.face.get_or_init(|| {
            slot.files
                .iter()
                .filter_map(|name| find(name))
                .find_map(|path| {
                    let face = FontFace::parse_system(&std::fs::read(path).ok()?).ok()?;
                    face.glyph_index(slot.probe).is_some().then_some(face)
                })
        });
        face.as_ref().is_some_and(|f| f.glyph_index(ch).is_some())
    })
}

pub(crate) fn face(slot: usize) -> Option<&'static FontFace> {
    SLOTS.get(slot)?.face.get()?.as_ref()
}

/// Every system font in use so far.
pub(crate) fn loaded<'a>() -> impl Iterator<Item = &'a FontFace> {
    SLOTS.iter().filter_map(|s| s.face.get()?.as_ref())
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
