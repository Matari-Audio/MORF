//! Pure-Rust `D3DCompile` diagnostic sanitization and formatting helpers.
//!
//! Keeps compiler error-blob extraction, control-character scrubbing, and UTF-8-safe truncation
//! testable on every host OS while `shared.rs` binds the Windows `d3dcompiler_47.dll` FFI path.

/// Maximum byte length emitted for a single `D3DCompile` compiler diagnostic blob.
pub(crate) const D3DCOMPILE_DIAG_MAX_BYTES: usize = 512;

// Compile-time guard: `D3DCompile` error reporting must keep `FfiError` strictly `Copy`.
const _: () = {
    const fn assert_copy<T: Copy>() {}
    assert_copy::<morf_hal_core::ffi::FfiError>();
};

/// Extracts, sanitizes, and truncates a raw `ID3DBlob` diagnostic buffer to at most
/// [`D3DCOMPILE_DIAG_MAX_BYTES`] valid UTF-8 bytes.
///
/// Strips NUL bytes, normalizes CRLF/CR line endings to LF, replaces other non-tab control
/// characters with spaces, trims surrounding whitespace, and appends `"..."` when truncated.
#[must_use]
pub(crate) fn sanitize_d3dcompile_error_blob(raw: &[u8]) -> String {
    let trimmed_nul = match raw.iter().rposition(|&b| b != 0) {
        Some(last) => &raw[..=last],
        None => return String::new(),
    };
    let lossy = String::from_utf8_lossy(trimmed_nul);
    let mut cleaned = String::with_capacity(lossy.len().min(D3DCOMPILE_DIAG_MAX_BYTES + 16));
    let mut chars = lossy.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\0' => {}
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                cleaned.push('\n');
            }
            '\n' | '\t' => cleaned.push(ch),
            c if c.is_control() => cleaned.push(' '),
            c => cleaned.push(c),
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.len() <= D3DCOMPILE_DIAG_MAX_BYTES {
        return trimmed.to_string();
    }
    let mut cut = D3DCOMPILE_DIAG_MAX_BYTES - 3;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    let prefix = trimmed[..cut].trim_end();
    let mut out = String::with_capacity(prefix.len() + 3);
    out.push_str(prefix);
    out.push_str("...");
    out
}

/// Formats a `D3DCompile` failure line containing entry point, shader profile target, raw `HRESULT`,
/// and the sanitized compiler diagnostic blob (truncated to [`D3DCOMPILE_DIAG_MAX_BYTES`]).
#[must_use]
pub(crate) fn format_d3dcompile_error(
    entry: &str,
    target: &str,
    hresult: i32,
    raw_blob: &[u8],
) -> String {
    let diag = sanitize_d3dcompile_error_blob(raw_blob);
    if diag.is_empty() {
        format!(
            "[morf-hal-d3d11] D3DCompile({entry}, {target}) failed: HRESULT=0x{:08X} (no compiler diagnostic)",
            hresult as u32,
        )
    } else {
        format!(
            "[morf-hal-d3d11] D3DCompile({entry}, {target}) failed: HRESULT=0x{:08X}: {diag}",
            hresult as u32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_nuls_controls_normalizes_crlf_and_handles_empty() {
        assert_eq!(sanitize_d3dcompile_error_blob(&[]), "");
        assert_eq!(sanitize_d3dcompile_error_blob(b"\0\0  \r\n\t\0"), "");

        let raw = b"  morf_d3d11.hlsl(42,10): error X3004:\x1b\x07 undeclared\0 'foo'\r\nline2\rline3\0\0";
        let sanitized = sanitize_d3dcompile_error_blob(raw);
        assert_eq!(
            sanitized,
            "morf_d3d11.hlsl(42,10): error X3004:   undeclared 'foo'\nline2\nline3"
        );
        assert!(!sanitized.contains('\0'));
        assert!(!sanitized.contains('\r'));
        assert!(!sanitized.contains('\x1b'));
    }

    #[test]
    fn sanitize_truncates_utf8_cleanly_at_or_below_limit() {
        // Exact boundary is not truncated.
        let exact = vec![b'a'; D3DCOMPILE_DIAG_MAX_BYTES];
        let got_exact = sanitize_d3dcompile_error_blob(&exact);
        assert_eq!(got_exact.len(), D3DCOMPILE_DIAG_MAX_BYTES);
        assert!(!got_exact.ends_with("..."));

        // Oversized multi-byte UTF-8 input truncates on a valid char boundary within 512 bytes.
        let mut long = "x".repeat(D3DCOMPILE_DIAG_MAX_BYTES - 5);
        long.push_str("éééé"); // 2-byte UTF-8 chars straddling the 509-byte cutoff
        let truncated = sanitize_d3dcompile_error_blob(long.as_bytes());
        assert!(truncated.len() <= D3DCOMPILE_DIAG_MAX_BYTES);
        assert!(truncated.ends_with("..."));
        assert!(truncated.starts_with("xxx"));

        // Invalid UTF-8 bytes are replaced lossily without panicking.
        let bad_utf8 = b"error: bad byte \xff\xfe in shader\0";
        let lossy = sanitize_d3dcompile_error_blob(bad_utf8);
        assert!(lossy.contains("error: bad byte"));
        assert!(lossy.contains('\u{FFFD}'));
    }

    #[test]
    fn format_d3dcompile_error_includes_entry_target_hresult_and_message() {
        let hr = 0x8000_4005_u32 as i32; // E_FAIL
        let with_blob = format_d3dcompile_error(
            "PSMain",
            "ps_5_0",
            hr,
            b"morf_d3d11.hlsl(12,5): error X3000: syntax error\r\n\0",
        );
        assert_eq!(
            with_blob,
            "[morf-hal-d3d11] D3DCompile(PSMain, ps_5_0) failed: HRESULT=0x80004005: morf_d3d11.hlsl(12,5): error X3000: syntax error"
        );

        let without_blob = format_d3dcompile_error("CSMain", "cs_5_0", hr, b"\0");
        assert_eq!(
            without_blob,
            "[morf-hal-d3d11] D3DCompile(CSMain, cs_5_0) failed: HRESULT=0x80004005 (no compiler diagnostic)"
        );
    }
}
