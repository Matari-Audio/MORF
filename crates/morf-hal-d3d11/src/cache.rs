//! Cross-platform pure D3D11 helpers: DXBC cache, unique atomic writes, adapter+LUID+UMD keying,
//! swapchain mode policy, dirty-rect clamping, and blend/specialization descriptors.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::abi::D3d11Rect;
use crate::{POST_HLSL_SRC, QUAD_HLSL_SRC, STROKE_HLSL_SRC};

static CACHE_DIR_OVERRIDE: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const CACHE_MAGIC: &[u8; 8] = b"MRFD3D11";
/// Bumped to 3 when custom `morf-shade` shaders moved to `/Ges /O1` to avoid FXC `/O3` compile stalls.
const CACHE_VERSION: u32 = 3;
pub const DEFAULT_FRAME_SPEC: u32 = 6;

/// Overrides the on-disk DXBC cache directory without mutating process env vars.
pub fn set_pipeline_cache_dir(dir: Option<Option<PathBuf>>) {
    if let Ok(mut slot) = CACHE_DIR_OVERRIDE.lock() {
        *slot = dir;
    }
}

#[must_use]
pub const fn fnv1a_mix(mut h: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        h = (h ^ bytes[i] as u64).wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    h ^ 0xff
}

/// FNV-1a 64-bit mix that skips `b'\r'` bytes so LF and CRLF checkouts produce identical hashes.
#[must_use]
pub const fn fnv1a_mix_lf(mut h: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\r' {
            h = (h ^ bytes[i] as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
        i += 1;
    }
    h ^ 0xff
}

#[must_use]
pub fn hash_u64(vals: &[u64]) -> u64 {
    vals.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, v| {
        fnv1a_mix(h, &v.to_le_bytes())
    })
}

#[must_use]
pub const fn builtin_shader_fingerprint() -> u64 {
    let h = fnv1a_mix_lf(0xcbf2_9ce4_8422_2325, QUAD_HLSL_SRC.as_bytes());
    fnv1a_mix_lf(
        fnv1a_mix_lf(h, POST_HLSL_SRC.as_bytes()),
        STROKE_HLSL_SRC.as_bytes(),
    )
}

/// Returns the versioned DXBC disk cache filename (`d3d11-dxbc-v<version>.bin`) so mixed plugin
/// builds with incompatible cache formats never overwrite each other's cache file.
#[must_use]
pub fn pipeline_cache_filename() -> String {
    format!("d3d11-dxbc-v{CACHE_VERSION}.bin")
}

#[must_use]
pub fn pipeline_cache_path() -> Option<PathBuf> {
    let dir = if let Ok(slot) = CACHE_DIR_OVERRIDE.lock()
        && let Some(over) = slot.as_ref()
    {
        over.clone()?
    } else {
        match std::env::var_os("MORF_PIPELINE_CACHE_DIR") {
            Some(v) if v.is_empty() => return None,
            Some(v) => PathBuf::from(v),
            None => {
                #[cfg(target_os = "windows")]
                let base = std::env::var_os("LOCALAPPDATA")
                    .filter(|v| !v.is_empty())
                    .map(|v| PathBuf::from(v).join("morf").join("cache"));
                #[cfg(not(target_os = "windows"))]
                let base = std::env::var_os("XDG_CACHE_HOME")
                    .filter(|v| !v.is_empty())
                    .map(|v| PathBuf::from(v).join("morf"))
                    .or_else(|| {
                        std::env::var_os("HOME")
                            .filter(|v| !v.is_empty())
                            .map(|v| PathBuf::from(v).join(".cache").join("morf"))
                    });
                base.unwrap_or_else(|| std::env::temp_dir().join("morf-d3d11-cache"))
            }
        }
    };
    // Bytecode does not depend on the adapter or driver, and every key hashes its own source.
    Some(dir.join(pipeline_cache_filename()))
}

#[must_use]
pub fn encode_pipeline_cache(entries: &[(u8, u64, Vec<u8>)]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(entries.iter().map(|(_, _, b)| 16 + b.len()).sum());
    let mut written = 0u32;
    for (tag, key, bytes) in entries {
        let Ok(len) = u32::try_from(bytes.len()) else {
            continue;
        };
        payload.extend_from_slice(&[*tag, 0, 0, 0]);
        payload.extend_from_slice(&len.to_le_bytes());
        payload.extend_from_slice(&key.to_le_bytes());
        payload.extend_from_slice(bytes);
        written += 1;
    }
    let sum = fnv1a_mix(0xcbf2_9ce4_8422_2325, &payload);
    let mut out = Vec::with_capacity(24 + payload.len());
    out.extend_from_slice(CACHE_MAGIC);
    out.extend_from_slice(&CACHE_VERSION.to_le_bytes());
    out.extend_from_slice(&written.to_le_bytes());
    out.extend_from_slice(&sum.to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

#[must_use]
pub fn decode_pipeline_cache(raw: &[u8]) -> Option<Vec<(u8, u64, Vec<u8>)>> {
    if raw.len() < 24
        || &raw[0..8] != CACHE_MAGIC
        || u32::from_le_bytes(raw[8..12].try_into().ok()?) != CACHE_VERSION
    {
        return None;
    }
    let count = u32::from_le_bytes(raw[12..16].try_into().ok()?) as usize;
    let expect = u64::from_le_bytes(raw[16..24].try_into().ok()?);
    let payload = &raw[24..];
    if fnv1a_mix(0xcbf2_9ce4_8422_2325, payload) != expect {
        return None;
    }
    let (mut entries, mut off) = (Vec::with_capacity(count.min(4096)), 0usize);
    for _ in 0..count {
        if off + 16 > payload.len() {
            return None;
        }
        let tag = payload[off];
        let len = u32::from_le_bytes(payload[off + 4..off + 8].try_into().ok()?) as usize;
        let key = u64::from_le_bytes(payload[off + 8..off + 16].try_into().ok()?);
        off += 16;
        if off.checked_add(len).is_none_or(|e| e > payload.len()) {
            return None;
        }
        entries.push((tag, key, payload[off..off + len].to_vec()));
        off += len;
    }
    (off == payload.len()).then_some(entries)
}

/// Unique sibling temp path `*.tmp.<pid>.<tid>.<seq>` for race-free multi-instance writes.
#[must_use]
pub fn unique_temp_path(path: &Path) -> PathBuf {
    let tid = fnv1a_mix(
        0xcbf2_9ce4_8422_2325,
        format!("{:?}", std::thread::current().id()).as_bytes(),
    ) & 0xffff_ffff;
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("bin.tmp.{}.{tid:08x}.{seq}", std::process::id()))
}

pub fn write_cache_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_cache_atomic_with(path, bytes, |tmp, data| std::fs::write(tmp, data))
}

fn write_cache_atomic_with(
    path: &Path,
    bytes: &[u8],
    write_fn: impl FnOnce(&Path, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = unique_temp_path(path);
    if let Err(e) = write_fn(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(path);
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    Ok(())
}

/// Tracks DXBC cache dirty state and the last attempted flush generation so a failed disk save
/// (e.g. full disk or read-only cache directory) is not retried on every UI frame until new
/// bytecode is compiled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheSaveTracker {
    generation: u64,
    saved_generation: u64,
    last_attempted_generation: u64,
}

impl CacheSaveTracker {
    /// Creates a clean tracker with no pending disk writes.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            generation: 0,
            saved_generation: 0,
            last_attempted_generation: 0,
        }
    }

    /// Marks a new or updated cache entry, advancing the dirty generation so the next flush runs.
    #[inline]
    pub fn mark_dirty(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Returns `Some(generation)` when unsaved entries exist that have not yet been attempted
    /// for the current generation.
    #[inline]
    #[must_use]
    pub const fn pending_generation(&self) -> Option<u64> {
        if self.generation != self.saved_generation
            && self.generation != self.last_attempted_generation
        {
            Some(self.generation)
        } else {
            None
        }
    }

    /// Returns `Some(generation)` whenever unsaved entries exist, ignoring
    /// `last_attempted_generation`, for a final shutdown flush on teardown.
    #[inline]
    #[must_use]
    pub const fn pending_generation_force(&self) -> Option<u64> {
        if self.generation != self.saved_generation {
            Some(self.generation)
        } else {
            None
        }
    }

    /// Records the outcome of attempting to persist `attempted_gen`.
    ///
    /// On success, marks `attempted_gen` saved. On failure, records `attempted_gen` as attempted
    /// so subsequent frames do not retry disk I/O until [`Self::mark_dirty`] advances the
    /// generation again.
    #[inline]
    pub fn finish_attempt(&mut self, attempted_gen: u64, wrote_ok: bool) {
        self.last_attempted_generation = attempted_gen;
        if wrote_ok {
            self.saved_generation = attempted_gen;
        }
    }

    /// Current monotonic cache generation.
    #[inline]
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

/// Decodes a NUL-terminated UTF-16 `DXGI_ADAPTER_DESC1::Description` into a trimmed adapter name,
/// falling back to `"D3D11 GPU"` if empty or blank.
#[must_use]
pub fn decode_dxgi_adapter_name(wide: &[u16]) -> String {
    let end = wide.iter().position(|&w| w == 0).unwrap_or(wide.len());
    let decoded = String::from_utf16_lossy(&wide[..end]);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        String::from("D3D11 GPU")
    } else {
        trimmed.to_owned()
    }
}

/// Formats a Windows `IDXGIAdapter::CheckInterfaceSupport(IID_IDXGIDevice)` UMD version
/// (`LARGE_INTEGER` packing four 16-bit components) into `"major.minor.build.revision"`.
#[must_use]
pub fn format_umd_driver_version(umd_ver: i64) -> String {
    if umd_ver == 0 {
        return String::new();
    }
    let u = umd_ver.cast_unsigned();
    format!(
        "{}.{}.{}.{}",
        (u >> 48) & 0xFFFF,
        (u >> 32) & 0xFFFF,
        (u >> 16) & 0xFFFF,
        u & 0xFFFF,
    )
}

/// Controls whether swapchain selection must preserve GDI (`StretchDIBits`) compatibility on the
/// target HWND after `D3d11Device::detach_surface`.
///
/// Per Microsoft's DXGI flip-model documentation, creating a `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`
/// swapchain on an HWND permanently switches that HWND's DWM redirection surface out of GDI mode
/// even after the swapchain is destroyed. Windows that may later detach from D3D11 and fall back
/// to CPU `StretchDIBits` rendering must use [`Self::PreserveGdi`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GdiFallbackPolicy {
    /// Skip `FlipSequential` so the HWND remains compatible with GDI `StretchDIBits` CPU fallback.
    PreserveGdi,
    /// Permit `FlipSequential` on opaque top-level HWNDs (or as an intermediate fallback from
    /// `Composition`) when the caller will not fall back to GDI `StretchDIBits` on the same HWND.
    AllowFlipModel,
}

/// Default [`GdiFallbackPolicy`] for a D3D11 device: preserves GDI CPU fallback compatibility
/// unless the caller explicitly requires GPU-only execution (`require_gpu = true`).
#[inline]
#[must_use]
pub const fn default_gdi_fallback_policy(require_gpu: bool) -> GdiFallbackPolicy {
    if require_gpu {
        GdiFallbackPolicy::AllowFlipModel
    } else {
        GdiFallbackPolicy::PreserveGdi
    }
}

/// Returns the ordered D3D11 swapchain mode fallback ladder for an HWND.
///
/// - Transparent windows always attempt `Composition` first; if DirectComposition fails (e.g.
///   `dcomp.dll` absent, RDP, Windows Server, or cross-process HWND), they fall back to opaque
///   presentation (`FlipSequential -> BitBltDiscard` under [`GdiFallbackPolicy::AllowFlipModel`]
///   on top-level HWNDs, or `BitBltDiscard` directly for `WS_CHILD` / [`GdiFallbackPolicy::PreserveGdi`]).
/// - Opaque `WS_CHILD` windows always use `BitBltDiscard`.
/// - Opaque top-level/popup windows use `BitBltDiscard` under [`GdiFallbackPolicy::PreserveGdi`]
///   or `FlipSequential -> BitBltDiscard` under [`GdiFallbackPolicy::AllowFlipModel`].
#[must_use]
pub const fn swapchain_fallback_ladder(
    is_child: bool,
    transparent: bool,
    gdi_policy: GdiFallbackPolicy,
) -> &'static [SwapchainMode] {
    match (is_child, transparent, gdi_policy) {
        (false, true, GdiFallbackPolicy::AllowFlipModel) => &[
            SwapchainMode::Composition,
            SwapchainMode::FlipSequential,
            SwapchainMode::BitBltDiscard,
        ],
        (_, true, _) => &[SwapchainMode::Composition, SwapchainMode::BitBltDiscard],
        (false, false, GdiFallbackPolicy::AllowFlipModel) => {
            &[SwapchainMode::FlipSequential, SwapchainMode::BitBltDiscard]
        }
        (_, false, _) => &[SwapchainMode::BitBltDiscard],
    }
}

/// Effective surface transparency after swapchain creation: only `SwapchainMode::Composition`
/// supports per-pixel alpha compositing; any fallback to `FlipSequential` or `BitBltDiscard`
/// clears transparency cleanly.
#[inline]
#[must_use]
pub const fn effective_transparent(requested_transparent: bool, mode: SwapchainMode) -> bool {
    requested_transparent && matches!(mode, SwapchainMode::Composition)
}

/// Resolves the DXGI `SyncInterval` (`0` or `1`) for `Present` / `Present1`.
///
/// - Flip-model swapchains (`Composition` / `FlipSequential`) honor `vsync` with `SyncInterval = 1`
///   (staying non-blocking via `DXGI_PRESENT_DO_NOT_WAIT` on DXGI 1.2+), which also enables
///   partial-present dirty rects instead of full-viewport copies.
/// - Top-level `BitBltDiscard` windows honor `vsync` with `SyncInterval = 1` so idle/low-end
///   windows do not spin unsynchronized full-viewport copies.
/// - Embedded `WS_CHILD` `BitBltDiscard` windows inside DAW hosts keep `SyncInterval = 0` so
///   multiple open plugin editors sharing the host UI thread never block serially on vblank.
#[inline]
#[must_use]
pub const fn resolve_present_sync(vsync: bool, mode: SwapchainMode, is_child: bool) -> u32 {
    if !vsync {
        return 0;
    }
    if mode.supports_partial_present() || !is_child {
        1
    } else {
        0
    }
}

/// Cross-platform DXGI 1.6 (`IDXGIFactory6::EnumAdapterByGpuPreference`) preference policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DxgiGpuPreference {
    MinimumPower,
    HighPerformance,
}

/// How DXGI adapters were enumerated before planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DxgiAdapterOrder {
    /// Legacy `IDXGIFactory1::EnumAdapters1` order: rank by `DeviceType`, `prefer_discrete`, and VRAM.
    LegacyEnumAdapters1,
    /// `IDXGIFactory6::EnumAdapterByGpuPreference` order: Windows already ordered hardware adapters
    /// for `MINIMUM_POWER` / `HIGH_PERFORMANCE` and user Graphics Preferences (including APUs with
    /// `>= 256 MiB` UMA VRAM), so preserve filtered OS enumeration order without VRAM re-sorting.
    OsGpuPreference,
}

/// Selects the DXGI 1.6 GPU preference matching `AdapterFilter::prefer_discrete`.
#[inline]
#[must_use]
pub const fn select_dxgi_gpu_preference(prefer_discrete: bool) -> DxgiGpuPreference {
    if prefer_discrete {
        DxgiGpuPreference::HighPerformance
    } else {
        DxgiGpuPreference::MinimumPower
    }
}

/// Minimal DXGI adapter identity used to deduplicate LUIDs and headless dual-WARP adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DxgiAdapterIdentity {
    pub luid_high: i32,
    pub luid_low: u32,
    pub vendor_id: u32,
    pub device_id: u32,
    pub is_software: bool,
}

/// Returns `true` when `id` represents Microsoft Basic Render Driver (WARP) / software adapter.
#[inline]
#[must_use]
pub const fn is_warp_adapter_identity(id: DxgiAdapterIdentity) -> bool {
    id.is_software || (id.vendor_id == 0x1414 && id.device_id == 0x008c)
}

/// Deduplicates enumerated DXGI adapters by LUID and collapses duplicate headless WARP entries,
/// preserving the first entry in OS enumeration order.
#[must_use]
pub fn dedup_dxgi_adapter_indices(identities: &[DxgiAdapterIdentity]) -> Vec<usize> {
    let mut keep = Vec::with_capacity(identities.len());
    let mut seen_luids: Vec<(i32, u32)> = Vec::with_capacity(identities.len());
    let mut seen_warp = false;
    for (idx, &id) in identities.iter().enumerate() {
        if is_warp_adapter_identity(id) {
            if seen_warp {
                continue;
            }
            seen_warp = true;
        }
        let luid = (id.luid_high, id.luid_low);
        if luid != (0, 0) && seen_luids.contains(&luid) {
            continue;
        }
        if luid != (0, 0) {
            seen_luids.push(luid);
        }
        keep.push(idx);
    }
    keep
}

/// Maximum number of failed custom shader keys retained in [`FailedShaderCache`].
const MAX_FAILED_SHADER_KEYS: usize = 256;

/// Bounded FIFO cache of custom fill/effect shaders whose `D3DCompile` or pixel-shader creation
/// failed, preventing per-frame FXC re-compilation storms and non-fatal GPU retirement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailedShaderCache {
    keys: Vec<(bool, u64, u64)>,
}

impl FailedShaderCache {
    /// Creates an empty failed-shader cache.
    #[must_use]
    pub const fn new() -> Self {
        Self { keys: Vec::new() }
    }

    /// Returns `true` if `(is_effect, id, src_hash)` previously failed to compile.
    #[must_use]
    pub fn contains(&self, is_effect: bool, id: u64, src_hash: u64) -> bool {
        self.keys.contains(&(is_effect, id, src_hash))
    }

    /// Records `(is_effect, id, src_hash)` as failed, evicting the oldest entry if full.
    pub fn record(&mut self, is_effect: bool, id: u64, src_hash: u64) {
        let key = (is_effect, id, src_hash);
        if self.keys.contains(&key) {
            return;
        }
        if self.keys.len() >= MAX_FAILED_SHADER_KEYS {
            self.keys.remove(0);
        }
        self.keys.push(key);
    }

    /// Clears all cached failed shader keys.
    pub fn clear(&mut self) {
        self.keys.clear();
    }

    /// Number of cached failed shader keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the cache has no recorded failures.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// Returns `true` when `err` from custom fill/effect shader compilation is not a device-loss or
/// shutdown/poison failure and should be isolated rather than retiring the D3D11 device.
///
/// - Custom **fill** shaders fall back to the pre-baked built-in `quad_pipe` even if
///   `d3dcompiler_47.dll` is missing.
/// - Custom **effect** shaders isolate per-shader HLSL compile errors by falling back to a cached
///   time-independent `EffectPS` passthrough shader when `d3dcompiler_47.dll` is present; if
///   `d3dcompiler_47.dll` itself is absent, compiling that fallback effect shader also fails
///   rather than binding `PostPS` with incompatible push constants.
#[must_use]
pub fn is_non_retiring_custom_shader_error(err: &morf_hal_core::ffi::FfiError) -> bool {
    use morf_hal_core::ffi::FfiError;
    match err {
        FfiError::D3d11 { hresult, .. } => !is_device_lost_hr(*hresult),
        FfiError::Backend(msg) => {
            !msg.contains("poisoned")
                && !msg.contains("shut down")
                && !msg.contains("device lost")
                && !msg.contains("device removed")
        }
        _ => false,
    }
}

/// Active D3D11 swapchain presentation strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapchainMode {
    Composition,
    FlipSequential,
    BitBltDiscard,
}

impl SwapchainMode {
    #[inline]
    #[must_use]
    pub const fn supports_partial_present(self) -> bool {
        matches!(self, Self::Composition | Self::FlipSequential)
    }

    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Composition => "Composition",
            Self::FlipSequential => "FlipSequential",
            Self::BitBltDiscard => "BitBltDiscard",
        }
    }
}

/// Builds clamped [`D3d11Rect`] dirty rects for `IDXGISwapChain1::Present1`; returns `0` for full swap.
#[must_use]
pub fn build_present_dirty_rects(
    mode: SwapchainMode,
    first: bool,
    rects: &[[u32; 4]],
    vp: [u32; 2],
    out: &mut [D3d11Rect; 16],
) -> usize {
    if first || !mode.supports_partial_present() || rects.is_empty() {
        return 0;
    }
    let mut n = 0usize;
    for &[x, y, rw, rh] in rects {
        let (w, h) = (
            rw.min(vp[0].saturating_sub(x)),
            rh.min(vp[1].saturating_sub(y)),
        );
        if w == 0 || h == 0 {
            continue;
        }
        if x == 0 && y == 0 && w >= vp[0] && h >= vp[1] {
            return 0;
        }
        let (Ok(l), Ok(t), Ok(r), Ok(b)) = (
            i32::try_from(x),
            i32::try_from(y),
            i32::try_from(x + w),
            i32::try_from(y + h),
        ) else {
            return 0;
        };
        out[n] = D3d11Rect {
            left: l,
            top: t,
            right: r,
            bottom: b,
        };
        n += 1;
        if n == out.len() {
            break;
        }
    }
    n
}

#[inline]
#[must_use]
pub const fn quad_spec_flags(ldr: bool, has_clip: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1)
}
#[inline]
#[must_use]
pub const fn stroke_spec_flags(ldr: bool, has_clip: bool, has_grad: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1) | ((has_grad as u32) << 2)
}
#[inline]
#[must_use]
pub const fn resolve_frame_spec(spec: Option<u32>) -> (bool, bool) {
    let b = match spec {
        Some(v) => v,
        None => DEFAULT_FRAME_SPEC,
    };
    ((b & 2) != 0, (b & 4) != 0)
}
#[inline]
#[must_use]
pub const fn stroke_window_extent(w: [u32; 4]) -> [u32; 2] {
    [w[2].saturating_sub(w[0]), w[3].saturating_sub(w[1])]
}

pub fn clamp_damage_tiles(tiles: &[[u32; 4]], vp: [u32; 2], out: &mut [[u32; 4]; 16]) -> usize {
    let mut n = 0usize;
    for &[x, y, rw, rh] in tiles {
        let (w, h) = (
            rw.min(vp[0].saturating_sub(x)),
            rh.min(vp[1].saturating_sub(y)),
        );
        if w == 0 || h == 0 {
            continue;
        }
        out[n] = [x, y, w, h];
        n += 1;
        if n == out.len() {
            break;
        }
    }
    n
}

#[inline]
#[must_use]
pub fn present_uv_scale(vp: [u32; 2], cap: [u32; 2], out_ext: [u32; 2]) -> [f32; 2] {
    [
        (vp[0] as f32 / cap[0].max(1) as f32) / out_ext[0].max(1) as f32,
        (vp[1] as f32 / cap[1].max(1) as f32) / out_ext[1].max(1) as f32,
    ]
}

/// Returns `true` when `hr` is one of the DXGI device-lost HRESULTs
/// (`DEVICE_REMOVED`, `DEVICE_HUNG`, `DEVICE_RESET`, `DRIVER_INTERNAL_ERROR`).
#[inline]
#[must_use]
pub const fn is_device_lost_hr(hr: i32) -> bool {
    matches!(
        hr.cast_unsigned(),
        0x887A_0005 | 0x887A_0006 | 0x887A_0007 | 0x887A_0020
    )
}

/// Classification of an `IDXGISwapChain::Present` / `Present1` HRESULT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentHr {
    /// `S_OK` (`0x0000_0000`): frame was presented to the swapchain.
    Ok,
    /// `DXGI_STATUS_OCCLUDED` (`0x087A_0001`): output is occluded; probe via `DXGI_PRESENT_TEST`.
    Occluded,
    /// `DXGI_ERROR_WAS_STILL_DRAWING` (`0x887A_000A`): GPU queue busy under `DXGI_PRESENT_DO_NOT_WAIT`.
    WasStillDrawing,
    /// `DXGI_ERROR_INVALID_CALL` (`0x887A_0001`): e.g. `DO_NOT_WAIT` unsupported on a legacy path.
    InvalidCall,
    /// Any other status or error HRESULT.
    Other(i32),
}

/// Classifies a raw DXGI present HRESULT into [`PresentHr`] for cross-platform policy tests.
///
/// Windows callers should match exact `windows::Win32` constants directly before invoking
/// [`PresentState`] transitions.
#[inline]
#[must_use]
pub const fn classify_present_hr(hr: i32) -> PresentHr {
    match hr.cast_unsigned() {
        0x0000_0000 => PresentHr::Ok,
        0x087A_0001 => PresentHr::Occluded,
        0x887A_000A => PresentHr::WasStillDrawing,
        0x887A_0001 => PresentHr::InvalidCall,
        _ => PresentHr::Other(hr),
    }
}

/// Present flags policy computed by [`PresentState::present_flags`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentFlagPolicy {
    /// Standard blocking present (`DXGI_PRESENT(0)`).
    Normal,
    /// Non-blocking present (`DXGI_PRESENT_DO_NOT_WAIT`) on DXGI 1.2+ swapchains.
    DoNotWait,
}

/// Whether the caller should probe occlusion with `DXGI_PRESENT_TEST` before rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcclusionProbeAction {
    /// Output is not occluded; render and present normally without calling `DXGI_PRESENT_TEST`.
    RenderNow,
    /// Output was occluded on a prior present; probe with `Present(0, DXGI_PRESENT_TEST)` first.
    ProbeTest,
}

/// Decision returned by [`PresentState::on_occlusion_probe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcclusionProbeOutcome {
    /// Probe returned `DXGI_STATUS_OCCLUDED`: skip GPU draw and present (`last_frame_shown = false`).
    StillOccluded,
    /// Probe returned `S_OK`: occlusion cleared; resume normal rendering and presentation.
    Recovered,
    /// Probe returned any non-`S_OK`, non-occluded HRESULT: route through `check_hr`.
    Error,
}

/// Decision returned by [`PresentState::on_present_result`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentOutcome {
    /// Present succeeded (`S_OK`): `first_present` cleared, `present_idx` advanced, `last_frame_shown = true`.
    Shown,
    /// Present did not display (`DXGI_STATUS_OCCLUDED` or `DXGI_ERROR_WAS_STILL_DRAWING`):
    /// non-fatal `Ok(())`, `last_frame_shown = false`, `first_present` and `present_idx` preserved.
    Skipped { invalidate_ages: bool },
    /// `DXGI_ERROR_INVALID_CALL` while `DO_NOT_WAIT` was used: `do_not_wait_supported` is now
    /// latched `false`; retry once with `DXGI_PRESENT(0)`.
    RetryWithoutDoNotWait,
    /// Non-recoverable error HRESULT to pass to `check_hr`.
    Error,
}

/// Returns `true` when rendering and presenting should be skipped because the root window is
/// minimized (`IsIconic`).
///
/// Only engages after the first successful present (`!first_present`) so initial plugin attach
/// ticks before `ShowWindow` still render and present normally.
#[inline]
#[must_use]
pub const fn should_skip_minimized(first_present: bool, root_is_iconic: bool) -> bool {
    !first_present && root_is_iconic
}

/// Cross-platform state machine for non-blocking, occlusion-aware D3D11 swapchain presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentState {
    /// Whether the swapchain last reported `DXGI_STATUS_OCCLUDED`.
    pub occluded: bool,
    /// Whether `DXGI_PRESENT_DO_NOT_WAIT` is still permitted on DXGI 1.2+ swapchains.
    pub do_not_wait_supported: bool,
    /// Whether the most recent frame reached the window (backs `GpuDevice::frame_was_shown`).
    pub last_frame_shown: bool,
    /// Whether the most recent present was skipped solely due to `DXGI_ERROR_WAS_STILL_DRAWING`
    /// (backs `GpuDevice::present_was_busy` so callers retry on the next refresh interval rather
    /// than pausing animations for the hidden-window backoff cadence).
    pub last_present_busy: bool,
}

impl Default for PresentState {
    fn default() -> Self {
        Self::new()
    }
}

impl PresentState {
    /// Creates a fresh present state with `DO_NOT_WAIT` enabled and `last_frame_shown = true`.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            occluded: false,
            do_not_wait_supported: true,
            last_frame_shown: true,
            last_present_busy: false,
        }
    }

    /// Resets per-surface occlusion tracking on swapchain attach, detach, resize, or recreation.
    ///
    /// Preserves `do_not_wait_supported` across recreations on the same device.
    #[inline]
    pub const fn on_surface_changed(&mut self) {
        self.occluded = false;
        self.last_frame_shown = true;
        self.last_present_busy = false;
    }

    /// Records that a frame skipped swapchain presentation because the root window is minimized.
    #[inline]
    pub const fn on_minimized_skip(&mut self) {
        self.last_frame_shown = false;
        self.last_present_busy = false;
    }

    /// Records an offscreen/headless present (no attached swapchain).
    #[inline]
    pub const fn on_headless_present(&mut self) {
        self.last_frame_shown = true;
        self.last_present_busy = false;
    }

    /// Clears transient busy state on a non-presenting frame (e.g. empty damage / compute-only).
    #[inline]
    pub const fn on_no_present_needed(&mut self) {
        self.last_present_busy = false;
    }

    /// Returns whether the next frame must probe `DXGI_PRESENT_TEST` before presenting.
    #[inline]
    #[must_use]
    pub const fn occlusion_probe_action(&self) -> OcclusionProbeAction {
        if self.occluded {
            OcclusionProbeAction::ProbeTest
        } else {
            OcclusionProbeAction::RenderNow
        }
    }

    /// Applies the result of a `Present(0, DXGI_PRESENT_TEST)` recovery probe.
    #[inline]
    pub const fn on_occlusion_probe(&mut self, hr: PresentHr) -> OcclusionProbeOutcome {
        match hr {
            PresentHr::Ok => {
                self.occluded = false;
                self.last_present_busy = false;
                OcclusionProbeOutcome::Recovered
            }
            PresentHr::Occluded => {
                self.occluded = true;
                self.last_frame_shown = false;
                self.last_present_busy = false;
                OcclusionProbeOutcome::StillOccluded
            }
            PresentHr::WasStillDrawing | PresentHr::InvalidCall | PresentHr::Other(_) => {
                self.last_frame_shown = false;
                self.last_present_busy = false;
                OcclusionProbeOutcome::Error
            }
        }
    }

    /// Chooses whether to pass `DXGI_PRESENT_DO_NOT_WAIT` for this present attempt.
    ///
    /// Enabled only when the swapchain exposes DXGI 1.2+ (`has_swapchain1`) and the device has
    /// not latched `do_not_wait_supported = false`.
    #[inline]
    #[must_use]
    pub const fn present_flags(&self, has_swapchain1: bool) -> PresentFlagPolicy {
        if has_swapchain1 && self.do_not_wait_supported {
            PresentFlagPolicy::DoNotWait
        } else {
            PresentFlagPolicy::Normal
        }
    }

    /// Applies the result of `Present` / `Present1` and updates `first_present` / `present_idx`.
    #[inline]
    pub fn on_present_result(
        &mut self,
        hr: PresentHr,
        used_do_not_wait: bool,
        first_present: &mut bool,
        present_idx: &mut usize,
    ) -> PresentOutcome {
        match hr {
            PresentHr::Ok => {
                self.occluded = false;
                self.last_frame_shown = true;
                self.last_present_busy = false;
                *first_present = false;
                *present_idx = present_idx.wrapping_add(1);
                PresentOutcome::Shown
            }
            PresentHr::Occluded => {
                self.occluded = true;
                self.last_frame_shown = false;
                self.last_present_busy = false;
                PresentOutcome::Skipped {
                    invalidate_ages: true,
                }
            }
            PresentHr::WasStillDrawing => {
                self.last_frame_shown = false;
                self.last_present_busy = true;
                PresentOutcome::Skipped {
                    invalidate_ages: true,
                }
            }
            PresentHr::InvalidCall if used_do_not_wait => {
                self.do_not_wait_supported = false;
                self.last_present_busy = false;
                PresentOutcome::RetryWithoutDoNotWait
            }
            PresentHr::InvalidCall | PresentHr::Other(_) => {
                self.last_frame_shown = false;
                self.last_present_busy = false;
                PresentOutcome::Error
            }
        }
    }
}

/// Canonical [`morf_hal_core::resilience::AdapterProbeInfo`] for D3D11 WARP (`0x1414:0x008c`),
/// matching `SharedD3d11::select_and_create`.
#[must_use]
pub fn warp_probe_info() -> morf_hal_core::resilience::AdapterProbeInfo {
    use morf_hal_core::resilience::{AdapterProbeInfo, DriverFingerprint};
    AdapterProbeInfo {
        backend: "d3d11",
        has_hw_adapter: true,
        fingerprint: DriverFingerprint {
            backend: String::from("d3d11"),
            vendor_id: 0x1414,
            device_id: 0x008c,
            driver_version: String::from("WARP (Microsoft Basic Render Driver (WARP))"),
        },
    }
}

/// Outcome of resolving D3D11 adapter selection against the WARP opt-in policy.
///
/// By default, D3D11 rejects software-only WARP hosts (and hardware device creation failures)
/// so plugins automatically use MORF's native CPU `TileGrid` rasterizer instead of stalling on
/// multi-second WARP shader compilation (`hang:ui.frame`). Explicit opt-in via `MORF_FORCE_WARP`,
/// `MORF_ALLOW_WARP`, or `MORF_ALLOW_SOFTWARE_GPU` preserves WARP for CI and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum D3d11AdapterPlan {
    /// Try hardware adapters in ranked index order; fall back to WARP only when `allow_warp_fallback` is true.
    Hardware {
        ranked_indices: Vec<usize>,
        allow_warp_fallback: bool,
    },
    /// Create a `D3D_DRIVER_TYPE_WARP` device directly (explicitly forced or opted in).
    Warp,
    /// Decline D3D11 device creation so `GpuPresenter` uses MORF's native CPU `TileGrid` rasterizer.
    FallbackToCpu(morf_hal_core::FallbackReason),
}

/// Pure, cross-platform D3D11 adapter ranking and WARP opt-in policy shared by device creation
/// (`SharedD3d11::select_and_create`) and probe telemetry (`select_d3d11_probe_fingerprint_ordered`).
///
/// When `order` is [`DxgiAdapterOrder::OsGpuPreference`], preserves the Windows
/// `IDXGIFactory6::EnumAdapterByGpuPreference` hardware order after filtering out software,
/// disallowed virtual, and under-VRAM adapters so APUs with `>= 256 MiB` UMA VRAM keep OS power
/// preference over higher-VRAM discrete GPUs.
#[must_use]
pub fn plan_d3d11_adapters_ordered(
    infos: &[morf_hal_core::AdapterInfo],
    filter: &morf_hal_core::AdapterFilter,
    order: DxgiAdapterOrder,
    force_warp: bool,
    allow_warp: bool,
) -> D3d11AdapterPlan {
    use morf_hal_core::{AdapterFilter, DeviceType, FallbackReason, HardwareSelection};
    if force_warp {
        return D3d11AdapterPlan::Warp;
    }
    match filter.select_hardware(infos) {
        HardwareSelection::Hardware(_) => {
            let eligible = infos.iter().enumerate().filter(|(_, a)| {
                !AdapterFilter::is_software_adapter(a)
                    && (a.device_type != DeviceType::VirtualGpu || filter.allow_virtual_gpu)
                    && a.vram_bytes >= filter.min_vram_bytes
            });
            let ranked_indices = match order {
                DxgiAdapterOrder::OsGpuPreference => eligible.map(|(idx, _)| idx).collect(),
                DxgiAdapterOrder::LegacyEnumAdapters1 => {
                    let mut ranked: Vec<(usize, u8, u64)> = eligible
                        .map(|(idx, a)| {
                            let tier = match (a.device_type, filter.prefer_discrete) {
                                (DeviceType::DiscreteGpu, true)
                                | (DeviceType::IntegratedGpu, false) => 4,
                                (DeviceType::IntegratedGpu, true)
                                | (DeviceType::DiscreteGpu, false) => 3,
                                (DeviceType::VirtualGpu, _) => 2,
                                _ => 1,
                            };
                            (idx, tier, a.vram_bytes)
                        })
                        .collect();
                    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
                    ranked.into_iter().map(|(idx, _, _)| idx).collect()
                }
            };
            D3d11AdapterPlan::Hardware {
                ranked_indices,
                allow_warp_fallback: allow_warp,
            }
        }
        HardwareSelection::FallbackToCpu {
            reason: FallbackReason::InsufficientVram,
            ..
        } => D3d11AdapterPlan::FallbackToCpu(FallbackReason::InsufficientVram),
        HardwareSelection::FallbackToCpu { .. } if allow_warp => D3d11AdapterPlan::Warp,
        HardwareSelection::FallbackToCpu { reason, .. } => D3d11AdapterPlan::FallbackToCpu(reason),
    }
}

/// Legacy convenience wrapper for [`plan_d3d11_adapters_ordered`] with
/// [`DxgiAdapterOrder::LegacyEnumAdapters1`].
#[must_use]
pub fn plan_d3d11_adapters(
    infos: &[morf_hal_core::AdapterInfo],
    filter: &morf_hal_core::AdapterFilter,
    force_warp: bool,
    allow_warp: bool,
) -> D3d11AdapterPlan {
    plan_d3d11_adapters_ordered(
        infos,
        filter,
        DxgiAdapterOrder::LegacyEnumAdapters1,
        force_warp,
        allow_warp,
    )
}

/// Pure DXGI adapter selection for `probe_driver_fingerprint()`, mirroring
/// `SharedD3d11::select_and_create` (`MORF_FORCE_WARP`, `MORF_ALLOW_WARP`, `MORF_ALLOW_SOFTWARE_GPU`)
/// and honoring [`DxgiAdapterOrder`].
#[must_use]
pub fn select_d3d11_probe_fingerprint_ordered(
    infos: &[morf_hal_core::AdapterInfo],
    versions: &[String],
    order: DxgiAdapterOrder,
    force_warp: bool,
    allow_warp: bool,
) -> morf_hal_core::resilience::AdapterProbeInfo {
    use morf_hal_core::AdapterFilter;
    use morf_hal_core::resilience::{AdapterProbeInfo, DriverFingerprint};
    match plan_d3d11_adapters_ordered(
        infos,
        &AdapterFilter::default(),
        order,
        force_warp,
        allow_warp,
    ) {
        D3d11AdapterPlan::Warp => warp_probe_info(),
        D3d11AdapterPlan::FallbackToCpu(_) => AdapterProbeInfo::no_hardware("d3d11"),
        D3d11AdapterPlan::Hardware { ranked_indices, .. } => {
            let Some(&idx) = ranked_indices.first() else {
                return AdapterProbeInfo::no_hardware("d3d11");
            };
            let a = &infos[idx];
            let ver = versions.get(idx).cloned().unwrap_or_default();
            let driver_version = if ver.is_empty() {
                a.name.clone()
            } else {
                format!("{ver} ({})", a.name)
            };
            AdapterProbeInfo {
                backend: "d3d11",
                has_hw_adapter: true,
                fingerprint: DriverFingerprint {
                    backend: String::from("d3d11"),
                    vendor_id: a.vendor_id,
                    device_id: a.device_id,
                    driver_version,
                },
            }
        }
    }
}

/// Pure DXGI adapter selection for `probe_driver_fingerprint()` using legacy `EnumAdapters1` order.
#[must_use]
pub fn select_d3d11_probe_fingerprint(
    infos: &[morf_hal_core::AdapterInfo],
    versions: &[String],
    force_warp: bool,
    allow_warp: bool,
) -> morf_hal_core::resilience::AdapterProbeInfo {
    select_d3d11_probe_fingerprint_ordered(
        infos,
        versions,
        DxgiAdapterOrder::LegacyEnumAdapters1,
        force_warp,
        allow_warp,
    )
}

/// Process-local weak singleton slot that serializes cold-start creation and defers dropping any
/// retired/unusable `Arc<T>` until after the slot mutex is released.
///
/// Holding the slot lock across `create()` prevents concurrent multi-instance startup from
/// creating duplicate `ID3D11Device` instances and racing teardown, while deferring the drop of a
/// retired device-lost `Arc<T>` guarantees `T::drop` (which acquires `DXGI_LIFECYCLE_LOCK`) can
/// never invert lock order or deadlock against `acquire_or_create`.
#[cfg_attr(
    not(all(target_os = "windows", feature = "d3d11-ffi")),
    allow(dead_code)
)]
pub(crate) struct SharedSingletonSlot<T, K> {
    inner: std::sync::Mutex<Option<(K, std::sync::Weak<T>)>>,
}

#[cfg_attr(
    not(all(target_os = "windows", feature = "d3d11-ffi")),
    allow(dead_code)
)]
impl<T, K: PartialEq> SharedSingletonSlot<T, K> {
    pub(crate) const fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(None),
        }
    }

    pub(crate) fn acquire_or_create<E>(
        &self,
        key: K,
        is_usable: impl Fn(&T) -> bool,
        create: impl FnOnce() -> Result<T, E>,
    ) -> Result<std::sync::Arc<T>, E> {
        // Declared BEFORE locking `self.inner` so any unusable upgraded `Arc<T>` drops strictly
        // AFTER `guard` is released (including on early error return from `create`).
        let mut retired: Option<std::sync::Arc<T>> = None;
        let result = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((slot_key, weak)) = guard.as_ref()
                && *slot_key == key
                && let Some(arc) = weak.upgrade()
            {
                if is_usable(&arc) {
                    return Ok(arc);
                }
                retired = Some(arc);
            }
            match create() {
                Ok(value) => {
                    let created = std::sync::Arc::new(value);
                    *guard = Some((key, std::sync::Arc::downgrade(&created)));
                    Ok(created)
                }
                Err(err) => Err(err),
            }
        };
        drop(retired);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baked_shaders_match_their_source() {
        assert_eq!(
            include_str!("../shaders/dxbc/FINGERPRINT").trim(),
            format!("{:016x}", builtin_shader_fingerprint()),
            "a built-in shader changed: rebake with tools/bake_dxbc.c"
        );
    }

    #[test]
    fn fnv1a_mix_lf_normalizes_crlf_to_lf() {
        let lf = b"float4 main() : SV_Target {\n    return float4(1, 0, 0, 1);\n}\n";
        let crlf = b"float4 main() : SV_Target {\r\n    return float4(1, 0, 0, 1);\r\n}\r\n";
        assert_eq!(
            fnv1a_mix_lf(0xcbf2_9ce4_8422_2325, lf),
            fnv1a_mix(0xcbf2_9ce4_8422_2325, lf),
            "LF-only input must produce the exact same hash as fnv1a_mix"
        );
        assert_eq!(
            fnv1a_mix_lf(0xcbf2_9ce4_8422_2325, lf),
            fnv1a_mix_lf(0xcbf2_9ce4_8422_2325, crlf),
            "CRLF input must hash identically to LF input"
        );
    }

    #[test]
    fn unique_temp_paths_never_collide() {
        let base = Path::new("/tmp/d3d11-test.bin");
        assert_ne!(unique_temp_path(base), unique_temp_path(base));
    }

    #[test]
    fn cache_roundtrip_and_corruption_rejection() {
        let entries = vec![
            (1u8, 0xdead_beef, vec![0x44, 0x58, 0x42, 0x43, 1, 2]),
            (1u8, 7, vec![9, 8]),
        ];
        let mut blob = encode_pipeline_cache(&entries);
        assert_eq!(decode_pipeline_cache(&blob), Some(entries));
        let last = blob.len() - 1;
        blob[last] ^= 0x80;
        assert!(decode_pipeline_cache(&blob).is_none());
    }

    #[test]
    fn present1_dirty_rect_policy_respects_mode_and_first_present() {
        let mut out = [D3d11Rect::default(); 16];
        assert_eq!(
            build_present_dirty_rects(
                SwapchainMode::FlipSequential,
                true,
                &[[10, 20, 30, 40]],
                [800, 600],
                &mut out
            ),
            0
        );
        assert_eq!(
            build_present_dirty_rects(
                SwapchainMode::BitBltDiscard,
                false,
                &[[10, 20, 30, 40]],
                [800, 600],
                &mut out
            ),
            0
        );
        assert_eq!(
            build_present_dirty_rects(
                SwapchainMode::FlipSequential,
                false,
                &[[10, 20, 30, 40], [780, 580, 50, 50]],
                [800, 600],
                &mut out
            ),
            2
        );
        assert_eq!(
            out[1],
            D3d11Rect {
                left: 780,
                top: 580,
                right: 800,
                bottom: 600
            }
        );
        assert_eq!(
            build_present_dirty_rects(
                SwapchainMode::Composition,
                false,
                &[[0, 0, 800, 600]],
                [800, 600],
                &mut out
            ),
            0
        );
    }

    #[test]
    fn decode_dxgi_adapter_name_and_intel_uhd_630_hardware_selection() {
        use morf_hal_core::{AdapterFilter, AdapterInfo, DeviceType, HardwareSelection};

        let encode = |s: &str| -> [u16; 128] {
            let mut buf = [0u16; 128];
            for (dst, ch) in buf.iter_mut().zip(s.encode_utf16()) {
                *dst = ch;
            }
            buf
        };

        let uhd_name = decode_dxgi_adapter_name(&encode("Intel(R) UHD Graphics 630"));
        assert_eq!(uhd_name, "Intel(R) UHD Graphics 630");
        assert_eq!(
            decode_dxgi_adapter_name(&encode("NVIDIA GeForce GTX 750")),
            "NVIDIA GeForce GTX 750"
        );
        assert_eq!(
            decode_dxgi_adapter_name(&encode("Microsoft Basic Render Driver")),
            "Microsoft Basic Render Driver"
        );
        assert_eq!(decode_dxgi_adapter_name(&[0u16; 128]), "D3D11 GPU");
        assert_eq!(decode_dxgi_adapter_name(&encode("   ")), "D3D11 GPU");

        // Intel UHD 630 reports 128 MiB DedicatedVideoMemory and 16 GiB SharedSystemMemory;
        // `vram_bytes = dedicated.max(shared)` must pass default AdapterFilter and beat software adapters.
        let uhd = AdapterInfo {
            name: uhd_name,
            driver_name: String::from("D3D11"),
            device_type: DeviceType::IntegratedGpu,
            vendor_id: 0x8086,
            device_id: 0x3E92,
            vram_bytes: u64::max(128u64 << 20, 16u64 << 30),
        };
        assert!(
            !AdapterFilter::is_software_adapter(&uhd),
            "Intel UHD 630 must never be rejected as software"
        );

        // Decoding the real adapter description also catches software drivers that omit DXGI_ADAPTER_FLAG_SOFTWARE.
        let spoofed_ms_basic = AdapterInfo {
            name: decode_dxgi_adapter_name(&encode("Microsoft Basic Render Driver")),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::IntegratedGpu,
            vendor_id: 0x1414,
            device_id: 0x0001,
            vram_bytes: 8u64 << 30,
        };
        assert!(AdapterFilter::is_software_adapter(&spoofed_ms_basic));

        let filter = AdapterFilter::default();
        assert_eq!(
            filter.select_hardware(&[spoofed_ms_basic, uhd.clone()]),
            HardwareSelection::Hardware(&uhd),
            "Intel UHD 630 must be selected as hardware GPU over software adapters"
        );
    }

    #[test]
    fn swapchain_mode_labels_and_primary_selection_match_fallback_ladder() {
        assert_eq!(
            swapchain_fallback_ladder(true, false, GdiFallbackPolicy::PreserveGdi)[0],
            SwapchainMode::BitBltDiscard
        );
        assert_eq!(
            swapchain_fallback_ladder(false, true, GdiFallbackPolicy::PreserveGdi)[0],
            SwapchainMode::Composition
        );
        assert_eq!(
            swapchain_fallback_ladder(true, true, GdiFallbackPolicy::PreserveGdi)[0],
            SwapchainMode::Composition
        );
        assert_eq!(
            swapchain_fallback_ladder(false, false, GdiFallbackPolicy::AllowFlipModel)[0],
            SwapchainMode::FlipSequential
        );
        assert_eq!(
            swapchain_fallback_ladder(false, false, GdiFallbackPolicy::PreserveGdi)[0],
            SwapchainMode::BitBltDiscard
        );
        assert_eq!(SwapchainMode::BitBltDiscard.as_str(), "BitBltDiscard");
        assert_eq!(SwapchainMode::Composition.as_str(), "Composition");
        assert_eq!(SwapchainMode::FlipSequential.as_str(), "FlipSequential");
    }

    #[test]
    fn format_umd_driver_version_unpacks_four_16bit_fields() {
        assert_eq!(format_umd_driver_version(0), "");
        let packed = (31i64 << 48) | (101i64 << 16) | 2125i64;
        assert_eq!(format_umd_driver_version(packed), "31.0.101.2125");
    }

    #[test]
    fn select_d3d11_probe_fingerprint_honors_force_warp_and_allow_warp() {
        use morf_hal_core::{AdapterInfo, DeviceType};

        let hw = AdapterInfo {
            name: String::from("NVIDIA GeForce RTX 4080"),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::DiscreteGpu,
            vendor_id: 0x10DE,
            device_id: 0x2704,
            vram_bytes: 16 << 30,
        };
        let sw = AdapterInfo {
            name: String::from("Microsoft Basic Render Driver"),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::Cpu,
            vendor_id: 0x1414,
            device_id: 0x008C,
            vram_bytes: 0,
        };

        // MORF_FORCE_WARP=1 always yields WARP even when discrete hardware exists.
        let forced = select_d3d11_probe_fingerprint(
            core::slice::from_ref(&hw),
            &[String::from("31.0.15.5599")],
            true,
            false,
        );
        assert!(forced.has_hw_adapter);
        assert_eq!(forced.fingerprint.vendor_id, 0x1414);
        assert_eq!(forced.fingerprint.device_id, 0x008C);
        assert_eq!(
            forced.fingerprint.driver_version,
            "WARP (Microsoft Basic Render Driver (WARP))"
        );

        // Hardware present without force_warp selects real hardware adapter + UMD version.
        let picked_hw = select_d3d11_probe_fingerprint(
            &[sw.clone(), hw],
            &[String::new(), String::from("31.0.15.5599")],
            false,
            true,
        );
        assert!(picked_hw.has_hw_adapter);
        assert_eq!(picked_hw.fingerprint.vendor_id, 0x10DE);
        assert_eq!(picked_hw.fingerprint.device_id, 0x2704);
        assert_eq!(
            picked_hw.fingerprint.driver_version,
            "31.0.15.5599 (NVIDIA GeForce RTX 4080)"
        );

        // Software-only host with MORF_ALLOW_WARP / MORF_ALLOW_SOFTWARE_GPU selects WARP (has_hw_adapter=true).
        let allowed_sw = select_d3d11_probe_fingerprint(
            core::slice::from_ref(&sw),
            &[String::new()],
            false,
            true,
        );
        assert!(allowed_sw.has_hw_adapter);
        assert_eq!(allowed_sw.fingerprint.vendor_id, 0x1414);
        assert_eq!(allowed_sw.fingerprint.device_id, 0x008C);

        // Software-only host without allow_warp reports no hardware adapter.
        let denied_sw = select_d3d11_probe_fingerprint(
            core::slice::from_ref(&sw),
            &[String::new()],
            false,
            false,
        );
        assert!(!denied_sw.has_hw_adapter);
        assert_eq!(denied_sw.fingerprint.vendor_id, 0);
        assert_eq!(denied_sw.fingerprint.device_id, 0);
    }

    #[test]
    fn plan_d3d11_adapters_blocks_unopted_warp_and_preserves_ci_opt_in() {
        use morf_hal_core::{AdapterFilter, AdapterInfo, DeviceType, FallbackReason};

        let hw = AdapterInfo {
            name: String::from("AMD Radeon RX 7900"),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::DiscreteGpu,
            vendor_id: 0x1002,
            device_id: 0x744C,
            vram_bytes: 20 << 30,
        };
        let igpu = AdapterInfo {
            name: String::from("Intel Iris Xe"),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::IntegratedGpu,
            vendor_id: 0x8086,
            device_id: 0x9A49,
            vram_bytes: 4 << 30,
        };
        let warp = AdapterInfo {
            name: String::from("Microsoft Basic Render Driver"),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::Cpu,
            vendor_id: 0x1414,
            device_id: 0x008C,
            vram_bytes: 0,
        };
        let default_filter = AdapterFilter::default();

        // Production default on WARP-only host: refuse WARP so editor uses native CPU TileGrid.
        assert_eq!(
            plan_d3d11_adapters(core::slice::from_ref(&warp), &default_filter, false, false),
            D3d11AdapterPlan::FallbackToCpu(FallbackReason::OnlySoftwareAdapters)
        );
        // Production default on empty adapter list: refuse WARP.
        assert_eq!(
            plan_d3d11_adapters(&[], &default_filter, false, false),
            D3d11AdapterPlan::FallbackToCpu(FallbackReason::NoAdaptersFound)
        );
        // Production default (`prefer_discrete: false`) with hardware GPUs: rank integrated
        // before discrete to avoid waking dual-GPU laptop dGPUs, and NEVER silently fall back to WARP.
        assert_eq!(
            plan_d3d11_adapters(
                &[warp.clone(), igpu.clone(), hw.clone()],
                &default_filter,
                false,
                false
            ),
            D3d11AdapterPlan::Hardware {
                ranked_indices: vec![1, 2],
                allow_warp_fallback: false,
            }
        );
        // Explicit `prefer_discrete: true` filter ranks discrete before integrated.
        let discrete_filter = AdapterFilter {
            prefer_discrete: true,
            ..AdapterFilter::default()
        };
        assert_eq!(
            plan_d3d11_adapters(
                &[warp.clone(), igpu.clone(), hw.clone()],
                &discrete_filter,
                false,
                false
            ),
            D3d11AdapterPlan::Hardware {
                ranked_indices: vec![2, 1],
                allow_warp_fallback: false,
            }
        );
        // Explicit opt-in (MORF_ALLOW_WARP / MORF_ALLOW_SOFTWARE_GPU) enables WARP on WARP-only hosts and HW failure.
        assert_eq!(
            plan_d3d11_adapters(core::slice::from_ref(&warp), &default_filter, false, true),
            D3d11AdapterPlan::Warp
        );
        assert_eq!(
            plan_d3d11_adapters(core::slice::from_ref(&hw), &default_filter, false, true),
            D3d11AdapterPlan::Hardware {
                ranked_indices: vec![0],
                allow_warp_fallback: true,
            }
        );
        // Explicit MORF_FORCE_WARP=1 overrides hardware adapters.
        assert_eq!(
            plan_d3d11_adapters(core::slice::from_ref(&hw), &default_filter, true, false),
            D3d11AdapterPlan::Warp
        );
        // InsufficientVram must NEVER silently fall back to WARP even when allow_warp=true.
        let strict = AdapterFilter {
            min_vram_bytes: 64 << 30,
            ..default_filter
        };
        assert_eq!(
            plan_d3d11_adapters(&[hw, warp], &strict, false, true),
            D3d11AdapterPlan::FallbackToCpu(FallbackReason::InsufficientVram)
        );
    }

    #[test]
    fn shared_singleton_slot_serializes_concurrent_cold_start_and_defers_lost_drop() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier, Mutex};
        use std::thread;
        use std::time::Duration;

        struct FakeDevice {
            id: usize,
            lost: AtomicBool,
            lifecycle_lock: Arc<Mutex<()>>,
            active_lifecycle_ops: Arc<AtomicUsize>,
            drop_count: Arc<AtomicUsize>,
            assert_slot_unlocked: Arc<dyn Fn() + Send + Sync>,
        }

        impl Drop for FakeDevice {
            fn drop(&mut self) {
                (self.assert_slot_unlocked)();
                let _guard = self
                    .lifecycle_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let prev = self.active_lifecycle_ops.fetch_add(1, Ordering::SeqCst);
                assert_eq!(prev, 0, "Drop must never overlap create/teardown");
                thread::sleep(Duration::from_millis(5));
                self.drop_count.fetch_add(1, Ordering::SeqCst);
                self.active_lifecycle_ops.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let slot = Arc::new(SharedSingletonSlot::<FakeDevice, (bool, u32)>::new());
        let slot_for_drop = Arc::downgrade(&slot);
        let assert_slot_unlocked: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(s) = slot_for_drop.upgrade() {
                assert!(
                    s.inner.try_lock().is_ok(),
                    "SharedSingletonSlot mutex must NOT be held while dropping retired device"
                );
            }
        });
        let lifecycle_lock = Arc::new(Mutex::new(()));
        let active_lifecycle_ops = Arc::new(AtomicUsize::new(0));
        let create_count = Arc::new(AtomicUsize::new(0));
        let drop_count = Arc::new(AtomicUsize::new(0));

        // 1. 8 concurrent threads race cold-start acquisition (mirroring Windows Layer 4 harness).
        //    Exactly ONE device must be created and shared by all 8 threads.
        let barrier = Arc::new(Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let slot = Arc::clone(&slot);
                let lifecycle_lock = Arc::clone(&lifecycle_lock);
                let active_lifecycle_ops = Arc::clone(&active_lifecycle_ops);
                let create_count = Arc::clone(&create_count);
                let drop_count = Arc::clone(&drop_count);
                let assert_slot_unlocked = Arc::clone(&assert_slot_unlocked);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    slot.acquire_or_create(
                        (true, 1),
                        |d| !d.lost.load(Ordering::Acquire),
                        || -> Result<FakeDevice, ()> {
                            let _guard = lifecycle_lock.lock().unwrap_or_else(|e| e.into_inner());
                            let prev = active_lifecycle_ops.fetch_add(1, Ordering::SeqCst);
                            assert_eq!(prev, 0, "create must never overlap another lifecycle op");
                            thread::sleep(Duration::from_millis(15));
                            let id = create_count.fetch_add(1, Ordering::SeqCst) + 1;
                            active_lifecycle_ops.fetch_sub(1, Ordering::SeqCst);
                            Ok(FakeDevice {
                                id,
                                lost: AtomicBool::new(false),
                                lifecycle_lock: Arc::clone(&lifecycle_lock),
                                active_lifecycle_ops: Arc::clone(&active_lifecycle_ops),
                                drop_count: Arc::clone(&drop_count),
                                assert_slot_unlocked: Arc::clone(&assert_slot_unlocked),
                            })
                        },
                    )
                    .expect("cold-start acquire")
                })
            })
            .collect();

        let devices: Vec<_> = handles
            .into_iter()
            .map(|h| h.join().expect("worker join"))
            .collect();
        assert_eq!(
            create_count.load(Ordering::SeqCst),
            1,
            "8 concurrent cold-start callers must share a single created device"
        );
        for d in &devices[1..] {
            assert!(Arc::ptr_eq(&devices[0], d));
            assert_eq!(d.id, 1);
        }

        // 2. Mark device #1 lost and have `is_usable` drop the last external `Arc` so the slot's
        //    upgraded `Arc` becomes the final strong reference. Its `Drop` MUST run AFTER the
        //    slot mutex is released (proven by `try_lock().is_ok()` inside `Drop`) and serialized
        //    against `create` via `lifecycle_lock` (zero overlap, zero deadlock).
        devices[0].lost.store(true, Ordering::Release);
        let external_holder = Mutex::new(Some(devices));
        let dev2 = slot
            .acquire_or_create(
                (true, 1),
                |d| {
                    // Release all external strong refs while the slot holds its upgraded `Arc`.
                    drop(
                        external_holder
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take(),
                    );
                    !d.lost.load(Ordering::Acquire)
                },
                || -> Result<FakeDevice, ()> {
                    let _guard = lifecycle_lock.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = active_lifecycle_ops.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(prev, 0, "replacement create must not overlap Drop");
                    let id = create_count.fetch_add(1, Ordering::SeqCst) + 1;
                    active_lifecycle_ops.fetch_sub(1, Ordering::SeqCst);
                    Ok(FakeDevice {
                        id,
                        lost: AtomicBool::new(false),
                        lifecycle_lock: Arc::clone(&lifecycle_lock),
                        active_lifecycle_ops: Arc::clone(&active_lifecycle_ops),
                        drop_count: Arc::clone(&drop_count),
                        assert_slot_unlocked: Arc::clone(&assert_slot_unlocked),
                    })
                },
            )
            .expect("replace lost device");
        assert_eq!(dev2.id, 2);
        assert_eq!(create_count.load(Ordering::SeqCst), 2);
        assert_eq!(
            drop_count.load(Ordering::SeqCst),
            1,
            "retired device #1 must have dropped right after slot unlock"
        );

        // 3. Key change creates a distinct device without reusing dev2.
        let dev3 = slot
            .acquire_or_create(
                (false, 1),
                |d| !d.lost.load(Ordering::Acquire),
                || -> Result<FakeDevice, ()> {
                    let _guard = lifecycle_lock.lock().unwrap_or_else(|e| e.into_inner());
                    let id = create_count.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(FakeDevice {
                        id,
                        lost: AtomicBool::new(false),
                        lifecycle_lock: Arc::clone(&lifecycle_lock),
                        active_lifecycle_ops: Arc::clone(&active_lifecycle_ops),
                        drop_count: Arc::clone(&drop_count),
                        assert_slot_unlocked: Arc::clone(&assert_slot_unlocked),
                    })
                },
            )
            .expect("key change acquire");
        assert_eq!(dev3.id, 3);
        drop(dev2);
        drop(dev3);
        assert_eq!(drop_count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn present_state_do_not_wait_requires_swapchain1_and_support() {
        let mut st = PresentState::new();
        assert!(st.last_frame_shown);
        assert!(!st.occluded);
        assert!(st.do_not_wait_supported);
        assert_eq!(st.present_flags(true), PresentFlagPolicy::DoNotWait);
        // Legacy DXGI 1.1 (`swapchain1.is_none()`): never pass DO_NOT_WAIT.
        assert_eq!(st.present_flags(false), PresentFlagPolicy::Normal);

        st.do_not_wait_supported = false;
        assert_eq!(st.present_flags(true), PresentFlagPolicy::Normal);
        assert_eq!(st.present_flags(false), PresentFlagPolicy::Normal);
    }

    #[test]
    fn present_state_occluded_probes_present_test_and_resumes_only_on_s_ok() {
        let mut st = PresentState::new();
        let mut first_present = true;
        let mut present_idx = 0usize;

        // Never probe `DXGI_PRESENT_TEST` when not occluded.
        assert_eq!(st.occlusion_probe_action(), OcclusionProbeAction::RenderNow);

        // `DXGI_STATUS_OCCLUDED` marks occluded, clears `last_frame_shown`, invalidates ages,
        // and preserves `first_present` / `present_idx`.
        let occluded_hr = classify_present_hr(0x087A_0001_u32 as i32);
        assert_eq!(occluded_hr, PresentHr::Occluded);
        assert_eq!(
            st.on_present_result(occluded_hr, true, &mut first_present, &mut present_idx),
            PresentOutcome::Skipped {
                invalidate_ages: true
            }
        );
        assert!(st.occluded);
        assert!(!st.last_frame_shown);
        assert!(first_present);
        assert_eq!(present_idx, 0);

        // Next frame probes `DXGI_PRESENT_TEST`.
        assert_eq!(st.occlusion_probe_action(), OcclusionProbeAction::ProbeTest);
        assert_eq!(
            st.on_occlusion_probe(PresentHr::Occluded),
            OcclusionProbeOutcome::StillOccluded
        );
        assert!(st.occluded);
        assert!(!st.last_frame_shown);

        // Non-`S_OK` / error probe HRESULT must NOT resume rendering.
        let dev_removed = classify_present_hr(0x887A_0005_u32 as i32);
        assert!(matches!(dev_removed, PresentHr::Other(_)));
        assert_eq!(
            st.on_occlusion_probe(dev_removed),
            OcclusionProbeOutcome::Error
        );
        assert!(st.occluded);
        assert!(!st.last_frame_shown);

        // Only `S_OK` clears occlusion and resumes normal rendering.
        let s_ok = classify_present_hr(0);
        assert_eq!(s_ok, PresentHr::Ok);
        assert_eq!(
            st.on_occlusion_probe(s_ok),
            OcclusionProbeOutcome::Recovered
        );
        assert!(!st.occluded);
        assert_eq!(st.occlusion_probe_action(), OcclusionProbeAction::RenderNow);

        // Subsequent `S_OK` present restores `last_frame_shown`, clears `first_present`, advances `present_idx`.
        assert_eq!(
            st.on_present_result(s_ok, true, &mut first_present, &mut present_idx),
            PresentOutcome::Shown
        );
        assert!(st.last_frame_shown);
        assert!(!first_present);
        assert_eq!(present_idx, 1);

        // Surface attach/detach/recreate resets `occluded` while preserving `do_not_wait_supported`.
        st.occluded = true;
        st.last_frame_shown = false;
        st.do_not_wait_supported = false;
        st.on_surface_changed();
        assert!(!st.occluded);
        assert!(st.last_frame_shown);
        assert!(!st.do_not_wait_supported);
    }

    #[test]
    fn present_state_was_still_drawing_is_non_fatal_and_preserves_counters() {
        let mut st = PresentState::new();
        let mut first_present = true;
        let mut present_idx = 3usize;

        let busy_hr = classify_present_hr(0x887A_000A_u32 as i32);
        assert_eq!(busy_hr, PresentHr::WasStillDrawing);
        assert_eq!(
            st.on_present_result(busy_hr, true, &mut first_present, &mut present_idx),
            PresentOutcome::Skipped {
                invalidate_ages: true
            }
        );
        assert!(!st.last_frame_shown);
        assert!(
            st.last_present_busy,
            "WAS_STILL_DRAWING must set last_present_busy so editor retries on next refresh"
        );
        assert!(!st.occluded);
        assert!(st.do_not_wait_supported);
        assert!(
            first_present,
            "WAS_STILL_DRAWING must preserve first_present"
        );
        assert_eq!(
            present_idx, 3,
            "WAS_STILL_DRAWING must not advance present_idx"
        );
        assert_eq!(st.occlusion_probe_action(), OcclusionProbeAction::RenderNow);

        // Occluded & minimized skips clear `last_present_busy` while keeping `last_frame_shown = false`.
        let mut st_occ = PresentState::new();
        let (mut fp, mut idx) = (false, 1);
        let _ = st_occ.on_present_result(PresentHr::Occluded, true, &mut fp, &mut idx);
        assert!(!st_occ.last_frame_shown);
        assert!(!st_occ.last_present_busy);
        st_occ.on_minimized_skip();
        assert!(!st_occ.last_frame_shown);
        assert!(!st_occ.last_present_busy);

        // Recovery on next `S_OK` present clears `last_present_busy`.
        assert_eq!(
            st.on_present_result(PresentHr::Ok, true, &mut first_present, &mut present_idx),
            PresentOutcome::Shown
        );
        assert!(st.last_frame_shown);
        assert!(!st.last_present_busy);
        assert!(!first_present);
        assert_eq!(present_idx, 4);

        // Non-presenting frame clears transient busy flag.
        let _ = st.on_present_result(busy_hr, true, &mut first_present, &mut present_idx);
        assert!(st.last_present_busy);
        st.on_no_present_needed();
        assert!(!st.last_present_busy);
    }

    #[test]
    fn present_state_invalid_call_latches_do_not_wait_and_retries_once() {
        let mut st = PresentState::new();
        let mut first_present = true;
        let mut present_idx = 0usize;

        let invalid_call = classify_present_hr(0x887A_0001_u32 as i32);
        assert_eq!(invalid_call, PresentHr::InvalidCall);

        // First attempt with `DO_NOT_WAIT` latches `do_not_wait_supported = false` and asks for one retry.
        assert_eq!(
            st.on_present_result(invalid_call, true, &mut first_present, &mut present_idx),
            PresentOutcome::RetryWithoutDoNotWait
        );
        assert!(!st.do_not_wait_supported);
        assert_eq!(st.present_flags(true), PresentFlagPolicy::Normal);
        assert!(first_present);
        assert_eq!(present_idx, 0);

        // Retry with `DXGI_PRESENT(0)` succeeding updates counters and marks shown.
        assert_eq!(
            st.on_present_result(PresentHr::Ok, false, &mut first_present, &mut present_idx),
            PresentOutcome::Shown
        );
        assert!(st.last_frame_shown);
        assert!(!first_present);
        assert_eq!(present_idx, 1);

        // A second `DXGI_ERROR_INVALID_CALL` without `DO_NOT_WAIT` must NOT retry infinitely.
        assert_eq!(
            st.on_present_result(invalid_call, false, &mut first_present, &mut present_idx),
            PresentOutcome::Error
        );
        assert!(!st.last_frame_shown);
        assert_eq!(present_idx, 1);
    }

    #[test]
    fn minimized_guard_only_skips_after_first_present() {
        assert!(!should_skip_minimized(true, true));
        assert!(!should_skip_minimized(true, false));
        assert!(!should_skip_minimized(false, false));
        assert!(should_skip_minimized(false, true));

        let mut st = PresentState::new();
        st.on_minimized_skip();
        assert!(!st.last_frame_shown);
        assert!(!st.last_present_busy);
        st.on_headless_present();
        assert!(st.last_frame_shown);
        assert!(!st.last_present_busy);
    }

    #[test]
    fn write_cache_atomic_cleans_up_temp_file_on_write_failure() {
        let dir = std::env::temp_dir().join(format!(
            "morf-d3d11-atomic-cleanup-{}-{}",
            std::process::id(),
            ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let cache_path = dir.join("d3d11-dxbc.bin");
        std::fs::write(&cache_path, b"existing-valid-cache").expect("seed existing cache");

        let mut created_tmp: Option<PathBuf> = None;
        let err = write_cache_atomic_with(&cache_path, b"partial", |tmp, _| {
            // Simulate partial write leaving a temp file on disk before returning an I/O error.
            std::fs::write(tmp, b"part").expect("create partial tmp");
            created_tmp = Some(tmp.to_path_buf());
            Err(std::io::Error::other("simulated disk full"))
        })
        .expect_err("simulated write failure must propagate");
        assert_eq!(err.kind(), std::io::ErrorKind::Other);
        let tmp = created_tmp.expect("writer was invoked");
        assert!(
            !tmp.exists(),
            "temp file {} must be deleted when std::fs::write fails",
            tmp.display()
        );
        assert_eq!(
            std::fs::read(&cache_path).expect("existing cache intact"),
            b"existing-valid-cache"
        );
        let remaining: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(remaining.len(), 1, "no leaked *.tmp.* files in cache dir");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_save_tracker_skips_unchanged_generation_after_failed_save() {
        let mut tracker = CacheSaveTracker::new();
        assert_eq!(tracker.pending_generation(), None);
        assert_eq!(tracker.pending_generation_force(), None);

        // First compiled shader advances generation to 1.
        assert_eq!(tracker.mark_dirty(), 1);
        assert_eq!(tracker.pending_generation(), Some(1));
        assert_eq!(tracker.pending_generation_force(), Some(1));

        // Failed save records attempt for generation 1; subsequent per-frame checks must NOT retry,
        // while shutdown force-flush still reports generation 1 as unsaved.
        tracker.finish_attempt(1, false);
        assert_eq!(tracker.pending_generation(), None);
        assert_eq!(tracker.pending_generation_force(), Some(1));

        // Compiling a new shader advances generation to 2 and unlocks a retry.
        assert_eq!(tracker.mark_dirty(), 2);
        assert_eq!(tracker.pending_generation(), Some(2));
        assert_eq!(tracker.pending_generation_force(), Some(2));

        // Concurrent compile advances generation to 3 while generation 2 is saving.
        assert_eq!(tracker.mark_dirty(), 3);
        tracker.finish_attempt(2, true);
        assert_eq!(
            tracker.pending_generation(),
            Some(3),
            "generation 3 compiled during generation 2 save must remain pending"
        );
        assert_eq!(tracker.pending_generation_force(), Some(3));

        tracker.finish_attempt(3, true);
        assert_eq!(tracker.pending_generation(), None);
        assert_eq!(tracker.pending_generation_force(), None);
        assert_eq!(tracker.generation(), 3);
    }

    #[test]
    fn pipeline_cache_filename_includes_cache_version() {
        let name = pipeline_cache_filename();
        assert_eq!(name, format!("d3d11-dxbc-v{CACHE_VERSION}.bin"));
        assert!(name.ends_with(".bin"));
        let dir = std::env::temp_dir().join("morf-d3d11-ver-path-test");
        set_pipeline_cache_dir(Some(Some(dir.clone())));
        let resolved = pipeline_cache_path();
        set_pipeline_cache_dir(None);
        assert_eq!(resolved, Some(dir.join(&name)));
    }

    #[test]
    fn swapchain_fallback_ladder_covers_dcomp_and_gdi_compat_policies() {
        assert_eq!(
            default_gdi_fallback_policy(false),
            GdiFallbackPolicy::PreserveGdi
        );
        assert_eq!(
            default_gdi_fallback_policy(true),
            GdiFallbackPolicy::AllowFlipModel
        );
        // Transparent top-level with AllowFlipModel: Composition -> FlipSequential -> BitBltDiscard.
        assert_eq!(
            swapchain_fallback_ladder(false, true, GdiFallbackPolicy::AllowFlipModel),
            &[
                SwapchainMode::Composition,
                SwapchainMode::FlipSequential,
                SwapchainMode::BitBltDiscard,
            ]
        );
        // Transparent top-level with PreserveGdi: Composition -> BitBltDiscard (skips FlipSequential).
        assert_eq!(
            swapchain_fallback_ladder(false, true, GdiFallbackPolicy::PreserveGdi),
            &[SwapchainMode::Composition, SwapchainMode::BitBltDiscard]
        );
        // Transparent WS_CHILD: Composition -> BitBltDiscard regardless of GDI policy.
        assert_eq!(
            swapchain_fallback_ladder(true, true, GdiFallbackPolicy::AllowFlipModel),
            &[SwapchainMode::Composition, SwapchainMode::BitBltDiscard]
        );
        // Opaque top-level with PreserveGdi uses BitBltDiscard so GDI StretchDIBits keeps working.
        assert_eq!(
            swapchain_fallback_ladder(false, false, GdiFallbackPolicy::PreserveGdi),
            &[SwapchainMode::BitBltDiscard]
        );
        // Opaque top-level with AllowFlipModel uses FlipSequential -> BitBltDiscard.
        assert_eq!(
            swapchain_fallback_ladder(false, false, GdiFallbackPolicy::AllowFlipModel),
            &[SwapchainMode::FlipSequential, SwapchainMode::BitBltDiscard]
        );
        // Opaque WS_CHILD always uses BitBltDiscard.
        assert_eq!(
            swapchain_fallback_ladder(true, false, GdiFallbackPolicy::AllowFlipModel),
            &[SwapchainMode::BitBltDiscard]
        );
        // Transparency is only effective when Composition succeeded.
        assert!(effective_transparent(true, SwapchainMode::Composition));
        assert!(!effective_transparent(true, SwapchainMode::FlipSequential));
        assert!(!effective_transparent(true, SwapchainMode::BitBltDiscard));
        assert!(!effective_transparent(false, SwapchainMode::Composition));
    }

    #[test]
    fn resolve_present_sync_avoids_host_ui_block_on_embedded_bitblt_and_paces_flip_or_toplevel() {
        assert_eq!(
            resolve_present_sync(false, SwapchainMode::Composition, false),
            0
        );
        assert_eq!(
            resolve_present_sync(false, SwapchainMode::FlipSequential, false),
            0
        );
        assert_eq!(
            resolve_present_sync(false, SwapchainMode::BitBltDiscard, false),
            0
        );
        assert_eq!(
            resolve_present_sync(true, SwapchainMode::Composition, true),
            1
        );
        assert_eq!(
            resolve_present_sync(true, SwapchainMode::FlipSequential, false),
            1
        );
        assert_eq!(
            resolve_present_sync(true, SwapchainMode::BitBltDiscard, false),
            1
        );
        assert_eq!(
            resolve_present_sync(true, SwapchainMode::BitBltDiscard, true),
            0
        );
    }

    #[test]
    fn dxgi_gpu_preference_and_dual_warp_luid_deduplication() {
        assert_eq!(
            select_dxgi_gpu_preference(false),
            DxgiGpuPreference::MinimumPower
        );
        assert_eq!(
            select_dxgi_gpu_preference(true),
            DxgiGpuPreference::HighPerformance
        );
        let igpu = DxgiAdapterIdentity {
            luid_high: 0,
            luid_low: 0x1001,
            vendor_id: 0x8086,
            device_id: 0x9A49,
            is_software: false,
        };
        let igpu_dup = igpu;
        let dgpu = DxgiAdapterIdentity {
            luid_high: 0,
            luid_low: 0x2002,
            vendor_id: 0x10DE,
            device_id: 0x2684,
            is_software: false,
        };
        let warp_a = DxgiAdapterIdentity {
            luid_high: 0,
            luid_low: 0x3003,
            vendor_id: 0x1414,
            device_id: 0x008c,
            is_software: true,
        };
        let warp_b = DxgiAdapterIdentity {
            luid_high: 0,
            luid_low: 0x4004,
            vendor_id: 0x1414,
            device_id: 0x008c,
            is_software: false,
        };
        assert!(is_warp_adapter_identity(warp_a));
        assert!(is_warp_adapter_identity(warp_b));
        assert!(!is_warp_adapter_identity(igpu));
        assert_eq!(
            dedup_dxgi_adapter_indices(&[igpu, igpu_dup, dgpu, warp_a, warp_b]),
            vec![0, 2, 3],
            "duplicate LUIDs and second headless WARP adapter must be dropped in order"
        );
    }

    #[test]
    fn os_gpu_preference_order_keeps_512mb_apu_ahead_of_8gb_dgpu_for_minimum_power() {
        use morf_hal_core::{AdapterFilter, AdapterInfo, DeviceType};

        // On AMD/Intel APUs with >= 256 MiB UMA carveout, legacy VRAM heuristics classify both
        // adapters as `DiscreteGpu`; `IDXGIFactory6::EnumAdapterByGpuPreference(MINIMUM_POWER)`
        // returns the 512 MiB APU first, and `OsGpuPreference` must preserve that order.
        let apu_512mb = AdapterInfo {
            name: String::from("AMD Radeon(TM) Graphics"),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::DiscreteGpu,
            vendor_id: 0x1002,
            device_id: 0x1638,
            vram_bytes: 512 << 20,
        };
        let dgpu_8gb = AdapterInfo {
            name: String::from("NVIDIA GeForce RTX 4060 Laptop GPU"),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::DiscreteGpu,
            vendor_id: 0x10DE,
            device_id: 0x28E0,
            vram_bytes: 8 << 30,
        };
        let warp = AdapterInfo {
            name: String::from("Microsoft Basic Render Driver"),
            driver_name: String::from("D3D11"),
            device_type: DeviceType::Cpu,
            vendor_id: 0x1414,
            device_id: 0x008C,
            vram_bytes: 0,
        };
        let filter = AdapterFilter {
            prefer_discrete: false,
            ..AdapterFilter::default()
        };
        let adapters = [apu_512mb.clone(), dgpu_8gb.clone(), warp];
        assert_eq!(
            plan_d3d11_adapters_ordered(
                &adapters,
                &filter,
                DxgiAdapterOrder::OsGpuPreference,
                false,
                false
            ),
            D3d11AdapterPlan::Hardware {
                ranked_indices: vec![0, 1],
                allow_warp_fallback: false,
            },
            "IDXGIFactory6 MINIMUM_POWER order must keep the 512 MiB APU ahead of the 8 GiB dGPU"
        );
        // Legacy EnumAdapters1 order still falls back to VRAM tie-breaking when DeviceType matches.
        assert_eq!(
            plan_d3d11_adapters_ordered(
                &adapters,
                &filter,
                DxgiAdapterOrder::LegacyEnumAdapters1,
                false,
                false
            ),
            D3d11AdapterPlan::Hardware {
                ranked_indices: vec![1, 0],
                allow_warp_fallback: false,
            }
        );
        // Probe fingerprint under OsGpuPreference selects the same first OS-preferred hardware GPU.
        let probe = select_d3d11_probe_fingerprint_ordered(
            &adapters,
            &[
                String::from("31.0.21029.1006"),
                String::from("31.0.15.5123"),
                String::new(),
            ],
            DxgiAdapterOrder::OsGpuPreference,
            false,
            false,
        );
        assert!(probe.has_hw_adapter);
        assert_eq!(probe.fingerprint.vendor_id, apu_512mb.vendor_id);
        assert_eq!(probe.fingerprint.device_id, apu_512mb.device_id);
    }

    #[test]
    fn failed_shader_cache_isolates_bad_shaders_and_bounds_entries() {
        use morf_hal_core::ffi::FfiError;

        let mut cache = FailedShaderCache::new();
        assert!(cache.is_empty());
        cache.record(false, 42, 0xAAAA);
        assert!(cache.contains(false, 42, 0xAAAA));
        assert!(!cache.contains(true, 42, 0xAAAA));
        assert!(!cache.contains(false, 42, 0xBBBB));
        cache.record(false, 42, 0xAAAA);
        assert_eq!(cache.len(), 1);

        for i in 0..(MAX_FAILED_SHADER_KEYS as u64 + 10) {
            cache.record(true, i, i ^ 0x5555);
        }
        assert_eq!(cache.len(), MAX_FAILED_SHADER_KEYS);
        assert!(
            !cache.contains(false, 42, 0xAAAA),
            "oldest failed shader key must be evicted once capacity is exceeded"
        );
        assert!(cache.contains(
            true,
            MAX_FAILED_SHADER_KEYS as u64 + 9,
            (MAX_FAILED_SHADER_KEYS as u64 + 9) ^ 0x5555
        ));

        // Non-device-lost compile errors are isolated; device-lost / poisoned errors still propagate.
        assert!(is_non_retiring_custom_shader_error(&FfiError::D3d11 {
            call: "D3DCompile",
            hresult: 0x8000_4005u32 as i32,
        }));
        assert!(is_non_retiring_custom_shader_error(&FfiError::Backend(
            "d3dcompiler_47.dll missing from System32"
        )));
        assert!(!is_non_retiring_custom_shader_error(&FfiError::D3d11 {
            call: "CreatePixelShader",
            hresult: 0x887A_0005u32 as i32,
        }));
        assert!(!is_non_retiring_custom_shader_error(&FfiError::Backend(
            "D3D11 shared state poisoned"
        )));
    }
}
