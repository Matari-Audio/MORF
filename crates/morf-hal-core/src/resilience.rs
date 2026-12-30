#![forbid(unsafe_code)]
//! Native HAL resilience: per-driver GPU crash sentinel, axiomatic
//! presentation fallback policy, and dynamic-image pinning port.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{any::Any, collections::HashMap, error::Error, fmt, fs, io::ErrorKind};

/// Number of abandoned `.inflight` crashes required before a driver key is written as `.tripped`.
pub const CRASH_SENTINEL_STRIKE_LIMIT: u8 = 2;

/// Maximum age (seconds) for another live process's `.inflight` marker to be treated as active
/// rather than abandoned (covers slow cold driver init past the OS mutex wait timeout).
pub const INFLIGHT_LIVE_GRACE_SECS: u64 = 60;

/// Expiry duration (seconds) after which a `.tripped` marker auto-expires so users are not
/// permanently locked on CPU forever (7 days).
pub const TRIPPED_EXPIRY_SECS: u64 = 7 * 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DriverFingerprint {
    pub backend: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub driver_version: String,
}

impl DriverFingerprint {
    #[must_use]
    pub fn key(&self) -> String {
        let hash = fnv1a_64(&[
            self.backend.as_bytes(),
            &self.vendor_id.to_le_bytes(),
            &self.device_id.to_le_bytes(),
            self.driver_version.as_bytes(),
        ]);
        format!(
            "{}_{:04x}_{:04x}_{}_{:016x}",
            sanitize(&self.backend),
            self.vendor_id,
            self.device_id,
            sanitize(&self.driver_version),
            hash
        )
    }

    /// Returns `true` when populated from a real hardware adapter rather than a zero sentinel.
    #[must_use]
    pub const fn is_hardware_identified(&self) -> bool {
        self.vendor_id != 0 || self.device_id != 0
    }

    /// Appends a sentinel epoch suffix (e.g. `"-v2"`) if not already present.
    #[must_use]
    pub fn with_epoch_suffix(mut self, epoch: &str) -> Self {
        let suffix = format!("-{epoch}");
        if !self.driver_version.ends_with(&suffix) {
            if self.driver_version.is_empty() {
                self.driver_version = format!(
                    "{}-{}{suffix}",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                );
            } else {
                self.driver_version.push_str(&suffix);
            }
        }
        self
    }
}

/// Lightweight hardware adapter probe summary used before constructing a full GPU device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterProbeInfo {
    pub backend: &'static str,
    pub has_hw_adapter: bool,
    pub fingerprint: DriverFingerprint,
}

impl AdapterProbeInfo {
    /// Fallback probe info when no native hardware adapter was discovered.
    #[must_use]
    pub fn no_hardware(backend: &'static str) -> Self {
        Self {
            backend,
            has_hw_adapter: false,
            fingerprint: DriverFingerprint {
                backend: backend.to_owned(),
                vendor_id: 0,
                device_id: 0,
                driver_version: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerState {
    Clean,
    InFlight,
    Tripped,
}

/// Hexagonal persistence port for per-driver crash sentinel markers.
pub trait SentinelStore {
    fn read(&self, key: &str) -> MarkerState;
    fn write(&mut self, key: &str, state: MarkerState) -> Result<(), String>;
    fn clear(&mut self, key: &str) -> Result<(), String>;

    /// Returns `true` when another live process currently holds a fresh `.inflight` marker for
    /// `key` (for example after an OS mutex wait timeout during slow cold driver initialization).
    fn has_live_peer_inflight(&self, _key: &str) -> bool {
        false
    }

    /// Reads the accumulated abandoned-crash strike count for `key`.
    fn read_strikes(&self, _key: &str) -> u8 {
        0
    }

    /// Persists the accumulated abandoned-crash strike count for `key`.
    fn write_strikes(&mut self, _key: &str, _strikes: u8) -> Result<(), String> {
        Ok(())
    }

    /// Directory backing this store when file-based, used to co-locate cross-process probe locks.
    fn lock_dir(&self) -> Option<&Path> {
        None
    }
}

/// Deterministic in-memory [`SentinelStore`] adapter for unit and CI tests.
#[derive(Debug, Default, Clone)]
pub struct MemSentinelStore {
    entries: HashMap<String, MarkerState>,
    strikes: HashMap<String, u8>,
}

impl MemSentinelStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SentinelStore for MemSentinelStore {
    fn read(&self, key: &str) -> MarkerState {
        self.entries.get(key).copied().unwrap_or(MarkerState::Clean)
    }
    fn write(&mut self, key: &str, state: MarkerState) -> Result<(), String> {
        match state {
            MarkerState::Clean => {
                self.entries.remove(key);
            }
            other => {
                self.entries.insert(key.to_owned(), other);
            }
        }
        Ok(())
    }
    fn clear(&mut self, key: &str) -> Result<(), String> {
        self.entries.remove(key);
        self.strikes.remove(key);
        Ok(())
    }
    fn read_strikes(&self, key: &str) -> u8 {
        self.strikes.get(key).copied().unwrap_or(0)
    }
    fn write_strikes(&mut self, key: &str, strikes: u8) -> Result<(), String> {
        if strikes == 0 {
            self.strikes.remove(key);
        } else {
            self.strikes.insert(key.to_owned(), strikes);
        }
        Ok(())
    }
}

fn system_now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn default_is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{pid}/stat");
        match fs::read_to_string(&stat_path) {
            Ok(stat) => {
                // `/proc/<pid>/stat` format: `<pid> (<comm>) <state> ...`
                // Treat zombie ('Z') or dead ('X'/'x') tasks as no longer alive.
                let state = stat
                    .rsplit_once(')')
                    .and_then(|(_, rest)| rest.trim_start().chars().next());
                !matches!(state, Some('Z' | 'X' | 'x'))
            }
            Err(_) => false,
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        match std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            Ok(status) => status.success(),
            // Inside a strict sandbox that blocks spawning `/bin/kill`, err on the side of
            // avoiding false `.tripped` promotion while the timestamp is still fresh.
            Err(_) => true,
        }
    }
    #[cfg(not(unix))]
    {
        // On non-Unix platforms (including Windows), live-process detection falls back to
        // OS file locking on `.inflight` checked by `FileSentinelStore::has_live_peer_inflight`.
        false
    }
}

fn parse_kv_u64(text: &str, key: &str) -> Option<u64> {
    for tok in text.split_whitespace() {
        if let Some(val) = tok.strip_prefix(key).and_then(|s| s.strip_prefix('='))
            && let Ok(parsed) = val.parse::<u64>()
        {
            return Some(parsed);
        }
    }
    None
}

fn parse_inflight_meta(text: &str) -> (Option<u32>, Option<u64>) {
    let pid = parse_kv_u64(text, "pid").and_then(|v| u32::try_from(v).ok());
    let ts = parse_kv_u64(text, "ts");
    (pid, ts)
}

fn is_transient_delete_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        // ERROR_ACCESS_DENIED (5) or ERROR_SHARING_VIOLATION (32) during AV file scans.
        matches!(err.raw_os_error(), Some(5 | 32))
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// OS filesystem [`SentinelStore`] writing `<dir>/<key>.inflight`, `.strikes`, and `.tripped`.
pub struct FileSentinelStore {
    dir: PathBuf,
    now_secs: fn() -> u64,
    current_pid: u32,
    is_pid_alive: fn(u32) -> bool,
    inflight_locks: HashMap<String, fs::File>,
}

impl fmt::Debug for FileSentinelStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileSentinelStore")
            .field("dir", &self.dir)
            .field("current_pid", &self.current_pid)
            .finish_non_exhaustive()
    }
}

impl Clone for FileSentinelStore {
    fn clone(&self) -> Self {
        Self {
            dir: self.dir.clone(),
            now_secs: self.now_secs,
            current_pid: self.current_pid,
            is_pid_alive: self.is_pid_alive,
            inflight_locks: HashMap::new(),
        }
    }
}

impl FileSentinelStore {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            now_secs: system_now_unix_secs,
            current_pid: std::process::id(),
            is_pid_alive: default_is_pid_alive,
            inflight_locks: HashMap::new(),
        }
    }

    /// Overrides the clock and process-liveness hooks for deterministic testing.
    #[must_use]
    pub fn with_hooks(
        mut self,
        now_secs: fn() -> u64,
        current_pid: u32,
        is_pid_alive: fn(u32) -> bool,
    ) -> Self {
        self.now_secs = now_secs;
        self.current_pid = current_pid;
        self.is_pid_alive = is_pid_alive;
        self
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    fn path(&self, key: &str, ext: &str) -> PathBuf {
        self.dir.join(format!("{key}.{ext}"))
    }

    fn remove_if_exists(path: &Path) -> Result<(), String> {
        const BACKOFF_MS: &[u64] = &[5, 10, 20, 40];
        let mut attempt = 0usize;
        loop {
            match fs::remove_file(path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                Err(e) if is_transient_delete_error(&e) && attempt < BACKOFF_MS.len() => {
                    std::thread::sleep(Duration::from_millis(BACKOFF_MS[attempt]));
                    attempt += 1;
                }
                Err(e) => return Err(format!("remove {}: {e}", path.display())),
            }
        }
    }

    fn tripped_timestamp(&self, path: &Path) -> Option<u64> {
        if let Ok(contents) = fs::read_to_string(path)
            && let Some(ts) = parse_kv_u64(&contents, "ts")
        {
            return Some(ts);
        }
        fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
    }

    fn is_inflight_file_locked(path: &Path) -> bool {
        let file = match fs::OpenOptions::new().read(true).write(true).open(path) {
            Ok(f) => f,
            Err(e) if is_transient_delete_error(&e) => return true,
            Err(_) => return false,
        };
        match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(fs::TryLockError::WouldBlock) => true,
            Err(fs::TryLockError::Error(e)) => is_transient_delete_error(&e),
        }
    }
}

impl SentinelStore for FileSentinelStore {
    fn read(&self, key: &str) -> MarkerState {
        let tripped_path = self.path(key, "tripped");
        if tripped_path.exists() {
            let now = (self.now_secs)();
            if let Some(ts) = self.tripped_timestamp(&tripped_path)
                && now.saturating_sub(ts) >= TRIPPED_EXPIRY_SECS
            {
                let _ = Self::remove_if_exists(&tripped_path);
            } else {
                return MarkerState::Tripped;
            }
        }
        if self.path(key, "inflight").exists() {
            MarkerState::InFlight
        } else {
            MarkerState::Clean
        }
    }

    fn has_live_peer_inflight(&self, key: &str) -> bool {
        let inflight_path = self.path(key, "inflight");
        if !inflight_path.exists() {
            return false;
        }
        // Check OS file lock FIRST: on Windows `LockFileEx` blocks sibling reads, and across all
        // OSes a live sibling `FileSentinelStore` (even inside the same DAW host process) holds a
        // distinct open file description / handle lock for the duration of `probe()`.
        if !self.inflight_locks.contains_key(key) && Self::is_inflight_file_locked(&inflight_path) {
            return true;
        }
        let Ok(contents) = fs::read_to_string(&inflight_path) else {
            return false;
        };
        let (Some(pid), Some(ts)) = parse_inflight_meta(&contents) else {
            return false;
        };
        if pid == 0 || pid == self.current_pid {
            return false;
        }
        let now = (self.now_secs)();
        // Treat future timestamps within small clock skew as fresh, and anything older than
        // `INFLIGHT_LIVE_GRACE_SECS` as stale.
        if now.saturating_sub(ts) >= INFLIGHT_LIVE_GRACE_SECS {
            return false;
        }
        (self.is_pid_alive)(pid)
    }

    fn read_strikes(&self, key: &str) -> u8 {
        let path = self.path(key, "strikes");
        let Ok(contents) = fs::read_to_string(&path) else {
            return 0;
        };
        parse_kv_u64(&contents, "strikes")
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(0)
    }

    fn write_strikes(&mut self, key: &str, strikes: u8) -> Result<(), String> {
        let path = self.path(key, "strikes");
        if strikes == 0 {
            return Self::remove_if_exists(&path);
        }
        fs::create_dir_all(&self.dir).map_err(|e| format!("mkdir {}: {e}", self.dir.display()))?;
        let now = (self.now_secs)();
        let body = format!("strikes={strikes} ts={now}\n");
        fs::write(&path, body).map_err(|e| format!("write {}: {e}", path.display()))
    }

    fn write(&mut self, key: &str, state: MarkerState) -> Result<(), String> {
        if state == MarkerState::Clean {
            self.inflight_locks.remove(key);
            Self::remove_if_exists(&self.path(key, "inflight"))?;
            return Self::remove_if_exists(&self.path(key, "tripped"));
        }
        fs::create_dir_all(&self.dir).map_err(|e| format!("mkdir {}: {e}", self.dir.display()))?;
        let now = (self.now_secs)();
        match state {
            MarkerState::InFlight => {
                let p = self.path(key, "inflight");
                let body = format!("pid={} ts={now}\n", self.current_pid);
                fs::write(&p, body).map_err(|e| format!("write {}: {e}", p.display()))?;
                if let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(&p)
                    && file.try_lock().is_ok()
                {
                    self.inflight_locks.insert(key.to_owned(), file);
                }
                Self::remove_if_exists(&self.path(key, "tripped"))
            }
            MarkerState::Tripped => {
                self.inflight_locks.remove(key);
                let p = self.path(key, "tripped");
                let body = format!("tripped ts={now}\n");
                fs::write(&p, body).map_err(|e| format!("write {}: {e}", p.display()))?;
                Self::remove_if_exists(&self.path(key, "inflight"))
            }
            MarkerState::Clean => unreachable!(),
        }
    }

    fn clear(&mut self, key: &str) -> Result<(), String> {
        self.inflight_locks.remove(key);
        Self::remove_if_exists(&self.path(key, "inflight"))?;
        Self::remove_if_exists(&self.path(key, "strikes"))?;
        Self::remove_if_exists(&self.path(key, "tripped"))
    }

    fn lock_dir(&self) -> Option<&Path> {
        Some(&self.dir)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProbeError<E> {
    AlreadyTripped,
    StoreError(String),
    Panicked(String),
    Failed(E),
}

impl<E: fmt::Display> fmt::Display for ProbeError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyTripped => f.write_str("driver sentinel already tripped"),
            Self::StoreError(m) => write!(f, "sentinel store error: {m}"),
            Self::Panicked(m) => write!(f, "driver probe panicked: {m}"),
            Self::Failed(e) => write!(f, "driver probe failed: {e}"),
        }
    }
}

impl<E: Error + 'static> Error for ProbeError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        if let Self::Failed(e) = self {
            Some(e)
        } else {
            None
        }
    }
}

/// Guards GPU probing against Rust panics and hard OS crashes across restarts.
#[derive(Debug)]
pub struct CrashSentinel<S: SentinelStore> {
    store: S,
}

impl<S: SentinelStore> CrashSentinel<S> {
    #[must_use]
    pub fn new(store: S) -> Self {
        Self { store }
    }
    #[must_use]
    pub fn store(&self) -> &S {
        &self.store
    }
    pub fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }

    pub fn is_tripped(&mut self, fp: &DriverFingerprint) -> bool {
        let key = fp.key();
        match self.store.read(&key) {
            MarkerState::Clean => false,
            MarkerState::Tripped => true,
            MarkerState::InFlight => {
                if self.store.has_live_peer_inflight(&key) {
                    return false;
                }
                let strikes = self.store.read_strikes(&key).saturating_add(1);
                if strikes >= CRASH_SENTINEL_STRIKE_LIMIT {
                    let _ = self.store.write(&key, MarkerState::Tripped);
                    let _ = self.store.write_strikes(&key, 0);
                    true
                } else {
                    let _ = self.store.write_strikes(&key, strikes);
                    let _ = self.store.write(&key, MarkerState::Clean);
                    false
                }
            }
        }
    }

    pub fn probe<T, E>(
        &mut self,
        fp: &DriverFingerprint,
        f: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, ProbeError<E>> {
        if self.is_tripped(fp) {
            return Err(ProbeError::AlreadyTripped);
        }
        let key = fp.key();
        let peer_active = self.store.has_live_peer_inflight(&key);
        if !peer_active {
            self.store
                .write(&key, MarkerState::InFlight)
                .map_err(ProbeError::StoreError)?;
        }
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(Ok(val)) => {
                if !peer_active {
                    self.store.clear(&key).map_err(ProbeError::StoreError)?;
                }
                Ok(val)
            }
            Ok(Err(err)) => {
                if !peer_active {
                    let _ = self.store.clear(&key);
                }
                Err(ProbeError::Failed(err))
            }
            Err(p) => {
                let _ = self.store.write(&key, MarkerState::Tripped);
                let _ = self.store.write_strikes(&key, 0);
                Err(ProbeError::Panicked(panic_msg(p)))
            }
        }
    }
}

/// Structured classification of GPU presentation and submission failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpuErrorClass {
    /// Swapchain geometry/format is stale (`VK_ERROR_OUT_OF_DATE_KHR`, `VK_SUBOPTIMAL_KHR`).
    SwapchainOutOfDate,
    /// Native window surface was lost (`VK_ERROR_SURFACE_LOST_KHR`, `VK_ERROR_NATIVE_WINDOW_IN_USE_KHR`).
    SurfaceLost,
    /// Transient host or device memory exhaustion (`VK_ERROR_OUT_OF_HOST_MEMORY`, `VK_ERROR_OUT_OF_DEVICE_MEMORY`, `E_OUTOFMEMORY`).
    OutOfMemory,
    /// Fatal logical device loss (`VK_ERROR_DEVICE_LOST`, DXGI `DEVICE_REMOVED`/`DEVICE_HUNG`/`DEVICE_RESET`, Metal device loss).
    DeviceLost,
    /// Transient backend/command-encoding error recoverable within bounded retries.
    TransientBackend,
    /// Permanent driver or shader/pipeline incompatibility (e.g. Metal PSO creation failing even
    /// without binary archive caches); retires directly to CPU fallback without retry loops.
    Permanent,
}

impl GpuErrorClass {
    /// Returns `true` when this error class is recoverable on the existing logical device without
    /// rebuilding the GPU backend. (`DeviceLost` requires rebuilding the backend within the
    /// bounded recovery budget; `Permanent` retires immediately to CPU fallback.)
    #[must_use]
    pub const fn is_recoverable(self) -> bool {
        !matches!(self, Self::DeviceLost | Self::Permanent)
    }
}

/// Concrete recovery action chosen by [`PresentationPolicy::recovery_action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpuRecoveryAction {
    /// Rebuild the swapchain in place and retry hardware presentation.
    RebuildSwapchain,
    /// Detach and recreate the native window surface and swapchain.
    RecreateSurface,
    /// Evict/shrink transient GPU caches and retry within the OOM budget.
    ShrinkCachesAndRetry,
    /// Transient backend failure; retry after bounded cooldown.
    RetryAfterBackoff,
    /// Logical device lost (e.g. TDR, sleep/resume, transient GPU reset); tear down and rebuild
    /// the GPU backend after bounded backoff within the retry budget before retiring to CPU.
    RebuildDevice,
    /// Exhausted recovery budget; retire GPU into CPU fallback.
    RetireToCpuFallback,
}

/// Decision for whether a backed-off or retired GPU path may attempt hardware recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HardwareRetryDecision {
    /// Stay on CPU fallback (cooldown active, retries exhausted, or retired on unchanged driver).
    StayCpu,
    /// Attempt hardware presentation and force full target reconstruction across the transition.
    RetryHardware { force_full_target_rebuild: bool },
}

/// Classifies a raw Vulkan `VkResult` (`i32`) into a [`GpuErrorClass`].
#[inline]
#[must_use]
pub const fn classify_vulkan_result(result: i32) -> GpuErrorClass {
    const VK_NOT_READY: i32 = 1;
    const VK_TIMEOUT: i32 = 2;
    const VK_SUBOPTIMAL_KHR: i32 = 1_000_001_003;
    const VK_ERROR_OUT_OF_HOST_MEMORY: i32 = -1;
    const VK_ERROR_OUT_OF_DEVICE_MEMORY: i32 = -2;
    const VK_ERROR_DEVICE_LOST: i32 = -4;
    const VK_ERROR_FRAGMENTED_POOL: i32 = -12;
    const VK_ERROR_SURFACE_LOST_KHR: i32 = -1_000_000_000;
    const VK_ERROR_NATIVE_WINDOW_IN_USE_KHR: i32 = -1_000_000_001;
    const VK_ERROR_OUT_OF_DATE_KHR: i32 = -1_000_001_004;
    const VK_ERROR_OUT_OF_POOL_MEMORY: i32 = -1_000_069_000;
    match result {
        VK_ERROR_OUT_OF_DATE_KHR | VK_SUBOPTIMAL_KHR => GpuErrorClass::SwapchainOutOfDate,
        VK_ERROR_SURFACE_LOST_KHR | VK_ERROR_NATIVE_WINDOW_IN_USE_KHR => GpuErrorClass::SurfaceLost,
        VK_ERROR_OUT_OF_HOST_MEMORY
        | VK_ERROR_OUT_OF_DEVICE_MEMORY
        | VK_ERROR_FRAGMENTED_POOL
        | VK_ERROR_OUT_OF_POOL_MEMORY => GpuErrorClass::OutOfMemory,
        VK_NOT_READY | VK_TIMEOUT => GpuErrorClass::TransientBackend,
        VK_ERROR_DEVICE_LOST => GpuErrorClass::DeviceLost,
        r if r < 0 => GpuErrorClass::DeviceLost,
        _ => GpuErrorClass::TransientBackend,
    }
}

/// Raw `MTLCommandBufferError` integer codes from Apple's Metal SDK (`MTLCommandBuffer.h`).
pub const MTL_CB_ERROR_NONE: isize = 0;
pub const MTL_CB_ERROR_INTERNAL: isize = 1;
pub const MTL_CB_ERROR_TIMEOUT: isize = 2;
pub const MTL_CB_ERROR_PAGE_FAULT: isize = 3;
pub const MTL_CB_ERROR_ACCESS_REVOKED: isize = 4;
pub const MTL_CB_ERROR_NOT_PERMITTED: isize = 7;
pub const MTL_CB_ERROR_OUT_OF_MEMORY: isize = 8;
pub const MTL_CB_ERROR_INVALID_RESOURCE: isize = 9;
pub const MTL_CB_ERROR_MEMORYLESS: isize = 10;
pub const MTL_CB_ERROR_DEVICE_REMOVED: isize = 11;
pub const MTL_CB_ERROR_STACK_OVERFLOW: isize = 12;

/// Classifies a raw DXGI / D3D11 `HRESULT` (`i32`) into a [`GpuErrorClass`].
#[inline]
#[must_use]
pub const fn classify_d3d11_hresult(hr: i32) -> GpuErrorClass {
    match hr.cast_unsigned() {
        0x887A_0005 | 0x887A_0006 | 0x887A_0007 | 0x887A_0020 => GpuErrorClass::DeviceLost,
        0x8007_000E => GpuErrorClass::OutOfMemory,
        0x887A_0001 | 0x887A_0022 => GpuErrorClass::SwapchainOutOfDate,
        _ => GpuErrorClass::TransientBackend,
    }
}

/// Human-readable symbolic name for common DXGI / D3D11 `HRESULT` values, including
/// `ID3D11Device::GetDeviceRemovedReason()` return codes.
#[inline]
#[must_use]
pub const fn d3d11_hresult_name(hr: i32) -> &'static str {
    match hr.cast_unsigned() {
        0x0000_0000 => "S_OK",
        0x8007_000E => "E_OUTOFMEMORY",
        0x887A_0001 => "DXGI_ERROR_INVALID_CALL",
        0x887A_0005 => "DXGI_ERROR_DEVICE_REMOVED",
        0x887A_0006 => "DXGI_ERROR_DEVICE_HUNG",
        0x887A_0007 => "DXGI_ERROR_DEVICE_RESET",
        0x887A_000A => "DXGI_ERROR_WAS_STILL_DRAWING",
        0x887A_0020 => "DXGI_ERROR_DRIVER_INTERNAL_ERROR",
        0x887A_0022 => "DXGI_ERROR_NOT_CURRENTLY_AVAILABLE",
        0x887A_0026 => "DXGI_ERROR_ACCESS_DENIED",
        0x887A_002B => "DXGI_ERROR_ACCESS_LOST",
        _ => "UNKNOWN_HRESULT",
    }
}

/// Classifies an `NSError.code` from `MTLCommandBuffer.error` into a [`GpuErrorClass`].
#[inline]
#[must_use]
pub const fn classify_metal_cb_error(code: isize) -> GpuErrorClass {
    match code {
        MTL_CB_ERROR_OUT_OF_MEMORY => GpuErrorClass::OutOfMemory,
        MTL_CB_ERROR_ACCESS_REVOKED | MTL_CB_ERROR_DEVICE_REMOVED => GpuErrorClass::DeviceLost,
        _ => GpuErrorClass::TransientBackend,
    }
}

/// Alpha encoding of an 8-bit sRGB CPU fallback pixel buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CpuAlphaMode {
    /// Straight (unassociated) alpha: RGB channels are not multiplied by alpha.
    /// Matches MORF's software `Pixmap` output (`write_srgb_rgba8` / `write_hdr_srgb_rgba8`).
    Straight,
    /// Premultiplied (associated) alpha: RGB channels are premultiplied by alpha (`rgb <= a`).
    /// Required by OS compositors such as CoreGraphics (`PremultipliedLast`) and Wayland (`ARGB8888`).
    Premultiplied,
}

/// Explicit pixel-format invariants enforced when presenting CPU fallback frames over a native surface.
///
/// Carries the buffer's honest [`CpuAlphaMode`] (`Straight` for MORF's software `Pixmap` or
/// `Premultiplied` for already-premultiplied presentation buffers), sRGB color space, and
/// `row_pitch_bytes >= width * 4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuFallbackPixelContract {
    pub alpha_mode: CpuAlphaMode,
    pub srgb_color_space: bool,
    pub width: u32,
    pub height: u32,
    pub row_pitch_bytes: usize,
}

impl CpuFallbackPixelContract {
    /// Contract matching MORF's software `Pixmap`: straight-alpha sRGB `RGBA8` with tight pitch.
    #[must_use]
    pub const fn rgba8_straight_srgb(width: u32, height: u32) -> Self {
        Self {
            alpha_mode: CpuAlphaMode::Straight,
            srgb_color_space: true,
            width,
            height,
            row_pitch_bytes: (width as usize).saturating_mul(4),
        }
    }

    /// Contract for an already-premultiplied sRGB `RGBA8` presentation buffer with tight pitch.
    #[must_use]
    pub const fn rgba8_premul_srgb(width: u32, height: u32) -> Self {
        Self {
            alpha_mode: CpuAlphaMode::Premultiplied,
            srgb_color_space: true,
            width,
            height,
            row_pitch_bytes: (width as usize).saturating_mul(4),
        }
    }

    pub const fn validate_buffer(&self, byte_len: usize) -> Result<(), &'static str> {
        if !self.srgb_color_space {
            return Err("CPU fallback surface requires sRGB color space");
        }
        if self.width == 0 || self.height == 0 {
            return Err("CPU fallback surface has zero extent");
        }
        let Some(min_pitch) = (self.width as usize).checked_mul(4) else {
            return Err("CPU fallback row pitch overflow");
        };
        if self.row_pitch_bytes < min_pitch {
            return Err("CPU fallback row pitch smaller than width * 4");
        }
        let Some(expected) = self.row_pitch_bytes.checked_mul(self.height as usize) else {
            return Err("CPU fallback buffer size overflow");
        };
        if byte_len != expected {
            return Err("CPU fallback buffer length mismatch");
        }
        Ok(())
    }
}

/// Bounded retry state tracking consecutive recovery attempts, elapsed cooldown time,
/// and the [`DriverFingerprint`] under which the last failure occurred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuRetryGate {
    failed_fingerprint: DriverFingerprint,
    attempts: u8,
    max_attempts: u8,
    retired: bool,
    base_cooldown_ms: u64,
    max_cooldown_ms: u64,
}

impl GpuRetryGate {
    #[must_use]
    pub fn new(
        fingerprint: DriverFingerprint,
        max_attempts: u8,
        base_cooldown_ms: u64,
        max_cooldown_ms: u64,
    ) -> Self {
        Self {
            failed_fingerprint: fingerprint,
            attempts: 0,
            max_attempts: max_attempts.max(1),
            retired: false,
            base_cooldown_ms,
            max_cooldown_ms: max_cooldown_ms.max(base_cooldown_ms),
        }
    }

    #[must_use]
    pub const fn attempts(&self) -> u8 {
        self.attempts
    }
    #[must_use]
    pub const fn max_attempts(&self) -> u8 {
        self.max_attempts
    }
    #[must_use]
    pub const fn max_cooldown_ms(&self) -> u64 {
        self.max_cooldown_ms
    }
    #[must_use]
    pub const fn is_retired(&self) -> bool {
        self.retired
    }
    #[must_use]
    pub fn failed_fingerprint(&self) -> &DriverFingerprint {
        &self.failed_fingerprint
    }

    /// Exponential backoff cooldown in milliseconds for the current failure count.
    #[must_use]
    pub const fn cooldown_ms(&self) -> u64 {
        if self.attempts == 0 {
            return 0;
        }
        let shift = if self.attempts > 6 {
            6
        } else {
            self.attempts - 1
        };
        let scaled = self.base_cooldown_ms.saturating_mul(1u64 << shift);
        if scaled > self.max_cooldown_ms {
            self.max_cooldown_ms
        } else {
            scaled
        }
    }

    /// Records a classified GPU failure under `fingerprint` and returns the concrete [`GpuRecoveryAction`].
    /// Aligned with [`PresentationPolicy::evaluate_retry`]: reaching `max_attempts` immediately returns
    /// [`GpuRecoveryAction::RetireToCpuFallback`] and sets `retired = true` so callers detach GPU surfaces cleanly.
    pub fn record_failure(
        &mut self,
        class: GpuErrorClass,
        fingerprint: DriverFingerprint,
    ) -> GpuRecoveryAction {
        if self.failed_fingerprint != fingerprint {
            self.failed_fingerprint = fingerprint;
            self.attempts = 0;
            self.retired = false;
        }
        let next_attempts = self.attempts.saturating_add(1);
        let action = PresentationPolicy::recovery_action(class, next_attempts, self.max_attempts);
        match action {
            GpuRecoveryAction::RetireToCpuFallback => {
                self.attempts = next_attempts.min(self.max_attempts);
                self.retired = true;
            }
            _ => {
                self.attempts = next_attempts;
            }
        }
        action
    }

    /// Clears retry counters and retirement state after a successful hardware-dispatched frame.
    pub fn record_success(&mut self, fingerprint: Option<DriverFingerprint>) {
        if let Some(fp) = fingerprint {
            self.failed_fingerprint = fp;
        }
        self.attempts = 0;
        self.retired = false;
    }

    /// Evaluates whether hardware presentation may be retried after `elapsed_ms` on `current_fingerprint`.
    /// A changed [`DriverFingerprint`] (driver update or GPU switch) always unlocks a fresh retry.
    #[must_use]
    pub fn evaluate_retry(
        &self,
        elapsed_ms: u64,
        current_fingerprint: &DriverFingerprint,
    ) -> HardwareRetryDecision {
        PresentationPolicy::evaluate_retry(self, elapsed_ms, current_fingerprint)
    }
}

/// Reason why [`PresentationPolicy::select`] chose CPU software rendering over hardware GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationFallbackReason {
    UserForcedSoftware,
    SentinelTripped,
    NoHardwareAdapter,
    LegacyDriverTier1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationPath {
    Hardware(&'static str),
    SoftwareCpuFallback(PresentationFallbackReason),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PresentationPolicy;

impl PresentationPolicy {
    #[must_use]
    pub const fn select(
        user_software_mode: bool,
        has_hw_adapter: bool,
        sentinel_tripped: bool,
        preferred_backend: &'static str,
    ) -> PresentationPath {
        if user_software_mode {
            PresentationPath::SoftwareCpuFallback(PresentationFallbackReason::UserForcedSoftware)
        } else if sentinel_tripped {
            PresentationPath::SoftwareCpuFallback(PresentationFallbackReason::SentinelTripped)
        } else if !has_hw_adapter {
            PresentationPath::SoftwareCpuFallback(PresentationFallbackReason::NoHardwareAdapter)
        } else if preferred_backend.is_empty() {
            PresentationPath::SoftwareCpuFallback(PresentationFallbackReason::LegacyDriverTier1)
        } else {
            PresentationPath::Hardware(preferred_backend)
        }
    }

    /// Maps a classified GPU failure and current retry budget to a concrete [`GpuRecoveryAction`].
    #[must_use]
    pub const fn recovery_action(
        error_class: GpuErrorClass,
        attempts_used: u8,
        max_attempts: u8,
    ) -> GpuRecoveryAction {
        if attempts_used >= max_attempts {
            return GpuRecoveryAction::RetireToCpuFallback;
        }
        match error_class {
            GpuErrorClass::SwapchainOutOfDate => GpuRecoveryAction::RebuildSwapchain,
            GpuErrorClass::SurfaceLost => GpuRecoveryAction::RecreateSurface,
            GpuErrorClass::OutOfMemory => GpuRecoveryAction::ShrinkCachesAndRetry,
            GpuErrorClass::TransientBackend => GpuRecoveryAction::RetryAfterBackoff,
            GpuErrorClass::DeviceLost => GpuRecoveryAction::RebuildDevice,
            GpuErrorClass::Permanent => GpuRecoveryAction::RetireToCpuFallback,
        }
    }

    /// Evaluates bounded hardware retry by elapsed cooldown time and [`DriverFingerprint`] change.
    #[must_use]
    pub fn evaluate_retry(
        gate: &GpuRetryGate,
        elapsed_ms: u64,
        current_fingerprint: &DriverFingerprint,
    ) -> HardwareRetryDecision {
        if *current_fingerprint != gate.failed_fingerprint {
            return HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            };
        }
        if gate.retired || gate.attempts >= gate.max_attempts {
            return HardwareRetryDecision::StayCpu;
        }
        if elapsed_ms < gate.cooldown_ms() {
            return HardwareRetryDecision::StayCpu;
        }
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true,
        }
    }
}

fn sanitize(input: &str) -> String {
    let s: String = input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        "unknown".to_owned()
    } else {
        s
    }
}

fn fnv1a_64(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        h = (h ^ 0xff).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn panic_msg(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static MOCK_NOW: AtomicU64 = AtomicU64::new(1_700_000_000);
    static MOCK_PEER_ALIVE: AtomicBool = AtomicBool::new(false);

    fn mock_now() -> u64 {
        MOCK_NOW.load(Ordering::SeqCst)
    }

    fn mock_pid_alive(pid: u32) -> bool {
        pid == 4242 && MOCK_PEER_ALIVE.load(Ordering::SeqCst)
    }

    fn sample_fp(ver: &str) -> DriverFingerprint {
        DriverFingerprint {
            backend: "vulkan".to_owned(),
            vendor_id: 0x10de,
            device_id: 0x2684,
            driver_version: ver.to_owned(),
        }
    }

    #[test]
    fn device_lost_uses_bounded_rebuild_budget_before_retiring() {
        let fp = sample_fp("560.35");
        let fp2 = sample_fp("565.00");
        let mut gate = GpuRetryGate::new(fp.clone(), 3, 500, 8_000);

        // First 2 DeviceLost events schedule bounded backend rebuild with exponential cooldown.
        assert_eq!(
            gate.record_failure(GpuErrorClass::DeviceLost, fp.clone()),
            GpuRecoveryAction::RebuildDevice
        );
        assert!(!gate.is_retired());
        assert_eq!(gate.cooldown_ms(), 500);
        assert_eq!(
            gate.evaluate_retry(200, &fp),
            HardwareRetryDecision::StayCpu
        );
        assert_eq!(
            gate.evaluate_retry(500, &fp),
            HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            }
        );

        assert_eq!(
            gate.record_failure(GpuErrorClass::DeviceLost, fp.clone()),
            GpuRecoveryAction::RebuildDevice
        );
        assert!(!gate.is_retired());
        assert_eq!(gate.cooldown_ms(), 1_000);
        assert_eq!(
            gate.evaluate_retry(800, &fp),
            HardwareRetryDecision::StayCpu
        );
        assert_eq!(
            gate.evaluate_retry(1_000, &fp),
            HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            }
        );

        // 3rd consecutive DeviceLost exhausts budget and permanently retires on same fingerprint.
        assert_eq!(
            gate.record_failure(GpuErrorClass::DeviceLost, fp.clone()),
            GpuRecoveryAction::RetireToCpuFallback
        );
        assert!(gate.is_retired());
        assert_eq!(
            gate.evaluate_retry(60_000, &fp),
            HardwareRetryDecision::StayCpu
        );
        // Driver change still unlocks retry.
        assert_eq!(
            gate.evaluate_retry(0, &fp2),
            HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            }
        );
    }

    #[test]
    fn sentinel_requires_two_strikes_ignores_live_peer_inflight_and_expires_tripped_after_7_days() {
        let fp = sample_fp("560.35");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "morf_sentinel_hardening_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // 1. Live peer process holding a fresh `.inflight` must NEVER be promoted to `.tripped`
        //    or increment strikes (e.g. mutex timeout during slow cold driver init).
        let base_ts = 1_700_000_000u64;
        MOCK_NOW.store(base_ts + 15, Ordering::SeqCst);
        MOCK_PEER_ALIVE.store(true, Ordering::SeqCst);
        let inflight_path = dir.join(format!("{}.inflight", fp.key()));
        fs::write(&inflight_path, format!("pid=4242 ts={base_ts}\n")).expect("write peer inflight");

        let store = FileSentinelStore::new(&dir).with_hooks(mock_now, 9999, mock_pid_alive);
        let mut sentinel = CrashSentinel::new(store);
        assert!(
            !sentinel.is_tripped(&fp),
            "fresh .inflight held by live peer must never trip sentinel"
        );
        assert!(
            inflight_path.exists(),
            "peer's live .inflight must not be deleted"
        );
        assert!(!dir.join(format!("{}.tripped", fp.key())).exists());
        assert_eq!(sentinel.store().read_strikes(&fp.key()), 0);
        // Probe succeeds without clobbering peer's `.inflight`.
        assert_eq!(sentinel.probe(&fp, || Ok::<_, ()>("ok")), Ok("ok"));
        assert!(inflight_path.exists());

        // 2. Once peer dies, abandoned `.inflight` counts as Strike 1 (NOT tripped yet!).
        MOCK_PEER_ALIVE.store(false, Ordering::SeqCst);
        assert!(
            !sentinel.is_tripped(&fp),
            "single abandoned .inflight must count strike 1 without tripping"
        );
        assert_eq!(sentinel.store().read_strikes(&fp.key()), 1);
        assert!(!dir.join(format!("{}.tripped", fp.key())).exists());
        assert!(!inflight_path.exists());

        // 3. Second abandoned `.inflight` hits Strike 2 -> writes `.tripped` with timestamp.
        fs::write(&inflight_path, format!("pid=4242 ts={base_ts}\n")).expect("write 2nd inflight");
        assert!(
            sentinel.is_tripped(&fp),
            "second abandoned .inflight must trip sentinel"
        );
        assert!(dir.join(format!("{}.tripped", fp.key())).exists());
        assert_eq!(
            sentinel.probe(&fp, || Ok::<_, ()>("skipped")),
            Err(ProbeError::AlreadyTripped)
        );

        // 4. Before 7 days, `.tripped` remains active.
        MOCK_NOW.store(base_ts + 15 + TRIPPED_EXPIRY_SECS - 10, Ordering::SeqCst);
        assert!(sentinel.is_tripped(&fp));

        // 5. After 7 days, `.tripped` expires automatically and clears to Clean.
        MOCK_NOW.store(base_ts + 15 + TRIPPED_EXPIRY_SECS + 1, Ordering::SeqCst);
        assert!(
            !sentinel.is_tripped(&fp),
            ".tripped must expire after 7 days"
        );
        assert!(!dir.join(format!("{}.tripped", fp.key())).exists());
        assert_eq!(
            sentinel.probe(&fp, || Ok::<_, ()>("recovered")),
            Ok("recovered")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_probe_clears_prior_strike_count() {
        let fp = sample_fp("561.00");
        let mut store = MemSentinelStore::new();
        store
            .write(&fp.key(), MarkerState::InFlight)
            .expect("write");
        let mut sentinel = CrashSentinel::new(store);
        assert!(!sentinel.is_tripped(&fp));
        assert_eq!(sentinel.store().read_strikes(&fp.key()), 1);
        assert_eq!(sentinel.probe(&fp, || Ok::<_, ()>(7)), Ok(7));
        assert_eq!(sentinel.store().read_strikes(&fp.key()), 0);
    }

    #[test]
    fn live_same_process_sibling_inflight_lock_never_counts_as_strike_or_trips() {
        let fp = sample_fp("562.00");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "morf_sentinel_same_proc_sibling_{}_{nanos}",
            std::process::id()
        ));
        let key = fp.key();

        // Instance A (in the same DAW process) starts probing and holds an OS lock on `.inflight`.
        let mut store_a = FileSentinelStore::new(&dir);
        store_a
            .write(&key, MarkerState::InFlight)
            .expect("instance A inflight");

        // Instance B (separate plugin instance in the same process) inspects the same sentinel dir:
        // must detect the live file lock BEFORE checking PID, never record a strike or trip.
        let mut sentinel_b = CrashSentinel::new(FileSentinelStore::new(&dir));
        for _ in 0..4 {
            assert!(
                !sentinel_b.is_tripped(&fp),
                "live same-process sibling lock must never trip sentinel"
            );
            assert_eq!(sentinel_b.store().read_strikes(&key), 0);
            assert!(dir.join(format!("{key}.inflight")).exists());
            assert!(!dir.join(format!("{key}.tripped")).exists());
        }
        assert_eq!(
            sentinel_b.probe(&fp, || Ok::<_, ()>("sibling_ok")),
            Ok("sibling_ok")
        );
        assert!(
            dir.join(format!("{key}.inflight")).exists(),
            "sibling probe must not clear or overwrite holder's live .inflight marker"
        );

        // Dropping store_a without cleaning up simulates a crash releasing the OS lock while
        // leaving `.inflight` behind -> strike 1 clears it, strike 2 trips it.
        drop(store_a);
        assert!(!sentinel_b.is_tripped(&fp));
        assert_eq!(sentinel_b.store().read_strikes(&key), 1);

        let mut store_c = FileSentinelStore::new(&dir);
        store_c
            .write(&key, MarkerState::InFlight)
            .expect("second abandoned inflight");
        drop(store_c);
        assert!(sentinel_b.is_tripped(&fp));
        assert!(dir.join(format!("{key}.tripped")).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_lockfileex_live_peer_records_zero_strikes_and_stale_file_trips() {
        let fp = sample_fp("31.0.15.5620");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "morf_sentinel_win32_lockfileex_{}_{nanos}",
            std::process::id()
        ));
        let key = fp.key();
        let inflight_path = dir.join(format!("{key}.inflight"));
        let tripped_path = dir.join(format!("{key}.tripped"));

        // Store A holds a real Win32 `LockFileEx` exclusive handle on `.inflight`.
        let mut store_a = FileSentinelStore::new(&dir);
        store_a
            .write(&key, MarkerState::InFlight)
            .expect("store_a write inflight");

        // Verify the OS-level Win32 lock is actively held against a separate handle.
        let probe_handle = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&inflight_path)
            .expect("open inflight file for lock probe");
        assert!(
            matches!(probe_handle.try_lock(), Err(fs::TryLockError::WouldBlock)),
            "Win32 LockFileEx must report WouldBlock while Store A holds the live lock"
        );
        drop(probe_handle);

        // Sibling Store B must see the live lock and record 0 strikes without tripping.
        let mut sentinel_b = CrashSentinel::new(FileSentinelStore::new(&dir));
        assert!(
            sentinel_b.store().has_live_peer_inflight(&key),
            "sibling FileSentinelStore must detect active Win32 LockFileEx peer"
        );
        assert!(
            !sentinel_b.is_tripped(&fp),
            "live Win32 peer lock must never trip sentinel"
        );
        assert_eq!(sentinel_b.store().read_strikes(&key), 0);
        assert!(!tripped_path.exists());

        // Release Store A's lock while leaving the `.inflight` file behind (simulated crash).
        drop(store_a);
        assert!(
            !sentinel_b.store().has_live_peer_inflight(&key),
            "unlocked stale .inflight must not be treated as a live peer"
        );
        assert!(!sentinel_b.is_tripped(&fp));
        assert_eq!(
            sentinel_b.store().read_strikes(&key),
            1,
            "first unlocked stale .inflight must record strike 1"
        );

        // A second unlocked stale `.inflight` file promotes directly to `.tripped`.
        fs::write(&inflight_path, "pid=0 ts=0\n").expect("write second unlocked stale inflight");
        assert!(
            sentinel_b.is_tripped(&fp),
            "second unlocked stale .inflight must trip sentinel"
        );
        assert_eq!(sentinel_b.store().read(&key), MarkerState::Tripped);
        assert!(tripped_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
