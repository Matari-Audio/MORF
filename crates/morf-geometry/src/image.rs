//! Shared images (`Image`, `Texels`, `ImageFormat`) and display options (`Fit`, `ImageFilter`, `ImageStyle`).
//! An image is a shared handle: writes go through it and are logged by version, so a GPU texture copies
//! only the texels written since it last looked. `push_column`/`push_row` write a ring: display texel `(i, j)`
//! reads stored texel `((i + origin.x) % width, (j + origin.y) % height)`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::vector::{ColorStop, Gradient};

/// Texel format of an [`Image`]. Value grids hold R8 bytes or little-endian R16 words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Rgba8,
    R8,
    R16,
}

impl ImageFormat {
    #[must_use]
    pub const fn bytes_per_texel(self) -> usize {
        match self {
            Self::Rgba8 => 4,
            Self::R8 => 1,
            Self::R16 => 2,
        }
    }
}

/// How an image is mapped into its destination box (matches MORF 1 `Fit` plus natural-size `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Fit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
}

/// Texel sampling filter for [`Image`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageFilter {
    #[default]
    Nearest,
    Linear,
}

/// Canonical lower bound (dBFS) of raw tilted dB encoded into `R16` (`Value16`) spectrogram texels.
pub const RAW_DB_MIN: f32 = -144.0;
/// Canonical dynamic range span (dB) of raw tilted dB encoded into `R16` (`Value16`) spectrogram texels (`-144..=+24 dBFS`).
pub const RAW_DB_SPAN: f32 = 168.0;

/// Per-texel value tone-map evaluated on `R8`/`R16` value images prior to colour-ramp lookup.
///
/// Maps normalized value `v` in `[0, 1]`:
/// `if v < cutoff { 0.0 } else { ((v - base) * inv_span).clamp(0.0, 1.0).powf(gamma) }`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueToneMap {
    pub cutoff: f32,
    pub base: f32,
    pub inv_span: f32,
    pub gamma: f32,
}

impl ValueToneMap {
    /// Builds a [`ValueToneMap`] for `RawTiltedDb`-encoded texels (`[-144, +24] dBFS`).
    ///
    /// `base` is intentionally unclamped so high brightness boosts preserve exact linear offset
    /// before clamping `(v - base) * inv_span` into `[0, 1]`.
    #[inline]
    #[must_use]
    pub const fn for_raw_db(
        floor_db: f32,
        ceiling_db: f32,
        display_span_db: f32,
        contrast_gamma: f32,
    ) -> Self {
        let raw_cutoff = (floor_db - RAW_DB_MIN) / RAW_DB_SPAN;
        let cutoff = if raw_cutoff > 1.0 {
            1.0
        } else if raw_cutoff > 0.0 {
            raw_cutoff
        } else {
            0.0
        };
        let base = ((ceiling_db - display_span_db) - RAW_DB_MIN) / RAW_DB_SPAN;
        let span = if display_span_db > 1e-6 {
            display_span_db
        } else {
            1e-6
        };
        let inv_span = RAW_DB_SPAN / span;
        let gamma = if contrast_gamma > 1e-3 {
            contrast_gamma
        } else {
            1e-3
        };
        Self {
            cutoff,
            base,
            inv_span,
            gamma,
        }
    }

    /// Evaluates this tone-map on a normalized value `v` in `[0, 1]`.
    #[inline]
    #[must_use]
    pub fn apply(self, v: f32) -> f32 {
        if v < self.cutoff {
            return 0.0;
        }
        let u = ((v - self.base) * self.inv_span).clamp(0.0, 1.0);
        if u <= 0.0 { 0.0 } else { u.powf(self.gamma) }
    }
}

/// Display options for an [`Image`]: sampling filter, linear-RGBA tint, fit mode, corner radii, 9-slice insets, and optional value tone-map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageStyle {
    pub filter: ImageFilter,
    /// Straight linear-RGBA tint multiplied into the sampled colour (`[1.0; 4]` = untinted).
    pub tint: [f32; 4],
    pub fit: Fit,
    /// Per-corner rounded-crop radii `[tl, tr, br, bl]` in logical pixels.
    pub radii: [f32; 4],
    /// Optional 9-slice insets `[top, right, bottom, left]` in source texels.
    pub nine_slice: Option<[f32; 4]>,
    /// Scale factor from logical texels to destination pixels (1.0 in logical units; multiplied by device scale).
    pub texel_scale: f32,
    /// Optional per-texel value tone-map applied to `R8`/`R16` value images before colour-ramp sampling.
    pub tone_map: Option<ValueToneMap>,
}

impl Default for ImageStyle {
    fn default() -> Self {
        Self {
            filter: ImageFilter::Nearest,
            tint: [1.0; 4],
            fit: Fit::Fill,
            radii: [0.0; 4],
            nine_slice: None,
            texel_scale: 1.0,
            tone_map: None,
        }
    }
}

impl ImageStyle {
    #[inline]
    #[must_use]
    pub const fn with_filter(mut self, filter: ImageFilter) -> Self {
        self.filter = filter;
        self
    }
    #[inline]
    #[must_use]
    pub const fn with_tint(mut self, tint: [f32; 4]) -> Self {
        self.tint = tint;
        self
    }
    #[inline]
    #[must_use]
    pub const fn with_fit(mut self, fit: Fit) -> Self {
        self.fit = fit;
        self
    }
    #[inline]
    #[must_use]
    pub const fn with_radii(mut self, radii: [f32; 4]) -> Self {
        self.radii = radii;
        self
    }
    #[inline]
    #[must_use]
    pub const fn with_nine_slice(mut self, insets: [f32; 4]) -> Self {
        self.nine_slice = Some(insets);
        self
    }
    #[inline]
    #[must_use]
    pub const fn with_tone_map(mut self, tone_map: Option<ValueToneMap>) -> Self {
        self.tone_map = tone_map;
        self
    }
    /// Scales radii and `texel_scale` by `s` for HiDPI device coordinates.
    #[inline]
    #[must_use]
    pub fn scaled(self, s: f32) -> Self {
        Self {
            radii: self.radii.map(|r| r * s),
            texel_scale: self.texel_scale * s,
            ..self
        }
    }
    /// Whether this style uses only the basic single-style image path (`Fill`, no radii, no 9-slice).
    #[inline]
    #[must_use]
    pub fn is_plain_box(&self) -> bool {
        self.fit == Fit::Fill
            && self.nine_slice.is_none()
            && self.radii.iter().all(|&r| r <= 0.0 || r.is_nan())
    }
}

/// Destination rectangle where `[0..tex_w, 0..tex_h]` maps inside `rect` under `fit` and `texel_scale`.
#[must_use]
pub fn fit_rect(
    [rx, ry, rw, rh]: [f32; 4],
    [tw, th]: [u32; 2],
    fit: Fit,
    texel_scale: f32,
) -> [f32; 4] {
    let (iw, ih) = (tw as f32, th as f32);
    if iw <= 0.0 || ih <= 0.0 || rw <= 0.0 || rh <= 0.0 {
        return [rx, ry, rw, rh];
    }
    let (dw, dh) = match fit {
        Fit::Fill => return [rx, ry, rw, rh],
        Fit::Contain => {
            let k = (rw / iw).min(rh / ih);
            (iw * k, ih * k)
        }
        Fit::Cover => {
            let k = (rw / iw).max(rh / ih);
            (iw * k, ih * k)
        }
        Fit::None => {
            let k = if texel_scale.is_finite() && texel_scale > 0.0 {
                texel_scale
            } else {
                1.0
            };
            (iw * k, ih * k)
        }
    };
    [rx + (rw - dw) * 0.5, ry + (rh - dh) * 0.5, dw, dh]
}

/// Clamped 9-slice `(src [left, right, top, bottom], dst [d_left, d_right, d_top, d_bottom])` for `[top, right, bottom, left]`.
#[must_use]
pub fn resolve_nine_slice(
    [top, right, bottom, left]: [f32; 4],
    [tw, th]: [u32; 2],
    [dw, dh]: [f32; 2],
    texel_scale: f32,
) -> ([f32; 4], [f32; 4]) {
    let s = if texel_scale.is_finite() && texel_scale > 0.0 {
        texel_scale
    } else {
        1.0
    };
    let clamp_pair = |a: f32, b: f32, lim: f32| {
        let (a, b) = (
            if a.is_finite() { a.max(0.0) } else { 0.0 },
            if b.is_finite() { b.max(0.0) } else { 0.0 },
        );
        if a + b > lim && a + b > 0.0 {
            let k = lim / (a + b);
            (a * k, b * k)
        } else {
            (a, b)
        }
    };
    let (sl, sr) = clamp_pair(left, right, tw as f32);
    let (st, sb) = clamp_pair(top, bottom, th as f32);
    let (dl, dr) = clamp_pair(sl * s, sr * s, dw.max(0.0));
    let (dt, db) = clamp_pair(st * s, sb * s, dh.max(0.0));
    ([sl, sr, st, sb], [dl, dr, dt, db])
}

/// Piecewise linear 1D 9-slice coordinate mapping from `[0, dst_len]` into `[0, src_len]`.
#[inline]
#[must_use]
pub fn slice_axis(x: f32, dst_len: f32, src_len: f32, a: f32, b: f32, da: f32, db: f32) -> f32 {
    if x < da {
        return if da > 0.0 { x * (a / da) } else { 0.0 };
    }
    let mid_end = dst_len - db;
    if x > mid_end {
        return if db > 0.0 {
            (src_len - b) + (x - mid_end) * (b / db)
        } else {
            src_len
        };
    }
    let mid_dst = (mid_end - da).max(1e-6);
    a + (x - da) * ((src_len - a - b) / mid_dst)
}

#[inline]
fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = f32::from(v) * (1.0 / 255.0);
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

const LOG_LEN: usize = 64;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// The texels of an [`Image`] (read under its lock).
#[derive(Debug)]
pub struct Texels {
    id: u64,
    width: u32,
    height: u32,
    format: ImageFormat,
    data: Vec<u8>,
    origin: [u32; 2],
    version: u64,
    hash: u64,
    log: VecDeque<(u64, [u32; 4])>,
}

impl Texels {
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }
    #[must_use]
    pub const fn size(&self) -> [u32; 2] {
        [self.width, self.height]
    }
    #[must_use]
    pub const fn format(&self) -> ImageFormat {
        self.format
    }
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }
    /// Whether this image holds no CPU texel backing (`Image::gpu_surface`) and lives solely in VRAM.
    #[must_use]
    pub fn is_gpu_only(&self) -> bool {
        self.data.is_empty()
    }
    /// Ring origin: display texel `(0, 0)` is stored texel `origin`.
    #[must_use]
    pub const fn origin(&self) -> [u32; 2] {
        self.origin
    }
    /// Bumped by every write.
    #[must_use]
    pub const fn version(&self) -> u64 {
        self.version
    }
    /// Hash of the pixels it was made from, the version and the origin.
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        self.hash
            ^ self.version.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (u64::from(self.origin[0]) << 32 | u64::from(self.origin[1]))
                .wrapping_mul(0xff51_afd7_ed55_8ccd)
    }
    /// Stored-texel rects `[x, y, w, h]` written after `version`, oldest first; `None` when the log no longer reaches back.
    #[must_use]
    pub fn changes_since(&self, version: u64) -> Option<impl Iterator<Item = [u32; 4]> + '_> {
        (version <= self.version && self.version - version <= self.log.len() as u64)
            .then(|| self.log.iter().filter(move |e| e.0 > version).map(|e| e.1))
    }
    /// Stored texel `(x, y)` (display texel mapped through the ring origin) as straight linear RGBA,
    /// applying optional `tone_map` on `R8`/`R16` values prior to `ramp` lookup.
    #[must_use]
    pub fn linear_mapped(
        &self,
        x: u32,
        y: u32,
        ramp: &[ColorStop],
        tone_map: Option<ValueToneMap>,
    ) -> [f32; 4] {
        if self.data.is_empty() {
            return match self.format {
                ImageFormat::Rgba8 => [0.0; 4],
                ImageFormat::R8 | ImageFormat::R16 => {
                    Gradient::sample_stops(ramp, tone_map.map_or(0.0, |tm| tm.apply(0.0)))
                }
            };
        }
        let i = (y as usize * self.width as usize + x as usize) * self.format.bytes_per_texel();
        let d = &self.data[i..];
        match self.format {
            ImageFormat::Rgba8 => [
                srgb_u8_to_linear(d[0]),
                srgb_u8_to_linear(d[1]),
                srgb_u8_to_linear(d[2]),
                f32::from(d[3]) / 255.0,
            ],
            ImageFormat::R8 => {
                let raw = f32::from(d[0]) / 255.0;
                Gradient::sample_stops(ramp, tone_map.map_or(raw, |tm| tm.apply(raw)))
            }
            ImageFormat::R16 => {
                let raw = f32::from(u16::from_le_bytes([d[0], d[1]])) / 65535.0;
                Gradient::sample_stops(ramp, tone_map.map_or(raw, |tm| tm.apply(raw)))
            }
        }
    }
    /// Stored texel `(x, y)` (display texel mapped through the ring origin) as straight linear RGBA, values through `ramp`.
    #[must_use]
    pub fn linear(&self, x: u32, y: u32, ramp: &[ColorStop]) -> [f32; 4] {
        self.linear_mapped(x, y, ramp, None)
    }
    fn write(&mut self, [x, y, w, h]: [u32; 4], bytes: &[u8]) {
        assert!(
            !self.data.is_empty(),
            "cannot CPU-write into Image::gpu_surface"
        );
        let (bpt, row) = (
            self.format.bytes_per_texel(),
            w as usize * self.format.bytes_per_texel(),
        );
        assert!(
            x + w <= self.width && y + h <= self.height && bytes.len() == row * h as usize,
            "write {w}x{h} at ({x}, {y}) outside {}x{} or not {} bytes",
            self.width,
            self.height,
            row * h as usize
        );
        for (r, src) in bytes.chunks_exact(row).enumerate() {
            let at = ((y as usize + r) * self.width as usize + x as usize) * bpt;
            self.data[at..at + row].copy_from_slice(src);
        }
        self.logged([x, y, w, h]);
    }
    /// Writes display-order texels as the newest column (`axis` 0) or row (1) and scrolls it in.
    fn push(&mut self, axis: usize, bytes: &[u8]) {
        assert!(
            !self.data.is_empty(),
            "cannot CPU-push into Image::gpu_surface"
        );
        let (w, h, bpt, [ox, oy]) = (
            self.width as usize,
            self.height as usize,
            self.format.bytes_per_texel(),
            self.origin.map(|v| v as usize),
        );
        assert_eq!(
            bytes.len(),
            if axis == 0 { h } else { w } * bpt,
            "a pushed line is one texel per row (column) or column (row)"
        );
        for (k, src) in bytes.chunks_exact(bpt).enumerate() {
            let at = if axis == 0 {
                ((k + oy) % h * w + ox) * bpt
            } else {
                (oy * w + (k + ox) % w) * bpt
            };
            self.data[at..at + bpt].copy_from_slice(src);
        }
        self.origin[axis] = (self.origin[axis] + 1) % [self.width, self.height][axis];
        self.logged(if axis == 0 {
            [ox as u32, 0, 1, self.height]
        } else {
            [0, oy as u32, self.width, 1]
        });
    }
    /// Updates the ring origin (`[ox, oy]`) directly without copying CPU texel bytes.
    /// Used by zero-readback GPU compute surfaces whose texels live directly in VRAM.
    pub fn set_origin(&mut self, origin: [u32; 2]) {
        let clamped = [
            origin[0] % self.width.max(1),
            origin[1] % self.height.max(1),
        ];
        if self.origin != clamped {
            self.origin = clamped;
            self.version = self.version.wrapping_add(1);
        }
    }
    /// Marks a GPU-compute-backed surface as having fresh VRAM texels without touching CPU storage
    /// or triggering CPU atlas uploads, so tile-damage hashing (`content_hash`) invalidates every
    /// tile displaying this image even when `origin` did not change.
    pub fn mark_gpu_dirty(&mut self) {
        self.version = self.version.wrapping_add(1);
    }
    fn logged(&mut self, rect: [u32; 4]) {
        self.version += 1;
        if self.log.len() == LOG_LEN {
            self.log.pop_front();
        }
        self.log.push_back((self.version, rect));
    }
}

const GREY: [ColorStop; 2] = [
    ColorStop {
        offset: 0.0,
        rgba: [0.0, 0.0, 0.0, 1.0],
    },
    ColorStop {
        offset: 1.0,
        rgba: [1.0, 1.0, 1.0, 1.0],
    },
];

/// Shared image handle; clones share texels. Value grids carry the ramp they are drawn through.
#[derive(Debug, Clone)]
pub struct Image {
    texels: Arc<Mutex<Texels>>,
    ramp: Option<Arc<[ColorStop]>>,
}

impl PartialEq for Image {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.texels, &o.texels) && self.ramp == o.ramp
    }
}

impl Image {
    /// A zeroed `width` x `height` image.
    ///
    /// # Panics
    /// When a side is 0 or the size overflows.
    #[must_use]
    pub fn blank(width: u32, height: u32, format: ImageFormat) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(format.bytes_per_texel()))
            .filter(|_| width > 0 && height > 0)
            .expect("image side 0 or size overflow");
        Self::new(width, height, format, vec![0; len])
    }
    /// A zero-allocation GPU-backed `width` x `height` surface whose texels live only in VRAM.
    ///
    /// Allocates 0 bytes of CPU texel storage and hashes `(id, width, height, format)` in O(1).
    ///
    /// # Panics
    /// When a side is 0 or the byte size overflows `usize`.
    #[must_use]
    pub fn gpu_surface(width: u32, height: u32, format: ImageFormat) -> Self {
        let _ = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(format.bytes_per_texel()))
            .filter(|_| width > 0 && height > 0)
            .expect("image side 0 or size overflow");
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for b in id
            .to_le_bytes()
            .into_iter()
            .chain(width.to_le_bytes())
            .chain(height.to_le_bytes())
            .chain([format as u8])
        {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        let texels = Texels {
            id,
            width,
            height,
            format,
            data: Vec::new(),
            origin: [0; 2],
            version: 0,
            hash: h,
            log: VecDeque::new(),
        };
        Self {
            texels: Arc::new(Mutex::new(texels)),
            ramp: None,
        }
    }
    fn new(width: u32, height: u32, format: ImageFormat, data: Vec<u8>) -> Self {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for b in width
            .to_le_bytes()
            .into_iter()
            .chain(height.to_le_bytes())
            .chain(data.iter().copied())
        {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        let texels = Texels {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            format,
            data,
            origin: [0; 2],
            version: 0,
            hash: h,
            log: VecDeque::with_capacity(LOG_LEN),
        };
        Self {
            texels: Arc::new(Mutex::new(texels)),
            ramp: None,
        }
    }
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, String> {
        let exp = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or("image size overflow")?;
        if width == 0 || height == 0 || rgba.len() != exp {
            return Err(format!(
                "expected {exp} RGBA bytes for {width}x{height}, got {}",
                rgba.len()
            ));
        }
        Ok(Self::new(width, height, ImageFormat::Rgba8, rgba))
    }
    /// MORF 1 compatibility constructor (`Image::rgba` returning `Option<Self>`).
    #[must_use]
    pub fn rgba(width: u32, height: u32, rgba: impl Into<Vec<u8>>) -> Option<Self> {
        Self::from_rgba(width, height, rgba.into()).ok()
    }
    #[cfg(feature = "png")]
    pub fn from_png(bytes: &[u8]) -> Result<Self, String> {
        let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
        dec.set_transformations(
            png::Transformations::EXPAND
                | png::Transformations::ALPHA
                | png::Transformations::STRIP_16,
        );
        let mut reader = dec.read_info().map_err(|e| e.to_string())?;
        let mut buf = vec![
            0u8;
            reader
                .output_buffer_size()
                .ok_or("png output size overflow")?
        ];
        let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
        let raw = &buf[..info.buffer_size()];
        let rgba = match info.color_type {
            png::ColorType::Rgba => raw.to_vec(),
            png::ColorType::Rgb => raw
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|&[r, g, b]| [r, g, b, 255])
                .collect(),
            png::ColorType::GrayscaleAlpha => raw
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|&[g, a]| [g, g, g, a])
                .collect(),
            png::ColorType::Grayscale => raw.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            other => return Err(format!("unsupported decoded PNG color type: {other:?}")),
        };
        Self::from_rgba(info.width, info.height, rgba)
    }
    /// The same texels drawn through `ramp` (value grids only; RGBA8 ignores it).
    #[must_use]
    pub fn with_ramp(mut self, ramp: impl Into<Arc<[ColorStop]>>) -> Self {
        self.ramp = Some(ramp.into());
        self
    }
    /// The ramp value texels are drawn through (grey when none was set).
    #[must_use]
    pub fn ramp(&self) -> &[ColorStop] {
        self.ramp.as_deref().unwrap_or(&GREY)
    }
    /// Locks the texels for reading.
    pub fn texels(&self) -> MutexGuard<'_, Texels> {
        self.texels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    #[must_use]
    pub fn width(&self) -> u32 {
        self.texels().width
    }
    #[must_use]
    pub fn height(&self) -> u32 {
        self.texels().height
    }
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        self.texels().content_hash()
    }
    /// Writes row-major texels into stored rect `[x, y, w, h]`.
    ///
    /// # Panics
    /// When the rect leaves the image or `bytes` is not `w * h` texels.
    pub fn write(&self, rect: [u32; 4], bytes: &[u8]) {
        self.texels().write(rect, bytes);
    }
    /// Writes the newest column (`height` texels, top of the display first) and scrolls it in at the right.
    pub fn push_column(&self, bytes: &[u8]) {
        self.texels().push(0, bytes);
    }
    /// Writes the newest row (`width` texels, left of the display first) and scrolls it in at the bottom.
    pub fn push_row(&self, bytes: &[u8]) {
        self.texels().push(1, bytes);
    }
    /// Updates the ring origin (`[ox, oy]`) directly for GPU-computed value grids without touching CPU texels.
    pub fn set_origin(&self, origin: [u32; 2]) {
        self.texels().set_origin(origin);
    }
    /// Marks a GPU-compute-backed surface as updated in VRAM so tile-damage hashing invalidates it.
    pub fn mark_gpu_dirty(&self) {
        self.texels().mark_gpu_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_tone_map_for_raw_db_preserves_floor_cutoff_and_unclamped_base() {
        // High brightness boost: ceiling_db = -72, span = 84 => base_db = -156 < RAW_DB_MIN (-144) => base < 0.
        let tm = ValueToneMap::for_raw_db(-96.0, -72.0, 84.0, 1.35);
        assert!((tm.cutoff - ((-96.0 - RAW_DB_MIN) / RAW_DB_SPAN)).abs() < 1e-6);
        assert!(
            tm.base < 0.0,
            "base must stay unclamped for high brightness boosts: {}",
            tm.base
        );
        assert!((tm.inv_span - 2.0).abs() < 1e-6);
        assert!((tm.gamma - 1.35).abs() < 1e-6);

        // Hard floor cutoff: values strictly below cutoff map to exact 0.0 even when (v - base) * inv_span > 0.
        let below = tm.cutoff - 1e-4;
        assert!((below - tm.base) * tm.inv_span > 0.0);
        assert_eq!(tm.apply(below), 0.0);

        // At and above cutoff: matches pow(clamp((v - base) * inv_span, 0, 1), gamma).
        let at_cutoff = tm.cutoff + 1e-4;
        let expected = ((at_cutoff - tm.base) * tm.inv_span)
            .clamp(0.0, 1.0)
            .powf(1.35);
        assert!((tm.apply(at_cutoff) - expected).abs() < 1e-6);
        assert_eq!(tm.apply(1.0), 1.0);
    }

    #[test]
    fn gpu_surface_is_zero_allocation_and_hashes_in_o1() {
        let a = Image::gpu_surface(1600, 640, ImageFormat::R16);
        let b = Image::gpu_surface(1600, 640, ImageFormat::R16);
        let ta = a.texels();
        let tb = b.texels();
        assert!(ta.is_gpu_only() && ta.data().is_empty());
        assert_eq!(ta.size(), [1600, 640]);
        assert_eq!(ta.format(), ImageFormat::R16);
        assert_ne!(
            ta.content_hash(),
            tb.content_hash(),
            "distinct gpu surfaces must hash distinctly"
        );

        let cpu = Image::blank(4, 4, ImageFormat::R16);
        assert!(!cpu.texels().is_gpu_only());
    }

    #[test]
    fn mark_gpu_dirty_bumps_version_and_content_hash_without_cpu_storage() {
        let img = Image::gpu_surface(256, 128, ImageFormat::R16);
        let v0 = img.texels().version();
        let h0 = img.content_hash();
        img.set_origin([0, 0]);
        assert_eq!(
            img.texels().version(),
            v0,
            "no-op set_origin([0, 0]) does not bump version"
        );
        img.mark_gpu_dirty();
        assert_eq!(img.texels().version(), v0 + 1);
        assert_ne!(
            img.content_hash(),
            h0,
            "mark_gpu_dirty must change content_hash"
        );
        assert!(img.texels().is_gpu_only() && img.texels().data().is_empty());
        assert_eq!(img.texels().origin(), [0, 0]);
    }

    #[test]
    fn linear_mapped_matches_tone_map_for_r8_and_r16() {
        let ramp = [
            ColorStop {
                offset: 0.0,
                rgba: [0.0, 0.0, 0.0, 1.0],
            },
            ColorStop {
                offset: 1.0,
                rgba: [1.0, 0.5, 0.25, 1.0],
            },
        ];
        let tm = ValueToneMap::for_raw_db(-90.0, 0.0, 84.0, 1.35);
        let img = Image::blank(3, 1, ImageFormat::R16);
        let q_lo: u16 = 10_000; // below -90 dB cutoff (~0.3214 * 65535 = 21065)
        let q_mid: u16 = 45_000;
        let q_hi: u16 = 65_535;
        let mut raw = Vec::new();
        for q in [q_lo, q_mid, q_hi] {
            raw.extend_from_slice(&q.to_le_bytes());
        }
        img.write([0, 0, 3, 1], &raw);
        let t = img.texels();
        assert_eq!(t.linear_mapped(0, 0, &ramp, Some(tm)), [0.0, 0.0, 0.0, 1.0]);
        let want_mid = tm.apply(f32::from(q_mid) / 65535.0);
        assert_eq!(
            t.linear_mapped(1, 0, &ramp, Some(tm)),
            Gradient::sample_stops(&ramp, want_mid)
        );
        assert_eq!(
            t.linear_mapped(2, 0, &ramp, Some(tm)),
            Gradient::sample_stops(&ramp, 1.0)
        );

        let img8 = Image::blank(2, 1, ImageFormat::R8);
        img8.write([0, 0, 2, 1], &[40, 200]);
        let t8 = img8.texels();
        assert_eq!(
            t8.linear_mapped(0, 0, &ramp, Some(tm)),
            [0.0, 0.0, 0.0, 1.0]
        );
        assert_eq!(
            t8.linear_mapped(1, 0, &ramp, Some(tm)),
            Gradient::sample_stops(&ramp, tm.apply(200.0 / 255.0))
        );
    }
}
