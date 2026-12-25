#![forbid(unsafe_code)]
//! Native HAL resilience: per-driver GPU crash sentinel, axiomatic
//! presentation fallback policy, and dynamic-image pinning port.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::{any::Any, collections::HashMap, error::Error, fmt, fs, io::ErrorKind};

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
}

/// Deterministic in-memory [`SentinelStore`] adapter for unit and CI tests.
#[derive(Debug, Default, Clone)]
pub struct MemSentinelStore {
    entries: HashMap<String, MarkerState>,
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
        Ok(())
    }
}

/// OS filesystem [`SentinelStore`] writing `<dir>/<key>.inflight` and `.tripped`.
#[derive(Debug, Clone)]
pub struct FileSentinelStore {
    dir: PathBuf,
}

impl FileSentinelStore {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    fn path(&self, key: &str, ext: &str) -> PathBuf {
        self.dir.join(format!("{key}.{ext}"))
    }
    fn remove_if_exists(path: &Path) -> Result<(), String> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("remove {}: {e}", path.display())),
        }
    }
}

impl SentinelStore for FileSentinelStore {
    fn read(&self, key: &str) -> MarkerState {
        if self.path(key, "tripped").exists() {
            MarkerState::Tripped
        } else if self.path(key, "inflight").exists() {
            MarkerState::InFlight
        } else {
            MarkerState::Clean
        }
    }
    fn write(&mut self, key: &str, state: MarkerState) -> Result<(), String> {
        if state == MarkerState::Clean {
            return self.clear(key);
        }
        fs::create_dir_all(&self.dir).map_err(|e| format!("mkdir {}: {e}", self.dir.display()))?;
        let (target, stale, body) = match state {
            MarkerState::InFlight => ("inflight", "tripped", b"inflight\n".as_slice()),
            MarkerState::Tripped => ("tripped", "inflight", b"tripped\n".as_slice()),
            MarkerState::Clean => unreachable!(),
        };
        let p = self.path(key, target);
        fs::write(&p, body).map_err(|e| format!("write {}: {e}", p.display()))?;
        Self::remove_if_exists(&self.path(key, stale))
    }
    fn clear(&mut self, key: &str) -> Result<(), String> {
        Self::remove_if_exists(&self.path(key, "inflight"))?;
        Self::remove_if_exists(&self.path(key, "tripped"))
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
                let _ = self.store.write(&key, MarkerState::Tripped);
                true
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
        self.store
            .write(&key, MarkerState::InFlight)
            .map_err(ProbeError::StoreError)?;
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(Ok(val)) => {
                self.store.clear(&key).map_err(ProbeError::StoreError)?;
                Ok(val)
            }
            Ok(Err(err)) => {
                let _ = self.store.clear(&key);
                Err(ProbeError::Failed(err))
            }
            Err(p) => {
                let _ = self.store.write(&key, MarkerState::Tripped);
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
}

impl GpuErrorClass {
    /// Returns `true` when this error class is recoverable without permanently retiring the hardware device.
    #[must_use]
    pub const fn is_recoverable(self) -> bool {
        !matches!(self, Self::DeviceLost)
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
    /// Fatal device loss or exhausted recovery budget; retire GPU into CPU fallback.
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
    const VK_ERROR_SURFACE_LOST_KHR: i32 = -1_000_000_000;
    const VK_ERROR_NATIVE_WINDOW_IN_USE_KHR: i32 = -1_000_000_001;
    const VK_ERROR_OUT_OF_DATE_KHR: i32 = -1_000_001_004;
    match result {
        VK_ERROR_OUT_OF_DATE_KHR | VK_SUBOPTIMAL_KHR => GpuErrorClass::SwapchainOutOfDate,
        VK_ERROR_SURFACE_LOST_KHR | VK_ERROR_NATIVE_WINDOW_IN_USE_KHR => GpuErrorClass::SurfaceLost,
        VK_ERROR_OUT_OF_HOST_MEMORY | VK_ERROR_OUT_OF_DEVICE_MEMORY => GpuErrorClass::OutOfMemory,
        VK_NOT_READY | VK_TIMEOUT => GpuErrorClass::TransientBackend,
        VK_ERROR_DEVICE_LOST => GpuErrorClass::DeviceLost,
        r if r < 0 => GpuErrorClass::DeviceLost,
        _ => GpuErrorClass::TransientBackend,
    }
}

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

/// Explicit pixel-format invariants enforced when presenting CPU fallback frames over a native surface.
///
/// Matches MORF's software `Pixmap`: premultiplied-alpha sRGB `RGBA8` with `row_pitch >= width * 4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuFallbackPixelContract {
    pub premultiplied_alpha: bool,
    pub srgb_color_space: bool,
    pub width: u32,
    pub height: u32,
    pub row_pitch_bytes: usize,
}

impl CpuFallbackPixelContract {
    #[must_use]
    pub const fn rgba8_premul_srgb(width: u32, height: u32) -> Self {
        Self {
            premultiplied_alpha: true,
            srgb_color_space: true,
            width,
            height,
            row_pitch_bytes: (width as usize).saturating_mul(4),
        }
    }

    pub const fn validate_buffer(&self, byte_len: usize) -> Result<(), &'static str> {
        if !self.premultiplied_alpha {
            return Err("CPU fallback surface requires premultiplied alpha");
        }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    UserForcedSoftware,
    SentinelTripped,
    NoHardwareAdapter,
    LegacyDriverTier1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationPath {
    Hardware(&'static str),
    SoftwareCpuFallback(FallbackReason),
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
            PresentationPath::SoftwareCpuFallback(FallbackReason::UserForcedSoftware)
        } else if sentinel_tripped {
            PresentationPath::SoftwareCpuFallback(FallbackReason::SentinelTripped)
        } else if !has_hw_adapter {
            PresentationPath::SoftwareCpuFallback(FallbackReason::NoHardwareAdapter)
        } else if preferred_backend.is_empty() {
            PresentationPath::SoftwareCpuFallback(FallbackReason::LegacyDriverTier1)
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
        if matches!(error_class, GpuErrorClass::DeviceLost) || attempts_used >= max_attempts {
            return GpuRecoveryAction::RetireToCpuFallback;
        }
        match error_class {
            GpuErrorClass::SwapchainOutOfDate => GpuRecoveryAction::RebuildSwapchain,
            GpuErrorClass::SurfaceLost => GpuRecoveryAction::RecreateSurface,
            GpuErrorClass::OutOfMemory => GpuRecoveryAction::ShrinkCachesAndRetry,
            GpuErrorClass::TransientBackend => GpuRecoveryAction::RetryAfterBackoff,
            GpuErrorClass::DeviceLost => GpuRecoveryAction::RetireToCpuFallback,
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

pub trait ImagePinPort {
    fn pin_current_image(&self) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetachDecision {
    SafeToDetach,
    MustJoinSynchronously,
}

#[must_use]
pub fn evaluate_thread_detach(pinner: &impl ImagePinPort) -> DetachDecision {
    if pinner.pin_current_image() {
        DetachDecision::SafeToDetach
    } else {
        DetachDecision::MustJoinSynchronously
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
