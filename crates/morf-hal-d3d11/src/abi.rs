//! Cross-platform pure-Rust Direct3D 11 backend constants and geometry types.
//!
//! All Windows COM interfaces, vtables, GUIDs, and SDK descriptors live in Microsoft's official
//! `windows` / `windows-core` crates (enabled on `target_os = "windows"` under `d3d11-ffi`).

/// Dynamic constant buffer payload size (32 B = 2 × 16 B, required multiple of 16 on FL 11_0).
pub const PUSH_CB_BYTES: u32 = 32;
/// Compute push-constant dynamic constant buffer size (`MAX_COMPUTE_PUSH_BYTES`, multiple of 16).
pub const COMPUTE_PUSH_CB_BYTES: u32 = 128;
/// Rotating dynamic constant buffer count in the FL 11_0 ring.
pub const CB_RING_LEN: usize = 8;

/// Cross-platform signed integer rectangle matching Win32 `RECT` / `D3D11_RECT` extents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct D3d11Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Cross-platform unsigned 3D subresource region matching `D3D11_BOX` extents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct D3d11Box {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}
