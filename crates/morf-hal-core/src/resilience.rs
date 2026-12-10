#![forbid(unsafe_code)]
//! Native HAL resilience: per-driver GPU crash sentinel, axiomatic
//! presentation fallback policy, and dynamic-image pinning port.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::{any::Any, collections::HashMap, error::Error, fmt, fs, io::ErrorKind};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DriverFingerprint { pub backend: String, pub vendor_id: u32, pub device_id: u32, pub driver_version: String }

impl DriverFingerprint {
    #[must_use] pub fn key(&self) -> String {
        let hash = fnv1a_64(&[self.backend.as_bytes(), &self.vendor_id.to_le_bytes(), &self.device_id.to_le_bytes(), self.driver_version.as_bytes()]);
        format!("{}_{:04x}_{:04x}_{}_{:016x}", sanitize(&self.backend), self.vendor_id, self.device_id, sanitize(&self.driver_version), hash)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerState { Clean, InFlight, Tripped }

/// Hexagonal persistence port for per-driver crash sentinel markers.
pub trait SentinelStore {
    fn read(&self, key: &str) -> MarkerState;
    fn write(&mut self, key: &str, state: MarkerState) -> Result<(), String>;
    fn clear(&mut self, key: &str) -> Result<(), String>;
}

/// Deterministic in-memory [`SentinelStore`] adapter for unit and CI tests.
#[derive(Debug, Default, Clone)]
pub struct MemSentinelStore { entries: HashMap<String, MarkerState> }

impl MemSentinelStore { #[must_use] pub fn new() -> Self { Self::default() } }

impl SentinelStore for MemSentinelStore {
    fn read(&self, key: &str) -> MarkerState { self.entries.get(key).copied().unwrap_or(MarkerState::Clean) }
    fn write(&mut self, key: &str, state: MarkerState) -> Result<(), String> {
        match state { MarkerState::Clean => { self.entries.remove(key); } other => { self.entries.insert(key.to_owned(), other); } }
        Ok(())
    }
    fn clear(&mut self, key: &str) -> Result<(), String> { self.entries.remove(key); Ok(()) }
}

/// OS filesystem [`SentinelStore`] writing `<dir>/<key>.inflight` and `.tripped`.
#[derive(Debug, Clone)]
pub struct FileSentinelStore { dir: PathBuf }

impl FileSentinelStore {
    #[must_use] pub fn new(dir: impl Into<PathBuf>) -> Self { Self { dir: dir.into() } }
    #[must_use] pub fn dir(&self) -> &Path { &self.dir }
    fn path(&self, key: &str, ext: &str) -> PathBuf { self.dir.join(format!("{key}.{ext}")) }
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
        if self.path(key, "tripped").exists() { MarkerState::Tripped }
        else if self.path(key, "inflight").exists() { MarkerState::InFlight }
        else { MarkerState::Clean }
    }
    fn write(&mut self, key: &str, state: MarkerState) -> Result<(), String> {
        if state == MarkerState::Clean { return self.clear(key); }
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
pub enum ProbeError<E> { AlreadyTripped, StoreError(String), Panicked(String), Failed(E) }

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
    fn source(&self) -> Option<&(dyn Error + 'static)> { if let Self::Failed(e) = self { Some(e) } else { None } }
}

/// Guards GPU probing against Rust panics and hard OS crashes across restarts.
#[derive(Debug)]
pub struct CrashSentinel<S: SentinelStore> { store: S }

impl<S: SentinelStore> CrashSentinel<S> {
    #[must_use] pub fn new(store: S) -> Self { Self { store } }
    #[must_use] pub fn store(&self) -> &S { &self.store }
    pub fn store_mut(&mut self) -> &mut S { &mut self.store }

    pub fn is_tripped(&mut self, fp: &DriverFingerprint) -> bool {
        let key = fp.key();
        match self.store.read(&key) {
            MarkerState::Clean => false,
            MarkerState::Tripped => true,
            MarkerState::InFlight => { let _ = self.store.write(&key, MarkerState::Tripped); true }
        }
    }

    pub fn probe<T, E>(&mut self, fp: &DriverFingerprint, f: impl FnOnce() -> Result<T, E>) -> Result<T, ProbeError<E>> {
        if self.is_tripped(fp) { return Err(ProbeError::AlreadyTripped); }
        let key = fp.key();
        self.store.write(&key, MarkerState::InFlight).map_err(ProbeError::StoreError)?;
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(Ok(val)) => { self.store.clear(&key).map_err(ProbeError::StoreError)?; Ok(val) }
            Ok(Err(err)) => { let _ = self.store.clear(&key); Err(ProbeError::Failed(err)) }
            Err(p) => { let _ = self.store.write(&key, MarkerState::Tripped); Err(ProbeError::Panicked(panic_msg(p))) }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason { UserForcedSoftware, SentinelTripped, NoHardwareAdapter, LegacyDriverTier1 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationPath { Hardware(&'static str), SoftwareCpuFallback(FallbackReason) }

#[derive(Debug, Clone, Copy, Default)]
pub struct PresentationPolicy;

impl PresentationPolicy {
    #[must_use] pub const fn select(user_software_mode: bool, has_hw_adapter: bool, sentinel_tripped: bool, preferred_backend: &'static str) -> PresentationPath {
        if user_software_mode { PresentationPath::SoftwareCpuFallback(FallbackReason::UserForcedSoftware) }
        else if sentinel_tripped { PresentationPath::SoftwareCpuFallback(FallbackReason::SentinelTripped) }
        else if !has_hw_adapter { PresentationPath::SoftwareCpuFallback(FallbackReason::NoHardwareAdapter) }
        else if preferred_backend.is_empty() { PresentationPath::SoftwareCpuFallback(FallbackReason::LegacyDriverTier1) }
        else { PresentationPath::Hardware(preferred_backend) }
    }
}

pub trait ImagePinPort { fn pin_current_image(&self) -> bool; }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetachDecision { SafeToDetach, MustJoinSynchronously }

#[must_use] pub fn evaluate_thread_detach(pinner: &impl ImagePinPort) -> DetachDecision {
    if pinner.pin_current_image() { DetachDecision::SafeToDetach } else { DetachDecision::MustJoinSynchronously }
}

fn sanitize(input: &str) -> String {
    let s: String = input.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    if s.is_empty() { "unknown".to_owned() } else { s }
}

fn fnv1a_64(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part { h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3); }
        h = (h ^ 0xff).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn panic_msg(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() { (*s).to_owned() }
    else if let Some(s) = payload.downcast_ref::<String>() { s.clone() }
    else { "unknown panic".to_owned() }
}

