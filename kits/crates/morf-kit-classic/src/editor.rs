//! A Classic plugin editor: MORF 1's `MorfEditor::new(params, ui, size, |ui, bridge| el)` call
//! shape on morf-next's [`PluginEditor`]. The tree is built each frame by the closure, its roles
//! resolved as MORF 1 painted them, and the window scales the tree to fit its design size unless
//! [`Editor::fixed_zoom`] is set.

use std::sync::{Arc, Mutex, PoisonError};

use moose_core::editor::{Editor as MooseEditor, PluginContext, RawWindowHandle};
use moose_morf::PluginEditor;
use moose_params::Params;
use morf::host::View;
use morf::prelude::{El, Fill, Len, Ui};
use morf::{Color, Size};

use crate::bridge::Bridge;
use crate::roles;
use crate::theme::Theme;

/// MORF 1's `Font` is morf-next's [`morf::Font`] directly, with [`FontExt::new`] for byte loading.
pub type Font = morf::Font;

/// Byte-loading constructor matching MORF 1's `Font::new(bytes)`.
pub trait FontExt: Sized {
    /// The font in `bytes` (TTF/OTF).
    ///
    /// # Errors
    /// The bytes are not a font.
    fn new(bytes: &[u8]) -> Result<Self, String>;
}

impl FontExt for Font {
    fn new(bytes: &[u8]) -> Result<Self, String> {
        Self::from_bytes("classic", bytes)
    }
}

/// What MORF 1 kept on its `Ui` before the first frame: the default font and the theme.
#[derive(Debug, Clone, Default)]
pub struct Setup {
    font: Option<Font>,
    theme: Theme,
}

impl Setup {
    /// Text uses `font`.
    pub fn font(mut self, font: Font) -> Self {
        self.font = Some(font);
        self
    }
    /// The editor paints with `theme`.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }
    /// The theme the editor paints with.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }
}

impl From<Ui> for Setup {
    fn from(ui: Ui) -> Self {
        Self {
            font: ui.default_font().cloned(),
            theme: roles::current(),
        }
    }
}

type Build<S> = dyn FnMut(&mut Ui, &mut Bridge<S>) -> El + Send;
type Changed = dyn FnMut() -> bool + Send;

/// A Classic plugin editor (MORF 1's `MorfEditor`).
pub struct Editor<S: Params + Send + Sync + 'static> {
    params: Arc<S>,
    setup: Setup,
    size: (u32, u32),
    min: Option<(u32, u32)>,
    fit: bool,
    scale: f64,
    title: &'static str,
    build: Arc<Mutex<Box<Build<S>>>>,
    changed: Option<Arc<Mutex<Box<Changed>>>>,
    live: Option<PluginEditor>,
}

impl<S: Params + Send + Sync + 'static> std::fmt::Debug for Editor<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Editor")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl<S: Params + Send + Sync + 'static> Editor<S> {
    /// An editor `size` points large whose tree `build` makes each frame; `(560, 660)` as MORF 1
    /// took it.
    pub fn new(
        params: Arc<S>,
        setup: impl Into<Setup>,
        size: (u32, u32),
        build: impl FnMut(&mut Ui, &mut Bridge<S>) -> El + Send + 'static,
    ) -> Self {
        Self {
            params,
            setup: setup.into(),
            size,
            min: None,
            fit: true,
            scale: 1.0,
            title: "",
            build: Arc::new(Mutex::new(Box::new(build))),
            changed: None,
            live: None,
        }
    }
    /// Sets the window size (MORF 1's `MorfEditor::set_size`).
    pub fn set_size(&mut self, width: u32, height: u32) -> bool {
        self.size = (width, height);
        self.live
            .as_mut()
            .is_none_or(|ed| ed.set_size(width, height))
    }
    /// The host may resize the window, down to `min` points.
    pub fn resizable(mut self, min: (u32, u32)) -> Self {
        self.min = Some(min);
        self
    }
    /// A resized window lays the tree out at the new size instead of scaling it.
    pub fn fixed_zoom(mut self) -> Self {
        self.fit = false;
        self
    }
    /// `f` runs every frame; `true` means the model moved and the tree rebuilds.
    pub fn changed(mut self, f: impl FnMut() -> bool + Send + 'static) -> Self {
        self.changed = Some(Arc::new(Mutex::new(Box::new(f))));
        self
    }
    /// The window title.
    pub fn title(mut self, title: &'static str) -> Self {
        self.title = title;
        self
    }
    /// Builds the [`View`] driving this editor (for direct `moose_morf::MorfEditor` probes).
    pub fn build_view(&self, ctx: Option<PluginContext>) -> impl View + use<S> + 'static {
        let design = self
            .fit
            .then(|| Size::new(self.size.0 as f32, self.size.1 as f32));
        ClassicView {
            bridge: Bridge::new(Arc::clone(&self.params)).with_context(ctx),
            setup: self.setup.clone(),
            build: Arc::clone(&self.build),
            changed: self.changed.clone(),
            design,
            font_set: false,
            seen: Vec::new(),
            now: Vec::new(),
        }
    }
    fn make_plugin_editor(&self) -> PluginEditor {
        let params = Arc::clone(&self.params);
        let setup = self.setup.clone();
        let build = Arc::clone(&self.build);
        let changed = self.changed.clone();
        let min = self.min.unwrap_or(self.size);
        let design = self
            .fit
            .then(|| Size::new(self.size.0 as f32, self.size.1 as f32));
        let mut ed = PluginEditor::new(self.title, self.size, min, move |ctx: PluginContext| {
            ClassicView {
                bridge: Bridge::new(Arc::clone(&params)).with_context(Some(ctx)),
                setup: setup.clone(),
                build: Arc::clone(&build),
                changed: changed.clone(),
                design,
                font_set: false,
                seen: Vec::new(),
                now: Vec::new(),
            }
        });
        if self.min.is_none() {
            ed = ed.max_size_limit(self.size);
        }
        if (self.scale - 1.0).abs() > f64::EPSILON {
            ed.set_scale_factor(self.scale);
        }
        ed
    }
    /// The morf-next editor this becomes.
    pub fn into_plugin_editor(mut self) -> PluginEditor {
        self.live
            .take()
            .unwrap_or_else(|| self.make_plugin_editor())
    }
    /// Boxed for the plugin's `editor()`.
    pub fn into_editor(self) -> Box<dyn MooseEditor> {
        Box::new(self.into_plugin_editor())
    }
    fn ensure_live(&mut self) -> &mut PluginEditor {
        if self.live.is_none() {
            self.live = Some(self.make_plugin_editor());
        }
        self.live.as_mut().expect("live initialized")
    }
}

impl<S: Params + Send + Sync + 'static> MooseEditor for Editor<S> {
    fn size(&self) -> (u32, u32) {
        self.live.as_ref().map_or(self.size, MooseEditor::size)
    }
    fn open(&mut self, parent: RawWindowHandle, context: PluginContext) {
        self.ensure_live().open(parent, context);
    }
    fn is_open(&self) -> bool {
        self.live.as_ref().is_some_and(MooseEditor::is_open)
    }
    fn supports_floating_x11(&self) -> bool {
        self.live.as_ref().map_or(
            cfg!(target_os = "linux"),
            MooseEditor::supports_floating_x11,
        )
    }
    fn open_floating_x11(
        &mut self,
        context: PluginContext,
        title: &str,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        self.ensure_live().open_floating_x11(context, title, closed)
    }
    fn supports_floating_wayland(&self) -> bool {
        self.live.as_ref().map_or(
            cfg!(target_os = "linux"),
            MooseEditor::supports_floating_wayland,
        )
    }
    fn open_floating_wayland(
        &mut self,
        context: PluginContext,
        title: &str,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        self.ensure_live()
            .open_floating_wayland(context, title, closed)
    }
    fn set_floating_title(&mut self, title: &str) {
        if let Some(ed) = &mut self.live {
            ed.set_floating_title(title);
        }
    }
    fn supports_wayland_embedding(&self) -> bool {
        self.live.as_ref().map_or(
            cfg!(target_os = "linux"),
            MooseEditor::supports_wayland_embedding,
        )
    }
    #[cfg(unix)]
    fn event_fd(&self) -> Option<std::os::fd::RawFd> {
        self.live.as_ref().and_then(MooseEditor::event_fd)
    }
    fn on_fd(&mut self) {
        if let Some(ed) = &mut self.live {
            ed.on_fd();
        }
    }
    fn wants_write(&self) -> bool {
        self.live.as_ref().is_some_and(MooseEditor::wants_write)
    }
    fn set_wayland_sync(&mut self, sync: bool) {
        if let Some(ed) = &mut self.live {
            ed.set_wayland_sync(sync);
        }
    }
    fn set_wayland_transient(&mut self, handle: &str) -> bool {
        self.ensure_live().set_wayland_transient(handle)
    }
    fn set_wayland_activation_token(&mut self, token: &str) -> bool {
        self.ensure_live().set_wayland_activation_token(token)
    }
    fn on_timer(&mut self) {
        if let Some(ed) = &mut self.live {
            ed.on_timer();
        }
    }
    fn on_host_key(&mut self, event: moose_core::HostKeyEvent) -> bool {
        self.live.as_mut().is_some_and(|ed| ed.on_host_key(event))
    }
    fn close(&mut self) {
        if let Some(ed) = &mut self.live {
            ed.close();
        }
    }
    fn idle(&mut self) {
        if let Some(ed) = &mut self.live {
            ed.idle();
        }
    }
    fn can_resize(&self) -> bool {
        self.min.is_some()
    }
    fn can_maximize(&self) -> bool {
        self.can_resize() && self.live.as_ref().is_none_or(MooseEditor::can_maximize)
    }
    fn min_size(&self) -> (u32, u32) {
        self.min.unwrap_or(self.size)
    }
    fn max_size(&self) -> (u32, u32) {
        self.live
            .as_ref()
            .map_or((u32::MAX, u32::MAX), MooseEditor::max_size)
    }
    fn aspect_ratio(&self) -> Option<(u32, u32)> {
        self.live.as_ref().and_then(MooseEditor::aspect_ratio)
    }
    fn set_size(&mut self, width: u32, height: u32) -> bool {
        Self::set_size(self, width, height)
    }
    fn set_scale_factor(&mut self, factor: f64) {
        self.scale = factor;
        if let Some(ed) = &mut self.live {
            ed.set_scale_factor(factor);
        }
    }
    fn window_scale(&self) -> Option<f64> {
        self.live.as_ref().and_then(MooseEditor::window_scale)
    }
    fn state_changed(&mut self) {
        if let Some(ed) = &mut self.live {
            ed.state_changed();
        }
    }
    fn screenshot(&mut self, params: Arc<dyn Params>) -> Option<(Vec<u8>, u32, u32)> {
        self.ensure_live().screenshot(params)
    }
}

struct ClassicView<S: Params + Send + Sync + 'static> {
    bridge: Bridge<S>,
    setup: Setup,
    build: Arc<Mutex<Box<Build<S>>>>,
    changed: Option<Arc<Mutex<Box<Changed>>>>,
    design: Option<Size>,
    font_set: bool,
    seen: Vec<f64>,
    now: Vec<f64>,
}

impl<S: Params + Send + Sync + 'static> View for ClassicView<S> {
    fn build(&mut self, ui: &mut Ui) -> El {
        if !self.font_set {
            self.font_set = true;
            if let Some(f) = &self.setup.font {
                ui.font(f.clone().with_size(self.setup.theme.text as f32));
            }
        }
        roles::set_current(&self.setup.theme);
        let mut el =
            (self.build.lock().unwrap_or_else(PoisonError::into_inner))(ui, &mut self.bridge);
        if el.width == Len::Fit {
            el.width = Len::Pct(100.0);
        }
        if el.height == Len::Fit {
            el.height = Len::Pct(100.0);
        }
        self.bridge.end_unbound();
        self.bridge.snapshot(&mut self.seen);
        let active_theme = roles::current();
        let ground = active_theme.palette.background();
        // Roles resolve over the window background. MORF 1 painted nothing outside the tree, so
        // a rounded root's corners stayed clear, which a plugin window shows as black; morf-next
        // clears to its own canvas colour, so the corners are painted black. A column, so the
        // tree shrinks to the window as MORF 1's root did.
        let root = morf::prelude::col([el])
            .w(Len::Pct(100.0))
            .h(Len::Pct(100.0))
            .fill(Fill::Color(Color::from_linear_rgba(
                morf::theme::LinearRgba::new(0.0, 0.0, 0.0, 1.0),
            )))
            .radius(0.0);
        roles::resolve(root, &active_theme, ground)
    }
    fn changed(&mut self) -> bool {
        self.bridge.snapshot(&mut self.now);
        let host = self.now != self.seen;
        let model = self
            .changed
            .as_ref()
            .is_some_and(|f| (f.lock().unwrap_or_else(PoisonError::into_inner))());
        host | model
    }
    fn cancel(&mut self, _ui: &mut Ui) {
        self.bridge.end_all();
    }
    fn zoom(&self, window: Size) -> f64 {
        self.design.map_or(1.0, |d| {
            let ok = |v: f32| v.is_finite() && v > 0.0;
            if ok(d.w) && ok(d.h) && ok(window.w) && ok(window.h) {
                f64::from((window.w / d.w).min(window.h / d.h))
            } else {
                1.0
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn moose_editor_forwards_on_timer_idle_and_lifecycle_to_live_plugin_editor() {
        let params = Arc::new(moose_params::DynamicParams::<0>::new());
        let builds = Arc::new(AtomicUsize::new(0));
        let dirty = Arc::new(AtomicBool::new(false));
        let b = Arc::clone(&builds);
        let d = Arc::clone(&dirty);

        let mut ed = Editor::new(
            Arc::clone(&params),
            Setup::default(),
            (320, 200),
            move |_, _| {
                b.fetch_add(1, Ordering::SeqCst);
                morf::prelude::block(320.0, 200.0)
            },
        )
        .changed(move || d.swap(false, Ordering::AcqRel))
        .resizable((160, 100))
        .title("ClassicForward");

        assert!(!MooseEditor::is_open(&ed));
        assert_eq!(
            MooseEditor::supports_floating_x11(&ed),
            cfg!(target_os = "linux")
        );
        assert_eq!(
            MooseEditor::supports_floating_wayland(&ed),
            cfg!(target_os = "linux")
        );
        assert_eq!(
            MooseEditor::supports_wayland_embedding(&ed),
            cfg!(target_os = "linux")
        );

        // Verify screenshot initializes live and renders, and on_timer/idle safely forward without panic.
        let shot = MooseEditor::screenshot(&mut ed, params);
        assert!(shot.is_some());
        assert!(builds.load(Ordering::SeqCst) >= 1);
        assert!(ed.live.is_some());

        // Forwarded calls when live is present (including on_timer, idle, on_fd, wants_write, max_size, aspect_ratio).
        MooseEditor::on_timer(&mut ed);
        MooseEditor::idle(&mut ed);
        MooseEditor::on_fd(&mut ed);
        assert!(!MooseEditor::wants_write(&ed));
        assert_eq!(MooseEditor::max_size(&ed), (u32::MAX, u32::MAX));
        assert_eq!(MooseEditor::aspect_ratio(&ed), None);
        MooseEditor::close(&mut ed);
        assert!(!MooseEditor::is_open(&ed));
    }
}
