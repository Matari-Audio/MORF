//! Compiled-Bundle Native VST3 Host-Contract Gate (`contracts.toml` + `IPlugView`).
//!
//! Unlike `os_host_interaction.rs` (which embeds `PluginEditor` directly in Rust), this harness
//! dynamically loads the compiled `.vst3` shared library, instantiates `IComponent` /
//! `IEditController` / `IPlugView` through `GetPluginFactory`, attaches to a genuine OS parent
//! window (`HWND` on Windows, `Xvfb` X11 window on Linux), reads live state through the read-only
//! C-ABI `morf_metaplugin_contract_snapshot` hook, and enforces 100% execution of every required
//! contract declared in `contracts.toml` for the current OS.

#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::path::PathBuf;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::sync::Arc;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::thread;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::time::{Duration, Instant};

const TEST_CASE_NAME: &str = "compiled_bundle_vst3_host_contract_gate";

const CANONICAL_CONTRACT_IDS: [&str; 7] = [
    "KEY-001",
    "KEY-002",
    "KEY-003",
    "KEY-004",
    "KEY-005",
    "LIVE-001",
    "RESIZE-001",
];

// =============================================================================
// Zero-Dependency `contracts.toml` Manifest Parser & Enforcer
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContractCase {
    id: String,
    os: Vec<String>,
    format: String,
    description: String,
}

impl ContractCase {
    fn applies_to(&self, target_os: &str) -> bool {
        self.os.iter().any(|entry| entry == target_os)
    }
}

fn unquote_toml_str(raw: &str, line_no: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() < 2 || !trimmed.starts_with('"') || !trimmed.ends_with('"') {
        return Err(format!(
            "line {line_no}: expected double-quoted string, got {trimmed:?}"
        ));
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    return Err(format!(
                        "line {line_no}: unsupported escape sequence '\\{other}'"
                    ));
                }
                None => return Err(format!("line {line_no}: trailing backslash in string")),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_toml_string_array(raw: &str, line_no: usize) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Err(format!("line {line_no}: expected array, got {trimmed:?}"));
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for part in inner.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        items.push(unquote_toml_str(p, line_no)?);
    }
    Ok(items)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_contracts_toml(src: &str) -> Result<Vec<ContractCase>, String> {
    #[derive(Default)]
    struct Builder {
        id: Option<String>,
        os: Option<Vec<String>>,
        format: Option<String>,
        description: Option<String>,
    }

    fn finish(b: Builder, section_line: usize) -> Result<ContractCase, String> {
        let id =
            b.id.filter(|s| !s.trim().is_empty())
                .ok_or_else(|| format!("section at line {section_line}: missing non-empty `id`"))?;
        let os =
            b.os.filter(|v| !v.is_empty())
                .ok_or_else(|| format!("contract `{id}`: missing non-empty `os` list"))?;
        for entry in &os {
            if !matches!(entry.as_str(), "windows" | "linux" | "macos") {
                return Err(format!("contract `{id}`: invalid os tag {entry:?}"));
            }
        }
        let format = b
            .format
            .ok_or_else(|| format!("contract `{id}`: missing `format`"))?;
        if format != "vst3" {
            return Err(format!(
                "contract `{id}`: unsupported format {format:?} (expected \"vst3\")"
            ));
        }
        let description = b
            .description
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("contract `{id}`: missing non-empty `description`"))?;
        Ok(ContractCase {
            id,
            os,
            format,
            description,
        })
    }

    let mut out = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut current: Option<(usize, Builder)> = None;

    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line == "[[contract]]" {
            if let Some((sec_line, builder)) = current.take() {
                let case = finish(builder, sec_line)?;
                if !seen_ids.insert(case.id.clone()) {
                    return Err(format!("duplicate contract id `{}`", case.id));
                }
                out.push(case);
            }
            current = Some((line_no, Builder::default()));
            continue;
        }
        let Some((_, builder)) = current.as_mut() else {
            return Err(format!(
                "line {line_no}: unexpected entry outside [[contract]]: {line:?}"
            ));
        };
        let Some((key, val)) = line.split_once('=') else {
            return Err(format!(
                "line {line_no}: expected `key = value`, got {line:?}"
            ));
        };
        match key.trim() {
            "id" => builder.id = Some(unquote_toml_str(val, line_no)?),
            "os" => builder.os = Some(parse_toml_string_array(val, line_no)?),
            "format" => builder.format = Some(unquote_toml_str(val, line_no)?),
            "description" => builder.description = Some(unquote_toml_str(val, line_no)?),
            other => return Err(format!("line {line_no}: unknown contract field {other:?}")),
        }
    }

    if let Some((sec_line, builder)) = current.take() {
        let case = finish(builder, sec_line)?;
        if !seen_ids.insert(case.id.clone()) {
            return Err(format!("duplicate contract id `{}`", case.id));
        }
        out.push(case);
    }

    if out.is_empty() {
        return Err("contracts.toml contains zero [[contract]] entries".to_owned());
    }
    Ok(out)
}

fn verify_required_contracts_executed(
    manifest: &[ContractCase],
    target_os: &str,
    executed: &BTreeSet<String>,
) -> Result<(), String> {
    let missing: Vec<&str> = manifest
        .iter()
        .filter(|c| c.applies_to(target_os))
        .filter(|c| !executed.contains(&c.id))
        .map(|c| c.id.as_str())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "incomplete host-contract execution for `{target_os}`: missing required cases {missing:?}"
        ))
    }
}

fn current_os_tag() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "unknown"
    }
}

// =============================================================================
// Zero-Dependency Snapshot JSON Decoder
// =============================================================================

#[derive(Debug, Clone, Default)]
struct ParsedSnapshot {
    focused: String,
    focus_is_text: bool,
    note_text: String,
    viewport_w: f32,
    viewport_h: f32,
    frames_built: u64,
    frames_presented: u64,
    scroll_y: f32,
    gain_db: f32,
    note_cx: f32,
    note_cy: f32,
    knob_cx: f32,
    knob_cy: f32,
}

fn parse_json_string_at(bytes: &[u8], start: usize) -> Result<(String, usize), String> {
    if bytes.get(start) != Some(&b'"') {
        return Err(format!("expected '\"' at byte {start}"));
    }
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Ok((out, i + 1));
        }
        if b == b'\\' {
            i += 1;
            let esc = *bytes
                .get(i)
                .ok_or_else(|| "unterminated escape in JSON string".to_owned())?;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let hex = std::str::from_utf8(
                        bytes
                            .get(i + 1..i + 5)
                            .ok_or_else(|| "short \\u escape in JSON".to_owned())?,
                    )
                    .map_err(|e| e.to_string())?;
                    let code = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
                    if let Some(ch) = char::from_u32(code) {
                        out.push(ch);
                    }
                    i += 4;
                }
                other => return Err(format!("unsupported JSON escape \\{}", other as char)),
            }
            i += 1;
        } else {
            let s = std::str::from_utf8(&bytes[i..]).map_err(|e| e.to_string())?;
            let ch = s
                .chars()
                .next()
                .ok_or_else(|| "unexpected EOF in JSON string".to_owned())?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Err("unterminated JSON string".to_owned())
}

fn parse_snapshot_json(json: &str) -> Result<ParsedSnapshot, String> {
    let bytes = json.as_bytes();
    let mut i = 0;
    let skip_ws = |idx: &mut usize| {
        while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
            *idx += 1;
        }
    };
    skip_ws(&mut i);
    if bytes.get(i) != Some(&b'{') {
        return Err(format!("expected '{{' at start of snapshot JSON: {json:?}"));
    }
    i += 1;
    let mut snap = ParsedSnapshot::default();
    loop {
        skip_ws(&mut i);
        if bytes.get(i) == Some(&b'}') {
            break;
        }
        let (key, next_i) = parse_json_string_at(bytes, i)?;
        i = next_i;
        skip_ws(&mut i);
        if bytes.get(i) != Some(&b':') {
            return Err(format!("expected ':' after key {key:?}"));
        }
        i += 1;
        skip_ws(&mut i);
        let read_token = |idx: &mut usize| -> &str {
            let start = *idx;
            while *idx < bytes.len()
                && !matches!(bytes[*idx], b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
            {
                *idx += 1;
            }
            std::str::from_utf8(&bytes[start..*idx]).unwrap_or("")
        };
        match key.as_str() {
            "focused" => {
                let (val, next_i) = parse_json_string_at(bytes, i)?;
                snap.focused = val;
                i = next_i;
            }
            "note_text" => {
                let (val, next_i) = parse_json_string_at(bytes, i)?;
                snap.note_text = val;
                i = next_i;
            }
            "focus_is_text" => {
                snap.focus_is_text = read_token(&mut i) == "true";
            }
            "viewport_w" => {
                snap.viewport_w = read_token(&mut i)
                    .parse::<f32>()
                    .map_err(|e| format!("bad viewport_w: {e}"))?;
            }
            "viewport_h" => {
                snap.viewport_h = read_token(&mut i)
                    .parse::<f32>()
                    .map_err(|e| format!("bad viewport_h: {e}"))?;
            }
            "frames_built" => {
                snap.frames_built = read_token(&mut i)
                    .parse::<u64>()
                    .map_err(|e| format!("bad frames_built: {e}"))?;
            }
            "frames_presented" => {
                snap.frames_presented = read_token(&mut i)
                    .parse::<u64>()
                    .map_err(|e| format!("bad frames_presented: {e}"))?;
            }
            "scroll_y" => {
                snap.scroll_y = read_token(&mut i)
                    .parse::<f32>()
                    .map_err(|e| format!("bad scroll_y: {e}"))?;
            }
            "gain_db" => {
                snap.gain_db = read_token(&mut i)
                    .parse::<f32>()
                    .map_err(|e| format!("bad gain_db: {e}"))?;
            }
            "note_cx" => {
                snap.note_cx = read_token(&mut i)
                    .parse::<f32>()
                    .map_err(|e| format!("bad note_cx: {e}"))?;
            }
            "note_cy" => {
                snap.note_cy = read_token(&mut i)
                    .parse::<f32>()
                    .map_err(|e| format!("bad note_cy: {e}"))?;
            }
            "knob_cx" => {
                snap.knob_cx = read_token(&mut i)
                    .parse::<f32>()
                    .map_err(|e| format!("bad knob_cx: {e}"))?;
            }
            "knob_cy" => {
                snap.knob_cy = read_token(&mut i)
                    .parse::<f32>()
                    .map_err(|e| format!("bad knob_cy: {e}"))?;
            }
            _ => {
                if bytes.get(i) == Some(&b'"') {
                    let (_, next_i) = parse_json_string_at(bytes, i)?;
                    i = next_i;
                } else {
                    let _ = read_token(&mut i);
                }
            }
        }
        skip_ws(&mut i);
        if bytes.get(i) == Some(&b',') {
            i += 1;
        }
    }
    Ok(snap)
}

fn run_manifest_and_parser_self_tests() -> Vec<ContractCase> {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("contracts.toml");
    let raw = std::fs::read_to_string(&manifest_path).unwrap_or_else(|e| {
        panic!(
            "failed to read contracts manifest at {}: {e}",
            manifest_path.display()
        )
    });
    let cases = parse_contracts_toml(&raw)
        .unwrap_or_else(|e| panic!("invalid {}: {e}", manifest_path.display()));

    let ids: BTreeSet<&str> = cases.iter().map(|c| c.id.as_str()).collect();
    for required in CANONICAL_CONTRACT_IDS {
        assert!(
            ids.contains(required),
            "contracts.toml is missing required canonical contract `{required}`"
        );
    }

    // Verify exhaustiveness enforcement catches missing cases.
    let mut partial = BTreeSet::new();
    partial.insert("KEY-001".to_owned());
    assert!(
        verify_required_contracts_executed(&cases, "windows", &partial).is_err(),
        "exhaustiveness gate must fail when Windows contracts are skipped"
    );
    assert!(
        verify_required_contracts_executed(&cases, "linux", &partial).is_err(),
        "exhaustiveness gate must fail when Linux contracts are skipped"
    );

    // Verify parser rejects duplicate IDs and invalid OS tags.
    let dup = "[[contract]]\nid=\"A\"\nos=[\"linux\"]\nformat=\"vst3\"\ndescription=\"one\"\n\
               [[contract]]\nid=\"A\"\nos=[\"linux\"]\nformat=\"vst3\"\ndescription=\"two\"\n";
    assert!(
        parse_contracts_toml(dup).is_err(),
        "parser must reject duplicate contract IDs"
    );
    let bad_os = "[[contract]]\nid=\"A\"\nos=[\"plan9\"]\nformat=\"vst3\"\ndescription=\"bad\"\n";
    assert!(
        parse_contracts_toml(bad_os).is_err(),
        "parser must reject unknown OS tags"
    );

    // Verify JSON encoder/decoder round-trip including escaped quotes and backslashes.
    let mut sample = morf_metaplugin::ContractSnapshot {
        frames_built: 42,
        frames_presented: 39,
        focused_id: Some("note_input".to_owned()),
        focus_is_text: true,
        note_text: "hello \"vst3\" \\ live10".to_owned(),
        viewport_logical: (960.0, 640.0),
        scroll_v_y: 12.5,
        gain_db: -3.25,
        ..morf_metaplugin::ContractSnapshot::default()
    };
    sample.rects.insert(
        "note_input".to_owned(),
        morf::prelude::Rect {
            x: 100.0,
            y: 200.0,
            w: 80.0,
            h: 20.0,
        },
    );
    sample.rects.insert(
        "knob_gain".to_owned(),
        morf::prelude::Rect {
            x: 40.0,
            y: 60.0,
            w: 50.0,
            h: 50.0,
        },
    );
    let encoded = sample.to_contract_json();
    let decoded = parse_snapshot_json(&encoded)
        .unwrap_or_else(|e| panic!("failed to decode ContractSnapshot JSON `{encoded}`: {e}"));
    assert_eq!(decoded.focused, "note_input");
    assert!(decoded.focus_is_text);
    assert_eq!(decoded.note_text, "hello \"vst3\" \\ live10");
    assert_eq!(decoded.frames_built, 42);
    assert_eq!(decoded.frames_presented, 39);

    // L4B-02 self-test: run-loop timer traffic must never mask missing X11 host heartbeats.
    let t0 = Instant::now();
    let timer_only: Vec<Instant> = (1..=30)
        .map(|i| t0 + Duration::from_millis(i * 16))
        .collect();
    let t_end = t0 + Duration::from_millis(500);
    let starved = summarize_host_heartbeats(t0, t_end, &[], &timer_only);
    assert_eq!(
        starved.0, 0,
        "run-loop timer timestamps must never count as X11 host heartbeat ticks"
    );
    assert_eq!(
        starved.2, 30,
        "run-loop timer timestamps must be tracked independently from host heartbeats"
    );
    assert!(
        starved.1 >= 500,
        "zero host heartbeats across 500 ms must report full 500 ms starvation gap (got {} ms)",
        starved.1
    );
    assert!((decoded.viewport_w - 960.0).abs() < 0.01);
    assert!((decoded.viewport_h - 640.0).abs() < 0.01);
    assert!((decoded.scroll_y - 12.5).abs() < 0.01);
    assert!((decoded.gain_db - (-3.25)).abs() < 0.01);
    assert!((decoded.note_cx - 140.0).abs() < 0.01);
    assert!((decoded.note_cy - 210.0).abs() < 0.01);
    assert!((decoded.knob_cx - 65.0).abs() < 0.01);
    assert!((decoded.knob_cy - 85.0).abs() < 0.01);

    println!(
        "[host_contract] manifest self-test PASS ({} contracts declared, {} required on {})",
        cases.len(),
        cases
            .iter()
            .filter(|c| c.applies_to(current_os_tag()))
            .count(),
        current_os_tag(),
    );
    cases
}

// =============================================================================
// Compiled VST3 COM Binary Interface (Zero External Dependencies)
// =============================================================================

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod vst3_abi {
    use std::ffi::{c_char, c_int, c_void};

    pub(crate) type TResult = c_int;
    pub(crate) type Tuid = [i8; 16];
    pub(crate) type FidString = *const c_char;
    pub(crate) type TBool = u8;

    #[cfg(target_os = "windows")]
    pub(crate) const K_NO_INTERFACE: TResult = 0x8000_4002_u32 as c_int;
    #[cfg(not(target_os = "windows"))]
    pub(crate) const K_NO_INTERFACE: TResult = -1;

    pub(crate) const K_RESULT_OK: TResult = 0;
    pub(crate) const K_RESULT_FALSE: TResult = 1;

    #[cfg(target_os = "windows")]
    pub(crate) const K_NOT_IMPLEMENTED: TResult = 0x8000_4001_u32 as c_int;
    #[cfg(not(target_os = "windows"))]
    pub(crate) const K_NOT_IMPLEMENTED: TResult = 3;

    pub(crate) const KEY_SPACE: i16 = 7;
    pub(crate) const KEY_INSERT: i16 = 21;

    pub(crate) const K_SHIFT_KEY: i16 = 1;
    pub(crate) const K_COMMAND_KEY: i16 = 4;

    #[cfg(target_os = "windows")]
    pub(crate) const fn uid(a: u32, b: u32, c: u32, d: u32) -> Tuid {
        [
            (a & 0xFF) as i8,
            ((a >> 8) & 0xFF) as i8,
            ((a >> 16) & 0xFF) as i8,
            ((a >> 24) & 0xFF) as i8,
            ((b >> 16) & 0xFF) as i8,
            ((b >> 24) & 0xFF) as i8,
            (b & 0xFF) as i8,
            ((b >> 8) & 0xFF) as i8,
            ((c >> 24) & 0xFF) as i8,
            ((c >> 16) & 0xFF) as i8,
            ((c >> 8) & 0xFF) as i8,
            (c & 0xFF) as i8,
            ((d >> 24) & 0xFF) as i8,
            ((d >> 16) & 0xFF) as i8,
            ((d >> 8) & 0xFF) as i8,
            (d & 0xFF) as i8,
        ]
    }

    #[cfg(not(target_os = "windows"))]
    pub(crate) const fn uid(a: u32, b: u32, c: u32, d: u32) -> Tuid {
        [
            ((a >> 24) & 0xFF) as i8,
            ((a >> 16) & 0xFF) as i8,
            ((a >> 8) & 0xFF) as i8,
            (a & 0xFF) as i8,
            ((b >> 24) & 0xFF) as i8,
            ((b >> 16) & 0xFF) as i8,
            ((b >> 8) & 0xFF) as i8,
            (b & 0xFF) as i8,
            ((c >> 24) & 0xFF) as i8,
            ((c >> 16) & 0xFF) as i8,
            ((c >> 8) & 0xFF) as i8,
            (c & 0xFF) as i8,
            ((d >> 24) & 0xFF) as i8,
            ((d >> 16) & 0xFF) as i8,
            ((d >> 8) & 0xFF) as i8,
            (d & 0xFF) as i8,
        ]
    }

    pub(crate) const IID_FUNKNOWN: Tuid = uid(0x0000_0000, 0x0000_0000, 0xC000_0000, 0x0000_0046);
    pub(crate) const IID_ICOMPONENT: Tuid = uid(0xE831_FF31, 0xF2D5_4301, 0x928E_BBEE, 0x2569_7802);
    pub(crate) const IID_IEDIT_CONTROLLER: Tuid =
        uid(0xDCD7_BBE3, 0x7742_448D, 0xA874_AACC, 0x979C_759E);
    pub(crate) const IID_IPLUG_FRAME: Tuid =
        uid(0x367F_AF01, 0xAFA9_4693, 0x8D4D_A2A0, 0xED08_82A3);
    pub(crate) const IID_IHOST_APPLICATION: Tuid =
        uid(0x58E5_95CC, 0xDB2D_4969, 0x8B6A_AF8C, 0x36A6_64E5);
    #[cfg(target_os = "linux")]
    pub(crate) const IID_IRUN_LOOP: Tuid = uid(0x18C3_5366, 0x9776_4F1A, 0x9C5B_8385, 0x7A87_1389);

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct ViewRect {
        pub(crate) left: i32,
        pub(crate) top: i32,
        pub(crate) right: i32,
        pub(crate) bottom: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct PClassInfo {
        pub(crate) cid: Tuid,
        pub(crate) cardinality: i32,
        pub(crate) category: [c_char; 32],
        pub(crate) name: [c_char; 64],
    }

    impl Default for PClassInfo {
        fn default() -> Self {
            Self {
                cid: [0; 16],
                cardinality: 0,
                category: [0; 32],
                name: [0; 64],
            }
        }
    }

    #[repr(C)]
    pub(crate) struct FUnknownVtbl {
        pub(crate) query_interface: unsafe extern "system" fn(
            this: *mut FUnknown,
            iid: *const Tuid,
            obj: *mut *mut c_void,
        ) -> TResult,
        pub(crate) add_ref: unsafe extern "system" fn(this: *mut FUnknown) -> u32,
        pub(crate) release: unsafe extern "system" fn(this: *mut FUnknown) -> u32,
    }

    #[repr(C)]
    pub(crate) struct FUnknown {
        pub(crate) vtbl: *const FUnknownVtbl,
    }

    #[repr(C)]
    pub(crate) struct IHostApplicationVtbl {
        pub(crate) base: FUnknownVtbl,
        pub(crate) get_name: unsafe extern "system" fn(
            this: *mut IHostApplication,
            name: *mut [u16; 128],
        ) -> TResult,
        pub(crate) create_instance: unsafe extern "system" fn(
            this: *mut IHostApplication,
            cid: *mut Tuid,
            iid: *mut Tuid,
            obj: *mut *mut c_void,
        ) -> TResult,
    }

    #[repr(C)]
    pub(crate) struct IHostApplication {
        pub(crate) vtbl: *const IHostApplicationVtbl,
    }

    #[repr(C)]
    pub(crate) struct IPluginFactoryVtbl {
        pub(crate) base: FUnknownVtbl,
        pub(crate) get_factory_info:
            unsafe extern "system" fn(this: *mut IPluginFactory, info: *mut c_void) -> TResult,
        pub(crate) count_classes: unsafe extern "system" fn(this: *mut IPluginFactory) -> i32,
        pub(crate) get_class_info: unsafe extern "system" fn(
            this: *mut IPluginFactory,
            index: i32,
            info: *mut PClassInfo,
        ) -> TResult,
        pub(crate) create_instance: unsafe extern "system" fn(
            this: *mut IPluginFactory,
            cid: FidString,
            iid: FidString,
            obj: *mut *mut c_void,
        ) -> TResult,
    }

    #[repr(C)]
    pub(crate) struct IPluginFactory {
        pub(crate) vtbl: *const IPluginFactoryVtbl,
    }

    #[repr(C)]
    pub(crate) struct IPluginBaseVtbl {
        pub(crate) base: FUnknownVtbl,
        pub(crate) initialize:
            unsafe extern "system" fn(this: *mut IPluginBase, context: *mut FUnknown) -> TResult,
        pub(crate) terminate: unsafe extern "system" fn(this: *mut IPluginBase) -> TResult,
    }

    #[repr(C)]
    pub(crate) struct IPluginBase {
        pub(crate) vtbl: *const IPluginBaseVtbl,
    }

    #[repr(C)]
    pub(crate) struct IEditControllerVtbl {
        pub(crate) base: IPluginBaseVtbl,
        pub(crate) set_component_state:
            unsafe extern "system" fn(this: *mut IEditController, state: *mut c_void) -> TResult,
        pub(crate) set_state:
            unsafe extern "system" fn(this: *mut IEditController, state: *mut c_void) -> TResult,
        pub(crate) get_state:
            unsafe extern "system" fn(this: *mut IEditController, state: *mut c_void) -> TResult,
        pub(crate) get_parameter_count:
            unsafe extern "system" fn(this: *mut IEditController) -> i32,
        pub(crate) get_parameter_info: unsafe extern "system" fn(
            this: *mut IEditController,
            param_index: i32,
            info: *mut c_void,
        ) -> TResult,
        pub(crate) get_param_string_by_value: unsafe extern "system" fn(
            this: *mut IEditController,
            id: u32,
            value_normalized: f64,
            string: *mut c_void,
        ) -> TResult,
        pub(crate) get_param_value_by_string: unsafe extern "system" fn(
            this: *mut IEditController,
            id: u32,
            string: *mut u16,
            value_normalized: *mut f64,
        ) -> TResult,
        pub(crate) normalized_param_to_plain:
            unsafe extern "system" fn(this: *mut IEditController, id: u32, value: f64) -> f64,
        pub(crate) plain_param_to_normalized:
            unsafe extern "system" fn(this: *mut IEditController, id: u32, plain: f64) -> f64,
        pub(crate) get_param_normalized:
            unsafe extern "system" fn(this: *mut IEditController, id: u32) -> f64,
        pub(crate) set_param_normalized:
            unsafe extern "system" fn(this: *mut IEditController, id: u32, value: f64) -> TResult,
        pub(crate) set_component_handler:
            unsafe extern "system" fn(this: *mut IEditController, handler: *mut c_void) -> TResult,
        pub(crate) create_view: unsafe extern "system" fn(
            this: *mut IEditController,
            name: FidString,
        ) -> *mut IPlugView,
    }

    #[repr(C)]
    pub(crate) struct IEditController {
        pub(crate) vtbl: *const IEditControllerVtbl,
    }

    #[repr(C)]
    pub(crate) struct IPlugFrameVtbl {
        pub(crate) base: FUnknownVtbl,
        pub(crate) resize_view: unsafe extern "system" fn(
            this: *mut IPlugFrame,
            view: *mut IPlugView,
            new_size: *mut ViewRect,
        ) -> TResult,
    }

    #[repr(C)]
    pub(crate) struct IPlugFrame {
        pub(crate) vtbl: *const IPlugFrameVtbl,
    }

    #[repr(C)]
    pub(crate) struct IPlugViewVtbl {
        pub(crate) base: FUnknownVtbl,
        pub(crate) is_platform_type_supported:
            unsafe extern "system" fn(this: *mut IPlugView, kind: FidString) -> TResult,
        pub(crate) attached: unsafe extern "system" fn(
            this: *mut IPlugView,
            parent: *mut c_void,
            kind: FidString,
        ) -> TResult,
        pub(crate) removed: unsafe extern "system" fn(this: *mut IPlugView) -> TResult,
        pub(crate) on_wheel:
            unsafe extern "system" fn(this: *mut IPlugView, distance: f32) -> TResult,
        pub(crate) on_key_down: unsafe extern "system" fn(
            this: *mut IPlugView,
            key: u16,
            key_code: i16,
            modifiers: i16,
        ) -> TResult,
        pub(crate) on_key_up: unsafe extern "system" fn(
            this: *mut IPlugView,
            key: u16,
            key_code: i16,
            modifiers: i16,
        ) -> TResult,
        pub(crate) get_size:
            unsafe extern "system" fn(this: *mut IPlugView, size: *mut ViewRect) -> TResult,
        pub(crate) on_size:
            unsafe extern "system" fn(this: *mut IPlugView, new_size: *mut ViewRect) -> TResult,
        pub(crate) on_focus:
            unsafe extern "system" fn(this: *mut IPlugView, state: TBool) -> TResult,
        pub(crate) set_frame:
            unsafe extern "system" fn(this: *mut IPlugView, frame: *mut IPlugFrame) -> TResult,
        pub(crate) can_resize: unsafe extern "system" fn(this: *mut IPlugView) -> TResult,
        pub(crate) check_size_constraint:
            unsafe extern "system" fn(this: *mut IPlugView, rect: *mut ViewRect) -> TResult,
    }

    #[repr(C)]
    pub(crate) struct IPlugView {
        pub(crate) vtbl: *const IPlugViewVtbl,
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    pub(crate) struct IEventHandlerVtbl {
        pub(crate) base: FUnknownVtbl,
        pub(crate) on_fd_is_set: unsafe extern "system" fn(this: *mut IEventHandler, fd: c_int),
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    pub(crate) struct IEventHandler {
        pub(crate) vtbl: *const IEventHandlerVtbl,
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    pub(crate) struct ITimerHandlerVtbl {
        pub(crate) base: FUnknownVtbl,
        pub(crate) on_timer: unsafe extern "system" fn(this: *mut ITimerHandler),
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    pub(crate) struct ITimerHandler {
        pub(crate) vtbl: *const ITimerHandlerVtbl,
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    pub(crate) struct IRunLoopVtbl {
        pub(crate) base: FUnknownVtbl,
        pub(crate) register_event_handler: unsafe extern "system" fn(
            this: *mut IRunLoop,
            handler: *mut IEventHandler,
            fd: c_int,
        ) -> TResult,
        pub(crate) unregister_event_handler:
            unsafe extern "system" fn(this: *mut IRunLoop, handler: *mut IEventHandler) -> TResult,
        pub(crate) register_timer: unsafe extern "system" fn(
            this: *mut IRunLoop,
            handler: *mut ITimerHandler,
            milliseconds: u64,
        ) -> TResult,
        pub(crate) unregister_timer:
            unsafe extern "system" fn(this: *mut IRunLoop, handler: *mut ITimerHandler) -> TResult,
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    pub(crate) struct IRunLoop {
        pub(crate) vtbl: *const IRunLoopVtbl,
    }

    pub(crate) type GetPluginFactoryFn = unsafe extern "system" fn() -> *mut IPluginFactory;
    pub(crate) type SnapshotFn = unsafe extern "C" fn(out_buf: *mut u8, cap: usize) -> usize;
    #[cfg(target_os = "windows")]
    pub(crate) type InitExitDllFn = unsafe extern "system" fn() -> bool;
    #[cfg(target_os = "linux")]
    pub(crate) type ModuleEntryFn = unsafe extern "system" fn(shared_lib: *mut c_void) -> bool;
    #[cfg(target_os = "linux")]
    pub(crate) type ModuleExitFn = unsafe extern "system" fn() -> bool;
}

// =============================================================================
// Host COM Objects: IHostApplication + IPlugFrame (+ Linux IRunLoop)
// =============================================================================

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod host_com {
    use std::ffi::c_void;
    use std::ptr::null_mut;
    #[cfg(target_os = "linux")]
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};
    #[cfg(target_os = "linux")]
    use std::time::{Duration, Instant};

    use super::vst3_abi::*;

    #[repr(C)]
    pub(crate) struct HostApplication {
        #[allow(dead_code)]
        vtbl: *const IHostApplicationVtbl,
        refs: AtomicU32,
    }

    static HOST_APP_VTBL: IHostApplicationVtbl = IHostApplicationVtbl {
        base: FUnknownVtbl {
            query_interface: host_app_qi,
            add_ref: host_app_add_ref,
            release: host_app_release,
        },
        get_name: host_app_get_name,
        create_instance: host_app_create_instance,
    };

    unsafe extern "system" fn host_app_qi(
        this: *mut FUnknown,
        iid: *const Tuid,
        obj: *mut *mut c_void,
    ) -> TResult {
        if iid.is_null() || obj.is_null() {
            return K_NO_INTERFACE;
        }
        // SAFETY: `iid` and `obj` are non-null COM out-parameters for this call.
        let want = unsafe { *iid };
        if want == IID_FUNKNOWN || want == IID_IHOST_APPLICATION {
            unsafe {
                host_app_add_ref(this);
                *obj = this.cast();
            }
            K_RESULT_OK
        } else {
            unsafe { *obj = null_mut() };
            K_NO_INTERFACE
        }
    }

    unsafe extern "system" fn host_app_add_ref(this: *mut FUnknown) -> u32 {
        // SAFETY: `this` points to a live `HostApplication` allocated via `Box::into_raw`.
        let app = unsafe { &*(this.cast::<HostApplication>()) };
        app.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn host_app_release(this: *mut FUnknown) -> u32 {
        // SAFETY: `this` points to a live `HostApplication`; drop when refcount reaches zero.
        let app = unsafe { &*(this.cast::<HostApplication>()) };
        let prev = app.refs.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            unsafe {
                drop(Box::from_raw(this.cast::<HostApplication>()));
            }
            0
        } else {
            prev - 1
        }
    }

    unsafe extern "system" fn host_app_get_name(
        _this: *mut IHostApplication,
        name: *mut [u16; 128],
    ) -> TResult {
        if let Some(dst) = unsafe { name.as_mut() } {
            dst.fill(0);
            for (slot, ch) in dst.iter_mut().zip("MORF HostContract".encode_utf16()) {
                *slot = ch;
            }
            K_RESULT_OK
        } else {
            K_RESULT_FALSE
        }
    }

    unsafe extern "system" fn host_app_create_instance(
        _this: *mut IHostApplication,
        _cid: *mut Tuid,
        _iid: *mut Tuid,
        obj: *mut *mut c_void,
    ) -> TResult {
        if !obj.is_null() {
            unsafe { *obj = null_mut() };
        }
        K_NOT_IMPLEMENTED
    }

    impl HostApplication {
        pub(crate) fn new_raw() -> *mut FUnknown {
            Box::into_raw(Box::new(Self {
                vtbl: &HOST_APP_VTBL,
                refs: AtomicU32::new(1),
            }))
            .cast()
        }
    }

    #[cfg(target_os = "linux")]
    struct RegisteredFd {
        handler: *mut IEventHandler,
        fd: std::ffi::c_int,
    }

    #[cfg(target_os = "linux")]
    struct RegisteredTimer {
        handler: *mut ITimerHandler,
        interval: Duration,
        last_fired: Instant,
    }

    #[repr(C)]
    pub(crate) struct HostPlugFrame {
        plug_frame_vtbl: *const IPlugFrameVtbl,
        #[cfg(target_os = "linux")]
        run_loop_vtbl: *const IRunLoopVtbl,
        refs: AtomicU32,
        resize_count: AtomicU32,
        #[cfg(target_os = "linux")]
        fds: Mutex<Vec<RegisteredFd>>,
        #[cfg(target_os = "linux")]
        timers: Mutex<Vec<RegisteredTimer>>,
    }

    static PLUG_FRAME_VTBL: IPlugFrameVtbl = IPlugFrameVtbl {
        base: FUnknownVtbl {
            query_interface: plug_frame_qi,
            add_ref: plug_frame_add_ref,
            release: plug_frame_release,
        },
        resize_view: plug_frame_resize_view,
    };

    #[cfg(target_os = "linux")]
    static RUN_LOOP_VTBL: IRunLoopVtbl = IRunLoopVtbl {
        base: FUnknownVtbl {
            query_interface: run_loop_qi,
            add_ref: run_loop_add_ref,
            release: run_loop_release,
        },
        register_event_handler: run_loop_register_fd,
        unregister_event_handler: run_loop_unregister_fd,
        register_timer: run_loop_register_timer,
        unregister_timer: run_loop_unregister_timer,
    };

    #[cfg(target_os = "linux")]
    unsafe fn frame_from_run_loop(this: *mut IRunLoop) -> *mut HostPlugFrame {
        let offset = std::mem::offset_of!(HostPlugFrame, run_loop_vtbl);
        // SAFETY: `this` points to the `run_loop_vtbl` field inside a live `HostPlugFrame`.
        unsafe { this.cast::<u8>().sub(offset).cast::<HostPlugFrame>() }
    }

    unsafe extern "system" fn plug_frame_qi(
        this: *mut FUnknown,
        iid: *const Tuid,
        obj: *mut *mut c_void,
    ) -> TResult {
        if iid.is_null() || obj.is_null() {
            return K_NO_INTERFACE;
        }
        let want = unsafe { *iid };
        if want == IID_FUNKNOWN || want == IID_IPLUG_FRAME {
            unsafe {
                plug_frame_add_ref(this);
                *obj = this.cast();
            }
            return K_RESULT_OK;
        }
        #[cfg(target_os = "linux")]
        if want == IID_IRUN_LOOP {
            let offset = std::mem::offset_of!(HostPlugFrame, run_loop_vtbl);
            unsafe {
                plug_frame_add_ref(this);
                *obj = this.cast::<u8>().add(offset).cast();
            }
            return K_RESULT_OK;
        }
        unsafe { *obj = null_mut() };
        K_NO_INTERFACE
    }

    unsafe extern "system" fn plug_frame_add_ref(this: *mut FUnknown) -> u32 {
        let frame = unsafe { &*(this.cast::<HostPlugFrame>()) };
        frame.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn plug_frame_release(this: *mut FUnknown) -> u32 {
        let frame = unsafe { &*(this.cast::<HostPlugFrame>()) };
        let prev = frame.refs.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            #[cfg(target_os = "linux")]
            {
                let leftover_fds =
                    std::mem::take(&mut *frame.fds.lock().unwrap_or_else(|e| e.into_inner()));
                for entry in leftover_fds {
                    if !entry.handler.is_null() {
                        unsafe {
                            let unk = entry.handler.cast::<FUnknown>();
                            ((*(*unk).vtbl).release)(unk);
                        }
                    }
                }
                let leftover_timers =
                    std::mem::take(&mut *frame.timers.lock().unwrap_or_else(|e| e.into_inner()));
                for entry in leftover_timers {
                    if !entry.handler.is_null() {
                        unsafe {
                            let unk = entry.handler.cast::<FUnknown>();
                            ((*(*unk).vtbl).release)(unk);
                        }
                    }
                }
            }
            unsafe {
                drop(Box::from_raw(this.cast::<HostPlugFrame>()));
            }
            0
        } else {
            prev - 1
        }
    }

    unsafe extern "system" fn plug_frame_resize_view(
        this: *mut IPlugFrame,
        _view: *mut IPlugView,
        _new_size: *mut ViewRect,
    ) -> TResult {
        let frame = unsafe { &*(this.cast::<HostPlugFrame>()) };
        frame.resize_count.fetch_add(1, Ordering::Relaxed);
        K_RESULT_OK
    }

    #[cfg(target_os = "linux")]
    unsafe extern "system" fn run_loop_qi(
        this: *mut FUnknown,
        iid: *const Tuid,
        obj: *mut *mut c_void,
    ) -> TResult {
        let base = unsafe { frame_from_run_loop(this.cast()) };
        unsafe { plug_frame_qi(base.cast(), iid, obj) }
    }

    #[cfg(target_os = "linux")]
    unsafe extern "system" fn run_loop_add_ref(this: *mut FUnknown) -> u32 {
        let base = unsafe { frame_from_run_loop(this.cast()) };
        unsafe { plug_frame_add_ref(base.cast()) }
    }

    #[cfg(target_os = "linux")]
    unsafe extern "system" fn run_loop_release(this: *mut FUnknown) -> u32 {
        let base = unsafe { frame_from_run_loop(this.cast()) };
        unsafe { plug_frame_release(base.cast()) }
    }

    #[cfg(target_os = "linux")]
    unsafe extern "system" fn run_loop_register_fd(
        this: *mut IRunLoop,
        handler: *mut IEventHandler,
        fd: std::ffi::c_int,
    ) -> TResult {
        if handler.is_null() || fd < 0 {
            return K_RESULT_FALSE;
        }
        let frame = unsafe { &*frame_from_run_loop(this) };
        unsafe {
            let unk = handler.cast::<FUnknown>();
            ((*(*unk).vtbl).add_ref)(unk);
        }
        frame
            .fds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(RegisteredFd { handler, fd });
        K_RESULT_OK
    }

    #[cfg(target_os = "linux")]
    unsafe extern "system" fn run_loop_unregister_fd(
        this: *mut IRunLoop,
        handler: *mut IEventHandler,
    ) -> TResult {
        let frame = unsafe { &*frame_from_run_loop(this) };
        let removed = {
            let mut list = frame.fds.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            let mut idx = 0;
            while idx < list.len() {
                if list[idx].handler == handler {
                    out.push(list.remove(idx));
                } else {
                    idx += 1;
                }
            }
            out
        };
        for entry in removed {
            unsafe {
                let unk = entry.handler.cast::<FUnknown>();
                ((*(*unk).vtbl).release)(unk);
            }
        }
        K_RESULT_OK
    }

    #[cfg(target_os = "linux")]
    unsafe extern "system" fn run_loop_register_timer(
        this: *mut IRunLoop,
        handler: *mut ITimerHandler,
        milliseconds: u64,
    ) -> TResult {
        if handler.is_null() {
            return K_RESULT_FALSE;
        }
        let frame = unsafe { &*frame_from_run_loop(this) };
        unsafe {
            let unk = handler.cast::<FUnknown>();
            ((*(*unk).vtbl).add_ref)(unk);
        }
        let interval = Duration::from_millis(milliseconds.max(1));
        frame
            .timers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(RegisteredTimer {
                handler,
                interval,
                last_fired: Instant::now() - interval,
            });
        K_RESULT_OK
    }

    #[cfg(target_os = "linux")]
    unsafe extern "system" fn run_loop_unregister_timer(
        this: *mut IRunLoop,
        handler: *mut ITimerHandler,
    ) -> TResult {
        let frame = unsafe { &*frame_from_run_loop(this) };
        let removed = {
            let mut list = frame.timers.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            let mut idx = 0;
            while idx < list.len() {
                if list[idx].handler == handler {
                    out.push(list.remove(idx));
                } else {
                    idx += 1;
                }
            }
            out
        };
        for entry in removed {
            unsafe {
                let unk = entry.handler.cast::<FUnknown>();
                ((*(*unk).vtbl).release)(unk);
            }
        }
        K_RESULT_OK
    }

    impl HostPlugFrame {
        pub(crate) fn new_raw() -> *mut HostPlugFrame {
            Box::into_raw(Box::new(Self {
                plug_frame_vtbl: &PLUG_FRAME_VTBL,
                #[cfg(target_os = "linux")]
                run_loop_vtbl: &RUN_LOOP_VTBL,
                refs: AtomicU32::new(1),
                resize_count: AtomicU32::new(0),
                #[cfg(target_os = "linux")]
                fds: Mutex::new(Vec::new()),
                #[cfg(target_os = "linux")]
                timers: Mutex::new(Vec::new()),
            }))
        }

        pub(crate) fn as_plug_frame(this: *mut HostPlugFrame) -> *mut IPlugFrame {
            this.cast()
        }

        pub(crate) unsafe fn release(this: *mut HostPlugFrame) {
            unsafe {
                let _ = ((*(*this).plug_frame_vtbl).base.release)(this.cast());
            }
        }

        #[cfg(target_os = "linux")]
        pub(crate) unsafe fn pump_run_loop(this: *mut HostPlugFrame) -> usize {
            #[repr(C)]
            struct PollFd {
                fd: std::ffi::c_int,
                events: i16,
                revents: i16,
            }
            const POLLIN: i16 = 0x0001;
            unsafe extern "C" {
                fn poll(
                    fds: *mut PollFd,
                    nfds: std::ffi::c_ulong,
                    timeout: std::ffi::c_int,
                ) -> std::ffi::c_int;
            }

            let frame = unsafe { &*this };
            // Snapshot and retain handlers outside locks so re-entrant unregistration is safe.
            let fd_snapshot: Vec<(*mut IEventHandler, std::ffi::c_int)> = {
                let list = frame.fds.lock().unwrap_or_else(|e| e.into_inner());
                list.iter()
                    .map(|e| {
                        unsafe {
                            let unk = e.handler.cast::<FUnknown>();
                            ((*(*unk).vtbl).add_ref)(unk);
                        }
                        (e.handler, e.fd)
                    })
                    .collect()
            };
            for (handler, fd) in fd_snapshot {
                let mut pfd = PollFd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                };
                let ready = unsafe { poll(&mut pfd, 1, 0) > 0 && (pfd.revents & POLLIN) != 0 };
                if ready {
                    unsafe { ((*(*handler).vtbl).on_fd_is_set)(handler, fd) };
                }
                unsafe {
                    let unk = handler.cast::<FUnknown>();
                    ((*(*unk).vtbl).release)(unk);
                }
            }

            let now = Instant::now();
            let due_timers: Vec<*mut ITimerHandler> = {
                let mut list = frame.timers.lock().unwrap_or_else(|e| e.into_inner());
                let mut due = Vec::new();
                for entry in list.iter_mut() {
                    if now.duration_since(entry.last_fired) >= entry.interval {
                        entry.last_fired = now;
                        unsafe {
                            let unk = entry.handler.cast::<FUnknown>();
                            ((*(*unk).vtbl).add_ref)(unk);
                        }
                        due.push(entry.handler);
                    }
                }
                due
            };
            let timers_fired = due_timers.len();
            for handler in due_timers {
                unsafe {
                    ((*(*handler).vtbl).on_timer)(handler);
                    let unk = handler.cast::<FUnknown>();
                    ((*(*unk).vtbl).release)(unk);
                }
            }
            timers_fired
        }
    }
}

// =============================================================================
// Bundle Path Resolution & Shared Watchdog / Contract Runner
// =============================================================================

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn resolve_vst3_binary_path(bundle_or_lib: &Path) -> PathBuf {
    if bundle_or_lib.is_file() {
        return bundle_or_lib.to_path_buf();
    }
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    #[cfg(target_os = "windows")]
    let candidates = [
        bundle_or_lib
            .join("Contents")
            .join(format!("{arch}-win"))
            .join("MORF Metaplugin.vst3"),
        bundle_or_lib
            .join("Contents")
            .join("x86_64-win")
            .join("MORF Metaplugin.vst3"),
    ];
    #[cfg(target_os = "linux")]
    let candidates = [
        bundle_or_lib
            .join("Contents")
            .join(format!("{arch}-linux"))
            .join("MORF Metaplugin.so"),
        bundle_or_lib
            .join("Contents")
            .join("x86_64-linux")
            .join("MORF Metaplugin.so"),
    ];
    for c in &candidates {
        if c.is_file() {
            return c.clone();
        }
    }
    panic!(
        "could not locate compiled VST3 binary inside {} (checked: {:?})",
        bundle_or_lib.display(),
        candidates
    );
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[derive(Debug, Clone, Copy)]
struct PixelReadbackStats {
    method: &'static str,
    width: u32,
    height: u32,
    sampled_total: usize,
    sampled_non_black: usize,
    right_edge_total: usize,
    right_edge_non_black: usize,
    bottom_edge_total: usize,
    bottom_edge_non_black: usize,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn sample_pixels(
    method: &'static str,
    width: u32,
    height: u32,
    mut is_non_black: impl FnMut(u32, u32) -> bool,
) -> PixelReadbackStats {
    let mut sampled_total = 0usize;
    let mut sampled_non_black = 0usize;
    let step_x = (width / 16).max(1);
    let step_y = (height / 12).max(1);
    let mut y = step_y / 2;
    while y < height {
        let mut x = step_x / 2;
        while x < width {
            sampled_total += 1;
            if is_non_black(x, y) {
                sampled_non_black += 1;
            }
            x += step_x;
        }
        y += step_y;
    }

    let mut right_edge_total = 0usize;
    let mut right_edge_non_black = 0usize;
    let rx = width.saturating_sub(4);
    let mut ey = 8;
    while ey < height.saturating_sub(8) {
        right_edge_total += 1;
        if is_non_black(rx, ey) {
            right_edge_non_black += 1;
        }
        ey += (height / 16).max(1);
    }

    let mut bottom_edge_total = 0usize;
    let mut bottom_edge_non_black = 0usize;
    let by = height.saturating_sub(4);
    let mut ex = 8;
    while ex < width.saturating_sub(8) {
        bottom_edge_total += 1;
        if is_non_black(ex, by) {
            bottom_edge_non_black += 1;
        }
        ex += (width / 16).max(1);
    }

    PixelReadbackStats {
        method,
        width,
        height,
        sampled_total,
        sampled_non_black,
        right_edge_total,
        right_edge_non_black,
        bottom_edge_total,
        bottom_edge_non_black,
    }
}

/// Computes `(host_heartbeat_ticks, max_gap_ms, run_loop_timer_ticks)` strictly from
/// `host_heartbeat_times`, never allowing `run_loop_timer_times` to mask host UI starvation.
fn summarize_host_heartbeats(
    start: Instant,
    end: Instant,
    host_heartbeat_times: &[Instant],
    run_loop_timer_times: &[Instant],
) -> (usize, u64, usize) {
    let max_gap_ms = if host_heartbeat_times.is_empty() {
        end.saturating_duration_since(start).as_millis() as u64
    } else {
        let mut gap = 0u64;
        let mut prev = start;
        for t in host_heartbeat_times {
            gap = gap.max(t.saturating_duration_since(prev).as_millis() as u64);
            prev = *t;
        }
        gap.max(end.saturating_duration_since(prev).as_millis() as u64)
    };
    (
        host_heartbeat_times.len(),
        max_gap_ms,
        run_loop_timer_times.len(),
    )
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
struct LivenessReport {
    ticks: usize,
    max_gap_ms: u64,
    paint_count: Option<usize>,
    run_loop_timers: usize,
    run_loop_timer_ticks: usize,
    frames_built_delta: u64,
    frames_presented_delta: u64,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
struct WatchdogGuard {
    stop: Arc<AtomicBool>,
    heartbeat_ms: Arc<AtomicU64>,
    start: Instant,
    handle: Option<thread::JoinHandle<()>>,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl WatchdogGuard {
    fn start(max_block_ms: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let heartbeat_ms = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let stop_bg = Arc::clone(&stop);
        let hb_bg = Arc::clone(&heartbeat_ms);
        let handle = thread::Builder::new()
            .name("host-contract-watchdog".to_owned())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(50));
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let now_ms = start.elapsed().as_millis() as u64;
                    let last_ms = hb_bg.load(Ordering::Acquire);
                    let stalled = now_ms.saturating_sub(last_ms);
                    if stalled > max_block_ms {
                        eprintln!(
                            "[host_contract] FATAL WATCHDOG ABORT: host main UI thread blocked for {stalled} ms (> {max_block_ms} ms)!"
                        );
                        std::process::abort();
                    }
                }
            })
            .expect("spawn watchdog thread");
        Self {
            stop,
            heartbeat_ms,
            start,
            handle: Some(handle),
        }
    }

    fn beat(&self) {
        let now_ms = self.start.elapsed().as_millis() as u64;
        self.heartbeat_ms.store(now_ms, Ordering::Release);
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl Drop for WatchdogGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
trait NativeVst3Host {
    fn platform_tag(&self) -> &'static str;
    fn read_snapshot(&self) -> Option<ParsedSnapshot>;
    fn pump_once(&mut self);
    fn wait_until(&mut self, timeout: Duration, mut pred: impl FnMut(&mut Self) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.pump_once();
            if pred(self) {
                return true;
            }
            thread::sleep(Duration::from_millis(8));
        }
        self.pump_once();
        pred(self)
    }
    fn set_os_clipboard(&mut self, text: &str);
    fn click_logical(&mut self, lx: f32, ly: f32);
    fn send_vst3_key_down(&mut self, key: u16, key_code: i16, modifiers: i16) -> vst3_abi::TResult;
    fn send_vst3_key_up(&mut self, key: u16, key_code: i16, modifiers: i16) -> vst3_abi::TResult;
    fn send_win32_wm_paste(&mut self) -> bool {
        false
    }
    fn measure_host_liveness(
        &mut self,
        duration: Duration,
        watchdog: &WatchdogGuard,
    ) -> LivenessReport;
    fn resize_and_check(&mut self, target_w: u32, target_h: u32) -> (u32, u32);
    fn readback_pixels(&mut self, w: u32, h: u32) -> Result<PixelReadbackStats, String>;
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn focus_note_input<H: NativeVst3Host>(host: &mut H) -> ParsedSnapshot {
    let snap = host
        .read_snapshot()
        .expect("contract snapshot must be available after initial render");
    if snap.focus_is_text && snap.focused == "note_input" {
        return snap;
    }
    assert!(
        snap.note_cx > 0.0 && snap.note_cy > 0.0,
        "note_input widget rect not laid out (cx={}, cy={})",
        snap.note_cx,
        snap.note_cy
    );
    host.click_logical(snap.note_cx, snap.note_cy);
    let ok = host.wait_until(Duration::from_secs(5), |h| {
        h.read_snapshot()
            .is_some_and(|s| s.focus_is_text && s.focused == "note_input")
    });
    let latest = host.read_snapshot().unwrap_or_default();
    assert!(
        ok,
        "[{}] clicking note_input at ({:.1}, {:.1}) did not acquire text focus (focused={:?}, focus_is_text={}, built={}, presented={})",
        host.platform_tag(),
        snap.note_cx,
        snap.note_cy,
        latest.focused,
        latest.focus_is_text,
        latest.frames_built,
        latest.frames_presented
    );
    latest
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn execute_all_contracts<H: NativeVst3Host>(
    host: &mut H,
    manifest: &[ContractCase],
    require_gate: bool,
) -> BTreeSet<String> {
    let plat = host.platform_tag();
    let mut executed = BTreeSet::new();

    // Wait for initial compiled-bundle frame and laid-out contract widget centers.
    let initial_ready = host.wait_until(Duration::from_secs(20), |h| {
        h.read_snapshot().is_some_and(|s| {
            s.frames_built >= 1 && s.frames_presented >= 1 && s.note_cx > 0.0 && s.knob_cx > 0.0
        })
    });
    let initial = host.read_snapshot().unwrap_or_default();
    assert!(
        initial_ready,
        "[{plat}] compiled VST3 bundle did not publish initial layout snapshot within 20 s ({initial:?})"
    );
    println!(
        "[host_contract] [{plat}] compiled VST3 ready: built={}, presented={}, viewport={}x{}, note=({:.1},{:.1}), knob=({:.1},{:.1})",
        initial.frames_built,
        initial.frames_presented,
        initial.viewport_w,
        initial.viewport_h,
        initial.note_cx,
        initial.note_cy,
        initial.knob_cx,
        initial.knob_cy
    );

    // -------------------------------------------------------------------------
    // KEY-001: Ableton Live 10/11 Windows VST3 paste `onKeyDown(0x16, 0, kCommandKey)`
    // -------------------------------------------------------------------------
    {
        focus_note_input(host);
        let token = "TOKEN_KEY001_0X16";
        host.set_os_clipboard(token);
        let res = host.send_vst3_key_down(0x0016, 0, vst3_abi::K_COMMAND_KEY);
        let _ = host.send_vst3_key_up(0x0016, 0, vst3_abi::K_COMMAND_KEY);
        assert_eq!(
            res,
            vst3_abi::K_RESULT_OK,
            "[{plat}] KEY-001: IPlugView::onKeyDown(0x16, 0, kCommandKey) must return kResultOk (got {res})"
        );
        let pasted = host.wait_until(Duration::from_secs(5), |h| {
            h.read_snapshot()
                .is_some_and(|s| s.note_text.contains(token))
        });
        let after = host.read_snapshot().unwrap_or_default();
        assert!(
            pasted,
            "[{plat}] KEY-001: expected note_text to contain {token:?}, got {:?}",
            after.note_text
        );
        executed.insert("KEY-001".to_owned());
        println!("[host_contract] PASS [{plat}] KEY-001 (0x16 + kCommandKey paste)");
    }

    // -------------------------------------------------------------------------
    // KEY-002: Standard `onKeyDown('v', 0, kCommandKey)` paste
    // -------------------------------------------------------------------------
    {
        focus_note_input(host);
        let token = "TOKEN_KEY002_LOWER_V";
        host.set_os_clipboard(token);
        let res = host.send_vst3_key_down(u16::from(b'v'), 0, vst3_abi::K_COMMAND_KEY);
        let _ = host.send_vst3_key_up(u16::from(b'v'), 0, vst3_abi::K_COMMAND_KEY);
        assert_eq!(
            res,
            vst3_abi::K_RESULT_OK,
            "[{plat}] KEY-002: IPlugView::onKeyDown('v', 0, kCommandKey) must return kResultOk (got {res})"
        );
        let pasted = host.wait_until(Duration::from_secs(5), |h| {
            h.read_snapshot()
                .is_some_and(|s| s.note_text.contains(token))
        });
        let after = host.read_snapshot().unwrap_or_default();
        assert!(
            pasted,
            "[{plat}] KEY-002: expected note_text to contain {token:?}, got {:?}",
            after.note_text
        );
        executed.insert("KEY-002".to_owned());
        println!("[host_contract] PASS [{plat}] KEY-002 ('v' + kCommandKey paste)");
    }

    // -------------------------------------------------------------------------
    // KEY-003: CUA `Shift+Insert` via `onKeyDown(0, KEY_INSERT, kShiftKey)`
    // -------------------------------------------------------------------------
    {
        focus_note_input(host);
        let token = "TOKEN_KEY003_SHIFT_INS";
        host.set_os_clipboard(token);
        let res = host.send_vst3_key_down(0, vst3_abi::KEY_INSERT, vst3_abi::K_SHIFT_KEY);
        let _ = host.send_vst3_key_up(0, vst3_abi::KEY_INSERT, vst3_abi::K_SHIFT_KEY);
        assert_eq!(
            res,
            vst3_abi::K_RESULT_OK,
            "[{plat}] KEY-003: IPlugView::onKeyDown(0, KEY_INSERT, kShiftKey) must return kResultOk (got {res})"
        );
        let pasted = host.wait_until(Duration::from_secs(5), |h| {
            h.read_snapshot()
                .is_some_and(|s| s.note_text.contains(token))
        });
        let after = host.read_snapshot().unwrap_or_default();
        assert!(
            pasted,
            "[{plat}] KEY-003: expected note_text to contain {token:?}, got {:?}",
            after.note_text
        );
        executed.insert("KEY-003".to_owned());
        println!("[host_contract] PASS [{plat}] KEY-003 (Shift+Insert paste)");
    }

    // -------------------------------------------------------------------------
    // KEY-004 (Windows): Win32 `WM_PASTE` (0x0302) sent to embedded child HWND
    // -------------------------------------------------------------------------
    if manifest
        .iter()
        .any(|c| c.id == "KEY-004" && c.applies_to(plat))
    {
        focus_note_input(host);
        let token = "TOKEN_KEY004_WM_PASTE";
        host.set_os_clipboard(token);
        assert!(
            host.send_win32_wm_paste(),
            "[{plat}] KEY-004: failed to dispatch WM_PASTE to embedded child HWND"
        );
        let pasted = host.wait_until(Duration::from_secs(5), |h| {
            h.read_snapshot()
                .is_some_and(|s| s.note_text.contains(token))
        });
        let after = host.read_snapshot().unwrap_or_default();
        assert!(
            pasted,
            "[{plat}] KEY-004: expected note_text to contain {token:?} after WM_PASTE, got {:?}",
            after.note_text
        );
        executed.insert("KEY-004".to_owned());
        println!("[host_contract] PASS [{plat}] KEY-004 (Win32 WM_PASTE)");
    }

    // -------------------------------------------------------------------------
    // KEY-005: Unfocused `Space` returns `kResultFalse` (does not steal DAW transport)
    // -------------------------------------------------------------------------
    {
        let snap = host.read_snapshot().unwrap_or_default();
        assert!(
            snap.knob_cx > 0.0 && snap.knob_cy > 0.0,
            "[{plat}] KEY-005: knob_gain center unavailable"
        );
        host.click_logical(snap.knob_cx, snap.knob_cy);
        let blurred = host.wait_until(Duration::from_secs(5), |h| {
            h.read_snapshot().is_some_and(|s| !s.focus_is_text)
        });
        assert!(
            blurred,
            "[{plat}] KEY-005: clicking knob_gain did not clear text focus"
        );
        let res = host.send_vst3_key_down(u16::from(b' '), vst3_abi::KEY_SPACE, 0);
        let _ = host.send_vst3_key_up(u16::from(b' '), vst3_abi::KEY_SPACE, 0);
        assert_eq!(
            res,
            vst3_abi::K_RESULT_FALSE,
            "[{plat}] KEY-005: unfocused Space must return kResultFalse so DAW transport runs (got {res})"
        );
        executed.insert("KEY-005".to_owned());
        println!("[host_contract] PASS [{plat}] KEY-005 (unfocused Space -> kResultFalse)");
    }

    // -------------------------------------------------------------------------
    // LIVE-001: Host UI-thread starvation & 2000 ms watchdog during continuous animation
    // -------------------------------------------------------------------------
    {
        let watchdog = WatchdogGuard::start(2000);
        let report = host.measure_host_liveness(Duration::from_millis(1600), &watchdog);
        drop(watchdog);
        println!(
            "[host_contract] [{plat}] LIVE-001 telemetry: host_ticks={}, max_gap_ms={}, paint_count={:?}, run_loop_timers={} ({} ticks), built_delta={}, presented_delta={}",
            report.ticks,
            report.max_gap_ms,
            report.paint_count,
            report.run_loop_timers,
            report.run_loop_timer_ticks,
            report.frames_built_delta,
            report.frames_presented_delta
        );
        assert!(
            report.ticks >= 10,
            "[{plat}] LIVE-001: host UI heartbeat delivered only {} ticks (< 10) in 1.6 s",
            report.ticks
        );
        assert!(
            report.max_gap_ms < 400,
            "[{plat}] LIVE-001: host UI heartbeat stalled for {} ms (>= 400 ms)",
            report.max_gap_ms
        );
        assert!(
            report.frames_presented_delta >= 5,
            "[{plat}] LIVE-001: compiled VST3 editor presented only {} frames (< 5; built={}) during 1.6 s continuous animation window",
            report.frames_presented_delta,
            report.frames_built_delta
        );
        if plat == "windows" {
            let paints = report.paint_count.unwrap_or(0);
            assert!(
                paints >= 5,
                "[{plat}] LIVE-001: host WM_PAINT starved (only {paints} paints delivered)"
            );
        }
        executed.insert("LIVE-001".to_owned());
        println!("[host_contract] PASS [{plat}] LIVE-001 (host UI liveness & watchdog)");
    }

    // -------------------------------------------------------------------------
    // RESIZE-001: Multi-step grow + shrink resize + pixel readback telemetry
    // -------------------------------------------------------------------------
    {
        let steps: [(u32, u32); 4] = [(880, 600), (960, 660), (640, 440), (800, 560)];
        for (target_w, target_h) in steps {
            let before_presented = host.read_snapshot().map_or(0, |s| s.frames_presented);
            let (cw, ch) = host.resize_and_check(target_w, target_h);
            let updated = host.wait_until(Duration::from_secs(10), |h| {
                h.read_snapshot().is_some_and(|s| {
                    (s.viewport_w - cw as f32).abs() <= 2.0
                        && (s.viewport_h - ch as f32).abs() <= 2.0
                        && s.frames_presented > before_presented
                })
            });
            let after = host.read_snapshot().unwrap_or_default();
            assert!(
                updated,
                "[{plat}] RESIZE-001: resize to {cw}x{ch} did not present a resized frame (viewport={:.1}x{:.1}, presented {} -> {}, built={})",
                after.viewport_w,
                after.viewport_h,
                before_presented,
                after.frames_presented,
                after.frames_built
            );
            // Pump briefly so the presented swapchain/surface reflects the newly sized frame.
            for _ in 0..4 {
                host.pump_once();
                thread::sleep(Duration::from_millis(16));
            }
            match host.readback_pixels(cw, ch) {
                Ok(px) => {
                    let ratio = if px.sampled_total > 0 {
                        (px.sampled_non_black as f64) / (px.sampled_total as f64)
                    } else {
                        0.0
                    };
                    println!(
                        "[host_contract] [{plat}] RESIZE-001 {cw}x{ch} readback ({}): non_black={}/{} ({:.1}%), right_edge={}/{}, bottom_edge={}/{}",
                        px.method,
                        px.sampled_non_black,
                        px.sampled_total,
                        ratio * 100.0,
                        px.right_edge_non_black,
                        px.right_edge_total,
                        px.bottom_edge_non_black,
                        px.bottom_edge_total
                    );
                    assert!(
                        px.sampled_non_black > 0,
                        "[{plat}] RESIZE-001: visible surface at {}x{} read back 100% pure black (#000000) via {}",
                        px.width,
                        px.height,
                        px.method
                    );
                    assert!(
                        px.right_edge_total > 0
                            && px.bottom_edge_total > 0
                            && px.right_edge_non_black * 4 >= px.right_edge_total * 3
                            && px.bottom_edge_non_black * 4 >= px.bottom_edge_total * 3,
                        "[{plat}] RESIZE-001: live-resize black strip detected at {}x{} via {} (right_edge={}/{}, bottom_edge={}/{}; require >=75% non-black)",
                        px.width,
                        px.height,
                        px.method,
                        px.right_edge_non_black,
                        px.right_edge_total,
                        px.bottom_edge_non_black,
                        px.bottom_edge_total
                    );
                }
                Err(reason) => {
                    assert!(
                        !require_gate,
                        "[{plat}] RESIZE-001: display surface readback failed at {cw}x{ch} while MORF_REQUIRE_HOST_CONTRACT=1: {reason}"
                    );
                    println!(
                        "[host_contract] [{plat}] RESIZE-001 {cw}x{ch}: display surface readback unavailable ({reason}); viewport + frame telemetry verified"
                    );
                }
            }
        }
        executed.insert("RESIZE-001".to_owned());
        println!("[host_contract] PASS [{plat}] RESIZE-001 (multi-step grow/shrink + readback)");
    }

    executed
}

// =============================================================================
// Linux X11 Compiled-Bundle Native VST3 Host
// =============================================================================

#[cfg(target_os = "linux")]
mod linux_host {
    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::host_com::{HostApplication, HostPlugFrame};
    use super::vst3_abi::*;
    use super::{
        LivenessReport, NativeVst3Host, ParsedSnapshot, PixelReadbackStats, WatchdogGuard,
        parse_snapshot_json, sample_pixels,
    };

    type DisplayPtr = *mut c_void;
    type Window = c_ulong;
    type Atom = c_ulong;
    type XErrorHandler = Option<unsafe extern "C" fn(DisplayPtr, *mut XErrorEvent) -> c_int>;

    const RTLD_NOW: c_int = 2;
    const RTLD_LOCAL: c_int = 0;

    const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
    const EXPOSURE_MASK: c_long = 1 << 15;
    const KEY_PRESS_MASK: c_long = 1 << 0;
    const KEY_RELEASE_MASK: c_long = 1 << 1;
    const BUTTON_PRESS_MASK: c_long = 1 << 2;
    const BUTTON_RELEASE_MASK: c_long = 1 << 3;
    const POINTER_MOTION_MASK: c_long = 1 << 6;
    const SUBSTRUCTURE_NOTIFY_MASK: c_long = 1 << 19;

    const BUTTON_PRESS: c_int = 4;
    const BUTTON_RELEASE: c_int = 5;
    const MOTION_NOTIFY: c_int = 6;
    const SELECTION_REQUEST: c_int = 30;
    const SELECTION_NOTIFY: c_int = 31;
    const CLIENT_MESSAGE: c_int = 33;
    const PROP_MODE_REPLACE: c_int = 0;
    const Z_PIXMAP: c_int = 2;
    const XA_ATOM: Atom = 4;
    const XA_STRING: Atom = 31;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XErrorEvent {
        ev_type: c_int,
        display: DisplayPtr,
        resourceid: c_ulong,
        serial: c_ulong,
        error_code: u8,
        request_code: u8,
        minor_code: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XButtonEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        window: Window,
        root: Window,
        subwindow: Window,
        time: c_ulong,
        x: c_int,
        y: c_int,
        x_root: c_int,
        y_root: c_int,
        state: c_uint,
        button: c_uint,
        same_screen: c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XMotionEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        window: Window,
        root: Window,
        subwindow: Window,
        time: c_ulong,
        x: c_int,
        y: c_int,
        x_root: c_int,
        y_root: c_int,
        state: c_uint,
        is_hint: c_char,
        same_screen: c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XSelectionRequestEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        owner: Window,
        requestor: Window,
        selection: Atom,
        target: Atom,
        property: Atom,
        time: c_ulong,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XSelectionEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        requestor: Window,
        selection: Atom,
        target: Atom,
        property: Atom,
        time: c_ulong,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XClientMessageEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        window: Window,
        message_type: Atom,
        format: c_int,
        data: [c_long; 5],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union XEvent {
        ev_type: c_int,
        button: XButtonEvent,
        motion: XMotionEvent,
        selection_request: XSelectionRequestEvent,
        selection: XSelectionEvent,
        client_message: XClientMessageEvent,
        pad: [c_long; 24],
    }

    #[repr(C)]
    struct XImageFuncs {
        create_image: *const c_void,
        destroy_image: Option<unsafe extern "C" fn(*mut XImage) -> c_int>,
        get_pixel: Option<unsafe extern "C" fn(*mut XImage, c_int, c_int) -> c_ulong>,
        put_pixel: *const c_void,
        sub_image: *const c_void,
        add_pixel: *const c_void,
    }

    #[repr(C)]
    struct XImage {
        width: c_int,
        height: c_int,
        xoffset: c_int,
        format: c_int,
        data: *mut c_char,
        byte_order: c_int,
        bitmap_unit: c_int,
        bitmap_bit_order: c_int,
        bitmap_pad: c_int,
        depth: c_int,
        bytes_per_line: c_int,
        bits_per_pixel: c_int,
        red_mask: c_ulong,
        green_mask: c_ulong,
        blue_mask: c_ulong,
        obdata: *mut c_char,
        f: XImageFuncs,
    }

    static LAST_X_ERROR: AtomicU8 = AtomicU8::new(0);

    unsafe extern "C" fn capture_x_error(_dpy: DisplayPtr, ev: *mut XErrorEvent) -> c_int {
        if !ev.is_null() {
            LAST_X_ERROR.store(unsafe { (*ev).error_code }, Ordering::Release);
        }
        0
    }

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    #[link(name = "X11")]
    unsafe extern "C" {
        fn XInitThreads() -> c_int;
        fn XOpenDisplay(display_name: *const c_char) -> DisplayPtr;
        fn XCloseDisplay(display: DisplayPtr) -> c_int;
        fn XDefaultScreen(display: DisplayPtr) -> c_int;
        fn XRootWindow(display: DisplayPtr, screen: c_int) -> Window;
        fn XCreateSimpleWindow(
            display: DisplayPtr,
            parent: Window,
            x: c_int,
            y: c_int,
            width: c_uint,
            height: c_uint,
            border_width: c_uint,
            border: c_ulong,
            background: c_ulong,
        ) -> Window;
        fn XSelectInput(display: DisplayPtr, w: Window, event_mask: c_long) -> c_int;
        fn XMapRaised(display: DisplayPtr, w: Window) -> c_int;
        fn XDestroyWindow(display: DisplayPtr, w: Window) -> c_int;
        fn XResizeWindow(display: DisplayPtr, w: Window, width: c_uint, height: c_uint) -> c_int;
        fn XQueryTree(
            display: DisplayPtr,
            w: Window,
            root_return: *mut Window,
            parent_return: *mut Window,
            children_return: *mut *mut Window,
            nchildren_return: *mut c_uint,
        ) -> c_int;
        fn XFree(data: *mut c_void) -> c_int;
        fn XPending(display: DisplayPtr) -> c_int;
        fn XNextEvent(display: DisplayPtr, event_return: *mut XEvent) -> c_int;
        fn XSendEvent(
            display: DisplayPtr,
            w: Window,
            propagate: c_int,
            event_mask: c_long,
            event_send: *mut XEvent,
        ) -> c_int;
        fn XFlush(display: DisplayPtr) -> c_int;
        fn XSync(display: DisplayPtr, discard: c_int) -> c_int;
        fn XInternAtom(
            display: DisplayPtr,
            atom_name: *const c_char,
            only_if_exists: c_int,
        ) -> Atom;
        fn XSetSelectionOwner(
            display: DisplayPtr,
            selection: Atom,
            owner: Window,
            time: c_ulong,
        ) -> c_int;
        fn XChangeProperty(
            display: DisplayPtr,
            w: Window,
            property: Atom,
            prop_type: Atom,
            format: c_int,
            mode: c_int,
            data: *const u8,
            nelements: c_int,
        ) -> c_int;
        fn XGetImage(
            display: DisplayPtr,
            d: Window,
            x: c_int,
            y: c_int,
            width: c_uint,
            height: c_uint,
            plane_mask: c_ulong,
            format: c_int,
        ) -> *mut XImage;
        fn XSetErrorHandler(handler: XErrorHandler) -> XErrorHandler;
    }

    /// Dedicated background X11 `CLIPBOARD` selection owner so synchronous `clipboard_get()`
    /// inside `IPlugView::onKeyDown` on the main thread receives real `SelectionNotify` replies
    /// without deadlocking.
    struct X11ClipboardOwner {
        text: Arc<Mutex<String>>,
        generation: Arc<AtomicU64>,
        acked_generation: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl X11ClipboardOwner {
        fn start() -> Self {
            let text = Arc::new(Mutex::new(String::new()));
            let generation = Arc::new(AtomicU64::new(0));
            let acked_generation = Arc::new(AtomicU64::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let ready = Arc::new(AtomicBool::new(false));

            let t_bg = Arc::clone(&text);
            let g_bg = Arc::clone(&generation);
            let ack_bg = Arc::clone(&acked_generation);
            let stop_bg = Arc::clone(&stop);
            let ready_bg = Arc::clone(&ready);

            let handle = thread::Builder::new()
                .name("x11-clipboard-owner".to_owned())
                .spawn(move || {
                    // SAFETY: Independent Xlib connection dedicated exclusively to this thread.
                    let dpy = unsafe { XOpenDisplay(null()) };
                    assert!(!dpy.is_null(), "clipboard owner XOpenDisplay failed");
                    let screen = unsafe { XDefaultScreen(dpy) };
                    let root = unsafe { XRootWindow(dpy, screen) };
                    let win = unsafe { XCreateSimpleWindow(dpy, root, 0, 0, 1, 1, 0, 0, 0) };
                    let atom_clipboard = unsafe { XInternAtom(dpy, c"CLIPBOARD".as_ptr(), 0) };
                    let atom_utf8 = unsafe { XInternAtom(dpy, c"UTF8_STRING".as_ptr(), 0) };
                    let atom_targets = unsafe { XInternAtom(dpy, c"TARGETS".as_ptr(), 0) };
                    unsafe { XSync(dpy, 0) };
                    ready_bg.store(true, Ordering::Release);

                    let mut last_gen = 0u64;
                    while !stop_bg.load(Ordering::Acquire) {
                        let cur_gen = g_bg.load(Ordering::Acquire);
                        if cur_gen != last_gen {
                            unsafe {
                                XSetSelectionOwner(dpy, atom_clipboard, win, 0);
                                XSync(dpy, 0);
                            }
                            last_gen = cur_gen;
                            ack_bg.store(cur_gen, Ordering::Release);
                        }
                        while unsafe { XPending(dpy) } > 0 {
                            let mut ev = XEvent { pad: [0; 24] };
                            unsafe { XNextEvent(dpy, &mut ev) };
                            if unsafe { ev.ev_type } == SELECTION_REQUEST {
                                let req = unsafe { ev.selection_request };
                                let reply_prop = if req.property == 0 {
                                    req.target
                                } else {
                                    req.property
                                };
                                let mut out_prop = 0;
                                if req.selection == atom_clipboard {
                                    if req.target == atom_targets {
                                        let supported = [atom_targets, atom_utf8, XA_STRING];
                                        unsafe {
                                            XChangeProperty(
                                                dpy,
                                                req.requestor,
                                                reply_prop,
                                                XA_ATOM,
                                                32,
                                                PROP_MODE_REPLACE,
                                                supported.as_ptr().cast(),
                                                supported.len() as c_int,
                                            );
                                        }
                                        out_prop = reply_prop;
                                    } else if req.target == atom_utf8 || req.target == XA_STRING {
                                        let payload =
                                            t_bg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                                        let bytes = payload.as_bytes();
                                        unsafe {
                                            XChangeProperty(
                                                dpy,
                                                req.requestor,
                                                reply_prop,
                                                req.target,
                                                8,
                                                PROP_MODE_REPLACE,
                                                bytes.as_ptr(),
                                                bytes.len() as c_int,
                                            );
                                        }
                                        out_prop = reply_prop;
                                    }
                                }
                                let mut notify = XEvent {
                                    selection: XSelectionEvent {
                                        ev_type: SELECTION_NOTIFY,
                                        serial: 0,
                                        send_event: 1,
                                        display: dpy,
                                        requestor: req.requestor,
                                        selection: req.selection,
                                        target: req.target,
                                        property: out_prop,
                                        time: req.time,
                                    },
                                };
                                unsafe {
                                    XSendEvent(dpy, req.requestor, 0, 0, &mut notify);
                                    XFlush(dpy);
                                }
                            }
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                    unsafe {
                        XDestroyWindow(dpy, win);
                        XCloseDisplay(dpy);
                    }
                })
                .expect("spawn X11 clipboard owner thread");

            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(
                ready.load(Ordering::Acquire),
                "X11 clipboard owner did not start"
            );

            Self {
                text,
                generation,
                acked_generation,
                stop,
                handle: Some(handle),
            }
        }

        fn set(&self, value: &str) {
            *self.text.lock().unwrap_or_else(|e| e.into_inner()) = value.to_owned();
            let next = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
            let deadline = Instant::now() + Duration::from_secs(2);
            while self.acked_generation.load(Ordering::Acquire) < next && Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(2));
            }
            assert!(
                self.acked_generation.load(Ordering::Acquire) >= next,
                "timed out waiting for X11 clipboard owner to claim CLIPBOARD selection"
            );
        }
    }

    impl Drop for X11ClipboardOwner {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    pub(crate) struct LinuxVst3Host {
        // Keep the loaded `.so` mapped until process exit (skip `dlclose` in `Drop`) so
        // background GPU driver threads spawned by the plugin cannot segfault on exit.
        _lib_handle: *mut c_void,
        module_exit: Option<ModuleExitFn>,
        snapshot_fn: SnapshotFn,
        host_app: *mut FUnknown,
        plug_frame: *mut HostPlugFrame,
        factory: *mut IPluginFactory,
        component: *mut IPluginBase,
        controller: *mut IEditController,
        view: *mut IPlugView,
        dpy: DisplayPtr,
        root: Window,
        parent: Window,
        child: Window,
        atom_heartbeat: Atom,
        clipboard: X11ClipboardOwner,
        prev_err_handler: XErrorHandler,
        event_time: c_ulong,
    }

    impl LinuxVst3Host {
        pub(crate) fn open(binary_path: &Path) -> Self {
            let c_path = CString::new(binary_path.as_os_str().as_bytes())
                .expect("valid UTF-8/Unix VST3 binary path");
            // SAFETY: Loading the compiled `.so` VST3 binary.
            let lib_handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
            if lib_handle.is_null() {
                let err = unsafe {
                    let p = dlerror();
                    if p.is_null() {
                        "unknown dlopen error".to_owned()
                    } else {
                        CStr::from_ptr(p).to_string_lossy().into_owned()
                    }
                };
                panic!("dlopen({}) failed: {err}", binary_path.display());
            }

            let resolve =
                |sym: &CStr| -> *mut c_void { unsafe { dlsym(lib_handle, sym.as_ptr()) } };
            let entry_ptr = resolve(c"ModuleEntry");
            if !entry_ptr.is_null() {
                let entry: ModuleEntryFn = unsafe { std::mem::transmute(entry_ptr) };
                assert!(
                    unsafe { entry(lib_handle) },
                    "VST3 ModuleEntry returned false"
                );
            }
            let exit_ptr = resolve(c"ModuleExit");
            let module_exit = (!exit_ptr.is_null())
                .then(|| unsafe { std::mem::transmute::<*mut c_void, ModuleExitFn>(exit_ptr) });

            let factory_sym = resolve(c"GetPluginFactory");
            assert!(!factory_sym.is_null(), "missing GetPluginFactory export");
            let get_factory: GetPluginFactoryFn = unsafe { std::mem::transmute(factory_sym) };

            let snap_sym = resolve(c"morf_metaplugin_contract_snapshot");
            assert!(
                !snap_sym.is_null(),
                "missing morf_metaplugin_contract_snapshot export"
            );
            let snapshot_fn: SnapshotFn = unsafe { std::mem::transmute(snap_sym) };

            let factory = unsafe { get_factory() };
            assert!(!factory.is_null(), "GetPluginFactory returned null");

            let count = unsafe { ((*(*factory).vtbl).count_classes)(factory) };
            assert!(count >= 1, "IPluginFactory reported {count} classes");

            let mut audio_cid = None;
            for idx in 0..count {
                let mut info = PClassInfo::default();
                let rc = unsafe { ((*(*factory).vtbl).get_class_info)(factory, idx, &mut info) };
                if rc == K_RESULT_OK {
                    let cat = unsafe { CStr::from_ptr(info.category.as_ptr()) }.to_string_lossy();
                    if cat.starts_with("Audio Module Class") {
                        audio_cid = Some(info.cid);
                        break;
                    }
                }
            }
            let cid = audio_cid.expect("VST3 factory did not expose an Audio Module Class");

            let mut comp_raw: *mut c_void = null_mut();
            let rc = unsafe {
                ((*(*factory).vtbl).create_instance)(
                    factory,
                    cid.as_ptr().cast(),
                    IID_ICOMPONENT.as_ptr().cast(),
                    &mut comp_raw,
                )
            };
            assert!(
                rc == K_RESULT_OK && !comp_raw.is_null(),
                "IPluginFactory::createInstance(IComponent) failed: rc={rc}"
            );
            let component = comp_raw.cast::<IPluginBase>();

            let host_app = HostApplication::new_raw();
            let rc = unsafe { ((*(*component).vtbl).initialize)(component, host_app) };
            assert_eq!(rc, K_RESULT_OK, "IComponent::initialize failed: rc={rc}");

            let mut ctrl_raw: *mut c_void = null_mut();
            let rc = unsafe {
                ((*(*component).vtbl).base.query_interface)(
                    component.cast(),
                    &IID_IEDIT_CONTROLLER,
                    &mut ctrl_raw,
                )
            };
            assert!(
                rc == K_RESULT_OK && !ctrl_raw.is_null(),
                "QueryInterface(IEditController) failed: rc={rc}"
            );
            let controller = ctrl_raw.cast::<IEditController>();

            let view =
                unsafe { ((*(*controller).vtbl).create_view)(controller, c"editor".as_ptr()) };
            assert!(
                !view.is_null(),
                "IEditController::createView(\"editor\") returned null"
            );

            let platform_str = c"X11EmbedWindowID".as_ptr();
            let supported =
                unsafe { ((*(*view).vtbl).is_platform_type_supported)(view, platform_str) };
            assert_eq!(
                supported, K_RESULT_OK,
                "IPlugView::isPlatformTypeSupported(X11EmbedWindowID) failed: rc={supported}"
            );

            unsafe {
                let _ = XInitThreads();
            }
            let prev_err_handler = unsafe { XSetErrorHandler(Some(capture_x_error)) };
            let dpy = unsafe { XOpenDisplay(null()) };
            assert!(
                !dpy.is_null(),
                "XOpenDisplay failed (ensure xvfb-run / DISPLAY is active)"
            );
            let screen = unsafe { XDefaultScreen(dpy) };
            let root = unsafe { XRootWindow(dpy, screen) };

            let mut initial_rect = ViewRect::default();
            let rc = unsafe { ((*(*view).vtbl).get_size)(view, &mut initial_rect) };
            assert_eq!(rc, K_RESULT_OK, "IPlugView::getSize failed: rc={rc}");
            let init_w = (initial_rect.right - initial_rect.left).max(1) as c_uint;
            let init_h = (initial_rect.bottom - initial_rect.top).max(1) as c_uint;

            let parent = unsafe { XCreateSimpleWindow(dpy, root, 0, 0, init_w, init_h, 0, 0, 0) };
            assert!(parent != 0, "XCreateSimpleWindow failed");
            unsafe {
                XSelectInput(
                    dpy,
                    parent,
                    STRUCTURE_NOTIFY_MASK
                        | EXPOSURE_MASK
                        | KEY_PRESS_MASK
                        | KEY_RELEASE_MASK
                        | SUBSTRUCTURE_NOTIFY_MASK,
                );
                XMapRaised(dpy, parent);
                XSync(dpy, 0);
            }

            let plug_frame = HostPlugFrame::new_raw();
            let rc = unsafe {
                ((*(*view).vtbl).set_frame)(view, HostPlugFrame::as_plug_frame(plug_frame))
            };
            assert_eq!(rc, K_RESULT_OK, "IPlugView::setFrame failed: rc={rc}");

            let rc =
                unsafe { ((*(*view).vtbl).attached)(view, parent as *mut c_void, platform_str) };
            assert_eq!(rc, K_RESULT_OK, "IPlugView::attached(X11) failed: rc={rc}");
            unsafe { XSync(dpy, 0) };

            let mut child = 0;
            let deadline = Instant::now() + Duration::from_secs(5);
            while child == 0 && Instant::now() < deadline {
                unsafe { HostPlugFrame::pump_run_loop(plug_frame) };
                let mut q_root = 0;
                let mut q_parent = 0;
                let mut children: *mut Window = null_mut();
                let mut nchildren = 0;
                if unsafe {
                    XQueryTree(
                        dpy,
                        parent,
                        &mut q_root,
                        &mut q_parent,
                        &mut children,
                        &mut nchildren,
                    )
                } != 0
                {
                    if nchildren > 0 && !children.is_null() {
                        child = unsafe { *children };
                    }
                    if !children.is_null() {
                        unsafe { XFree(children.cast()) };
                    }
                }
                if child == 0 {
                    thread::sleep(Duration::from_millis(10));
                }
            }
            assert!(
                child != 0,
                "embedded plugin child X11 window did not appear under host parent"
            );

            let atom_heartbeat = unsafe { XInternAtom(dpy, c"MORF_HOST_HEARTBEAT".as_ptr(), 0) };
            let clipboard = X11ClipboardOwner::start();

            Self {
                _lib_handle: lib_handle,
                module_exit,
                snapshot_fn,
                host_app,
                plug_frame,
                factory,
                component,
                controller,
                view,
                dpy,
                root,
                parent,
                child,
                atom_heartbeat,
                clipboard,
                prev_err_handler,
                event_time: 1000,
            }
        }

        fn next_time(&mut self) -> c_ulong {
            self.event_time = self.event_time.wrapping_add(16);
            self.event_time
        }
    }

    impl NativeVst3Host for LinuxVst3Host {
        fn platform_tag(&self) -> &'static str {
            "linux"
        }

        fn read_snapshot(&self) -> Option<ParsedSnapshot> {
            let mut buf = vec![0u8; 8192];
            let written = unsafe { (self.snapshot_fn)(buf.as_mut_ptr(), buf.len()) };
            if written == 0 {
                return None;
            }
            let text = std::str::from_utf8(&buf[..written.min(buf.len())]).ok()?;
            parse_snapshot_json(text).ok()
        }

        fn pump_once(&mut self) {
            unsafe {
                HostPlugFrame::pump_run_loop(self.plug_frame);
                XSync(self.dpy, 0);
                while XPending(self.dpy) > 0 {
                    let mut ev = XEvent { pad: [0; 24] };
                    XNextEvent(self.dpy, &mut ev);
                }
            }
        }

        fn set_os_clipboard(&mut self, text: &str) {
            self.clipboard.set(text);
        }

        fn click_logical(&mut self, lx: f32, ly: f32) {
            let x = lx.round() as c_int;
            let y = ly.round() as c_int;
            let t0 = self.next_time();
            let t1 = self.next_time();
            let t2 = self.next_time();
            let mut motion = XEvent {
                motion: XMotionEvent {
                    ev_type: MOTION_NOTIFY,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: self.child,
                    root: self.root,
                    subwindow: 0,
                    time: t0,
                    x,
                    y,
                    x_root: x,
                    y_root: y,
                    state: 0,
                    is_hint: 0,
                    same_screen: 1,
                },
            };
            let mut press = XEvent {
                button: XButtonEvent {
                    ev_type: BUTTON_PRESS,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: self.child,
                    root: self.root,
                    subwindow: 0,
                    time: t1,
                    x,
                    y,
                    x_root: x,
                    y_root: y,
                    state: 0,
                    button: 1,
                    same_screen: 1,
                },
            };
            let mut release = XEvent {
                button: XButtonEvent {
                    ev_type: BUTTON_RELEASE,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: self.child,
                    root: self.root,
                    subwindow: 0,
                    time: t2,
                    x,
                    y,
                    x_root: x,
                    y_root: y,
                    state: 1 << 8,
                    button: 1,
                    same_screen: 1,
                },
            };
            unsafe {
                XSendEvent(self.dpy, self.child, 0, POINTER_MOTION_MASK, &mut motion);
                XSendEvent(self.dpy, self.child, 0, BUTTON_PRESS_MASK, &mut press);
                XSendEvent(self.dpy, self.child, 0, BUTTON_RELEASE_MASK, &mut release);
                XFlush(self.dpy);
            }
            self.pump_once();
        }

        fn send_vst3_key_down(&mut self, key: u16, key_code: i16, modifiers: i16) -> TResult {
            let rc =
                unsafe { ((*(*self.view).vtbl).on_key_down)(self.view, key, key_code, modifiers) };
            self.pump_once();
            rc
        }

        fn send_vst3_key_up(&mut self, key: u16, key_code: i16, modifiers: i16) -> TResult {
            let rc =
                unsafe { ((*(*self.view).vtbl).on_key_up)(self.view, key, key_code, modifiers) };
            self.pump_once();
            rc
        }

        fn measure_host_liveness(
            &mut self,
            duration: Duration,
            watchdog: &WatchdogGuard,
        ) -> LivenessReport {
            let (built_before, presented_before) = self
                .read_snapshot()
                .map_or((0, 0), |s| (s.frames_built, s.frames_presented));
            let start = Instant::now();
            let mut next_ping = start;
            let mut ping_seq: c_long = 0;
            let mut x11_heartbeat_times: Vec<Instant> = Vec::new();
            let mut run_loop_timer_times: Vec<Instant> = Vec::new();
            let mut run_loop_timers = 0usize;

            while start.elapsed() < duration {
                let now = Instant::now();
                if now >= next_ping {
                    ping_seq = ping_seq.wrapping_add(1);
                    let mut ping = XEvent {
                        client_message: XClientMessageEvent {
                            ev_type: CLIENT_MESSAGE,
                            serial: 0,
                            send_event: 1,
                            display: self.dpy,
                            window: self.parent,
                            message_type: self.atom_heartbeat,
                            format: 32,
                            data: [ping_seq, 0, 0, 0, 0],
                        },
                    };
                    unsafe {
                        XSendEvent(self.dpy, self.parent, 0, 0, &mut ping);
                        XFlush(self.dpy);
                    }
                    next_ping = now + Duration::from_millis(16);
                }

                let timers_fired = unsafe { HostPlugFrame::pump_run_loop(self.plug_frame) };
                if timers_fired > 0 {
                    run_loop_timers = run_loop_timers.saturating_add(timers_fired);
                    run_loop_timer_times.push(Instant::now());
                }

                unsafe {
                    XSync(self.dpy, 0);
                    while XPending(self.dpy) > 0 {
                        let mut ev = XEvent { pad: [0; 24] };
                        XNextEvent(self.dpy, &mut ev);
                        if ev.ev_type == CLIENT_MESSAGE
                            && ev.client_message.message_type == self.atom_heartbeat
                        {
                            x11_heartbeat_times.push(Instant::now());
                        }
                    }
                }
                watchdog.beat();
                thread::sleep(Duration::from_millis(4));
            }

            let end = Instant::now();
            let (built_after, presented_after) = self
                .read_snapshot()
                .map_or((0, 0), |s| (s.frames_built, s.frames_presented));
            let (ticks, max_gap_ms, run_loop_timer_ticks) = super::summarize_host_heartbeats(
                start,
                end,
                &x11_heartbeat_times,
                &run_loop_timer_times,
            );
            LivenessReport {
                ticks,
                max_gap_ms,
                paint_count: None,
                run_loop_timers,
                run_loop_timer_ticks,
                frames_built_delta: built_after.saturating_sub(built_before),
                frames_presented_delta: presented_after.saturating_sub(presented_before),
            }
        }

        fn resize_and_check(&mut self, target_w: u32, target_h: u32) -> (u32, u32) {
            let mut rect = ViewRect {
                left: 0,
                top: 0,
                right: target_w as i32,
                bottom: target_h as i32,
            };
            let rc = unsafe { ((*(*self.view).vtbl).check_size_constraint)(self.view, &mut rect) };
            assert_eq!(
                rc, K_RESULT_OK,
                "IPlugView::checkSizeConstraint failed: rc={rc}"
            );
            let cw = (rect.right - rect.left).max(1) as u32;
            let ch = (rect.bottom - rect.top).max(1) as u32;
            unsafe {
                XResizeWindow(self.dpy, self.parent, cw, ch);
                XSync(self.dpy, 0);
            }
            let rc = unsafe { ((*(*self.view).vtbl).on_size)(self.view, &mut rect) };
            assert_eq!(
                rc, K_RESULT_OK,
                "IPlugView::onSize({cw}x{ch}) failed: rc={rc}"
            );
            self.pump_once();
            (cw, ch)
        }

        fn readback_pixels(&mut self, w: u32, h: u32) -> Result<PixelReadbackStats, String> {
            LAST_X_ERROR.store(0, Ordering::Release);
            unsafe { XSync(self.dpy, 0) };
            let img = unsafe {
                let first = XGetImage(self.dpy, self.child, 0, 0, w, h, c_ulong::MAX, Z_PIXMAP);
                if !first.is_null() {
                    first
                } else {
                    XGetImage(self.dpy, self.parent, 0, 0, w, h, c_ulong::MAX, Z_PIXMAP)
                }
            };
            if img.is_null() {
                let err_code = LAST_X_ERROR.load(Ordering::Acquire);
                return Err(format!(
                    "XGetImage({w}x{h}) returned null (last_x_error={err_code})"
                ));
            }
            let (iw, ih, get_pixel, destroy_image) = unsafe {
                (
                    (*img).width.max(0) as u32,
                    (*img).height.max(0) as u32,
                    (*img).f.get_pixel,
                    (*img).f.destroy_image,
                )
            };
            let Some(get_pixel) = get_pixel else {
                if let Some(destroy) = destroy_image {
                    unsafe { destroy(img) };
                }
                return Err("XImage missing get_pixel function pointer".to_owned());
            };
            let rgb_mask = unsafe { (*img).red_mask | (*img).green_mask | (*img).blue_mask };
            let mask = if rgb_mask != 0 { rgb_mask } else { 0x00FF_FFFF };
            let stats = sample_pixels("XGetImage", iw, ih, |x, y| {
                let px = unsafe { get_pixel(img, x as c_int, y as c_int) };
                (px & mask) != 0
            });
            if let Some(destroy) = destroy_image {
                unsafe { destroy(img) };
            }
            Ok(stats)
        }
    }

    impl Drop for LinuxVst3Host {
        fn drop(&mut self) {
            unsafe {
                let _ = ((*(*self.view).vtbl).removed)(self.view);
                let _ = ((*(*self.view).vtbl).set_frame)(self.view, null_mut());
                let _ = ((*(*self.view).vtbl).base.release)(self.view.cast());
                let _ = ((*(*self.controller).vtbl).base.base.release)(self.controller.cast());
                let _ = ((*(*self.component).vtbl).terminate)(self.component);
                let _ = ((*(*self.component).vtbl).base.release)(self.component.cast());
                let _ = ((*(*self.factory).vtbl).base.release)(self.factory.cast());
                HostPlugFrame::release(self.plug_frame);
                let _ = ((*(*self.host_app).vtbl).release)(self.host_app);

                XDestroyWindow(self.dpy, self.parent);
                XCloseDisplay(self.dpy);
                XSetErrorHandler(self.prev_err_handler);

                if let Some(exit_fn) = self.module_exit {
                    let _ = exit_fn();
                }
                // Intentionally skip `dlclose` so background GPU driver/ICD threads cannot
                // fault on unmapped code pages during test process teardown.
            }
        }
    }
}

// =============================================================================
// Windows Win32 Compiled-Bundle Native VST3 Host
// =============================================================================

#[cfg(target_os = "windows")]
mod windows_host {
    use std::ffi::{CStr, OsStr, c_char, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::host_com::{HostApplication, HostPlugFrame};
    use super::vst3_abi::*;
    use super::{
        LivenessReport, NativeVst3Host, ParsedSnapshot, PixelReadbackStats, WatchdogGuard,
        parse_snapshot_json, sample_pixels,
    };

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hmodule = *mut c_void;
    type Hdc = *mut c_void;
    type Hgdiobj = *mut c_void;
    type Hglobal = *mut c_void;
    type Wparam = usize;
    type Lparam = isize;
    type Lresult = isize;

    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const SW_SHOW: i32 = 5;
    const GW_CHILD: u32 = 5;
    const PM_REMOVE: u32 = 0x0001;

    const WM_PAINT: u32 = 0x000F;
    const WM_TIMER: u32 = 0x0113;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_PASTE: u32 = 0x0302;
    const MK_LBUTTON: Wparam = 0x0001;

    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    const SRCCOPY: u32 = 0x00CC_0020;

    const HOST_TIMER_ID: usize = 0x4D4F;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        wparam: Wparam,
        lparam: Lparam,
        time: u32,
        pt: Point,
        lprivate: u32,
    }

    #[repr(C)]
    struct PaintStruct {
        hdc: Hdc,
        f_erase: i32,
        rc_paint: Rect,
        f_restore: i32,
        f_inc_update: i32,
        rgb_reserved: [u8; 32],
    }

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: *mut c_void,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 1],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> Hinstance;
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> Hmodule;
        fn GetProcAddress(h_module: Hmodule, lp_proc_name: *const c_char) -> *mut c_void;
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> Hglobal;
        fn GlobalLock(h_mem: Hglobal) -> *mut c_void;
        fn GlobalUnlock(h_mem: Hglobal) -> i32;
        fn GlobalFree(h_mem: Hglobal) -> Hglobal;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(wc: *const WndClassExW) -> u16;
        fn UnregisterClassW(lp_class_name: *const u16, h_instance: Hinstance) -> i32;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            hwnd_parent: Hwnd,
            h_menu: *mut c_void,
            h_instance: Hinstance,
            lp_param: *mut c_void,
        ) -> Hwnd;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn ShowWindow(hwnd: Hwnd, n_cmd_show: i32) -> i32;
        fn UpdateWindow(hwnd: Hwnd) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
        fn SetActiveWindow(hwnd: Hwnd) -> Hwnd;
        fn SetFocus(hwnd: Hwnd) -> Hwnd;
        fn GetWindow(hwnd: Hwnd, u_cmd: u32) -> Hwnd;
        fn PeekMessageW(
            lp_msg: *mut Msg,
            hwnd: Hwnd,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
            w_remove_msg: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> Lresult;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
        fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
        fn SetTimer(
            hwnd: Hwnd,
            n_id_event: usize,
            u_elapse: u32,
            lp_timer_func: *const c_void,
        ) -> usize;
        fn KillTimer(hwnd: Hwnd, u_id_event: usize) -> i32;
        fn InvalidateRect(hwnd: Hwnd, lp_rect: *const Rect, b_erase: i32) -> i32;
        fn BeginPaint(hwnd: Hwnd, lp_paint: *mut PaintStruct) -> Hdc;
        fn EndPaint(hwnd: Hwnd, lp_paint: *const PaintStruct) -> i32;
        fn AdjustWindowRectEx(
            lp_rect: *mut Rect,
            dw_style: u32,
            b_menu: i32,
            dw_ex_style: u32,
        ) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            hwnd_insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        fn OpenClipboard(hwnd_new_owner: Hwnd) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(u_format: u32, h_mem: Hglobal) -> Hglobal;
        fn CloseClipboard() -> i32;
        fn PrintWindow(hwnd: Hwnd, hdc_blt: Hdc, n_flags: u32) -> i32;
        fn GetDC(hwnd: Hwnd) -> Hdc;
        fn ReleaseDC(hwnd: Hwnd, hdc: Hdc) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: Hdc) -> Hdc;
        fn DeleteDC(hdc: Hdc) -> i32;
        fn CreateDIBSection(
            hdc: Hdc,
            pbmi: *const BitmapInfo,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: *mut c_void,
            offset: u32,
        ) -> Hgdiobj;
        fn SelectObject(hdc: Hdc, h: Hgdiobj) -> Hgdiobj;
        fn DeleteObject(ho: Hgdiobj) -> i32;
        fn BitBlt(
            hdc: Hdc,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            hdc_src: Hdc,
            x1: i32,
            y1: i32,
            rop: u32,
        ) -> i32;
    }

    static LIVENESS_ACTIVE: AtomicBool = AtomicBool::new(false);
    static PAINT_COUNT: AtomicUsize = AtomicUsize::new(0);
    static TIMER_TICKS: Mutex<Vec<Instant>> = Mutex::new(Vec::new());

    unsafe extern "system" fn host_wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        wp: Wparam,
        lp: Lparam,
    ) -> Lresult {
        match msg {
            WM_TIMER if wp == HOST_TIMER_ID => {
                if LIVENESS_ACTIVE.load(Ordering::Acquire) {
                    TIMER_TICKS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(Instant::now());
                    // Trigger a real WM_PAINT cycle on the host window each timer tick.
                    unsafe {
                        let _ = InvalidateRect(hwnd, null(), 0);
                    }
                }
                0
            }
            WM_PAINT => {
                let mut ps: PaintStruct = unsafe { std::mem::zeroed() };
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                if LIVENESS_ACTIVE.load(Ordering::Acquire) {
                    PAINT_COUNT.fetch_add(1, Ordering::Relaxed);
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }

    fn wide_nul(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    fn make_lparam(x: i32, y: i32) -> Lparam {
        let lo = (x as u16) as usize;
        let hi = ((y as u16) as usize) << 16;
        (lo | hi) as Lparam
    }

    fn window_outer_size(client_w: i32, client_h: i32) -> (i32, i32) {
        let mut r = Rect {
            left: 0,
            top: 0,
            right: client_w,
            bottom: client_h,
        };
        unsafe {
            let _ = AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, 0, 0);
        }
        (r.right - r.left, r.bottom - r.top)
    }

    pub(crate) struct WindowsVst3Host {
        // Keep the loaded VST3 DLL mapped until process exit (skip `FreeLibrary` in `Drop`) so
        // background D3D11/WARP driver threads cannot fault on unloaded code pages on exit.
        _hmodule: Hmodule,
        exit_dll: Option<InitExitDllFn>,
        snapshot_fn: SnapshotFn,
        host_app: *mut FUnknown,
        plug_frame: *mut HostPlugFrame,
        factory: *mut IPluginFactory,
        component: *mut IPluginBase,
        controller: *mut IEditController,
        view: *mut IPlugView,
        hinst: Hinstance,
        class_name: Vec<u16>,
        parent: Hwnd,
        child: Hwnd,
    }

    impl WindowsVst3Host {
        pub(crate) fn open(binary_path: &Path) -> Self {
            let wide_path = wide_nul(binary_path.as_os_str());
            let hmodule = unsafe { LoadLibraryW(wide_path.as_ptr()) };
            assert!(
                !hmodule.is_null(),
                "LoadLibraryW({}) failed",
                binary_path.display()
            );

            let resolve =
                |sym: &CStr| -> *mut c_void { unsafe { GetProcAddress(hmodule, sym.as_ptr()) } };
            let init_ptr = resolve(c"InitDll");
            if !init_ptr.is_null() {
                let init_fn: InitExitDllFn = unsafe { std::mem::transmute(init_ptr) };
                assert!(unsafe { init_fn() }, "VST3 InitDll returned false");
            }
            let exit_ptr = resolve(c"ExitDll");
            let exit_dll = (!exit_ptr.is_null())
                .then(|| unsafe { std::mem::transmute::<*mut c_void, InitExitDllFn>(exit_ptr) });

            let factory_sym = resolve(c"GetPluginFactory");
            assert!(!factory_sym.is_null(), "missing GetPluginFactory export");
            let get_factory: GetPluginFactoryFn = unsafe { std::mem::transmute(factory_sym) };

            let snap_sym = resolve(c"morf_metaplugin_contract_snapshot");
            assert!(
                !snap_sym.is_null(),
                "missing morf_metaplugin_contract_snapshot export"
            );
            let snapshot_fn: SnapshotFn = unsafe { std::mem::transmute(snap_sym) };

            let factory = unsafe { get_factory() };
            assert!(!factory.is_null(), "GetPluginFactory returned null");

            let count = unsafe { ((*(*factory).vtbl).count_classes)(factory) };
            assert!(count >= 1, "IPluginFactory reported {count} classes");

            let mut audio_cid = None;
            for idx in 0..count {
                let mut info = PClassInfo::default();
                let rc = unsafe { ((*(*factory).vtbl).get_class_info)(factory, idx, &mut info) };
                if rc == K_RESULT_OK {
                    let cat = unsafe { CStr::from_ptr(info.category.as_ptr()) }.to_string_lossy();
                    if cat.starts_with("Audio Module Class") {
                        audio_cid = Some(info.cid);
                        break;
                    }
                }
            }
            let cid = audio_cid.expect("VST3 factory did not expose an Audio Module Class");

            let mut comp_raw: *mut c_void = null_mut();
            let rc = unsafe {
                ((*(*factory).vtbl).create_instance)(
                    factory,
                    cid.as_ptr().cast(),
                    IID_ICOMPONENT.as_ptr().cast(),
                    &mut comp_raw,
                )
            };
            assert!(
                rc == K_RESULT_OK && !comp_raw.is_null(),
                "IPluginFactory::createInstance(IComponent) failed: rc={rc}"
            );
            let component = comp_raw.cast::<IPluginBase>();

            let host_app = HostApplication::new_raw();
            let rc = unsafe { ((*(*component).vtbl).initialize)(component, host_app) };
            assert_eq!(rc, K_RESULT_OK, "IComponent::initialize failed: rc={rc}");

            let mut ctrl_raw: *mut c_void = null_mut();
            let rc = unsafe {
                ((*(*component).vtbl).base.query_interface)(
                    component.cast(),
                    &IID_IEDIT_CONTROLLER,
                    &mut ctrl_raw,
                )
            };
            assert!(
                rc == K_RESULT_OK && !ctrl_raw.is_null(),
                "QueryInterface(IEditController) failed: rc={rc}"
            );
            let controller = ctrl_raw.cast::<IEditController>();

            let view =
                unsafe { ((*(*controller).vtbl).create_view)(controller, c"editor".as_ptr()) };
            assert!(
                !view.is_null(),
                "IEditController::createView(\"editor\") returned null"
            );

            let platform_str = c"HWND".as_ptr();
            let supported =
                unsafe { ((*(*view).vtbl).is_platform_type_supported)(view, platform_str) };
            assert_eq!(
                supported, K_RESULT_OK,
                "IPlugView::isPlatformTypeSupported(HWND) failed: rc={supported}"
            );

            let mut initial_rect = ViewRect::default();
            let rc = unsafe { ((*(*view).vtbl).get_size)(view, &mut initial_rect) };
            assert_eq!(rc, K_RESULT_OK, "IPlugView::getSize failed: rc={rc}");
            let (outer_w, outer_h) = window_outer_size(
                (initial_rect.right - initial_rect.left).max(1),
                (initial_rect.bottom - initial_rect.top).max(1),
            );

            let class_name = wide_nul(OsStr::new("MorfHostContractParent"));
            let title = wide_nul(OsStr::new("MORF Compiled-Bundle Host Contract"));
            let hinst = unsafe { GetModuleHandleW(null()) };
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: Some(host_wnd_proc),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinst,
                h_icon: null_mut(),
                h_cursor: null_mut(),
                hbr_background: null_mut(),
                lpsz_menu_name: null(),
                lpsz_class_name: class_name.as_ptr(),
                h_icon_sm: null_mut(),
            };
            unsafe {
                let _ = RegisterClassExW(&wc);
            }
            let parent = unsafe {
                CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    10,
                    10,
                    outer_w,
                    outer_h,
                    null_mut(),
                    null_mut(),
                    hinst,
                    null_mut(),
                )
            };
            assert!(!parent.is_null(), "CreateWindowExW failed");
            unsafe {
                let _ = ShowWindow(parent, SW_SHOW);
                let _ = UpdateWindow(parent);
                let _ = SetForegroundWindow(parent);
                let _ = SetActiveWindow(parent);
                let _ = SetFocus(parent);
            }

            let plug_frame = HostPlugFrame::new_raw();
            let rc = unsafe {
                ((*(*view).vtbl).set_frame)(view, HostPlugFrame::as_plug_frame(plug_frame))
            };
            assert_eq!(rc, K_RESULT_OK, "IPlugView::setFrame failed: rc={rc}");

            let rc = unsafe { ((*(*view).vtbl).attached)(view, parent, platform_str) };
            assert_eq!(rc, K_RESULT_OK, "IPlugView::attached(HWND) failed: rc={rc}");

            let child = unsafe { GetWindow(parent, GW_CHILD) };
            assert!(
                !child.is_null(),
                "expected embedded Win32 child HWND under parent"
            );

            Self {
                _hmodule: hmodule,
                exit_dll,
                snapshot_fn,
                host_app,
                plug_frame,
                factory,
                component,
                controller,
                view,
                hinst,
                class_name,
                parent,
                child,
            }
        }
    }

    impl NativeVst3Host for WindowsVst3Host {
        fn platform_tag(&self) -> &'static str {
            "windows"
        }

        fn read_snapshot(&self) -> Option<ParsedSnapshot> {
            let mut buf = vec![0u8; 8192];
            let written = unsafe { (self.snapshot_fn)(buf.as_mut_ptr(), buf.len()) };
            if written == 0 {
                return None;
            }
            let text = std::str::from_utf8(&buf[..written.min(buf.len())]).ok()?;
            parse_snapshot_json(text).ok()
        }

        fn pump_once(&mut self) {
            let mut msg: Msg = unsafe { std::mem::zeroed() };
            let mut drained = 0usize;
            while drained < 256
                && unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0
            {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
                drained += 1;
            }
        }

        fn set_os_clipboard(&mut self, text: &str) {
            let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            let byte_len = wide.len() * std::mem::size_of::<u16>();
            let mut opened = false;
            for _ in 0..20 {
                if unsafe { OpenClipboard(self.parent) } != 0 {
                    opened = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            assert!(opened, "OpenClipboard failed on Windows host parent");
            unsafe {
                let _ = EmptyClipboard();
                let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
                assert!(!hmem.is_null(), "GlobalAlloc for clipboard failed");
                let dst = GlobalLock(hmem).cast::<u16>();
                assert!(!dst.is_null(), "GlobalLock for clipboard failed");
                std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(hmem);
                let set_res = SetClipboardData(CF_UNICODETEXT, hmem);
                if set_res.is_null() {
                    let _ = GlobalFree(hmem);
                    let _ = CloseClipboard();
                    panic!("SetClipboardData(CF_UNICODETEXT) failed");
                }
                let _ = CloseClipboard();
            }
        }

        fn click_logical(&mut self, lx: f32, ly: f32) {
            let lp = make_lparam(lx.round() as i32, ly.round() as i32);
            unsafe {
                let _ = SendMessageW(self.child, WM_MOUSEMOVE, 0, lp);
                let _ = SendMessageW(self.child, WM_LBUTTONDOWN, MK_LBUTTON, lp);
                let _ = SendMessageW(self.child, WM_LBUTTONUP, 0, lp);
            }
            self.pump_once();
        }

        fn send_vst3_key_down(&mut self, key: u16, key_code: i16, modifiers: i16) -> TResult {
            let rc =
                unsafe { ((*(*self.view).vtbl).on_key_down)(self.view, key, key_code, modifiers) };
            self.pump_once();
            rc
        }

        fn send_vst3_key_up(&mut self, key: u16, key_code: i16, modifiers: i16) -> TResult {
            let rc =
                unsafe { ((*(*self.view).vtbl).on_key_up)(self.view, key, key_code, modifiers) };
            self.pump_once();
            rc
        }

        fn send_win32_wm_paste(&mut self) -> bool {
            unsafe {
                let _ = SendMessageW(self.child, WM_PASTE, 0, 0);
            }
            self.pump_once();
            true
        }

        fn measure_host_liveness(
            &mut self,
            duration: Duration,
            watchdog: &WatchdogGuard,
        ) -> LivenessReport {
            TIMER_TICKS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            PAINT_COUNT.store(0, Ordering::Release);
            LIVENESS_ACTIVE.store(true, Ordering::Release);
            let timer_ok = unsafe { SetTimer(self.parent, HOST_TIMER_ID, 16, null()) };
            assert!(
                timer_ok != 0,
                "SetTimer(16 ms) on Windows host parent failed"
            );

            let (built_before, presented_before) = self
                .read_snapshot()
                .map_or((0, 0), |s| (s.frames_built, s.frames_presented));
            let start = Instant::now();
            while start.elapsed() < duration {
                self.pump_once();
                watchdog.beat();
                thread::sleep(Duration::from_millis(4));
            }
            let end = Instant::now();
            LIVENESS_ACTIVE.store(false, Ordering::Release);
            unsafe {
                let _ = KillTimer(self.parent, HOST_TIMER_ID);
            }
            let (built_after, presented_after) = self
                .read_snapshot()
                .map_or((0, 0), |s| (s.frames_built, s.frames_presented));
            let ticks = TIMER_TICKS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let (tick_count, max_gap_ms, _) =
                super::summarize_host_heartbeats(start, end, &ticks, &[]);
            LivenessReport {
                ticks: tick_count,
                max_gap_ms,
                paint_count: Some(PAINT_COUNT.load(Ordering::Acquire)),
                run_loop_timers: 0,
                run_loop_timer_ticks: 0,
                frames_built_delta: built_after.saturating_sub(built_before),
                frames_presented_delta: presented_after.saturating_sub(presented_before),
            }
        }

        fn resize_and_check(&mut self, target_w: u32, target_h: u32) -> (u32, u32) {
            let mut rect = ViewRect {
                left: 0,
                top: 0,
                right: target_w as i32,
                bottom: target_h as i32,
            };
            let rc = unsafe { ((*(*self.view).vtbl).check_size_constraint)(self.view, &mut rect) };
            assert_eq!(
                rc, K_RESULT_OK,
                "IPlugView::checkSizeConstraint failed: rc={rc}"
            );
            let cw = (rect.right - rect.left).max(1) as u32;
            let ch = (rect.bottom - rect.top).max(1) as u32;
            let (outer_w, outer_h) = window_outer_size(cw as i32, ch as i32);
            unsafe {
                let _ = SetWindowPos(
                    self.parent,
                    null_mut(),
                    0,
                    0,
                    outer_w,
                    outer_h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let rc = unsafe { ((*(*self.view).vtbl).on_size)(self.view, &mut rect) };
            assert_eq!(
                rc, K_RESULT_OK,
                "IPlugView::onSize({cw}x{ch}) failed: rc={rc}"
            );
            self.pump_once();
            (cw, ch)
        }

        fn readback_pixels(&mut self, w: u32, h: u32) -> Result<PixelReadbackStats, String> {
            let screen_dc = unsafe { GetDC(self.child) };
            if screen_dc.is_null() {
                return Err("GetDC(child) returned null".to_owned());
            }
            let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
            if mem_dc.is_null() {
                unsafe {
                    let _ = ReleaseDC(self.child, screen_dc);
                }
                return Err("CreateCompatibleDC returned null".to_owned());
            }
            let bmi = BitmapInfo {
                bmi_header: BitmapInfoHeader {
                    bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    bi_width: w as i32,
                    bi_height: -(h as i32), // top-down DIB
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels_per_meter: 0,
                    bi_y_pels_per_meter: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                bmi_colors: [0],
            };
            let mut bits_ptr: *mut c_void = null_mut();
            let dib = unsafe {
                CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0)
            };
            if dib.is_null() || bits_ptr.is_null() {
                unsafe {
                    let _ = DeleteDC(mem_dc);
                    let _ = ReleaseDC(self.child, screen_dc);
                }
                return Err(format!("CreateDIBSection({w}x{h}) returned null"));
            }
            let old = unsafe { SelectObject(mem_dc, dib) };
            let pixel_count = (w as usize).saturating_mul(h as usize);

            // Create a fresh short-lived immutable slice ONLY after each GDI mutator completes,
            // never holding a Rust `&[u32]` across `PrintWindow`/`BitBlt` writes into `bits_ptr`.
            let has_non_black = || -> bool {
                // SAFETY: `bits_ptr` points to `pixel_count` initialized `u32` pixels in `dib`
                // and no GDI call is mutating the DIB during this borrow.
                let slice =
                    unsafe { std::slice::from_raw_parts(bits_ptr.cast::<u32>(), pixel_count) };
                slice.iter().any(|&p| (p & 0x00FF_FFFF) != 0)
            };

            let mut method = "PrintWindow(PW_RENDERFULLCONTENT)";
            let mut ok = unsafe { PrintWindow(self.child, mem_dc, PW_RENDERFULLCONTENT) != 0 };
            if !ok || !has_non_black() {
                if unsafe { PrintWindow(self.child, mem_dc, 0) != 0 } && has_non_black() {
                    method = "PrintWindow(0)";
                    ok = true;
                } else if unsafe {
                    BitBlt(mem_dc, 0, 0, w as i32, h as i32, screen_dc, 0, 0, SRCCOPY) != 0
                } {
                    method = "BitBlt(child_dc)";
                    ok = true;
                }
            }

            let stats = if ok {
                // SAFETY: All GDI writes to `bits_ptr` have completed; this borrow drops before
                // `SelectObject`/`DeleteObject(dib)`.
                let pixels =
                    unsafe { std::slice::from_raw_parts(bits_ptr.cast::<u32>(), pixel_count) };
                Ok(sample_pixels(method, w, h, |x, y| {
                    let idx = (y as usize) * (w as usize) + (x as usize);
                    pixels.get(idx).is_some_and(|&p| (p & 0x00FF_FFFF) != 0)
                }))
            } else {
                Err(format!(
                    "PrintWindow and BitBlt both failed for {w}x{h} child HWND"
                ))
            };

            unsafe {
                let _ = SelectObject(mem_dc, old);
                let _ = DeleteObject(dib);
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(self.child, screen_dc);
            }
            stats
        }
    }

    impl Drop for WindowsVst3Host {
        fn drop(&mut self) {
            unsafe {
                let _ = ((*(*self.view).vtbl).removed)(self.view);
                let _ = ((*(*self.view).vtbl).set_frame)(self.view, null_mut());
                let _ = ((*(*self.view).vtbl).base.release)(self.view.cast());
                let _ = ((*(*self.controller).vtbl).base.base.release)(self.controller.cast());
                let _ = ((*(*self.component).vtbl).terminate)(self.component);
                let _ = ((*(*self.component).vtbl).base.release)(self.component.cast());
                let _ = ((*(*self.factory).vtbl).base.release)(self.factory.cast());
                HostPlugFrame::release(self.plug_frame);
                let _ = ((*(*self.host_app).vtbl).release)(self.host_app);

                let _ = DestroyWindow(self.parent);
                let _ = UnregisterClassW(self.class_name.as_ptr(), self.hinst);

                if let Some(exit_fn) = self.exit_dll {
                    let _ = exit_fn();
                }
                // Intentionally skip `FreeLibrary` so background D3D11/WARP driver threads cannot
                // fault on unloaded code pages during test process teardown.
            }
        }
    }
}

// =============================================================================
// Entry Point (libtest-compatible `harness = false` on Main OS Thread)
// =============================================================================

fn positional_test_filter(args: &[String]) -> Option<&str> {
    let mut skip_value = false;
    for arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        match arg.as_str() {
            "--format" | "--test-threads" | "--color" | "--logfile" | "--skip"
            | "--report-time" => {
                skip_value = true;
            }
            a if a.starts_with('-') => {}
            positional => return Some(positional),
        }
    }
    None
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_list = args.iter().any(|a| a == "--list");
    let is_ignored = args.iter().any(|a| a == "--ignored");
    if is_list {
        if !is_ignored {
            println!("{TEST_CASE_NAME}: test");
        }
        return;
    }
    if is_ignored {
        return;
    }
    if let Some(f) = positional_test_filter(&args)
        && !TEST_CASE_NAME.contains(f)
    {
        return;
    }

    let manifest = run_manifest_and_parser_self_tests();

    let require_gate = std::env::var("MORF_REQUIRE_HOST_CONTRACT")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let bundle_env = std::env::var_os("MORF_HOST_CONTRACT_VST3_BUNDLE").filter(|v| !v.is_empty());

    let Some(bundle_raw) = bundle_env else {
        assert!(
            !require_gate,
            "MORF_REQUIRE_HOST_CONTRACT=1 was set, but MORF_HOST_CONTRACT_VST3_BUNDLE is missing"
        );
        println!(
            "[host_contract] MORF_HOST_CONTRACT_VST3_BUNDLE unset; skipping live compiled-bundle execution"
        );
        return;
    };

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    {
        // SAFETY: Single-threaded main setup before loading the bundle or spawning helper threads.
        unsafe {
            std::env::set_var("MORF_METAPLUGIN_CONTINUOUS_ANIM", "1");
        }
        let binary_path = resolve_vst3_binary_path(Path::new(&bundle_raw));
        println!(
            "[host_contract] Loading compiled VST3 binary: {}",
            binary_path.display()
        );

        #[cfg(target_os = "linux")]
        let executed = {
            let mut host = linux_host::LinuxVst3Host::open(&binary_path);
            execute_all_contracts(&mut host, &manifest, require_gate)
        };

        #[cfg(target_os = "windows")]
        let executed = {
            let mut host = windows_host::WindowsVst3Host::open(&binary_path);
            execute_all_contracts(&mut host, &manifest, require_gate)
        };

        verify_required_contracts_executed(&manifest, current_os_tag(), &executed)
            .unwrap_or_else(|e| panic!("{e}"));
        println!(
            "[host_contract] ALL {} required `{}` contracts PASSED: {:?}",
            executed.len(),
            current_os_tag(),
            executed
        );
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (bundle_raw, manifest);
        assert!(
            !require_gate,
            "compiled-bundle VST3 host_contract Phase 1 supports windows and linux (got {})",
            current_os_tag()
        );
        println!(
            "[host_contract] live compiled-bundle execution not enabled on {} in Phase 1; manifest self-test passed",
            current_os_tag()
        );
    }
}
