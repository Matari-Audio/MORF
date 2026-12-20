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
/// Bumped to 2 when `D3DCompile` standardized on `/Ges /O3` (`ENABLE_STRICTNESS | OPTIMIZATION_LEVEL3`).
const CACHE_VERSION: u32 = 2;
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

#[must_use]
pub fn hash_u64(vals: &[u64]) -> u64 {
    vals.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, v| {
        fnv1a_mix(h, &v.to_le_bytes())
    })
}

#[must_use]
pub const fn builtin_shader_fingerprint() -> u64 {
    let h = fnv1a_mix(0xcbf2_9ce4_8422_2325, QUAD_HLSL_SRC.as_bytes());
    fnv1a_mix(
        fnv1a_mix(h, POST_HLSL_SRC.as_bytes()),
        STROKE_HLSL_SRC.as_bytes(),
    )
}

/// Collision-resistant cache key mixing PCI IDs, adapter LUID, and UMD driver version.
#[must_use]
pub fn adapter_cache_key(
    vendor: u32,
    device: u32,
    rev: u32,
    luid_lo: u32,
    luid_hi: i32,
    umd_ver: i64,
) -> u64 {
    let pci = (u64::from(vendor) << 32) | (u64::from(device) << 16) | u64::from(rev & 0xffff);
    let luid = (u64::from(luid_hi as u32) << 32) | u64::from(luid_lo);
    hash_u64(&[pci, luid, umd_ver as u64])
}

#[must_use]
pub fn pipeline_cache_path(adapter_key: u64, shader_fp: u64) -> Option<PathBuf> {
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
    Some(dir.join(format!(
        "d3d11-dxbc-{adapter_key:016x}-{shader_fp:016x}.bin"
    )))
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
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = unique_temp_path(path);
    std::fs::write(&tmp, bytes)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(path);
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    Ok(())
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

/// Selects the preferred D3D11 swapchain presentation strategy for a surface.
///
/// Transparent top-level windows require DirectComposition (`Composition`); opaque embedded
/// `WS_CHILD` windows inside DAW hosts use hardware `BitBltDiscard` directly (avoiding DComp
/// invisible-clip bugs under cross-process hosts and `WS_EX_LAYERED` wrappers); opaque top-level
/// windows prefer `FlipSequential`.
#[inline]
#[must_use]
pub const fn select_swapchain_mode(is_child: bool, transparent: bool) -> SwapchainMode {
    if transparent {
        SwapchainMode::Composition
    } else if is_child {
        SwapchainMode::BitBltDiscard
    } else {
        SwapchainMode::FlipSequential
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
/// (`SharedD3d11::select_and_create`) and probe telemetry (`select_d3d11_probe_fingerprint`).
#[must_use]
pub fn plan_d3d11_adapters(
    infos: &[morf_hal_core::AdapterInfo],
    filter: &morf_hal_core::AdapterFilter,
    force_warp: bool,
    allow_warp: bool,
) -> D3d11AdapterPlan {
    use morf_hal_core::{AdapterFilter, DeviceType, FallbackReason, HardwareSelection};
    if force_warp {
        return D3d11AdapterPlan::Warp;
    }
    match filter.select_hardware(infos) {
        HardwareSelection::Hardware(_) => {
            let mut ranked: Vec<(usize, u8, u64)> = infos
                .iter()
                .enumerate()
                .filter(|(_, a)| {
                    !AdapterFilter::is_software_adapter(a)
                        && (a.device_type != DeviceType::VirtualGpu || filter.allow_virtual_gpu)
                        && a.vram_bytes >= filter.min_vram_bytes
                })
                .map(|(idx, a)| {
                    let tier = match (a.device_type, filter.prefer_discrete) {
                        (DeviceType::DiscreteGpu, true) | (DeviceType::IntegratedGpu, false) => 4,
                        (DeviceType::IntegratedGpu, true) | (DeviceType::DiscreteGpu, false) => 3,
                        (DeviceType::VirtualGpu, _) => 2,
                        _ => 1,
                    };
                    (idx, tier, a.vram_bytes)
                })
                .collect();
            ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
            D3d11AdapterPlan::Hardware {
                ranked_indices: ranked.into_iter().map(|(idx, _, _)| idx).collect(),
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

/// Pure DXGI adapter selection for `probe_driver_fingerprint()`, mirroring
/// `SharedD3d11::select_and_create` (`MORF_FORCE_WARP`, `MORF_ALLOW_WARP`, `MORF_ALLOW_SOFTWARE_GPU`).
#[must_use]
pub fn select_d3d11_probe_fingerprint(
    infos: &[morf_hal_core::AdapterInfo],
    versions: &[String],
    force_warp: bool,
    allow_warp: bool,
) -> morf_hal_core::resilience::AdapterProbeInfo {
    use morf_hal_core::AdapterFilter;
    use morf_hal_core::resilience::{AdapterProbeInfo, DriverFingerprint};
    match plan_d3d11_adapters(infos, &AdapterFilter::default(), force_warp, allow_warp) {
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
    fn adapter_cache_key_changes_with_luid_and_umd_version() {
        let a = adapter_cache_key(0x8086, 0x9bc5, 5, 0x1234, 0, 0x001f_0000_0065_2125);
        assert_ne!(
            a,
            adapter_cache_key(0x8086, 0x9bc5, 5, 0x1234, 0, 0x001f_0000_0065_2126)
        );
        assert_ne!(
            a,
            adapter_cache_key(0x8086, 0x9bc5, 5, 0x1235, 0, 0x001f_0000_0065_2125)
        );
    }

    #[test]
    fn unique_temp_paths_never_collide() {
        let base = Path::new("/tmp/d3d11-test.bin");
        assert_ne!(unique_temp_path(base), unique_temp_path(base));
    }

    #[test]
    fn cache_roundtrip_and_corruption_rejection() {
        assert_ne!(builtin_shader_fingerprint(), 0);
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
    fn swapchain_mode_policy_uses_bitblt_for_opaque_child_and_composition_for_transparent() {
        assert_eq!(
            select_swapchain_mode(true, false),
            SwapchainMode::BitBltDiscard
        );
        assert_eq!(
            select_swapchain_mode(false, true),
            SwapchainMode::Composition
        );
        assert_eq!(
            select_swapchain_mode(true, true),
            SwapchainMode::Composition
        );
        assert_eq!(
            select_swapchain_mode(false, false),
            SwapchainMode::FlipSequential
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
        // Production default with hardware GPU: rank discrete before integrated and NEVER silently fall back to WARP.
        assert_eq!(
            plan_d3d11_adapters(
                &[warp.clone(), igpu.clone(), hw.clone()],
                &default_filter,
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
}
