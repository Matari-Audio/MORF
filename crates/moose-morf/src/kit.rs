#![forbid(unsafe_code)]
//! Host helpers for plugin editors. Components, tokens, placement and meter ballistics live in
//! the `morf-kit` crates.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub use moose_core::prefs::user_config_dir;

const COOLDOWN_MS: u64 = 1_000;
static EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_OPEN_MS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowedUrl {
    Http,
    OsDeepLink,
}

fn classify_url(url: &str) -> Option<AllowedUrl> {
    if url.is_empty()
        || url.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '`' | '\\' | '<' | '>')
        })
    {
        return None;
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        Some(AllowedUrl::Http)
    } else if url.starts_with("x-apple.systempreferences:") || url.starts_with("musehub:") {
        Some(AllowedUrl::OsDeepLink)
    } else {
        None
    }
}

fn try_claim_cooldown(now_ms: u64, last_open_ms: &AtomicU64) -> bool {
    let mut prev = last_open_ms.load(Ordering::Relaxed);
    loop {
        if prev != 0 && now_ms.saturating_sub(prev) < COOLDOWN_MS {
            return false;
        }
        match last_open_ms.compare_exchange_weak(prev, now_ms, Ordering::AcqRel, Ordering::Relaxed)
        {
            Ok(_) => return true,
            Err(actual) => prev = actual,
        }
    }
}

fn monotonic_ms() -> u64 {
    let origin = EPOCH.get_or_init(Instant::now);
    // Offset by 1 so 0 remains the "never opened" sentinel.
    u64::try_from(origin.elapsed().as_millis())
        .unwrap_or(u64::MAX - 1)
        .saturating_add(1)
}

#[cfg(target_os = "macos")]
fn launch_os_deep_link(url: &str) {
    let _ = std::process::Command::new("open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(target_os = "windows")]
fn launch_os_deep_link(url: &str) {
    let _ = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn launch_os_deep_link(url: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Opens `url` in the default browser (or an allowlisted OS deep link) on a detached worker
/// thread with a 1-second monotonic debounce so it never blocks the DAW UI thread.
///
/// Short-circuits cleanly without spawning a thread or OS process when external OS side effects
/// are denied via [`morf_os::external::deny`].
///
/// Uses direct OS protocol handlers (`open`, `rundll32 url.dll,FileProtocolHandler`, `xdg-open`)
/// with a strict scheme/character allowlist, avoiding shell injection and Windows `cmd /C start`
/// `&` query truncation without adding external crate dependencies to `moose-morf`.
pub fn open_url(url: &str) {
    let Some(_kind) = classify_url(url) else {
        return;
    };
    crate::ui_health::record_editor_action_ack();
    if morf_os::external::denied() {
        return;
    }
    if !try_claim_cooldown(monotonic_ms(), &LAST_OPEN_MS) {
        return;
    }
    let owned = url.to_owned();
    let _ = std::thread::Builder::new()
        .name("morf-open-url".into())
        .spawn(move || launch_os_deep_link(&owned));
}

fn has_forbidden_path_chars(s: &str, reject_quotes: bool) -> bool {
    s.is_empty()
        || s.chars()
            .any(|c| c.is_control() || (reject_quotes && c == '"'))
}

#[cfg(any(target_os = "windows", test))]
fn strip_windows_verbatim_str(s: &str) -> String {
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        s.to_owned()
    }
}

#[cfg(any(target_os = "windows", test))]
fn windows_select_raw_arg(path: &str) -> Option<String> {
    let clean = strip_windows_verbatim_str(path);
    if has_forbidden_path_chars(&clean, true) {
        return None;
    }
    Some(format!("/select,\"{clean}\""))
}

#[cfg(any(target_os = "windows", test))]
fn windows_open_folder_raw_arg(path: &str) -> Option<String> {
    let clean = strip_windows_verbatim_str(path);
    if has_forbidden_path_chars(&clean, true) {
        return None;
    }
    Some(format!("\"{clean}\""))
}

fn sanitize_fs_path(path: &Path) -> Option<PathBuf> {
    let raw = path.to_str()?;
    let reject_quotes = cfg!(target_os = "windows");
    if has_forbidden_path_chars(raw, reject_quotes) {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    let canonical_str = canonical.to_str()?;
    #[cfg(target_os = "windows")]
    let normalized = PathBuf::from(strip_windows_verbatim_str(canonical_str));
    #[cfg(not(target_os = "windows"))]
    let normalized = {
        let _ = canonical_str;
        canonical
    };
    let final_str = normalized.to_str()?;
    if has_forbidden_path_chars(final_str, reject_quotes) {
        return None;
    }
    Some(normalized)
}

fn validate_folder_path(path: &Path) -> Option<PathBuf> {
    let normalized = sanitize_fs_path(path)?;
    normalized.is_dir().then_some(normalized)
}

fn validate_reveal_path(path: &Path) -> Option<PathBuf> {
    sanitize_fs_path(path)
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn encode_file_uri(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    if !s.starts_with('/') || has_forbidden_path_chars(s, false) {
        return None;
    }
    let mut uri = String::with_capacity(7 + s.len() + 16);
    uri.push_str("file://");
    for &b in s.as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/');
        if safe {
            uri.push(char::from(b));
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    Some(uri)
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn linux_dbus_show_items_args(path: &Path) -> Option<Vec<String>> {
    let uri = encode_file_uri(path)?;
    Some(vec![
        "--session".to_owned(),
        "--print-reply".to_owned(),
        "--reply-timeout=3000".to_owned(),
        "--dest=org.freedesktop.FileManager1".to_owned(),
        "/org/freedesktop/FileManager1".to_owned(),
        "org.freedesktop.FileManager1.ShowItems".to_owned(),
        format!("array:string:{uri}"),
        "string:".to_owned(),
    ])
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn linux_reveal_fallback_dir(path: &Path) -> &Path {
    if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    }
}

#[cfg(target_os = "macos")]
fn launch_open_folder(dir: &Path) {
    let _ = Command::new("open")
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "windows")]
fn launch_open_folder(dir: &Path) {
    use std::os::windows::process::CommandExt as _;
    let Some(raw) = dir.to_str().and_then(windows_open_folder_raw_arg) else {
        return;
    };
    let _ = Command::new("explorer.exe")
        .raw_arg(raw)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn launch_open_folder(dir: &Path) {
    let _ = Command::new("xdg-open")
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "macos")]
fn launch_reveal_path(path: &Path) {
    let _ = Command::new("open")
        .arg("-R")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "windows")]
fn launch_reveal_path(path: &Path) {
    use std::os::windows::process::CommandExt as _;
    let Some(raw) = path.to_str().and_then(windows_select_raw_arg) else {
        return;
    };
    let _ = Command::new("explorer.exe")
        .raw_arg(raw)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn launch_reveal_path(path: &Path) {
    let showed = linux_dbus_show_items_args(path).is_some_and(|args| {
        Command::new("dbus-send")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    });
    if !showed {
        launch_open_folder(linux_reveal_fallback_dir(path));
    }
}

/// Opens an existing directory `path` in the OS file manager on a detached worker thread with the
/// shared 1-second monotonic debounce so it never blocks the DAW UI thread.
///
/// Returns `false` if `path` does not exist, is not a directory, fails validation, is blocked
/// by the active debounce cooldown, or external OS side effects are denied via
/// [`morf_os::external::deny`].
#[must_use]
pub fn open_folder(path: &Path) -> bool {
    if morf_os::external::denied() {
        return false;
    }
    let Some(canonical) = validate_folder_path(path) else {
        return false;
    };
    if !try_claim_cooldown(monotonic_ms(), &LAST_OPEN_MS) {
        return false;
    }
    std::thread::Builder::new()
        .name("morf-open-folder".into())
        .spawn(move || launch_open_folder(&canonical))
        .is_ok()
}

/// Reveals and selects an existing file or directory `path` in the OS file manager (`explorer.exe
/// /select,<path>` on Windows, `open -R <path>` on macOS, `org.freedesktop.FileManager1.ShowItems`
/// via `dbus-send` with `xdg-open` parent fallback on Linux) on a detached worker thread with the
/// shared 1-second monotonic debounce.
///
/// Returns `false` if `path` does not exist, fails validation, is blocked by the active
/// debounce cooldown, or external OS side effects are denied via [`morf_os::external::deny`].
#[must_use]
pub fn reveal_in_file_manager(path: &Path) -> bool {
    if morf_os::external::denied() {
        return false;
    }
    let Some(canonical) = validate_reveal_path(path) else {
        return false;
    };
    if !try_claim_cooldown(monotonic_ms(), &LAST_OPEN_MS) {
        return false;
    }
    std::thread::Builder::new()
        .name("morf-reveal-path".into())
        .spawn(move || launch_reveal_path(&canonical))
        .is_ok()
}

/// Synchronizes the process-wide anonymous diagnostics auto-upload setting when `toggled` is
/// `Some(enabled)` and returns the current effective setting.
#[must_use]
pub fn sync_diagnostics_setting(toggled: Option<bool>) -> bool {
    if let Some(enabled) = toggled {
        moose_core::diagnostics::set_auto_upload_enabled(enabled);
    }
    moose_core::diagnostics::auto_upload_enabled()
}

/// Appends zero-PII plugin UTM query parameters (`utm_source`, `utm_medium=plugin`,
/// `utm_campaign`, `utm_content=vX.Y.Z_<tier>`) to `base_url`, stripping any pre-release or build
/// metadata from `pkg_version` and preserving any existing query string or fragment.
#[must_use]
pub fn append_plugin_utm(
    base_url: &str,
    source: &str,
    campaign: &str,
    pkg_version: &str,
    tier: &str,
) -> String {
    let core = pkg_version.split(['-', '+']).next().unwrap_or(pkg_version);
    let mut parts = core.split('.');
    let maj: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let min: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let pat: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let (without_frag, frag) = match base_url.split_once('#') {
        Some((base, f)) => (base, Some(f)),
        None => (base_url, None),
    };
    let sep = if without_frag.contains('?') { '&' } else { '?' };
    let mut url = String::with_capacity(without_frag.len() + 96);
    url.push_str(without_frag);
    let _ = write!(
        url,
        "{sep}utm_source={source}&utm_medium=plugin&utm_campaign={campaign}&utm_content=v{maj}.{min}.{pat}_{tier}"
    );
    if let Some(f) = frag {
        url.push('#');
        url.push_str(f);
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_allowed_and_blocked_urls() {
        assert_eq!(
            classify_url("https://matari-audio.com/morf?utm_source=morf&utm_medium=plugin"),
            Some(AllowedUrl::Http)
        );
        assert_eq!(
            classify_url(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            ),
            Some(AllowedUrl::OsDeepLink)
        );
        assert_eq!(classify_url("musehub://open"), Some(AllowedUrl::OsDeepLink));
        assert_eq!(classify_url("file:///etc/passwd"), None);
        assert_eq!(classify_url("javascript:alert(1)"), None);
        assert_eq!(
            classify_url("https://matari-audio.com/morf --proxy-server=evil"),
            None
        );
        assert_eq!(classify_url("https://matari-audio.com/morf\"&calc"), None);
        assert_eq!(classify_url("https://matari-audio.com/morf`id`"), None);
        assert_eq!(classify_url(""), None);
    }

    #[test]
    fn cooldown_blocks_rapid_double_clicks() {
        let state = AtomicU64::new(0);
        assert!(try_claim_cooldown(1, &state));
        assert!(!try_claim_cooldown(500, &state));
        assert!(!try_claim_cooldown(1_000, &state));
        assert!(try_claim_cooldown(1_001, &state));
    }

    #[test]
    fn appends_plugin_utm_cleanly() {
        assert_eq!(
            append_plugin_utm(
                "https://relay.matari-audio.com/room-42",
                "relay",
                "listen_page",
                "0.6.0-rc.1+abc",
                "free",
            ),
            "https://relay.matari-audio.com/room-42?utm_source=relay&utm_medium=plugin&utm_campaign=listen_page&utm_content=v0.6.0_free"
        );
        assert_eq!(
            append_plugin_utm(
                "https://relay.matari-audio.com/room-42?v=1#top",
                "relay",
                "listen_page",
                "0.6.0",
                "free",
            ),
            "https://relay.matari-audio.com/room-42?v=1&utm_source=relay&utm_medium=plugin&utm_campaign=listen_page&utm_content=v0.6.0_free#top"
        );
    }

    #[test]
    fn strips_windows_verbatim_prefixes_and_formats_select_arg() {
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\C:\Users\Alex\My Presets\init.wav"),
            r"C:\Users\Alex\My Presets\init.wav"
        );
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\UNC\nas\audio\kit.wav"),
            r"\\nas\audio\kit.wav"
        );
        assert_eq!(
            windows_select_raw_arg(r"\\?\C:\My Folder\a,b & c.wav").as_deref(),
            Some(r#"/select,"C:\My Folder\a,b & c.wav""#)
        );
        assert_eq!(
            windows_open_folder_raw_arg(r"\\?\C:\My,Presets").as_deref(),
            Some(r#""C:\My,Presets""#),
            "folder paths with commas must be quoted for explorer.exe"
        );
        assert_eq!(
            windows_open_folder_raw_arg(r#"C:\bad"quote"#),
            None,
            "double quotes must be rejected for folder args too"
        );
        assert_eq!(
            windows_select_raw_arg(r#"C:\bad"quote\file.wav"#),
            None,
            "double quotes must be rejected to prevent argument injection"
        );
        assert_eq!(
            windows_select_raw_arg("C:\\bad\nnewline"),
            None,
            "control characters must be rejected"
        );
    }

    #[test]
    fn encodes_linux_file_uri_and_dbus_args_safely() {
        let p = Path::new("/tmp/My Presets/a,b#1?x%20/café.wav");
        let uri = encode_file_uri(p).expect("valid absolute path");
        assert_eq!(
            uri, "file:///tmp/My%20Presets/a%2Cb%231%3Fx%2520/caf%C3%A9.wav",
            "spaces, commas, #, ?, %, and UTF-8 bytes must be percent-encoded"
        );
        let args = linux_dbus_show_items_args(p).expect("dbus args");
        assert_eq!(args.len(), 8);
        assert_eq!(args[2], "--reply-timeout=3000");
        assert_eq!(args[5], "org.freedesktop.FileManager1.ShowItems");
        assert_eq!(
            args[6],
            "array:string:file:///tmp/My%20Presets/a%2Cb%231%3Fx%2520/caf%C3%A9.wav"
        );
        assert_eq!(args[7], "string:");
        assert_eq!(
            encode_file_uri(Path::new("relative/path.wav")),
            None,
            "relative paths must be rejected"
        );
        assert_eq!(
            encode_file_uri(Path::new("/tmp/bad\npath")),
            None,
            "control characters must be rejected"
        );
    }

    #[test]
    fn validates_paths_and_does_not_burn_cooldown_on_invalid_targets() {
        let missing = std::env::temp_dir().join("moose-morf-kit-does-not-exist-xyz-999");
        let _ = std::fs::remove_file(&missing);
        let _ = std::fs::remove_dir_all(&missing);

        assert_eq!(validate_folder_path(&missing), None);
        assert_eq!(validate_reveal_path(&missing), None);
        assert!(!open_folder(&missing));
        assert!(!reveal_in_file_manager(&missing));
        assert!(!open_folder(Path::new("")));
        assert!(!reveal_in_file_manager(Path::new("bad\0nul")));

        // A real temporary file is valid for reveal_in_file_manager, but rejected by open_folder.
        let dir = std::env::temp_dir().join(format!("moose-morf-kit-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("sample.wav");
        std::fs::write(&file, b"ok").expect("write temp file");

        assert!(validate_folder_path(&dir).is_some());
        assert_eq!(validate_folder_path(&file), None);
        assert!(validate_reveal_path(&file).is_some());
        assert_eq!(
            linux_reveal_fallback_dir(&file),
            dir.as_path(),
            "Linux fallback for a file must target its parent directory"
        );
        assert_eq!(
            linux_reveal_fallback_dir(&dir),
            dir.as_path(),
            "Linux fallback for a directory must target the directory itself"
        );

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn sync_diagnostics_setting_reads_and_updates_auto_upload_flag() {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                moose_core::diagnostics::set_auto_upload_enabled(self.0);
            }
        }
        let original = sync_diagnostics_setting(None);
        let _guard = Restore(original);

        assert!(!sync_diagnostics_setting(Some(false)));
        assert!(!sync_diagnostics_setting(None));
        assert!(sync_diagnostics_setting(Some(true)));
        assert!(sync_diagnostics_setting(None));
    }

    #[test]
    fn external_deny_short_circuits_open_url_folder_and_reveal() {
        let dir =
            std::env::temp_dir().join(format!("moose-morf-kit-deny-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("sample.wav");
        std::fs::write(&file, b"ok").expect("write temp file");

        // Confirm paths are genuinely valid so rejection comes strictly from `external::deny()`.
        assert!(validate_folder_path(&dir).is_some());
        assert!(validate_reveal_path(&file).is_some());

        morf_os::external::deny();
        assert!(morf_os::external::denied());

        let before_ms = LAST_OPEN_MS.load(Ordering::Acquire);
        open_url("https://example.com/docs");
        assert_eq!(
            LAST_OPEN_MS.load(Ordering::Acquire),
            before_ms,
            "denied open_url must return before claiming cooldown or spawning a launcher"
        );
        assert!(
            !open_folder(&dir),
            "denied open_folder must return false without launching file manager"
        );
        assert!(
            !reveal_in_file_manager(&file),
            "denied reveal_in_file_manager must return false without launching file manager"
        );
        assert_eq!(
            LAST_OPEN_MS.load(Ordering::Acquire),
            before_ms,
            "denied folder/reveal calls must not claim cooldown"
        );
        assert!(
            crate::update_prompt::UpdatePrompt::for_current_plugin().is_none(),
            "denied update prompt must not initialize update checker or installer"
        );

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }
}
