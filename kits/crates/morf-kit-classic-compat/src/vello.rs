//! MORF 1 `morf::vello` headless software capture compatibility backed by `morf::SoftwareRenderer`.
//!
//! **Off-frame-path only:** used solely by headless screenshot/capture tests and tools. Live plugin
//! windows never call this module and never upload CPU rasters to the GPU.

use morf::{Pixmap as NativePixmap, ResolvedScene, SoftwareRenderer};

/// Anything that exposes a [`ResolvedScene`] for software capture (`&ResolvedScene` or Classic `Scene`).
pub trait AsResolvedScene {
    fn as_resolved_scene(&self) -> &ResolvedScene;
}

impl AsResolvedScene for ResolvedScene {
    fn as_resolved_scene(&self) -> &ResolvedScene {
        self
    }
}

impl<T: AsResolvedScene + ?Sized> AsResolvedScene for &T {
    fn as_resolved_scene(&self) -> &ResolvedScene {
        (**self).as_resolved_scene()
    }
}

pub mod kurbo {
    /// Minimal 2D scale transform matching MORF 1's `vello::kurbo::Affine::scale` / `IDENTITY`.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct Affine {
        pub scale_x: f64,
        pub scale_y: f64,
    }
    impl Affine {
        pub const IDENTITY: Self = Self::scale(1.0);
        pub const fn scale(s: f64) -> Self {
            Self {
                scale_x: s,
                scale_y: s,
            }
        }
    }
    impl Default for Affine {
        fn default() -> Self {
            Self::IDENTITY
        }
    }
}

pub mod peniko {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ImageAlphaType {
        Alpha,
        AlphaPremultiplied,
    }
}

pub mod software {
    use super::{AsResolvedScene, NativePixmap, SoftwareRenderer, kurbo::Affine};

    /// Renders `scene` to tight RGBA8 pixels at `(width, height)` using `morf::SoftwareRenderer`.
    pub fn rgba8(
        scene: impl AsResolvedScene,
        transform: Affine,
        (width, height): (u32, u32),
    ) -> Result<Vec<u8>, String> {
        let scale = transform.scale_x;
        if width == 0 || height == 0 || !scale.is_finite() || scale <= 0.0 {
            return Err("Capture dimensions and scale must be positive and finite".into());
        }
        let mut renderer = SoftwareRenderer::new(width, height);
        renderer.set_clear_color(morf::Color::oklcha(0.0, 0.0, 0.0, 0.0));
        let mut pixmap = NativePixmap::new(width, height);
        renderer.render_scene_scaled(scene.as_resolved_scene(), scale as f32, &mut pixmap);
        Ok(pixmap.data().to_vec())
    }
}

pub mod vello_cpu {
    use super::peniko::ImageAlphaType;

    #[derive(Debug, Default)]
    pub struct Resources;

    #[derive(Debug)]
    pub struct RenderContext {
        pub(crate) width: u32,
        pub(crate) height: u32,
        pub(crate) rgba: Vec<u8>,
    }
    impl RenderContext {
        pub fn new(width: u16, height: u16) -> Self {
            let (w, h) = (u32::from(width), u32::from(height));
            Self {
                width: w,
                height: h,
                rgba: vec![0; (w * h * 4) as usize],
            }
        }
        pub fn flush(&mut self) {}
        pub fn render(&self, pix: &mut Pixmap, _resources: &mut Resources) {
            pix.rgba = self.rgba.clone();
        }
    }

    #[derive(Debug)]
    pub struct Pixmap {
        pub(crate) rgba: Vec<u8>,
    }
    impl Pixmap {
        pub fn new(width: u16, height: u16) -> Self {
            Self {
                rgba: vec![0; usize::from(width) * usize::from(height) * 4],
            }
        }
        pub fn take_rgba8(self, _alpha: ImageAlphaType) -> Vec<u8> {
            self.rgba
        }
    }
}

#[derive(Debug, Default)]
pub struct Cache;

#[derive(Debug)]
pub struct Cpu<'a> {
    pub ctx: &'a mut vello_cpu::RenderContext,
    pub resources: &'a mut vello_cpu::Resources,
    pub cache: &'a mut Cache,
}

/// Paints `scene` into `cpu.ctx` via `morf::SoftwareRenderer`.
///
/// # Errors
/// Propagates invalid dimensions or scale from [`software::rgba8`].
pub fn paint(
    cpu: &mut Cpu<'_>,
    scene: impl AsResolvedScene,
    transform: kurbo::Affine,
) -> Result<(), String> {
    cpu.ctx.rgba = software::rgba8(scene, transform, (cpu.ctx.width, cpu.ctx.height))?;
    Ok(())
}
