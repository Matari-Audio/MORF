//! Typed, bounded, user-initiated clipboard image read contract shared across
//! `morf-core`, `morf-os`, `morf-interact`, `morf`, and `moose-morf`.

use std::fmt;

/// Default maximum encoded transfer size accepted when reading an image from the OS clipboard
/// (`16 MiB`). Enforced before copying or allocating unbounded OS buffers.
pub const DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Maximum decoded image width or height (in pixels) accepted by built-in raw pixel decoders
/// (e.g. Win32 `CF_DIB` / `CF_DIBV5`).
pub const MAX_CLIPBOARD_IMAGE_DIMENSION: u32 = 16_384;

/// Maximum decoded pixel count (`width * height`) accepted by built-in raw pixel decoders
/// (`64M` pixels = `256 MiB` RGBA8).
pub const MAX_CLIPBOARD_IMAGE_PIXELS: usize = 64 * 1024 * 1024;

/// Monotonic non-zero identifier for a user-initiated clipboard image read request.
///
/// Returned by `Ui::request_clipboard_image` and echoed back in [`ClipboardImageDelivery`] so
/// views can deterministically ignore stale or superseded responses across focus changes,
/// cancellations, or window transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClipboardImageRequestId(pub u64);

impl ClipboardImageRequestId {
    /// Creates a request identifier from a raw `u64` value (`0` is reserved as invalid).
    #[inline]
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying `u64` identifier.
    #[inline]
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns `true` when this identifier is non-zero.
    #[inline]
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

/// Representation of a clipboard image payload returned by an OS backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardImageFormat {
    /// Encoded PNG byte stream (`image/png`).
    Png,
    /// Encoded TIFF byte stream (`image/tiff`, e.g. macOS pasteboard fallback).
    Tiff,
    /// Decoded straight-alpha 8-bit RGBA pixel buffer (e.g. Windows `CF_DIB` / `CF_DIBV5`).
    Rgba8,
}

impl ClipboardImageFormat {
    /// Canonical MIME type string for this format.
    #[inline]
    #[must_use]
    pub const fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Tiff => "image/tiff",
            Self::Rgba8 => "image/x-rgba8",
        }
    }
}

/// Image payload read from the OS clipboard without forcing image-codec crates into `morf-os`.
#[derive(Clone, PartialEq, Eq)]
pub enum ClipboardImage {
    /// Raw PNG-encoded bytes.
    Png(Vec<u8>),
    /// Raw TIFF-encoded bytes.
    Tiff(Vec<u8>),
    /// Decoded straight-alpha RGBA8 pixels (`pixels.len() == width * height * 4`).
    Rgba8 {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
}

impl ClipboardImage {
    /// Returns the [`ClipboardImageFormat`] of this payload.
    #[inline]
    #[must_use]
    pub const fn format(&self) -> ClipboardImageFormat {
        match self {
            Self::Png(_) => ClipboardImageFormat::Png,
            Self::Tiff(_) => ClipboardImageFormat::Tiff,
            Self::Rgba8 { .. } => ClipboardImageFormat::Rgba8,
        }
    }

    /// Returns the byte length of the underlying encoded or pixel buffer.
    #[inline]
    #[must_use]
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Png(bytes) | Self::Tiff(bytes) | Self::Rgba8 { pixels: bytes, .. } => bytes.len(),
        }
    }

    /// Borrows the raw PNG bytes if this image is [`Self::Png`].
    #[inline]
    #[must_use]
    pub fn as_png(&self) -> Option<&[u8]> {
        match self {
            Self::Png(bytes) => Some(bytes.as_slice()),
            Self::Tiff(_) | Self::Rgba8 { .. } => None,
        }
    }

    /// Borrows the raw TIFF bytes if this image is [`Self::Tiff`].
    #[inline]
    #[must_use]
    pub fn as_tiff(&self) -> Option<&[u8]> {
        match self {
            Self::Tiff(bytes) => Some(bytes.as_slice()),
            Self::Png(_) | Self::Rgba8 { .. } => None,
        }
    }

    /// Borrows `(width, height, rgba_pixels)` if this image is [`Self::Rgba8`].
    #[inline]
    #[must_use]
    pub fn as_rgba8(&self) -> Option<(u32, u32, &[u8])> {
        match self {
            Self::Rgba8 {
                width,
                height,
                pixels,
            } => Some((*width, *height, pixels.as_slice())),
            Self::Png(_) | Self::Tiff(_) => None,
        }
    }
}

impl fmt::Debug for ClipboardImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Png(bytes) => f
                .debug_struct("ClipboardImage::Png")
                .field("bytes", &bytes.len())
                .finish(),
            Self::Tiff(bytes) => f
                .debug_struct("ClipboardImage::Tiff")
                .field("bytes", &bytes.len())
                .finish(),
            Self::Rgba8 {
                width,
                height,
                pixels,
            } => f
                .debug_struct("ClipboardImage::Rgba8")
                .field("width", width)
                .field("height", height)
                .field("bytes", &pixels.len())
                .finish(),
        }
    }
}

/// Typed outcome of a user-initiated OS clipboard image read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardImageOutcome {
    /// An image payload was read within the configured byte ceiling.
    Image(ClipboardImage),
    /// The OS clipboard is currently empty (no owner or zero payload).
    Empty,
    /// The OS clipboard contains data, but no supported image representation (e.g. text only).
    Unsupported,
    /// The OS clipboard image exceeded the configured transfer byte ceiling (`limit_bytes`).
    Oversized { limit_bytes: usize },
    /// Clipboard image access was denied by policy (e.g. external OS side effects disabled).
    Denied,
    /// The remote selection owner or OS clipboard transfer timed out before completing.
    Timeout,
    /// Native OS, protocol, or decoder failure.
    Failed(String),
}

impl ClipboardImageOutcome {
    /// Returns `true` when this outcome contains an image payload.
    #[inline]
    #[must_use]
    pub const fn is_image(&self) -> bool {
        matches!(self, Self::Image(_))
    }

    /// Borrows the [`ClipboardImage`] if this outcome is [`Self::Image`].
    #[inline]
    #[must_use]
    pub fn as_image(&self) -> Option<&ClipboardImage> {
        match self {
            Self::Image(img) => Some(img),
            _ => None,
        }
    }

    /// Extracts the [`ClipboardImage`] if this outcome is [`Self::Image`].
    #[inline]
    #[must_use]
    pub fn into_image(self) -> Option<ClipboardImage> {
        match self {
            Self::Image(img) => Some(img),
            _ => None,
        }
    }
}

/// Explicit, user-initiated clipboard image read request emitted by `Ui` for the host window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardImageRequest {
    /// Monotonic identifier echoed back in [`ClipboardImageDelivery`].
    pub id: ClipboardImageRequestId,
    /// Maximum encoded transfer byte ceiling enforced before unbounded copies/allocations.
    pub max_bytes: usize,
}

/// Completed clipboard image response delivered back into a frame's `Input`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardImageDelivery {
    /// Request identifier issued when the read was started.
    pub id: ClipboardImageRequestId,
    /// Typed outcome of the OS clipboard image read.
    pub outcome: ClipboardImageOutcome,
}
