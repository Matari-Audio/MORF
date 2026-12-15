//! Cross-platform pure D3D11 helpers: DXBC cache, unique atomic writes, adapter+LUID+UMD keying,
//! swapchain mode policy, dirty-rect clamping, and blend/specialization descriptors.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::abi::{
    D3D11_BLEND_DEST_COLOR, D3D11_BLEND_INV_DEST_ALPHA, D3D11_BLEND_INV_SRC_ALPHA,
    D3D11_BLEND_INV_SRC_COLOR, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_OP_MAX,
    D3D11_BLEND_OP_REV_SUBTRACT, D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ZERO, D3D11_RECT,
    D3D11_RENDER_TARGET_BLEND_DESC, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR, HRESULT,
};
use crate::{POST_HLSL_SRC, QUAD_HLSL_SRC, STROKE_HLSL_SRC};
use morf_hal_core::BlendMode;

static CACHE_DIR_OVERRIDE: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const CACHE_MAGIC: &[u8; 8] = b"MRFD3D11";
const CACHE_VERSION: u32 = 1;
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

/// Builds clamped `D3D11_RECT` dirty rects for `IDXGISwapChain1::Present1`; returns `0` for full swap.
#[must_use]
pub fn build_present_dirty_rects(
    mode: SwapchainMode,
    first: bool,
    rects: &[[u32; 4]],
    vp: [u32; 2],
    out: &mut [D3D11_RECT; 16],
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
        out[n] = D3D11_RECT {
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

#[inline]
#[must_use]
pub const fn is_device_lost_hr(hr: HRESULT) -> bool {
    matches!(
        hr,
        DXGI_ERROR_DEVICE_REMOVED
            | DXGI_ERROR_DEVICE_HUNG
            | DXGI_ERROR_DEVICE_RESET
            | DXGI_ERROR_DRIVER_INTERNAL_ERROR
    )
}

#[must_use]
pub const fn rt_blend_desc(blend: BlendMode, uncovered: bool) -> D3D11_RENDER_TARGET_BLEND_DESC {
    use BlendMode as B;
    let (en, sc, dc, oc, sa, da, oa, mask) = if uncovered {
        (
            1,
            D3D11_BLEND_INV_DEST_ALPHA,
            D3D11_BLEND_ONE,
            D3D11_BLEND_OP_ADD,
            D3D11_BLEND_INV_DEST_ALPHA,
            D3D11_BLEND_ONE,
            D3D11_BLEND_OP_ADD,
            0xf,
        )
    } else {
        match blend {
            B::SrcOver | B::Overlay => (
                1,
                D3D11_BLEND_ONE,
                D3D11_BLEND_INV_SRC_ALPHA,
                D3D11_BLEND_OP_ADD,
                D3D11_BLEND_ONE,
                D3D11_BLEND_INV_SRC_ALPHA,
                D3D11_BLEND_OP_ADD,
                0xf,
            ),
            B::Opaque => (
                0,
                D3D11_BLEND_ONE,
                D3D11_BLEND_ZERO,
                D3D11_BLEND_OP_ADD,
                D3D11_BLEND_ONE,
                D3D11_BLEND_ZERO,
                D3D11_BLEND_OP_ADD,
                0xf,
            ),
            B::Add => (
                1,
                D3D11_BLEND_ONE,
                D3D11_BLEND_ONE,
                D3D11_BLEND_OP_ADD,
                D3D11_BLEND_ONE,
                D3D11_BLEND_ONE,
                D3D11_BLEND_OP_ADD,
                0xf,
            ),
            B::Sub => (
                1,
                D3D11_BLEND_ONE,
                D3D11_BLEND_ONE,
                D3D11_BLEND_OP_REV_SUBTRACT,
                D3D11_BLEND_ZERO,
                D3D11_BLEND_ONE,
                D3D11_BLEND_OP_ADD,
                0xf,
            ),
            B::Multiply => (
                1,
                D3D11_BLEND_DEST_COLOR,
                D3D11_BLEND_INV_SRC_ALPHA,
                D3D11_BLEND_OP_ADD,
                D3D11_BLEND_ZERO,
                D3D11_BLEND_ONE,
                D3D11_BLEND_OP_ADD,
                0xf,
            ),
            B::Screen => (
                1,
                D3D11_BLEND_ONE,
                D3D11_BLEND_INV_SRC_COLOR,
                D3D11_BLEND_OP_ADD,
                D3D11_BLEND_ONE,
                D3D11_BLEND_INV_SRC_ALPHA,
                D3D11_BLEND_OP_ADD,
                0xf,
            ),
            B::MaskAdd => (
                1,
                D3D11_BLEND_ONE,
                D3D11_BLEND_INV_SRC_ALPHA,
                D3D11_BLEND_OP_ADD,
                D3D11_BLEND_ONE,
                D3D11_BLEND_INV_SRC_ALPHA,
                D3D11_BLEND_OP_ADD,
                0x8,
            ),
            B::MaskRemove => (
                1,
                D3D11_BLEND_ONE,
                D3D11_BLEND_ONE,
                D3D11_BLEND_OP_REV_SUBTRACT,
                D3D11_BLEND_ONE,
                D3D11_BLEND_ONE,
                D3D11_BLEND_OP_REV_SUBTRACT,
                0x8,
            ),
            B::MaskMult => (
                1,
                D3D11_BLEND_ZERO,
                D3D11_BLEND_SRC_ALPHA,
                D3D11_BLEND_OP_ADD,
                D3D11_BLEND_ZERO,
                D3D11_BLEND_SRC_ALPHA,
                D3D11_BLEND_OP_ADD,
                0xf,
            ),
        }
    };
    D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: en,
        SrcBlend: sc,
        DestBlend: dc,
        BlendOp: oc,
        SrcBlendAlpha: sa,
        DestBlendAlpha: da,
        BlendOpAlpha: oa,
        RenderTargetWriteMask: mask,
    }
}

#[must_use]
pub const fn stroke_cov_blend_desc() -> D3D11_RENDER_TARGET_BLEND_DESC {
    D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: 1,
        SrcBlend: D3D11_BLEND_ONE,
        DestBlend: D3D11_BLEND_ONE,
        BlendOp: D3D11_BLEND_OP_MAX,
        SrcBlendAlpha: D3D11_BLEND_ONE,
        DestBlendAlpha: D3D11_BLEND_ONE,
        BlendOpAlpha: D3D11_BLEND_OP_MAX,
        RenderTargetWriteMask: 0xf,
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
        let mut out = [D3D11_RECT::default(); 16];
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
            D3D11_RECT {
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
}
