//! Bundled official Apache-2.0 Adobe Spectrum 2 icon pack (`assets/spectrum2-icons.ttf`,
//! `assets/LICENSE-SPECTRUM2-ICONS.txt`).
//!
//! Rebuild deterministically with `tools/build-s2-icons.py --s2-dir <path/to/@react-spectrum/s2>`.

use std::sync::OnceLock;

use morf::Font;

/// Official Apache-2.0 Adobe Spectrum 2 subset TrueType icon font bytes.
pub const S2_ICONS_TTF: &[u8] = include_bytes!("../assets/spectrum2-icons.ttf");

/// Returns the cached [`Font`] handle for [`S2_ICONS_TTF`].
#[must_use]
pub fn s2_icon_font() -> Font {
    static FONT: OnceLock<Font> = OnceLock::new();
    FONT.get_or_init(|| {
        Font::from_bytes("Spectrum 2 Icons", S2_ICONS_TTF)
            .expect("bundled Spectrum 2 Icons font parses")
    })
    .clone()
}

macro_rules! define_s2_icons {
    ($($variant:ident => $code:expr, $name:expr;)+) => {
        /// Curated studio icon from the bundled Apache-2.0 Adobe Spectrum 2 icon font.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum S2Icon {
            $($variant,)+
        }

        impl S2Icon {
            /// Every bundled Spectrum 2 icon in font codepoint order.
            pub const ALL: &'static [Self] = &[
                $(Self::$variant,)+
            ];

            /// Private Use Area codepoint assigned to this icon in [`S2_ICONS_TTF`].
            #[must_use]
            pub const fn codepoint(self) -> char {
                match self {
                    $(Self::$variant => $code,)+
                }
            }

            /// Human-readable icon name matching its glyph name in [`S2_ICONS_TTF`].
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }
        }
    };
}

define_s2_icons! {
    // Navigation & chrome
    Settings => '\u{E000}', "Settings";
    Close => '\u{E001}', "Close";
    CloseCircle => '\u{E002}', "CloseCircle";
    Add => '\u{E003}', "Add";
    AddCircle => '\u{E004}', "AddCircle";
    Remove => '\u{E005}', "Remove";
    RemoveCircle => '\u{E006}', "RemoveCircle";
    Delete => '\u{E007}', "Delete";
    Check => '\u{E008}', "Check";
    CheckCircle => '\u{E009}', "CheckCircle";
    Menu => '\u{E00A}', "Menu";
    More => '\u{E00B}', "More";
    MoreVertical => '\u{E00C}', "MoreVertical";
    ChevronLeft => '\u{E00D}', "ChevronLeft";
    ChevronRight => '\u{E00E}', "ChevronRight";
    ChevronUp => '\u{E00F}', "ChevronUp";
    ChevronDown => '\u{E010}', "ChevronDown";
    ChevronDoubleLeft => '\u{E011}', "ChevronDoubleLeft";
    ChevronDoubleRight => '\u{E012}', "ChevronDoubleRight";
    Maximize => '\u{E013}', "Maximize";
    Minimize => '\u{E014}', "Minimize";
    OpenIn => '\u{E015}', "OpenIn";
    Search => '\u{E016}', "Search";
    Filter => '\u{E017}', "Filter";
    Refresh => '\u{E018}', "Refresh";
    // Editing & history
    Edit => '\u{E019}', "Edit";
    Copy => '\u{E01A}', "Copy";
    Paste => '\u{E01B}', "Paste";
    Cut => '\u{E01C}', "Cut";
    Duplicate => '\u{E01D}', "Duplicate";
    Undo => '\u{E01E}', "Undo";
    Redo => '\u{E01F}', "Redo";
    Revert => '\u{E020}', "Revert";
    Draw => '\u{E021}', "Draw";
    VectorDraw => '\u{E022}', "VectorDraw";
    Crop => '\u{E023}', "Crop";
    // Files & presets
    File => '\u{E024}', "File";
    FileText => '\u{E025}', "FileText";
    FileAdd => '\u{E026}', "FileAdd";
    Folder => '\u{E027}', "Folder";
    FolderOpen => '\u{E028}', "FolderOpen";
    FolderAdd => '\u{E029}', "FolderAdd";
    Save => '\u{E02A}', "Save";
    Export => '\u{E02B}', "Export";
    Import => '\u{E02C}', "Import";
    Upload => '\u{E02D}', "Upload";
    Download => '\u{E02E}', "Download";
    // Audio & studio controls
    AudioWave => '\u{E02F}', "AudioWave";
    MusicNote => '\u{E030}', "MusicNote";
    VolumeOff => '\u{E031}', "VolumeOff";
    VolumeLow => '\u{E032}', "VolumeLow";
    VolumeHigh => '\u{E033}', "VolumeHigh";
    Microphone => '\u{E034}', "Microphone";
    MicrophoneOff => '\u{E035}', "MicrophoneOff";
    Play => '\u{E036}', "Play";
    Pause => '\u{E037}', "Pause";
    Stop => '\u{E038}', "Stop";
    Keyboard => '\u{E039}', "Keyboard";
    Link => '\u{E03A}', "Link";
    Unlink => '\u{E03B}', "Unlink";
    Lock => '\u{E03C}', "Lock";
    LockOpen => '\u{E03D}', "LockOpen";
    PinOn => '\u{E03E}', "PinOn";
    PinOff => '\u{E03F}', "PinOff";
    Grid => '\u{E040}', "Grid";
    GridsAndRulers => '\u{E041}', "GridsAndRulers";
    PluginGear => '\u{E042}', "PluginGear";
    SpeedFast => '\u{E043}', "SpeedFast";
    Clock => '\u{E044}', "Clock";
    Contrast => '\u{E045}', "Contrast";
    Color => '\u{E046}', "Color";
    ColorHarmony => '\u{E047}', "ColorHarmony";
    Eyedropper => '\u{E048}', "Eyedropper";
    Star => '\u{E049}', "Star";
    StarFilled => '\u{E04A}', "StarFilled";
    Heart => '\u{E04B}', "Heart";
    HeartFilled => '\u{E04C}', "HeartFilled";
    Info => '\u{E04D}', "Info";
    Warning => '\u{E04E}', "Warning";
    Help => '\u{E04F}', "Help";
    Eye => '\u{E050}', "Eye";
    EyeOff => '\u{E051}', "EyeOff";
    DragHandle => '\u{E052}', "DragHandle";
    Shuffle => '\u{E053}', "Shuffle";
    RotateCcw => '\u{E054}', "RotateCcw";
    RotateCw => '\u{E055}', "RotateCw";
    ZoomIn => '\u{E056}', "ZoomIn";
    ZoomOut => '\u{E057}', "ZoomOut";
    ZoomFit => '\u{E058}', "ZoomFit";
    FullScreen => '\u{E059}', "FullScreen";
    FullScreenExit => '\u{E05A}', "FullScreenExit";
    Layers => '\u{E05B}', "Layers";
    ZoomFitToHeight => '\u{E05C}', "ZoomFitToHeight";
    ZoomFitToWidth => '\u{E05D}', "ZoomFitToWidth";
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use super::*;

    fn u16_be(bytes: &[u8], off: usize) -> u16 {
        u16::from_be_bytes([bytes[off], bytes[off + 1]])
    }

    fn i16_be(bytes: &[u8], off: usize) -> i16 {
        i16::from_be_bytes([bytes[off], bytes[off + 1]])
    }

    fn u32_be(bytes: &[u8], off: usize) -> u32 {
        u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    }

    fn sfnt_tables(data: &[u8]) -> HashMap<&[u8], &[u8]> {
        let num_tables = usize::from(u16_be(data, 4));
        let mut out = HashMap::with_capacity(num_tables);
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            let tag = &data[rec..rec + 4];
            let off = u32_be(data, rec + 8) as usize;
            let len = u32_be(data, rec + 12) as usize;
            out.insert(tag, &data[off..off + len]);
        }
        out
    }

    fn cmap_format4_map(cmap: &[u8]) -> HashMap<u32, u16> {
        let num_sub = usize::from(u16_be(cmap, 2));
        let mut sub_off = None;
        for i in 0..num_sub {
            let rec = 4 + i * 8;
            let platform = u16_be(cmap, rec);
            let encoding = u16_be(cmap, rec + 2);
            let off = u32_be(cmap, rec + 4) as usize;
            if ((platform == 3 && encoding == 1) || (platform == 0 && sub_off.is_none()))
                && u16_be(cmap, off) == 4
            {
                sub_off = Some(off);
            }
        }
        let off = sub_off.expect("TTF has cmap format 4 subtable");
        let sub = &cmap[off..];
        let seg_count = usize::from(u16_be(sub, 6)) / 2;
        let end_off = 14;
        let start_off = end_off + seg_count * 2 + 2;
        let delta_off = start_off + seg_count * 2;
        let range_off = delta_off + seg_count * 2;
        let mut map = HashMap::new();
        for i in 0..seg_count {
            let end_cp = u16_be(sub, end_off + i * 2);
            let start_cp = u16_be(sub, start_off + i * 2);
            if start_cp == 0xFFFF && end_cp == 0xFFFF {
                break;
            }
            let delta = i16_be(sub, delta_off + i * 2) as i32;
            let ro_pos = range_off + i * 2;
            let ro = usize::from(u16_be(sub, ro_pos));
            for cp in start_cp..=end_cp {
                let gid = if ro == 0 {
                    (i32::from(cp) + delta) as u16
                } else {
                    let g_pos = ro_pos + ro + usize::from(cp - start_cp) * 2;
                    let raw = u16_be(sub, g_pos);
                    if raw == 0 {
                        0
                    } else {
                        (i32::from(raw) + delta) as u16
                    }
                };
                if gid != 0 {
                    map.insert(u32::from(cp), gid);
                }
            }
        }
        map
    }

    #[test]
    fn s2_icon_font_loads_and_is_pointer_stable() {
        let a = s2_icon_font();
        let b = s2_icon_font();
        let fa = a.face.as_ref().expect("font face loaded");
        let fb = b.face.as_ref().expect("font face loaded");
        assert!(Arc::ptr_eq(fa, fb));
        assert!(Arc::ptr_eq(&a.family, &b.family));
        assert_eq!(a.family.as_ref(), "Spectrum 2 Icons");
        assert!(S2_ICONS_TTF.len() < 48 * 1024, "icon TTF stayed compact");
    }

    #[test]
    fn every_s2_icon_has_unique_pua_codepoint_and_nonempty_ttf_glyph() {
        let tables = sfnt_tables(S2_ICONS_TTF);
        let head = tables.get(b"head".as_slice()).expect("head table");
        let loca = tables.get(b"loca".as_slice()).expect("loca table");
        let glyf = tables.get(b"glyf".as_slice()).expect("glyf table");
        let cmap = tables.get(b"cmap".as_slice()).expect("cmap table");
        let maxp = tables.get(b"maxp".as_slice()).expect("maxp table");

        let num_glyphs = usize::from(u16_be(maxp, 4));
        let long_loca = i16_be(head, 50) != 0;
        let glyph_range = |gid: u16| -> (usize, usize) {
            let idx = usize::from(gid);
            assert!(idx < num_glyphs, "glyph id {gid} in range");
            if long_loca {
                (
                    u32_be(loca, idx * 4) as usize,
                    u32_be(loca, (idx + 1) * 4) as usize,
                )
            } else {
                (
                    usize::from(u16_be(loca, idx * 2)) * 2,
                    usize::from(u16_be(loca, (idx + 1) * 2)) * 2,
                )
            }
        };

        let map = cmap_format4_map(cmap);
        let mut seen_cp = HashSet::new();
        let mut seen_names = HashSet::new();
        let face = s2_icon_font().face.expect("face loaded");

        for &icon in S2Icon::ALL {
            let cp = u32::from(icon.codepoint());
            assert!(
                (0xE000..=0xF8FF).contains(&cp),
                "{} codepoint U+{cp:04X} must be in PUA",
                icon.name()
            );
            assert!(seen_cp.insert(cp), "duplicate codepoint U+{cp:04X}");
            assert!(seen_names.insert(icon.name()), "duplicate icon name");

            let gid = *map
                .get(&cp)
                .unwrap_or_else(|| panic!("{} missing from cmap", icon.name()));
            assert_ne!(gid, 0, "{} mapped to .notdef", icon.name());

            let (start, end) = glyph_range(gid);
            assert!(
                end > start + 10,
                "{} (gid {gid}) has empty glyf entry",
                icon.name()
            );
            let num_contours = i16_be(glyf, start);
            assert!(
                num_contours > 0,
                "{} (gid {gid}) must have positive contour count, got {num_contours}",
                icon.name()
            );
            let x_min = i16_be(glyf, start + 2);
            let y_min = i16_be(glyf, start + 4);
            let x_max = i16_be(glyf, start + 6);
            let y_max = i16_be(glyf, start + 8);
            assert!(
                x_min < x_max && y_min < y_max,
                "{} invalid bbox",
                icon.name()
            );
            assert!(
                x_min >= -50 && x_max <= 1050 && y_min >= -200 && y_max <= 900,
                "{} bbox out of em bounds: ({x_min},{y_min})..({x_max},{y_max})",
                icon.name()
            );

            let shaped = face.shape_text(&icon.codepoint().to_string(), 20.0, &[]);
            assert_eq!(shaped.len(), 1, "{} must shape to 1 glyph", icon.name());
            let outline = face
                .outline_glyph(shaped[0].glyph_id)
                .unwrap_or_else(|e| panic!("{} failed to outline: {e:?}", icon.name()));
            assert!(
                !outline.contours.is_empty(),
                "{} outlined with zero contours",
                icon.name()
            );
        }

        assert_eq!(
            S2Icon::Settings.codepoint(),
            '\u{E000}',
            "Settings icon must map to the plain Spectrum 2 cog glyph (S2_Icon_Settings_20_N)"
        );
        assert_eq!(
            S2Icon::PluginGear.codepoint(),
            '\u{E042}',
            "PluginGear icon keeps the plugin-block-with-gear glyph (S2_Icon_PluginGear_20_N)"
        );
        assert_eq!(
            map.len(),
            S2Icon::ALL.len(),
            "cmap count matches S2Icon::ALL"
        );
    }
}
