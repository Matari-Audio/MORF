#![forbid(unsafe_code)]
//! Rotating structured diagnostics logger and OS-standard data paths for `moose-morf`.
//!
//! Uses only standard OS application data directories (`%LOCALAPPDATA%` on Windows,
//! `~/Library/Logs` & `~/Library/Caches` on macOS, XDG state/cache on Linux) with
//! bounded file rotation (`MAX_LOG_BYTES` x `MAX_ROTATED_FILES`). Never called from
//! audio threads.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const APP_DIR_NAME: &str = "MatariAudio";
const LOG_FILE_NAME: &str = "morf-editor.jsonl";
/// Maximum size of the active diagnostics log before rotation (512 KiB).
pub(crate) const MAX_LOG_BYTES: u64 = 512 * 1024;
/// Number of rotated backup log files kept alongside the active file.
pub(crate) const MAX_ROTATED_FILES: usize = 3;
/// Maximum buffered async log entries before oldest entries are evicted.
pub(crate) const MAX_PENDING_LOG_EVENTS: usize = 256;
/// Maximum distinct event signatures tracked in the bounded burst-dedupe table.
const MAX_DEDUPE_ENTRIES: usize = 32;
/// Cooldown window during which repeated identical `(level, event, detail)` records coalesce.
const DEDUPE_WINDOW: Duration = Duration::from_secs(5);
/// Idle duration after which the background writer thread exits cleanly so unloaded plugin DLLs/SOs
/// never leave permanently parked threads behind. It respawns automatically on the next event.
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(2);

static LOG_LOCK: Mutex<()> = Mutex::new(());
static ASYNC_WRITER: OnceLock<AsyncDiagWriter> = OnceLock::new();

struct PendingLogEvent {
    dir: PathBuf,
    level: String,
    event: String,
    detail: String,
    max_bytes: u64,
    max_rotated: usize,
    ts_ms: u128,
}

struct DedupeEntry {
    dir: PathBuf,
    level: String,
    event: String,
    detail: String,
    last_emit: Instant,
    suppressed: u64,
}

struct DiagQueueState {
    queue: VecDeque<PendingLogEvent>,
    dedupe: VecDeque<DedupeEntry>,
    dropped_oldest: u64,
    enqueued_seq: u64,
    flushed_seq: u64,
    paused: bool,
    worker_alive: bool,
    thread_name: String,
    #[cfg(test)]
    idle_timeout: Duration,
}

struct AsyncDiagInner {
    state: Mutex<DiagQueueState>,
    cv: Condvar,
    flushed_cv: Condvar,
}

#[derive(Clone)]
pub(crate) struct AsyncDiagWriter {
    inner: Arc<AsyncDiagInner>,
}

impl AsyncDiagWriter {
    fn global() -> &'static Self {
        ASYNC_WRITER.get_or_init(|| Self::new("morf-diag-log"))
    }

    pub(crate) fn new(name: &str) -> Self {
        let inner = Arc::new(AsyncDiagInner {
            state: Mutex::new(DiagQueueState {
                queue: VecDeque::new(),
                dedupe: VecDeque::new(),
                dropped_oldest: 0,
                enqueued_seq: 0,
                flushed_seq: 0,
                paused: false,
                worker_alive: false,
                thread_name: name.to_owned(),
                #[cfg(test)]
                idle_timeout: WORKER_IDLE_TIMEOUT,
            }),
            cv: Condvar::new(),
            flushed_cv: Condvar::new(),
        });
        Self { inner }
    }

    #[cfg(test)]
    pub(crate) fn spawn(name: &str) -> Self {
        Self::new(name)
    }

    fn ensure_worker_locked(inner: &Arc<AsyncDiagInner>, g: &mut DiagQueueState) -> bool {
        if g.worker_alive {
            return true;
        }
        let worker = Arc::clone(inner);
        let name = g.thread_name.clone();
        match std::thread::Builder::new()
            .name(name)
            .spawn(move || Self::worker_loop(worker))
        {
            Ok(_) => {
                g.worker_alive = true;
                true
            }
            Err(_) => {
                g.worker_alive = false;
                inner.flushed_cv.notify_all();
                false
            }
        }
    }

    fn worker_loop(worker: Arc<AsyncDiagInner>) {
        let mut batch = Vec::with_capacity(16);
        loop {
            let batch_seq = {
                let mut g = worker
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                #[cfg(test)]
                let timeout = g.idle_timeout;
                #[cfg(not(test))]
                let timeout = WORKER_IDLE_TIMEOUT;
                while g.paused || g.queue.is_empty() {
                    if g.queue.is_empty() {
                        g.flushed_seq = g.enqueued_seq;
                        worker.flushed_cv.notify_all();
                    }
                    let (next, wait_res) = worker
                        .cv
                        .wait_timeout(g, timeout)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    g = next;
                    if wait_res.timed_out() && g.queue.is_empty() && !g.paused {
                        g.worker_alive = false;
                        g.flushed_seq = g.enqueued_seq;
                        worker.flushed_cv.notify_all();
                        return;
                    }
                }
                batch.extend(g.queue.drain(..));
                g.enqueued_seq
            };
            for ev in batch.drain(..) {
                let _ = append_event_at(
                    &ev.dir,
                    ev.ts_ms,
                    &ev.level,
                    &ev.event,
                    &ev.detail,
                    ev.max_bytes,
                    ev.max_rotated,
                );
            }
            let mut g = worker
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if batch_seq > g.flushed_seq {
                g.flushed_seq = batch_seq;
                worker.flushed_cv.notify_all();
            }
        }
    }

    /// Enqueues one event without performing any filesystem I/O on the calling thread.
    /// Returns `true` if queued, or `false` if coalesced into the bounded dedupe window.
    pub(crate) fn enqueue(
        &self,
        dir: PathBuf,
        level: &str,
        event: &str,
        detail: &str,
        now: Instant,
    ) -> bool {
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let mut g = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut suppressed_suffix: u64 = 0;
        if let Some(pos) = g.dedupe.iter().position(|e| {
            e.dir == dir && e.level == level && e.event == event && e.detail == detail
        }) {
            let entry = &mut g.dedupe[pos];
            if now.saturating_duration_since(entry.last_emit) < DEDUPE_WINDOW {
                entry.suppressed = entry.suppressed.saturating_add(1);
                return false;
            }
            suppressed_suffix = entry.suppressed;
            entry.suppressed = 0;
            entry.last_emit = now;
        } else {
            if g.dedupe.len() >= MAX_DEDUPE_ENTRIES {
                g.dedupe.pop_front();
            }
            g.dedupe.push_back(DedupeEntry {
                dir: dir.clone(),
                level: level.to_owned(),
                event: event.to_owned(),
                detail: detail.to_owned(),
                last_emit: now,
                suppressed: 0,
            });
        }
        let final_detail = if suppressed_suffix > 0 {
            format!("{detail} (suppressed {suppressed_suffix})")
        } else {
            detail.to_owned()
        };
        if g.queue.len() >= MAX_PENDING_LOG_EVENTS {
            g.queue.pop_front();
            g.dropped_oldest = g.dropped_oldest.saturating_add(1);
        }
        g.enqueued_seq = g.enqueued_seq.wrapping_add(1);
        g.queue.push_back(PendingLogEvent {
            dir,
            level: level.to_owned(),
            event: event.to_owned(),
            detail: final_detail,
            max_bytes: MAX_LOG_BYTES,
            max_rotated: MAX_ROTATED_FILES,
            ts_ms,
        });
        if !g.paused {
            let _ = Self::ensure_worker_locked(&self.inner, &mut g);
        }
        self.inner.cv.notify_one();
        true
    }

    #[cfg(test)]
    fn set_paused(&self, paused: bool) {
        let mut g = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.paused = paused;
        if !paused && !g.queue.is_empty() {
            let _ = Self::ensure_worker_locked(&self.inner, &mut g);
        }
        self.inner.cv.notify_all();
    }

    #[cfg(test)]
    fn queue_len(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .queue
            .len()
    }

    #[cfg(test)]
    fn worker_alive(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .worker_alive
    }

    #[cfg(test)]
    fn set_idle_timeout(&self, timeout: Duration) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .idle_timeout = timeout;
    }

    #[cfg(test)]
    fn flush(&self) {
        let mut g = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = g.enqueued_seq;
        while g.flushed_seq < target {
            if !g.worker_alive && !Self::ensure_worker_locked(&self.inner, &mut g) {
                // Worker could not be spawned: never deadlock waiting on flushed_cv.
                break;
            }
            let (next, _) = self
                .inner
                .flushed_cv
                .wait_timeout(g, Duration::from_secs(5))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g = next;
        }
    }
}

/// Whether `MORF_FORCE_CPU` is enabled in the environment (`!= ""` and `!= "0"`).
#[must_use]
pub fn gpu_forced_cpu() -> bool {
    parse_truthy_env(std::env::var_os("MORF_FORCE_CPU").as_deref())
}

pub(crate) fn parse_truthy_env(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(raw) = value else { return false };
    let Some(s) = raw.to_str() else {
        return !raw.is_empty();
    };
    let trimmed = s.trim();
    !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("0")
        && !trimmed.eq_ignore_ascii_case("false")
        && !trimmed.eq_ignore_ascii_case("no")
        && !trimmed.eq_ignore_ascii_case("off")
}

/// Standard OS directory for structured rotating editor diagnostics logs.
#[must_use]
pub fn diagnostics_log_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("MORF_DIAGNOSTICS_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(override_dir).join("logs");
    }
    default_log_dir()
}

/// Standard OS directory for per-driver GPU crash sentinel markers.
#[must_use]
pub fn sentinel_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("MORF_DIAGNOSTICS_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(override_dir).join("sentinel");
    }
    default_sentinel_dir()
}

fn default_log_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local).join(APP_DIR_NAME).join("logs");
        }
        std::env::temp_dir().join(APP_DIR_NAME).join("logs")
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Logs")
                .join(APP_DIR_NAME);
        }
        std::env::temp_dir().join(APP_DIR_NAME).join("logs")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(state).join(APP_DIR_NAME).join("logs");
        }
        if let Some(cache) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(cache).join(APP_DIR_NAME).join("logs");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("state")
                .join(APP_DIR_NAME)
                .join("logs");
        }
        std::env::temp_dir().join(APP_DIR_NAME).join("logs")
    }
}

fn default_sentinel_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local).join(APP_DIR_NAME).join("sentinel");
        }
        std::env::temp_dir().join(APP_DIR_NAME).join("sentinel")
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Caches")
                .join(APP_DIR_NAME)
                .join("sentinel");
        }
        std::env::temp_dir().join(APP_DIR_NAME).join("sentinel")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(state).join(APP_DIR_NAME).join("sentinel");
        }
        if let Some(cache) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(cache).join(APP_DIR_NAME).join("sentinel");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("state")
                .join(APP_DIR_NAME)
                .join("sentinel");
        }
        std::env::temp_dir().join(APP_DIR_NAME).join("sentinel")
    }
}

/// Enqueues one structured JSONL event to the async rotating diagnostics writer
/// (zero synchronous filesystem I/O on the calling thread; bounded dedupe & drop-oldest queue).
pub(crate) fn log_event(level: &str, event: &str, detail: &str) {
    let dir = diagnostics_log_dir();
    let _ = AsyncDiagWriter::global().enqueue(dir, level, event, detail, Instant::now());
}

#[cfg(test)]
pub(crate) fn append_event_in(
    dir: &Path,
    level: &str,
    event: &str,
    detail: &str,
    max_bytes: u64,
    max_rotated: usize,
) -> std::io::Result<()> {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    append_event_at(dir, ts_ms, level, event, detail, max_bytes, max_rotated)
}

fn append_event_at(
    dir: &Path,
    ts_ms: u128,
    level: &str,
    event: &str,
    detail: &str,
    max_bytes: u64,
    max_rotated: usize,
) -> std::io::Result<()> {
    let _guard = LOG_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fs::create_dir_all(dir)?;
    let path = dir.join(LOG_FILE_NAME);
    if max_bytes > 0
        && let Ok(meta) = fs::metadata(&path)
        && meta.len() >= max_bytes
    {
        rotate_files(&path, max_rotated);
    }
    let pid = std::process::id();
    let mut line = String::with_capacity(96 + event.len() + detail.len());
    line.push_str("{\"ts_ms\":");
    line.push_str(&ts_ms.to_string());
    line.push_str(",\"pid\":");
    line.push_str(&pid.to_string());
    line.push_str(",\"os\":\"");
    push_json_escaped(&mut line, std::env::consts::OS);
    line.push_str("\",\"level\":\"");
    push_json_escaped(&mut line, level);
    line.push_str("\",\"event\":\"");
    push_json_escaped(&mut line, event);
    line.push_str("\",\"detail\":\"");
    push_json_escaped(&mut line, detail);
    line.push_str("\"}\n");

    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(line.as_bytes())
}

fn rotate_files(base: &Path, max_rotated: usize) {
    if max_rotated == 0 {
        let _ = fs::remove_file(base);
        return;
    }
    let oldest = rotated_path(base, max_rotated);
    let _ = fs::remove_file(&oldest);
    for idx in (1..max_rotated).rev() {
        let src = rotated_path(base, idx);
        let dst = rotated_path(base, idx + 1);
        if src.exists() {
            let _ = fs::rename(&src, &dst);
        }
    }
    if base.exists() {
        let _ = fs::rename(base, rotated_path(base, 1));
    }
}

fn rotated_path(base: &Path, index: usize) -> PathBuf {
    let mut s = base.as_os_str().to_os_string();
    s.push(format!(".{index}"));
    PathBuf::from(s)
}

fn push_json_escaped(out: &mut String, input: &str) {
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn parse_truthy_env_handles_empty_zero_and_enabled_values() {
        assert!(!parse_truthy_env(None));
        assert!(!parse_truthy_env(Some(OsStr::new(""))));
        assert!(!parse_truthy_env(Some(OsStr::new("0"))));
        assert!(parse_truthy_env(Some(OsStr::new("1"))));
        assert!(parse_truthy_env(Some(OsStr::new("true"))));
    }

    #[test]
    fn rotating_diagnostics_log_writes_escaped_jsonl_and_rotates_bounded() {
        let dir = std::env::temp_dir().join(format!("morf_diag_rot_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for i in 0..8 {
            append_event_in(
                &dir,
                "warn",
                "gpu.fallback",
                &format!("line \"#{i}\"\nnext"),
                120,
                2,
            )
            .expect("append diagnostics event");
        }
        let active = fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("read active log");
        assert!(active.contains("\"event\":\"gpu.fallback\""));
        assert!(active.contains("\\\"#7\\\"\\nnext"));
        assert!(
            dir.join(format!("{LOG_FILE_NAME}.1")).exists(),
            "first rotated backup must exist"
        );
        assert!(
            dir.join(format!("{LOG_FILE_NAME}.2")).exists(),
            "second rotated backup must exist"
        );
        assert!(
            !dir.join(format!("{LOG_FILE_NAME}.3")).exists(),
            "rotation must stay bounded to max_rotated"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_writer_does_no_sync_io_on_calling_thread_and_bounds_needs_full_bursts() {
        let dir = std::env::temp_dir().join(format!(
            "morf_diag_async_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&dir);

        let writer = AsyncDiagWriter::spawn("morf-diag-test");
        writer.set_paused(true);

        // 100 rapid NeedsFull / flap events with the same signature -> coalesced to 1 queued entry,
        // and zero filesystem directory/file creation happened synchronously on the caller thread.
        let t0 = Instant::now();
        let mut accepted = 0usize;
        for i in 0..100 {
            if writer.enqueue(
                dir.clone(),
                "warn",
                "gpu.fallback",
                "Vulkan: NeedsFullFrame retry flap",
                t0 + Duration::from_millis(i),
            ) {
                accepted += 1;
            }
        }
        assert_eq!(
            accepted, 1,
            "identical rapid NeedsFull flap events must coalesce"
        );
        assert_eq!(writer.queue_len(), 1);
        assert!(
            !dir.exists(),
            "enqueue must not perform synchronous filesystem I/O on the calling thread"
        );

        // After dedupe window expires, the suppressed count is flushed in the next event.
        assert!(writer.enqueue(
            dir.clone(),
            "warn",
            "gpu.fallback",
            "Vulkan: NeedsFullFrame retry flap",
            t0 + DEDUPE_WINDOW + Duration::from_millis(1),
        ));
        writer.set_paused(false);
        writer.flush();

        let content = fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("flushed log file");
        assert!(
            content.contains("suppressed 99"),
            "unexpected log: {content}"
        );
        assert_eq!(content.lines().count(), 2);

        // Even 400 distinct events stay bounded by MAX_PENDING_LOG_EVENTS (drop-oldest) with zero sync I/O.
        let dir2 = dir.join("burst");
        writer.set_paused(true);
        for i in 0..400 {
            writer.enqueue(
                dir2.clone(),
                "warn",
                "gpu.fallback",
                &format!("flap-distinct-{i}"),
                t0 + DEDUPE_WINDOW + Duration::from_millis(10 + i),
            );
        }
        assert!(
            writer.queue_len() <= MAX_PENDING_LOG_EVENTS,
            "pending async queue must stay strictly bounded"
        );
        assert!(
            !dir2.exists(),
            "distinct burst enqueue must still do zero synchronous filesystem I/O"
        );
        writer.set_paused(false);
        writer.flush();

        let burst_content =
            fs::read_to_string(dir2.join(LOG_FILE_NAME)).expect("flushed burst file");
        assert!(
            burst_content.lines().count() <= MAX_PENDING_LOG_EVENTS,
            "flushed burst must remain bounded"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_exits_when_idle_and_respawns_on_demand() {
        let dir = std::env::temp_dir().join(format!(
            "morf_diag_idle_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&dir);

        let writer = AsyncDiagWriter::new("morf-diag-idle-test");
        writer.set_idle_timeout(Duration::from_millis(40));
        assert!(
            !writer.worker_alive(),
            "no thread should be parked before first event"
        );

        let t0 = Instant::now();
        assert!(writer.enqueue(dir.clone(), "info", "test.one", "first", t0));
        writer.flush();
        assert!(writer.worker_alive());

        // Wait past idle timeout so worker exits cleanly (no permanently parked DLL/SO thread).
        let deadline = Instant::now() + Duration::from_secs(2);
        while writer.worker_alive() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(
            !writer.worker_alive(),
            "idle diagnostics worker must exit after idle timeout"
        );

        // Respawn automatically on subsequent event.
        assert!(writer.enqueue(
            dir.clone(),
            "info",
            "test.two",
            "second",
            t0 + Duration::from_millis(10)
        ));
        writer.flush();
        let content = fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("respawned log file");
        assert!(content.contains("test.one") && content.contains("test.two"));
        let _ = fs::remove_dir_all(&dir);
    }
}
