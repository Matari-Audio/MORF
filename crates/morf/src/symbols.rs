#![forbid(unsafe_code)]
//! Curated Material Symbols / audio / DAW icon codepoints for MORF UIs.
//! Replaces an 8,684-LOC generated wall of unused icons with 128 studio/DAW/UI
//! glyphs plus a compile-time `codepoint(u32)` escape hatch for any glyph.

/// Converts a raw Unicode scalar value into a `char`.
pub const fn codepoint(cp: u32) -> Option<char> {
    char::from_u32(cp)
}

fn name_matches(canonical: &str, query: &str) -> bool {
    let (a, b) = (canonical.as_bytes(), query.as_bytes());
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(&x, &y)| {
            x == if y == b'-' {
                b'_'
            } else {
                y.to_ascii_uppercase()
            }
        })
}

macro_rules! define_symbols {
    ($( $name:ident => $cp:expr ),* $(,)?) => {
        $(
            pub const $name: char = match codepoint($cp) {
                Some(c) => c,
                None => panic!("invalid Unicode codepoint in MORF symbol table"),
            };
        )*

        pub const ALL: &[(&str, char)] = &[
            $( (stringify!($name), $name), )*
        ];

        pub fn by_name(name: &str) -> Option<char> {
            let trimmed = name.trim();
            ALL.iter().find(|(k, _)| name_matches(k, trimmed)).map(|(_, ch)| *ch)
        }
    };
}

define_symbols! {
    // Transport & Playback
    PLAY_ARROW => 0xE037, PLAY_CIRCLE => 0xE1C4, PAUSE => 0xE034, PAUSE_CIRCLE => 0xE1A2,
    STOP => 0xE047, STOP_CIRCLE => 0xEF71, FIBER_MANUAL_RECORD => 0xE061, REPLAY => 0xE042,
    FAST_FORWARD => 0xE01F, FAST_REWIND => 0xE020, SKIP_NEXT => 0xE044, SKIP_PREVIOUS => 0xE045,
    LOOP => 0xE028, REPEAT => 0xE040, REPEAT_ONE => 0xE041, SHUFFLE => 0xE043,
    // Audio, DSP, Mixing & Metering
    VOLUME_UP => 0xE050, VOLUME_DOWN => 0xE04D, VOLUME_MUTE => 0xE04E, VOLUME_OFF => 0xE04F,
    EQUALIZER => 0xE01D, GRAPHIC_EQ => 0xE1B8, TUNE => 0xE429, MULTITRACK_AUDIO => 0xE1B9,
    WAVES => 0xE176, PIANO => 0xE521, MIC => 0xE029, MIC_OFF => 0xE02B,
    HEADPHONES => 0xF01F, SPEAKER => 0xE32D, SURROUND_SOUND => 0xE049, HEARING => 0xE023,
    MUSIC_NOTE => 0xE405, AUDIOTRACK => 0xE3A1, QUEUE_MUSIC => 0xE03D, LIBRARY_MUSIC => 0xE030,
    SPEED => 0xE9E4, TIMER => 0xE425, METRONOME => 0xE426, BOLT => 0xEA0B,
    // File, Preset & Editing
    SAVE => 0xE161, SAVE_AS => 0xEB60, FOLDER => 0xE2C7, FOLDER_OPEN => 0xE2C8,
    CREATE_NEW_FOLDER => 0xE2CC, UPLOAD => 0xF09B, DOWNLOAD => 0xF090, FILE_OPEN => 0xEAF3,
    UNDO => 0xE166, REDO => 0xE15A, COPY => 0xE14D, CUT => 0xE14E, PASTE => 0xE14F,
    EDIT => 0xE3C9, DELETE => 0xE872, ADD => 0xE145, REMOVE => 0xE15B,
    ADD_CIRCLE => 0xE147, REMOVE_CIRCLE => 0xE15C, CLEAR => 0xE14C, SELECT_ALL => 0xE162,
    // State, Lock, Visibility & Favorites
    LOCK => 0xE897, LOCK_OPEN => 0xE898, VISIBILITY => 0xE8F4, VISIBILITY_OFF => 0xE8F5,
    STAR => 0xE838, STAR_BORDER => 0xE83A, FAVORITE => 0xE87D, FAVORITE_BORDER => 0xE87E,
    BOOKMARK => 0xE866, PUSH_PIN => 0xF10D, POWER_SETTINGS_NEW => 0xE8AC, LINK => 0xE157,
    LINK_OFF => 0xE16F, CHECK => 0xE5CA, CHECK_CIRCLE => 0xE86C, RADIO_BUTTON_CHECKED => 0xE837,
    // Navigation & Window Chrome
    CLOSE => 0xE5CD, MENU => 0xE5D2, MORE_VERT => 0xE5D4, MORE_HORIZ => 0xE5D3,
    SETTINGS => 0xE8B8, SEARCH => 0xE8B6, FILTER_LIST => 0xE152, SORT => 0xE164,
    REFRESH => 0xE5D5, SYNC => 0xE627, ZOOM_IN => 0xE8FF, ZOOM_OUT => 0xE900,
    FULLSCREEN => 0xE5D0, FULLSCREEN_EXIT => 0xE5D1, OPEN_IN_NEW => 0xE89E, DOCK => 0xE30E,
    CHEVRON_LEFT => 0xE5CB, CHEVRON_RIGHT => 0xE5CC, CHEVRON_DOWN => 0xE5CF,
    EXPAND_MORE => 0xE5CF, EXPAND_LESS => 0xE5CE, UNFOLD_MORE => 0xE5D7, UNFOLD_LESS => 0xE5D6,
    ARROW_BACK => 0xE5C4, ARROW_FORWARD => 0xE5C8, ARROW_UPWARD => 0xE5D8, ARROW_DOWNWARD => 0xE5DB,
    // Canvas, Grid, Theme & Alerts
    GRID_ON => 0xE3EC, GRID_OFF => 0xE3EB, LAYERS => 0xE53B, PALETTE => 0xE40A,
    DARK_MODE => 0xE51C, LIGHT_MODE => 0xE518, CONTRAST => 0xEB37, GRADIENT => 0xE3E9,
    SHOW_CHART => 0xE6E1, TIMELINE => 0xE922, STRAIGHTEN => 0xE41C, CROP => 0xE3BE,
    INFO => 0xE88E, WARNING => 0xE002, ERROR => 0xE000, HELP => 0xE887,
    BUG_REPORT => 0xE868, TERMINAL => 0xEB8E, CODE => 0xE86F, MEMORY => 0xE322,
}
