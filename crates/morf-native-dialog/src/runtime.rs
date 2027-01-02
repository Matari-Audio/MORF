//! Cross-platform non-blocking file dialog runtime, single-active-dialog slot,
//! and window/instance teardown ownership.
//!
//! - On Linux with feature `xdg-portal`, [`DialogRuntime`] routes requests through
//!   `crate::portal::DialogService` (per-worker Tokio runtime, instant D-Bus
//!   `Request.Close` cancellation, zero global reactor thread leak on plugin unload)
//!   and falls back to cancelable `zenity`/`kdialog` subprocesses when no portal is
//!   available on minimal window managers.
//! - On macOS and Windows, requests execute via [`run_blocking`] (`rfd::FileDialog`)
//!   on a dedicated worker thread that is detached on teardown so AppKit main-thread
//!   dispatch never deadlocks and host UI threads never stall waiting on modal panels.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::{DialogKind, DialogRequest, DialogResult};

/// Default teardown grace window when detaching pinned plugin images.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

type CancelHook = Box<dyn FnOnce() + Send>;

/// Error reported by [`DialogSlot::poll`] when the background worker stopped
/// without delivering a result (for example, after cancellation or panic).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogSlotError {
    /// The dialog worker channel disconnected without sending a value.
    Disconnected,
}

impl fmt::Display for DialogSlotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => f.write_str("file dialog worker stopped"),
        }
    }
}

impl std::error::Error for DialogSlotError {}

/// Non-blocking, idempotent cancellation token for a single dialog job.
#[derive(Clone, Default)]
pub struct DialogCancel {
    shared: Arc<CancelState>,
}

#[derive(Default)]
struct CancelState {
    flag: Arc<AtomicBool>,
    #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
    portal: Mutex<Option<crate::portal::CancelHandle>>,
    hooks: Mutex<Vec<CancelHook>>,
}

impl fmt::Debug for DialogCancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialogCancel")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl DialogCancel {
    /// Create a fresh cancellation token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
    pub(crate) fn with_portal(portal: crate::portal::CancelHandle) -> Self {
        Self {
            shared: Arc::new(CancelState {
                portal: Mutex::new(Some(portal)),
                ..Default::default()
            }),
        }
    }

    /// Underlying shared cancellation flag for cooperative background reads.
    #[must_use]
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shared.flag)
    }

    /// Register a one-shot cleanup hook to run immediately on [`Self::cancel`].
    /// If already cancelled, `hook` executes immediately.
    pub fn on_cancel(&self, hook: impl FnOnce() + Send + 'static) {
        let mut hooks = self
            .shared
            .hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.shared.flag.load(Ordering::Acquire) {
            drop(hooks);
            hook();
        } else {
            hooks.push(Box::new(hook));
        }
    }

    /// True once [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
        {
            self.shared.flag.load(Ordering::Acquire)
                || self
                    .shared
                    .portal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(crate::portal::CancelHandle::is_cancelled)
        }
        #[cfg(not(all(target_os = "linux", feature = "xdg-portal")))]
        {
            self.shared.flag.load(Ordering::Acquire)
        }
    }

    /// Cancel the dialog immediately. Safe to call repeatedly and from host close callbacks.
    pub fn cancel(&self) {
        self.shared.flag.store(true, Ordering::Release);
        #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
        let portal = self
            .shared
            .portal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
        if let Some(portal) = portal {
            portal.cancel();
        }
        let hooks = {
            let mut guard = self
                .shared
                .hooks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for hook in hooks {
            hook();
        }
    }
}

/// Execute a [`DialogRequest`] synchronously on the calling thread via `rfd`.
///
/// Always call this from a background worker thread (or via [`DialogSlot`] /
/// [`DialogRuntime`]) so the host UI thread stays responsive.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub fn run_blocking(request: &DialogRequest) -> DialogResult {
    if morf_os::external::denied() {
        return Ok(None);
    }
    let mut dialog = rfd::FileDialog::new();
    if !request.title.is_empty() {
        dialog = dialog.set_title(&request.title);
    }
    if let Some(dir) = &request.directory {
        dialog = dialog.set_directory(dir);
    }
    for filter in &request.filters {
        if !filter.extensions.is_empty() {
            let exts: Vec<&str> = filter
                .extensions
                .iter()
                .map(|ext| ext.trim_start_matches('.'))
                .collect();
            dialog = dialog.add_filter(&filter.name, &exts);
        }
    }
    let paths = match &request.kind {
        DialogKind::OpenFile { multiple: false } => dialog.pick_file().map(|p| vec![p]),
        DialogKind::OpenFile { multiple: true } => dialog.pick_files(),
        DialogKind::SaveFile { file_name } => {
            if let Some(name) = file_name {
                dialog = dialog.set_file_name(name);
            }
            dialog.save_file().map(|p| vec![p])
        }
        DialogKind::PickFolder { multiple: false } => dialog.pick_folder().map(|p| vec![p]),
        DialogKind::PickFolder { multiple: true } => dialog.pick_folders(),
    };
    Ok(paths)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub fn run_blocking(_request: &DialogRequest) -> DialogResult {
    if morf_os::external::denied() {
        return Ok(None);
    }
    Err("Native file dialogs are not supported on this platform".into())
}

/// Execute a [`DialogRequest`] synchronously on the calling thread via [`run_blocking`] and
/// return the first selected path (`Ok(None)` when cancelled).
pub fn run_blocking_single(request: &DialogRequest) -> Result<Option<PathBuf>, String> {
    run_blocking(request).map(|paths| paths.and_then(|list| list.into_iter().next()))
}

/// Maximum bytes captured from a Linux dialog subprocess's `stderr` (bounded so verbose toolkit
/// logs can never grow unboundedly while still capturing display/init errors).
#[cfg(any(target_os = "linux", test))]
const MAX_LINUX_DIALOG_STDERR_BYTES: usize = 4096;

/// Maximum characters included from sanitized stderr in a surfaced dialog error string.
#[cfg(any(target_os = "linux", test))]
const MAX_LINUX_DIALOG_ERR_SUMMARY_CHARS: usize = 200;

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxDialogBackend {
    Zenity,
    Kdialog,
}

#[cfg(any(target_os = "linux", test))]
impl LinuxDialogBackend {
    const fn name(self) -> &'static str {
        match self {
            Self::Zenity => "zenity",
            Self::Kdialog => "kdialog",
        }
    }
}

/// Parses newline-delimited dialog stdout paths while stripping ONLY line terminators (`\r`, `\n`),
/// preserving valid leading and trailing spaces in filenames (e.g. `"  song  .wav "`).
#[cfg(any(target_os = "linux", test))]
fn parse_linux_dialog_paths(output: &str) -> Option<Vec<PathBuf>> {
    let paths: Vec<PathBuf> = output
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    (!paths.is_empty()).then_some(paths)
}

/// Normalizes captured stderr bytes into a single-line string with control characters and
/// whitespace collapsed (WITHOUT display truncation) so failure signatures anywhere in the
/// bounded 4 KiB capture are evaluated accurately before truncating for display.
#[cfg(any(target_os = "linux", test))]
fn normalize_linux_dialog_stderr(bytes: &[u8]) -> String {
    let bounded = &bytes[..bytes.len().min(MAX_LINUX_DIALOG_STDERR_BYTES)];
    let text = String::from_utf8_lossy(bounded);
    let mut out = String::new();
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Truncates a normalized stderr string to at most [`MAX_LINUX_DIALOG_ERR_SUMMARY_CHARS`]
/// characters, optionally starting from a character offset so a late fatal error stays visible.
#[cfg(any(target_os = "linux", test))]
fn truncate_linux_dialog_stderr_summary(normalized: &str, start_byte: usize) -> String {
    let slice = normalized.get(start_byte..).unwrap_or(normalized);
    slice
        .chars()
        .take(MAX_LINUX_DIALOG_ERR_SUMMARY_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Specific fatal failure signatures in `zenity`/`kdialog` stderr when exiting with code 1.
/// Intentionally excludes overly broad tokens like `"error:"` so benign GTK CSS warnings
/// (e.g. `Theme parsing error:`) on an ordinary user cancel do not false-positive.
#[cfg(any(target_os = "linux", test))]
const LINUX_DIALOG_FATAL_STDERR_SIGNATURES: &[&str] = &[
    "cannot open display",
    "failed to open display",
    "unable to init server",
    "could not connect to display",
    "couldn't connect to display",
    "cannot connect to x server",
    "could not load the qt platform plugin",
    "no qt platform plugin could be initialized",
    "gtk-critical",
    "gdk-critical",
    "g-io-error",
    "segmentation fault",
    "aborted",
    "killed",
    "fatal",
    "permission denied",
    "no such file",
    "command not found",
    "dbus",
    "d-bus",
    "failed to launch",
];

/// Returns the byte offset in `normalized_stderr` of the first fatal failure signature if stderr
/// indicates a real display/toolkit/execution failure rather than benign desktop warnings.
#[cfg(any(target_os = "linux", test))]
fn find_linux_dialog_failure_offset(normalized_stderr: &str) -> Option<usize> {
    if normalized_stderr.is_empty() {
        return None;
    }
    let lower = normalized_stderr.to_ascii_lowercase();
    LINUX_DIALOG_FATAL_STDERR_SIGNATURES
        .iter()
        .filter_map(|needle| lower.find(needle))
        .min()
}

/// Classifies the completed result of a `zenity`/`kdialog` subprocess:
/// - `exit 0`: parses newline-delimited paths (preserving leading/trailing spaces) and propagates
///   any `stdout` I/O error instead of silently ignoring it.
/// - `exit 1` with empty/benign stderr: documented user cancel (`Ok(None)`).
/// - `exit 1` with fatal display/toolkit stderr (evaluated over the full bounded 4 KiB capture
///   before display truncation), any other non-zero exit code (e.g. `255`/`-1`, `5`, `2`, `127`),
///   or termination by signal (`exit_code == None`): returns an honest `Err(...)` with a sanitized
///   message.
#[cfg(any(target_os = "linux", test))]
fn classify_linux_dialog_result(
    backend: LinuxDialogBackend,
    exit_code: Option<i32>,
    signal: Option<i32>,
    stdout_res: Result<&str, &str>,
    stderr_bytes: &[u8],
) -> DialogResult {
    let name = backend.name();
    let normalized_stderr = normalize_linux_dialog_stderr(stderr_bytes);
    match exit_code {
        Some(0) => {
            let output = stdout_res
                .map_err(|err| format!("Linux file dialog ({name}) stdout read failed: {err}"))?;
            Ok(parse_linux_dialog_paths(output))
        }
        Some(1) => {
            if let Some(match_offset) = find_linux_dialog_failure_offset(&normalized_stderr) {
                let start = if normalized_stderr[..match_offset].chars().count()
                    < MAX_LINUX_DIALOG_ERR_SUMMARY_CHARS / 2
                {
                    0
                } else {
                    match_offset
                };
                let summary = truncate_linux_dialog_stderr_summary(&normalized_stderr, start);
                Err(format!(
                    "Linux file dialog ({name}) failed (exit 1): {summary}"
                ))
            } else {
                Ok(None)
            }
        }
        Some(code) => {
            let stderr_summary = truncate_linux_dialog_stderr_summary(&normalized_stderr, 0);
            if stderr_summary.is_empty() {
                Err(format!(
                    "Linux file dialog ({name}) failed with exit code {code}"
                ))
            } else {
                Err(format!(
                    "Linux file dialog ({name}) failed with exit code {code}: {stderr_summary}"
                ))
            }
        }
        None => {
            let stderr_summary = truncate_linux_dialog_stderr_summary(&normalized_stderr, 0);
            let sig_desc = match signal {
                Some(sig) => format!("terminated by signal {sig}"),
                None => "terminated abnormally".to_string(),
            };
            if stderr_summary.is_empty() {
                Err(format!("Linux file dialog ({name}) {sig_desc}"))
            } else {
                Err(format!(
                    "Linux file dialog ({name}) {sig_desc}: {stderr_summary}"
                ))
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn_linux_subprocess(
    request: &DialogRequest,
) -> Result<(std::process::Child, LinuxDialogBackend), String> {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new("zenity");
    cmd.arg("--file-selection")
        .arg(format!("--title={}", request.title))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match &request.kind {
        DialogKind::OpenFile { multiple } => {
            if *multiple {
                cmd.arg("--multiple").arg("--separator=\n");
            }
        }
        DialogKind::SaveFile { file_name } => {
            cmd.arg("--save").arg("--confirm-overwrite");
            if let Some(name) = file_name {
                cmd.arg(format!("--filename={name}"));
            }
        }
        DialogKind::PickFolder { multiple } => {
            cmd.arg("--directory");
            if *multiple {
                cmd.arg("--multiple").arg("--separator=\n");
            }
        }
    }
    if let Some(dir) = &request.directory
        && !matches!(request.kind, DialogKind::SaveFile { file_name: Some(_) })
    {
        cmd.arg(format!("--filename={}/", dir.display()));
    }
    for filter in &request.filters {
        if !filter.extensions.is_empty() {
            let globs = filter
                .extensions
                .iter()
                .map(|ext| format!("*.{}", ext.trim_start_matches('.')))
                .collect::<Vec<_>>()
                .join(" ");
            cmd.arg(format!("--file-filter={} | {globs}", filter.name));
        }
    }
    if let Ok(child) = cmd.spawn() {
        return Ok((child, LinuxDialogBackend::Zenity));
    }

    let mut kcmd = Command::new("kdialog");
    kcmd.arg("--title")
        .arg(&request.title)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match &request.kind {
        DialogKind::OpenFile { multiple } => {
            kcmd.arg("--getopenfilename");
            if *multiple {
                kcmd.arg("--multiple").arg("--separate-output");
            }
        }
        DialogKind::SaveFile { .. } => {
            kcmd.arg("--getsavefilename");
        }
        DialogKind::PickFolder { .. } => {
            kcmd.arg("--getexistingdirectory");
        }
    }
    if let Some(dir) = &request.directory {
        kcmd.arg(dir);
    } else {
        kcmd.arg(".");
    }
    kcmd.spawn()
        .map(|child| (child, LinuxDialogBackend::Kdialog))
        .map_err(|err| format!("Could not launch Linux file chooser (zenity/kdialog): {err}"))
}

#[cfg(target_os = "linux")]
struct LinuxSubprocessOutput {
    exit_code: Option<i32>,
    signal: Option<i32>,
    stdout_res: Result<String, String>,
    stderr_bytes: Vec<u8>,
}

#[cfg(target_os = "linux")]
fn collect_linux_subprocess_output(
    mut child: std::process::Child,
    cancel: &DialogCancel,
) -> Option<Result<LinuxSubprocessOutput, String>> {
    use std::io::Read as _;
    use std::os::unix::process::ExitStatusExt as _;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let gate = Arc::new(Mutex::new(Some(child)));
    let kill_gate = Arc::clone(&gate);
    cancel.on_cancel(move || {
        if let Some(child) = kill_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            let _ = child.kill();
        }
    });

    // Drain `stderr` concurrently (bounded at 4 KiB in memory, overflowing into `io::sink`) so a
    // verbose child process can never deadlock waiting on a full stderr pipe while we read stdout.
    let stderr_thread = stderr.map(|mut pipe| {
        std::thread::Builder::new()
            .name("morf-file-dialog-stderr".into())
            .spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe
                    .by_ref()
                    .take(MAX_LINUX_DIALOG_STDERR_BYTES as u64)
                    .read_to_end(&mut buf);
                let _ = std::io::copy(&mut pipe, &mut std::io::sink());
                buf
            })
            .ok()
    });

    let mut output = String::new();
    let stdout_res = match stdout {
        Some(mut pipe) => pipe
            .read_to_string(&mut output)
            .map(|_| output)
            .map_err(|err| err.to_string()),
        None => Ok(output),
    };

    let stderr_bytes = stderr_thread
        .flatten()
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    // Only this worker reaps the child, including after a cancellation.
    let mut child = gate.lock().unwrap_or_else(PoisonError::into_inner).take()?;
    let status = match child.wait() {
        Ok(status) => status,
        Err(err) => return Some(Err(err.to_string())),
    };
    if cancel.is_cancelled() {
        return None;
    }
    Some(Ok(LinuxSubprocessOutput {
        exit_code: status.code(),
        signal: status.signal(),
        stdout_res,
        stderr_bytes,
    }))
}

#[cfg(target_os = "linux")]
fn run_linux_subprocess(request: &DialogRequest, cancel: &DialogCancel) -> Option<DialogResult> {
    if morf_os::external::denied() {
        return Some(Ok(None));
    }
    if cancel.is_cancelled() {
        return None;
    }
    let (child, backend) = match spawn_linux_subprocess(request) {
        Ok(spawned) => spawned,
        Err(err) => return Some(Err(err)),
    };
    let collected = match collect_linux_subprocess_output(child, cancel)? {
        Ok(out) => out,
        Err(err) => return Some(Err(err)),
    };
    Some(classify_linux_dialog_result(
        backend,
        collected.exit_code,
        collected.signal,
        collected.stdout_res.as_deref().map_err(String::as_str),
        &collected.stderr_bytes,
    ))
}

/// Single-active-dialog non-blocking slot for editor views.
///
/// Guarantees at most one in-flight dialog per slot, wakes the editor when the
/// background worker finishes, clears automatically on [`Self::poll`], and
/// signals cancellation on [`Self::cancel`] or `Drop`.
pub struct DialogSlot<T> {
    pending: Option<SlotInner<T>>,
}

struct SlotInner<T> {
    rx: Receiver<T>,
    cancel: DialogCancel,
}

impl<T> fmt::Debug for DialogSlot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialogSlot")
            .field("pending", &self.pending.is_some())
            .finish()
    }
}

impl<T> Default for DialogSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> DialogSlot<T> {
    /// Empty slot with no active dialog.
    #[must_use]
    pub const fn new() -> Self {
        Self { pending: None }
    }

    /// True while a dialog worker is currently in flight.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Construct a slot fed by a synthetic receiver (useful for deterministic tests).
    #[must_use]
    pub fn from_receiver(rx: Receiver<T>) -> Self {
        Self {
            pending: Some(SlotInner {
                rx,
                cancel: DialogCancel::new(),
            }),
        }
    }

    /// Spawn arbitrary dialog work on a named worker thread if no dialog is active.
    ///
    /// Returns `Err` if a dialog is already pending or thread creation fails.
    pub fn spawn_waking(
        &mut self,
        thread_name: &str,
        work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<(), String>
    where
        T: Send + 'static,
    {
        if self.pending.is_some() {
            return Err("A file dialog is already open".into());
        }
        let cancel = DialogCancel::new();
        let flag = cancel.flag();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                let value = work(&flag);
                if !flag.load(Ordering::Acquire) {
                    let _ = tx.send(value);
                    wake();
                }
            })
            .map_err(|err| format!("Could not start file dialog worker: {err}"))?;
        self.pending = Some(SlotInner { rx, cancel });
        Ok(())
    }

    /// Spawn arbitrary dialog work without a wake callback.
    pub fn spawn(
        &mut self,
        thread_name: &str,
        work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
    ) -> Result<(), String>
    where
        T: Send + 'static,
    {
        self.spawn_waking(thread_name, work, || {})
    }

    /// Spawn a [`DialogRequest`] and map its [`DialogResult`] on the worker thread.
    pub fn spawn_request_mapped(
        &mut self,
        request: DialogRequest,
        map: impl FnOnce(DialogResult, &AtomicBool) -> T + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<(), String>
    where
        T: Send + 'static,
    {
        self.spawn_waking(
            "morf-file-dialog",
            move |cancelled| {
                let result = run_blocking(&request);
                map(result, cancelled)
            },
            wake,
        )
    }

    /// Spawn a single-path [`DialogRequest`] and map its `Result<Option<PathBuf>, String>` on the
    /// worker thread.
    pub fn spawn_single_mapped(
        &mut self,
        request: DialogRequest,
        map: impl FnOnce(Result<Option<PathBuf>, String>, &AtomicBool) -> T + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<(), String>
    where
        T: Send + 'static,
    {
        self.spawn_waking(
            "morf-file-dialog",
            move |cancelled| {
                let result = run_blocking_single(&request);
                map(result, cancelled)
            },
            wake,
        )
    }

    /// Non-blocking poll for completion. Clears the slot once a value arrives or
    /// the worker disconnects.
    pub fn poll(&mut self) -> Option<Result<T, DialogSlotError>> {
        let state = match self.pending.as_ref()?.rx.try_recv() {
            Ok(value) => Some(Ok(value)),
            Err(TryRecvError::Disconnected) => Some(Err(DialogSlotError::Disconnected)),
            Err(TryRecvError::Empty) => None,
        };
        if state.is_some() {
            self.pending = None;
        }
        state
    }

    /// Cancel any in-flight dialog and clear the slot.
    pub fn cancel(&mut self) {
        if let Some(inner) = self.pending.take() {
            inner.cancel.cancel();
        }
    }
}

impl DialogSlot<DialogResult> {
    /// Spawn a [`DialogRequest`] directly into this slot, invoking `wake` on finish.
    pub fn spawn_request(
        &mut self,
        request: DialogRequest,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<(), String> {
        self.spawn_request_mapped(request, |result, _| result, wake)
    }
}

impl DialogSlot<Result<Option<PathBuf>, String>> {
    /// Spawn a single-path [`DialogRequest`] directly into this slot, invoking `wake` on finish.
    pub fn spawn_single(
        &mut self,
        request: DialogRequest,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<(), String> {
        self.spawn_single_mapped(request, |result, _| result, wake)
    }
}

impl<T> DialogSlot<Result<T, String>> {
    /// Attach a [`PendingDialog`] spawned by [`DialogRuntime`] so [`Self::poll`], [`Self::cancel`],
    /// and `Drop` manage it with single-active-dialog guarantees.
    ///
    /// Returns `Err` if another dialog is already active in this slot (cancelling `pending` on
    /// drop).
    pub fn attach(&mut self, pending: PendingDialog<T>) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("A file dialog is already open".into());
        }
        let (rx, _cancelled, cancel) = pending.into_parts()?;
        self.pending = Some(SlotInner { rx, cancel });
        Ok(())
    }
}

impl<T> Drop for DialogSlot<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Per-editor-window dialog session. Closing the editor calls [`Self::cancel`],
/// immediately cancelling every dialog spawned under this session without
/// waiting on worker threads.
#[derive(Default)]
pub struct DialogSession {
    closed: AtomicBool,
    // The pending result (including into_parts) outlives the worker that sent it.
    jobs: Mutex<Vec<Weak<CancelState>>>,
}

impl fmt::Debug for DialogSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialogSession")
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl DialogSession {
    /// Create a fresh open session.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// True once [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Mark the session closed and cancel all active dialogs in it (idempotent).
    pub fn cancel(&self) {
        self.closed.store(true, Ordering::Release);
        let jobs = std::mem::take(&mut *self.jobs.lock().unwrap_or_else(PoisonError::into_inner));
        for shared in jobs.into_iter().filter_map(|job| job.upgrade()) {
            DialogCancel { shared }.cancel();
        }
    }

    fn register(&self, cancel: &DialogCancel) {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_closed() {
            drop(jobs);
            cancel.cancel();
        } else {
            jobs.retain(|weak| weak.strong_count() > 0);
            jobs.push(Arc::downgrade(&cancel.shared));
        }
    }
}

/// Handle to a dialog worker spawned by [`DialogRuntime`].
///
/// Dropping `PendingDialog` cancels the dialog unless [`Self::into_parts`]
/// transferred ownership to another job wrapper.
pub struct PendingDialog<T> {
    receive: Option<Receiver<Result<T, String>>>,
    cancel: Option<DialogCancel>,
    cancelled: Arc<AtomicBool>,
}

impl<T> fmt::Debug for PendingDialog<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingDialog")
            .field("cancelled", &self.cancelled.load(Ordering::Acquire))
            .finish()
    }
}

/// Raw parts returned by [`PendingDialog::into_parts`].
pub type PendingParts<T> = (Receiver<Result<T, String>>, Arc<AtomicBool>, DialogCancel);

type DialogWaiter = Box<dyn FnOnce(&DialogCancel) -> Option<DialogResult> + Send>;

impl<T> PendingDialog<T> {
    /// Non-blocking poll for the processed dialog result.
    pub fn try_recv(&self) -> Result<Result<T, String>, TryRecvError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(TryRecvError::Disconnected);
        }
        self.receive
            .as_ref()
            .ok_or(TryRecvError::Disconnected)?
            .try_recv()
    }

    /// Cancel the dialog immediately.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }

    /// Transfer the raw receiver, shared cancellation flag, and cancel token
    /// without triggering cancellation on drop.
    pub fn into_parts(mut self) -> Result<PendingParts<T>, String> {
        let receive = self
            .receive
            .take()
            .ok_or("The file dialog has no receiver")?;
        let cancel = self
            .cancel
            .take()
            .ok_or("The file dialog has no cancel handle")?;
        Ok((receive, Arc::clone(&self.cancelled), cancel))
    }
}

impl<T> Drop for PendingDialog<T> {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            self.cancelled.store(true, Ordering::Release);
            cancel.cancel();
        }
    }
}

struct WorkerSignal {
    done: Mutex<bool>,
    cv: Condvar,
}

impl WorkerSignal {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn notify(&self) {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        *done = true;
        self.cv.notify_all();
    }

    fn wait_until(&self, deadline: Instant) -> bool {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        while !*done {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, result) = self
                .cv
                .wait_timeout(done, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            done = guard;
            if result.timed_out() {
                return *done;
            }
        }
        true
    }
}

struct WorkerGuard(Arc<WorkerSignal>);

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.notify();
    }
}

struct WorkerEntry {
    handle: JoinHandle<()>,
    cancel: DialogCancel,
    cancelable: bool,
    signal: Option<Arc<WorkerSignal>>,
}

#[derive(Default)]
struct Workers {
    closing: bool,
    handles: Vec<WorkerEntry>,
}

/// Plugin-instance-scoped dialog runtime that owns dialog workers until plugin
/// teardown while letting editor windows open and close freely via [`DialogSession`].
#[derive(Default)]
pub struct DialogRuntime {
    #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
    portal: Arc<crate::portal::DialogService>,
    workers: Mutex<Workers>,
    session: Mutex<Option<Weak<DialogSession>>>,
}

impl fmt::Debug for DialogRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("DialogRuntime")
            .field("closing", &workers.closing)
            .field("active_workers", &workers.handles.len())
            .finish()
    }
}

impl DialogRuntime {
    /// Create a fresh runtime.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Access the underlying Linux XDG portal service when `xdg-portal` is active.
    #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
    #[must_use]
    pub fn portal_service(&self) -> &Arc<crate::portal::DialogService> {
        &self.portal
    }

    /// Record the currently open editor window's session.
    pub fn attach_session(&self, session: &Arc<DialogSession>) {
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Arc::downgrade(session));
    }

    /// Retrieve the currently attached live session, if any.
    #[must_use]
    pub fn current_session(&self) -> Option<Arc<DialogSession>> {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()?
            .upgrade()
    }

    /// True after [`Self::shutdown`] or [`Self::shutdown_with_grace`] has started.
    #[must_use]
    pub fn is_closing(&self) -> bool {
        self.workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closing
    }

    /// Number of tracked background worker handles currently owned by this runtime.
    #[must_use]
    pub fn active_worker_count(&self) -> usize {
        self.workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .handles
            .len()
    }

    /// Register an externally spawned cooperative worker thread with this runtime
    /// so plugin teardown cancels and drains it cleanly.
    pub fn register_worker(&self, handle: JoinHandle<()>, cancelled: Arc<AtomicBool>) {
        let cancel = DialogCancel {
            shared: Arc::new(CancelState {
                flag: cancelled,
                ..Default::default()
            }),
        };
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        if workers.closing {
            drop(workers);
            cancel.cancel();
            let _ = handle.join();
            return;
        }
        workers.handles.push(WorkerEntry {
            handle,
            cancel,
            cancelable: true,
            signal: None,
        });
    }

    #[cfg(test)]
    fn register_non_cancelable_worker(&self, handle: JoinHandle<()>, cancelled: Arc<AtomicBool>) {
        let cancel = DialogCancel {
            shared: Arc::new(CancelState {
                flag: cancelled,
                ..Default::default()
            }),
        };
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        if workers.closing {
            drop(workers);
            cancel.cancel();
            return;
        }
        workers.handles.push(WorkerEntry {
            handle,
            cancel,
            cancelable: false,
            signal: None,
        });
    }

    /// Cancel all active dialogs and drain cancelable workers; non-cancelable OS
    /// modal workers (`rfd`) are detached immediately so main-thread teardown
    /// never deadlocks (macOS AppKit) or stalls (Windows/non-portal Linux).
    pub fn shutdown(&self) {
        self.shutdown_with_grace(DEFAULT_SHUTDOWN_GRACE, false);
    }

    /// Cancel all active dialogs and drain cancelable workers within `grace`.
    ///
    /// - Non-cancelable OS modal workers (`rfd::FileDialog`) are ALWAYS detached
    ///   after marking `cancelled = true` (their late results are discarded) so
    ///   calling teardown on a host UI/main thread never deadlocks.
    /// - Cancelable workers (Linux XDG portal, subprocess fallback, or cooperative
    ///   registered workers) are cancelled and awaited via condvar up to `grace`;
    ///   when `detach_on_timeout` is true (pinned plugin image), slow workers
    ///   detach past `grace` rather than blocking host teardown.
    pub fn shutdown_with_grace(&self, grace: Duration, detach_on_timeout: bool) {
        let entries = {
            let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
            if workers.closing {
                return;
            }
            workers.closing = true;
            std::mem::take(&mut workers.handles)
        };
        for entry in &entries {
            entry.cancel.cancel();
        }
        let deadline = Instant::now() + grace;
        #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
        {
            if detach_on_timeout {
                let portal = Arc::clone(&self.portal);
                let (done_tx, done_rx) = mpsc::channel();
                match std::thread::Builder::new()
                    .name("morf-dialog-shutdown".into())
                    .spawn(move || {
                        portal.shutdown();
                        let _ = done_tx.send(());
                    }) {
                    Ok(thread) => {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if done_rx.recv_timeout(remaining).is_ok() {
                            let _ = thread.join();
                        }
                    }
                    Err(_) => self.portal.shutdown(),
                }
            } else {
                self.portal.shutdown();
            }
        }
        for entry in entries {
            if !entry.cancelable {
                // Non-cancelable OS panel (e.g. macOS rfd running on AppKit main
                // thread or Windows modal IFileDialog): detach immediately so
                // teardown on the UI thread never deadlocks or hangs.
                drop(entry.handle);
                continue;
            }
            if detach_on_timeout {
                let finished = if let Some(signal) = &entry.signal {
                    signal.wait_until(deadline)
                } else {
                    while !entry.handle.is_finished() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    entry.handle.is_finished()
                };
                if finished {
                    let _ = entry.handle.join();
                }
            } else {
                let _ = entry.handle.join();
            }
        }
    }

    /// Spawn a file dialog under `session`, running `process` on the background
    /// worker thread with the first selected path (or `None` on cancel) and
    /// invoking `wake` when complete.
    pub fn spawn_single<T: Send + 'static>(
        &self,
        request: DialogRequest,
        session: &DialogSession,
        wake: impl FnOnce() + Send + 'static,
        process: impl FnOnce(Option<PathBuf>, &AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Result<PendingDialog<T>, String> {
        self.spawn_processed(request, session, wake, move |paths, cancelled| {
            process(paths.and_then(|v| v.into_iter().next()), cancelled)
        })
    }

    /// Spawn a file dialog under `session`, running `process` on the background
    /// worker thread with the selected paths (`None` on cancel) and invoking
    /// `wake` when complete.
    pub fn spawn_processed<T: Send + 'static>(
        &self,
        request: DialogRequest,
        session: &DialogSession,
        wake: impl FnOnce() + Send + 'static,
        process: impl FnOnce(Option<Vec<PathBuf>>, &AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Result<PendingDialog<T>, String> {
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        reap_finished(&mut workers.handles);
        if workers.closing {
            return Err("The plugin is closing".into());
        }
        if session.is_closed() {
            return Err("The editor window is closed".into());
        }

        #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
        let (cancel, cancelable, wait_dialog): (DialogCancel, bool, DialogWaiter) = {
            match self.portal.spawn(request.clone()) {
                Ok(job) => {
                    let cancel = DialogCancel::with_portal(job.cancel_handle());
                    let wait: DialogWaiter = Box::new(move |cancel: &DialogCancel| {
                        // Event-driven wait (zero busy-poll): wakes on completion or cancel().
                        match job.wait_result() {
                            None => None,
                            Some(Ok(paths)) => Some(Ok(paths)),
                            Some(Err(_portal_err)) if !cancel.is_cancelled() => {
                                // Minimal WMs without xdg-desktop-portal: fall back to
                                // cancelable zenity/kdialog subprocess.
                                run_linux_subprocess(&request, cancel)
                            }
                            Some(Err(err)) => Some(Err(err)),
                        }
                    });
                    (cancel, true, wait)
                }
                Err(_) => {
                    let cancel = DialogCancel::new();
                    let wait: DialogWaiter = Box::new(move |cancel: &DialogCancel| {
                        run_linux_subprocess(&request, cancel)
                    });
                    (cancel, true, wait)
                }
            }
        };

        #[cfg(all(target_os = "linux", not(feature = "xdg-portal")))]
        let (cancel, cancelable, wait_dialog): (DialogCancel, bool, DialogWaiter) = {
            let cancel = DialogCancel::new();
            let wait: DialogWaiter =
                Box::new(move |cancel: &DialogCancel| run_linux_subprocess(&request, cancel));
            (cancel, true, wait)
        };

        #[cfg(not(target_os = "linux"))]
        let (cancel, cancelable, wait_dialog): (DialogCancel, bool, DialogWaiter) = {
            let cancel = DialogCancel::new();
            let wait: DialogWaiter = Box::new(move |cancel: &DialogCancel| {
                if cancel.is_cancelled() {
                    return None;
                }
                Some(run_blocking(&request))
            });
            (cancel, false, wait)
        };

        let cancelled = cancel.flag();
        session.register(&cancel);
        let worker_cancel = cancel.clone();
        let worker_cancelled = Arc::clone(&cancelled);
        let signal = WorkerSignal::new();
        let worker_signal = Arc::clone(&signal);
        let (send, receive) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("morf-file-dialog".into())
            .spawn(move || {
                let _guard = WorkerGuard(worker_signal);
                if let Some(result) = wait_dialog(&worker_cancel)
                    && !worker_cancelled.load(Ordering::Acquire)
                {
                    let processed = result.and_then(|paths| process(paths, &worker_cancelled));
                    let _ = send.send(processed);
                    wake();
                }
            })
            .map_err(|err| err.to_string())?;
        workers.handles.push(WorkerEntry {
            handle,
            cancel: cancel.clone(),
            cancelable,
            signal: Some(signal),
        });
        Ok(PendingDialog {
            receive: Some(receive),
            cancel: Some(cancel),
            cancelled,
        })
    }
}

impl Drop for DialogRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn reap_finished(handles: &mut Vec<WorkerEntry>) {
    let mut i = 0;
    while i < handles.len() {
        if handles[i].handle.is_finished() {
            let entry = handles.swap_remove(i);
            let _ = entry.handle.join();
        } else {
            i += 1;
        }
    }
}

/// Tracks open Linux XDG portal editor windows so plugin teardown can cancel
/// every active window's chooser without borrowing editor state.
#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
#[derive(Default)]
pub struct DialogWindows {
    closed: AtomicBool,
    windows: Mutex<Vec<Weak<DialogWindow>>>,
}

#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
impl fmt::Debug for DialogWindows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialogWindows")
            .field("closed", &self.closed.load(Ordering::Acquire))
            .finish()
    }
}

#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
impl DialogWindows {
    /// Register a new editor window with an optional copied parent identity.
    #[must_use]
    pub fn open(&self, parent: Option<crate::Parent>) -> Arc<DialogWindow> {
        let closed = self.closed.load(Ordering::Acquire);
        let window = Arc::new(DialogWindow {
            parent,
            closed: AtomicBool::new(closed),
            cancellation: Mutex::new(None),
        });
        if !closed {
            let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
            windows.retain(|existing| existing.strong_count() > 0);
            if self.closed.load(Ordering::Acquire) {
                drop(windows);
                window.close();
            } else {
                windows.push(Arc::downgrade(&window));
            }
        }
        window
    }

    /// Close every tracked window and cancel any active portal dialogs.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let windows =
            std::mem::take(&mut *self.windows.lock().unwrap_or_else(PoisonError::into_inner));
        for window in windows {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        }
    }
}

/// One open editor window's portal dialog cancellation owner.
#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
pub struct DialogWindow {
    parent: Option<crate::Parent>,
    closed: AtomicBool,
    cancellation: Mutex<Option<crate::portal::CancelHandle>>,
}

#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
impl fmt::Debug for DialogWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialogWindow")
            .field("parent", &self.parent)
            .field("closed", &self.is_closed())
            .finish()
    }
}

#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
impl DialogWindow {
    /// Copied portal parent identity associated with this window, if any.
    #[must_use]
    pub fn parent(&self) -> Option<crate::Parent> {
        self.parent.clone()
    }

    /// True once this window has closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Mark the window closed and cancel its active portal dialog, if any.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let cancel = self
            .cancellation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    /// Attach a newly spawned portal dialog's cancel handle, cancelling any
    /// previous dialog owned by this window (or cancelling immediately if closed).
    pub fn attach(&self, cancel: crate::portal::CancelHandle) {
        let previous = {
            let mut slot = self
                .cancellation
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.is_closed() {
                Some(cancel)
            } else {
                slot.replace(cancel)
            }
        };
        if let Some(cancel) = previous {
            cancel.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_slot_enforces_single_active_dialog_and_wakes_on_completion() {
        let mut slot: DialogSlot<Option<PathBuf>> = DialogSlot::new();
        let woke = Arc::new(AtomicBool::new(false));
        let woke_worker = Arc::clone(&woke);
        let (gate_tx, gate_rx) = mpsc::channel::<()>();

        assert!(!slot.is_pending());
        slot.spawn_waking(
            "test-dialog",
            move |_| {
                let _ = gate_rx.recv();
                Some(PathBuf::from("/tmp/example.wav"))
            },
            move || {
                woke_worker.store(true, Ordering::Release);
            },
        )
        .expect("first spawn succeeds");

        assert!(slot.is_pending());
        assert!(
            slot.spawn("test-dialog-dup", |_| None).is_err(),
            "second concurrent spawn must be rejected"
        );
        assert!(slot.poll().is_none());

        gate_tx.send(()).expect("release worker");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut result = None;
        while Instant::now() < deadline {
            if let Some(r) = slot.poll() {
                result = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        assert_eq!(result, Some(Ok(Some(PathBuf::from("/tmp/example.wav")))));
        assert!(!slot.is_pending());
        while !woke.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(woke.load(Ordering::Acquire));
    }

    #[test]
    fn dialog_slot_reports_disconnect_and_clears() {
        let (tx, rx) = mpsc::channel::<Option<PathBuf>>();
        let mut slot = DialogSlot::from_receiver(rx);
        assert!(slot.is_pending());
        drop(tx);
        assert_eq!(slot.poll(), Some(Err(DialogSlotError::Disconnected)));
        assert!(!slot.is_pending());
    }

    #[test]
    fn dialog_slot_cancel_suppresses_late_wake_and_allows_respawn() {
        let mut slot: DialogSlot<u32> = DialogSlot::new();
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let woke = Arc::new(AtomicBool::new(false));
        let woke_worker = Arc::clone(&woke);
        let saw_cancel = Arc::new(AtomicBool::new(false));
        let saw_cancel_worker = Arc::clone(&saw_cancel);

        slot.spawn_waking(
            "test-cancel-dialog",
            move |cancelled| {
                let _ = gate_rx.recv();
                saw_cancel_worker.store(cancelled.load(Ordering::Acquire), Ordering::Release);
                let _ = done_tx.send(());
                7
            },
            move || {
                woke_worker.store(true, Ordering::Release);
            },
        )
        .expect("spawn succeeds");

        slot.cancel();
        assert!(!slot.is_pending());
        gate_tx.send(()).expect("release worker");
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker finishes");
        // Small margin for the worker closure to exit past the `if !flag` guard.
        std::thread::sleep(Duration::from_millis(10));
        assert!(saw_cancel.load(Ordering::Acquire));
        assert!(
            !woke.load(Ordering::Acquire),
            "cancelled dialog must not fire stale editor wake"
        );

        // Slot can immediately accept a fresh dialog after cancel.
        slot.spawn("test-respawn", |_| 99)
            .expect("respawn succeeds");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut out = None;
        while Instant::now() < deadline {
            if let Some(res) = slot.poll() {
                out = Some(res);
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(out, Some(Ok(99)));
        assert!(!slot.is_pending());
    }

    #[test]
    fn dialog_slot_attach_tracks_pending_dialog_and_cancels_on_clear() {
        let cancel = DialogCancel::new();
        let (tx, rx) = mpsc::channel();
        let pending = PendingDialog {
            receive: Some(rx),
            cancelled: cancel.flag(),
            cancel: Some(cancel.clone()),
        };

        let mut slot: DialogSlot<Result<PathBuf, String>> = DialogSlot::new();
        slot.attach(pending).expect("attach into idle slot");
        assert!(slot.is_pending());

        // Second attach while busy is rejected and cancels the rejected PendingDialog.
        let dup_cancel = DialogCancel::new();
        let (_dup_tx, dup_rx) = mpsc::channel::<Result<PathBuf, String>>();
        let dup_pending = PendingDialog {
            receive: Some(dup_rx),
            cancelled: dup_cancel.flag(),
            cancel: Some(dup_cancel.clone()),
        };
        assert!(slot.attach(dup_pending).is_err());
        assert!(
            dup_cancel.is_cancelled(),
            "rejected PendingDialog must cancel on drop"
        );

        tx.send(Ok(PathBuf::from("/tmp/picked.wav")))
            .expect("send result");
        assert_eq!(slot.poll(), Some(Ok(Ok(PathBuf::from("/tmp/picked.wav")))));
        assert!(!slot.is_pending());
        assert!(!cancel.is_cancelled());

        // Dropping/cancelling an attached pending dialog fires its cancel handle.
        let cancel2 = DialogCancel::new();
        let (_tx2, rx2) = mpsc::channel::<Result<PathBuf, String>>();
        let pending2 = PendingDialog {
            receive: Some(rx2),
            cancelled: cancel2.flag(),
            cancel: Some(cancel2.clone()),
        };
        slot.attach(pending2).expect("attach after poll");
        slot.cancel();
        assert!(cancel2.is_cancelled());
        assert!(!slot.is_pending());
    }

    #[test]
    fn dialog_runtime_teardown_drains_workers_and_rejects_new_spawns() {
        let runtime = Arc::new(DialogRuntime::new());
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let done = Arc::new(AtomicBool::new(false));
        let worker_done = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            while !worker_cancelled.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            worker_done.store(true, Ordering::Release);
        });
        runtime.register_worker(handle, cancelled);
        assert_eq!(runtime.active_worker_count(), 1);

        runtime.shutdown();
        assert!(done.load(Ordering::Acquire));
        assert!(runtime.is_closing());
        assert_eq!(runtime.active_worker_count(), 0);

        let session = DialogSession::new();
        let refused = runtime.spawn_single(
            DialogRequest::open_file("Closed"),
            &session,
            || {},
            |_, _| Ok(()),
        );
        assert!(refused.is_err());
    }

    #[test]
    fn shutdown_detaches_non_cancelable_workers_without_blocking() {
        let runtime = Arc::new(DialogRuntime::new());
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let cancelled = Arc::new(AtomicBool::new(false));
        let handle = std::thread::spawn(move || {
            // Simulates a blocking OS rfd panel waiting on user/main thread.
            let _ = release_rx.recv();
        });
        runtime.register_non_cancelable_worker(handle, Arc::clone(&cancelled));

        let start = Instant::now();
        runtime.shutdown();
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "shutdown must not block waiting on non-cancelable OS dialog threads"
        );
        assert!(cancelled.load(Ordering::Acquire));
        assert!(runtime.is_closing());
        let _ = release_tx.send(());
    }

    #[test]
    fn session_prunes_finished_jobs_and_unlocks_before_hooks() {
        let session = Arc::new(DialogSession::new());
        let finished = DialogCancel::new();
        let finished_flag = finished.flag();
        session.register(&finished);
        drop(finished);
        let queued = DialogCancel::new();
        session.register(&queued);
        let (send, receive) = mpsc::channel();
        send.send(Ok(42)).unwrap();
        drop(send);
        let pending = PendingDialog {
            receive: Some(receive),
            cancelled: queued.flag(),
            cancel: Some(queued),
        };
        let active = DialogCancel::new();
        let reentrant = session.clone();
        active.on_cancel(move || {
            assert!(reentrant.jobs.try_lock().is_ok());
            reentrant.cancel();
        });
        session.register(&active);
        assert_eq!(session.jobs.lock().unwrap().len(), 2);
        session.cancel();
        assert!(active.is_cancelled());
        assert!(!finished_flag.load(Ordering::Acquire));
        assert_eq!(pending.try_recv(), Err(TryRecvError::Disconnected));
    }

    #[test]
    fn cancel_hooks_fire_immediately_and_idempotently() {
        let cancel = DialogCancel::new();
        let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f1 = Arc::clone(&fired);
        cancel.on_cancel(move || {
            f1.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(fired.load(Ordering::Relaxed), 0);

        cancel.cancel();
        cancel.cancel();
        assert_eq!(fired.load(Ordering::Relaxed), 1);

        // Registering after cancellation runs immediately.
        let f2 = Arc::clone(&fired);
        cancel.on_cancel(move || {
            f2.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(fired.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn closed_session_rejects_spawns_and_reopen_replaces_session() {
        let runtime = Arc::new(DialogRuntime::new());
        let old = Arc::new(DialogSession::new());
        runtime.attach_session(&old);
        old.cancel();
        old.cancel();
        assert!(old.is_closed());

        let refused = runtime.spawn_single(
            DialogRequest::pick_folder("Closed"),
            &old,
            || {},
            |_, _| Ok(()),
        );
        assert!(refused.is_err());

        let fresh = Arc::new(DialogSession::new());
        runtime.attach_session(&fresh);
        assert!(!fresh.is_closed());
        assert!(
            runtime
                .current_session()
                .is_some_and(|s| Arc::ptr_eq(&s, &fresh))
        );
    }

    #[test]
    fn request_builders_populate_fields_cleanly() {
        let req = DialogRequest::save_file("Export", Some("tone.wav"))
            .with_directory(PathBuf::from("/tmp"))
            .with_filter("Audio", ["wav", "flac"]);
        assert_eq!(req.title, "Export");
        assert_eq!(
            req.kind,
            DialogKind::SaveFile {
                file_name: Some("tone.wav".into()),
            }
        );
        assert_eq!(req.directory, Some(PathBuf::from("/tmp")));
        assert_eq!(req.filters.len(), 1);
        assert_eq!(req.filters[0].extensions, vec!["wav", "flac"]);
    }

    #[test]
    fn linux_dialog_cancel_vs_error_and_trailing_space_paths() {
        // (a) Documented user cancel (exit 1 with empty or benign GTK theme stderr) -> Ok(None).
        assert_eq!(
            classify_linux_dialog_result(LinuxDialogBackend::Zenity, Some(1), None, Ok(""), b""),
            Ok(None)
        );
        assert_eq!(
            classify_linux_dialog_result(
                LinuxDialogBackend::Zenity,
                Some(1),
                None,
                Ok(""),
                b"Gtk-Message: 12:00:00.000: Failed to load module \"canberra-gtk-module\"\n"
            ),
            Ok(None)
        );
        assert_eq!(
            classify_linux_dialog_result(LinuxDialogBackend::Kdialog, Some(1), None, Ok(""), b""),
            Ok(None)
        );

        // (b) Crash / signal / error exit codes / fatal display stderr / stdout read error -> Err(...).
        let sig_err = classify_linux_dialog_result(
            LinuxDialogBackend::Zenity,
            None,
            Some(11),
            Ok(""),
            b"Segmentation fault\n",
        )
        .expect_err("signal termination must return Err");
        assert!(sig_err.contains("signal 11"), "got: {sig_err}");

        let exit255 = classify_linux_dialog_result(
            LinuxDialogBackend::Zenity,
            Some(255),
            None,
            Ok(""),
            b"Gtk-WARNING **: cannot open display: :99\r\n\x07",
        )
        .expect_err("zenity exit 255 must return Err");
        assert!(exit255.contains("exit code 255"), "got: {exit255}");
        assert!(exit255.contains("cannot open display"), "got: {exit255}");
        assert!(
            !exit255.chars().any(char::is_control),
            "stderr must be sanitized"
        );

        let exit5 =
            classify_linux_dialog_result(LinuxDialogBackend::Zenity, Some(5), None, Ok(""), b"")
                .expect_err("zenity exit 5 must return Err");
        assert!(exit5.contains("exit code 5"), "got: {exit5}");

        let fatal_exit1 = classify_linux_dialog_result(
            LinuxDialogBackend::Zenity,
            Some(1),
            None,
            Ok(""),
            b"Unable to init server: Could not connect: Connection refused\n",
        )
        .expect_err("exit 1 with fatal display error must return Err, not Ok(None)");
        assert!(
            fatal_exit1.contains("Unable to init server"),
            "got: {fatal_exit1}"
        );

        let io_err = classify_linux_dialog_result(
            LinuxDialogBackend::Kdialog,
            Some(0),
            None,
            Err("invalid UTF-8"),
            b"",
        )
        .expect_err("stdout read error must return Err");
        assert!(io_err.contains("stdout read failed"), "got: {io_err}");

        // Long stderr is cleanly bounded and sanitized.
        let huge_stderr = vec![b'E'; MAX_LINUX_DIALOG_STDERR_BYTES * 2];
        let bounded =
            truncate_linux_dialog_stderr_summary(&normalize_linux_dialog_stderr(&huge_stderr), 0);
        assert_eq!(bounded.len(), MAX_LINUX_DIALOG_ERR_SUMMARY_CHARS);

        // (c) Filenames with leading/trailing spaces survive round-trip intact (only \r/\n stripped).
        let spaced = classify_linux_dialog_result(
            LinuxDialogBackend::Zenity,
            Some(0),
            None,
            Ok("  song  .wav \n/tmp/  lead and trail  .flac \r\n"),
            b"",
        )
        .expect("exit 0 must succeed")
        .expect("paths must be Some");
        assert_eq!(
            spaced,
            vec![
                PathBuf::from("  song  .wav "),
                PathBuf::from("/tmp/  lead and trail  .flac "),
            ]
        );

        // (d) Benign GTK CSS Theme parsing warning on exit 1 MUST stay Ok(None) (user cancel).
        assert_eq!(
            classify_linux_dialog_result(
                LinuxDialogBackend::Zenity,
                Some(1),
                None,
                Ok(""),
                b"Gtk-WARNING **: 12:00:00.000: Theme parsing error: gtk.css:1:0: Expected a valid selector\n"
            ),
            Ok(None),
            "benign GTK Theme parsing error on exit 1 must not be misclassified as dialog failure"
        );

        // (e) Late fatal error appearing past 200 bytes of verbose GTK warnings (still inside 4 KiB
        // capture) MUST be classified as Err(...), not truncated into Ok(None)!
        let mut late_stderr = "Gtk-WARNING **: Theme parsing error: gtk.css:1:0: padding warning\n"
            .repeat(6)
            .into_bytes();
        assert!(late_stderr.len() > MAX_LINUX_DIALOG_ERR_SUMMARY_CHARS);
        late_stderr.extend_from_slice(b"Gtk-WARNING **: cannot open display: :99\n");
        let late_err = classify_linux_dialog_result(
            LinuxDialogBackend::Zenity,
            Some(1),
            None,
            Ok(""),
            &late_stderr,
        )
        .expect_err("fatal display error past 200 bytes must still return Err");
        assert!(
            late_err.contains("cannot open display"),
            "late fatal signature must be preserved in summary, got: {late_err}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_dialog_subprocess_drains_large_stdout_and_stderr_without_pipe_deadlock() {
        use std::process::{Command, Stdio};

        // Emit > 128 KiB to stderr BEFORE emitting > 128 KiB to stdout (exceeding the Linux 64 KiB
        // pipe buffer on both pipes) to prove concurrent stderr draining prevents deadlock.
        let child = Command::new("/bin/sh")
            .arg("-c")
            .arg("dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'E' >&2; dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'A'")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pipe-stress subprocess");

        let cancel = DialogCancel::new();
        let collected = collect_linux_subprocess_output(child, &cancel)
            .expect("subprocess should not be cancelled")
            .expect("subprocess should complete without I/O error");
        assert_eq!(collected.exit_code, Some(0));
        assert_eq!(collected.signal, None);
        let stdout = collected.stdout_res.expect("stdout must read cleanly");
        assert_eq!(stdout.len(), 128 * 1024);
        assert_eq!(
            collected.stderr_bytes.len(),
            MAX_LINUX_DIALOG_STDERR_BYTES,
            "captured stderr must be capped at 4 KiB while draining the rest of the pipe"
        );
    }
}
