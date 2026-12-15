//! MORF 1 host window coordination (`Requests`, `HostScale`, `Shared`, `lock`), native dialog
//! request types (`dialog`), layout/tree audit (`audit`), and polygon fillet helpers (`geometry`).

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

pub use moose_morf::PluginEditor;

/// MORF 1 fine-drag multiplier (`f64`).
pub const FINE_DRAG: f64 = 0.1;

/// A 2D size in logical points (`f64`, MORF 1's `Size`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}
impl Size {
    pub const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }
}

/// Alias for [`Size`] used in [`WindowSize`].
pub type LogicalSize = Size;

/// A 2D point in logical points (`f64`, MORF 1's `Point`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
    pub fn distance(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}
impl From<Point> for (f64, f64) {
    fn from(p: Point) -> Self {
        (p.x, p.y)
    }
}

/// MORF 1 `ParentWindow(RawWindowHandle)` wrapper for embedded native editors.
#[derive(Debug, Clone, Copy)]
pub struct ParentWindow(pub moose_core::editor::RawWindowHandle);

/// MORF 1 pointer snapshot (`f64` position + `Buttons` + `Mods`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PointerInput {
    pub pos: Option<Point>,
    pub buttons: morf::Buttons,
    pub mods: morf::Mods,
}
impl From<PointerInput> for morf::Input {
    fn from(p: PointerInput) -> Self {
        Self {
            pointer: morf::PointerInput {
                pos: p.pos.map(|q| morf::Vec2::new(q.x as f32, q.y as f32)),
                down: p.buttons,
                mods: p.mods,
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// MORF 1 frame input carrying [`PointerInput`] (`input.pointer.buttons`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClassicInput {
    pub pointer: PointerInput,
    pub wheel: morf::Vec2,
    pub keys: Vec<morf::KeyPress>,
    pub text: String,
}
impl From<ClassicInput> for morf::Input {
    fn from(i: ClassicInput) -> Self {
        let mut out: Self = i.pointer.into();
        out.wheel = i.wheel;
        out.keys = i.keys;
        out.text = i.text;
        out
    }
}

/// MORF 1 spring descriptor (`Spring::new(response_s, damping)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub response_s: f64,
    pub damping: f64,
}
impl Spring {
    pub const fn new(response_s: f64, damping: f64) -> Self {
        Self {
            response_s,
            damping,
        }
    }
    pub fn to_native(self, initial: f32) -> morf::motion::Spring {
        let mut s = morf::motion::Spring::snappy(initial);
        if self.response_s.is_finite() && self.response_s > 0.0 {
            s.stiffness = (std::f64::consts::TAU / self.response_s).powi(2) as f32;
            s.damping_ratio = self.damping.max(0.0) as f32;
        }
        s
    }
}

/// Axis-aligned hit bounds `[min_x, min_y, max_x, max_y]` for [`input::Hit`].
pub trait HitBounds {
    fn hit_bounds(&self) -> [f64; 4];
}
impl HitBounds for [f64; 4] {
    fn hit_bounds(&self) -> [f64; 4] {
        *self
    }
}

/// Minimal MORF 1 `morf::input::Hit` compatibility shim.
pub mod input {
    use super::{HitBounds, Point};
    #[derive(Debug, Default)]
    pub struct Hit {
        entries: Vec<(String, [f64; 4])>,
    }
    impl Hit {
        pub fn push_clipped<B: HitBounds, C: HitBounds>(
            &mut self,
            id: impl Into<String>,
            path: &B,
            clip: Option<C>,
        ) -> Result<(), &'static str> {
            let mut b = path.hit_bounds();
            if let Some(c) = clip {
                let cb = c.hit_bounds();
                b = [
                    b[0].max(cb[0]),
                    b[1].max(cb[1]),
                    b[2].min(cb[2]),
                    b[3].min(cb[3]),
                ];
            }
            if b[2] > b[0] && b[3] > b[1] {
                self.entries.push((id.into(), b));
            }
            Ok(())
        }
        pub fn at(&self, pos: Point) -> Option<&str> {
            self.entries
                .iter()
                .rev()
                .find(|(_, b)| pos.x >= b[0] && pos.x <= b[2] && pos.y >= b[1] && pos.y <= b[3])
                .map(|(id, _)| id.as_str())
        }
    }
}

/// Logical size and DPI scale factor of a live native editor window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowSize {
    pub logical: LogicalSize,
    pub scale_factor: f64,
}

/// Real floating Wayland window handle backed by [`moose_morf::PluginEditor`].
pub mod wayland {
    use std::sync::Arc;

    use moose_core::editor::{Editor as MooseEditor, PluginContext};
    use moose_morf::PluginEditor;
    use morf::host::View;

    /// Floating top-level window owning a live [`PluginEditor`] (`open_floating_wayland`).
    #[derive(Debug)]
    pub struct FloatingWindow(PluginEditor);

    impl FloatingWindow {
        /// Opens a floating Wayland window hosting `view` via [`PluginEditor::open_floating_wayland`].
        ///
        /// # Errors
        /// Returns an error if the compositor/platform refuses a floating Wayland window.
        pub fn open<V: View + 'static>(
            title: &'static str,
            size: (u32, u32),
            min: (u32, u32),
            context: PluginContext,
            closed: Arc<dyn Fn() + Send + Sync>,
            view: impl Fn(PluginContext) -> V + Send + Sync + 'static,
        ) -> Result<Self, String> {
            let mut ed = PluginEditor::new(title, size, min, view);
            if ed.open_floating_wayland(context, title, closed) {
                Ok(Self(ed))
            } else {
                Err("floating Wayland window unavailable".into())
            }
        }
        /// Physical pixel `(width, height)` and active scale factor.
        pub fn size(&self) -> ((u32, u32), f64) {
            let (lw, lh) = self.0.size();
            let scale = self.0.window_scale().unwrap_or(1.0);
            (
                (
                    (f64::from(lw) * scale).round() as u32,
                    (f64::from(lh) * scale).round() as u32,
                ),
                scale,
            )
        }
        /// Updates the floating window title.
        pub fn title(&mut self, title: String) {
            self.0.set_floating_title(&title);
        }
    }

    impl Drop for FloatingWindow {
        fn drop(&mut self) {
            self.0.close();
        }
    }
}

/// MORF 1 `morf_baseview::View` trait bridged onto [`moose_morf::MorfEditor`].
pub trait View: Send {
    fn build(&mut self, ui: &mut morf::prelude::Ui, input: &ClassicInput) -> morf::prelude::El;
    fn changed(&mut self) -> bool {
        false
    }
    fn request_resize(&mut self, _width: u32, _height: u32) -> bool {
        false
    }
    fn after_frame(&mut self, _ui: &mut morf::prelude::Ui) {}
    fn cancel(&mut self, _ui: &morf::prelude::Ui) {}
    fn zoom(&self, _window: Size) -> f64 {
        1.0
    }
    fn claims_key(&self, _key: &morf::Key, _mods: morf::Mods) -> bool {
        false
    }
    fn drop_files(
        &mut self,
        _ui: &morf::prelude::Ui,
        _at: Point,
        _paths: &[PathBuf],
        _dropped: bool,
    ) -> bool {
        false
    }
    fn log(&mut self, _line: &str) {}
}

struct CompatViewAdapter<V: View> {
    shared: Arc<Mutex<Shared<V>>>,
    requests: Arc<Requests>,
    font_synced: bool,
}

impl<V: View> morf::host::View for CompatViewAdapter<V> {
    fn build(&mut self, ui: &mut morf::prelude::Ui) -> morf::prelude::El {
        let mut s = lock(&self.shared);
        if !self.font_synced {
            self.font_synced = true;
            if let Some(font) = s.ui.default_font().cloned() {
                ui.set_default_font(font);
            }
        }
        let keys = ui.keys().to_vec();
        let text: String = keys
            .iter()
            .filter_map(|kp| match kp.key {
                morf::Key::Char(c) if !kp.mods.ctrl && !kp.mods.alt && !kp.mods.meta => Some(c),
                _ => None,
            })
            .collect();
        let input = ClassicInput {
            pointer: PointerInput {
                pos: ui
                    .last_pointer()
                    .map(|p| Point::new(f64::from(p.x), f64::from(p.y))),
                buttons: ui.last_buttons(),
                mods: ui.mods(),
            },
            wheel: ui.wheel(),
            keys,
            text,
        };
        s.view.build(ui, &input)
    }
    fn changed(&mut self) -> bool {
        self.requests.take_redraw() || lock(&self.shared).view.changed()
    }
    fn after_frame(&mut self, ui: &mut morf::prelude::Ui) {
        lock(&self.shared).view.after_frame(ui);
    }
    fn cancel(&mut self, ui: &mut morf::prelude::Ui) {
        lock(&self.shared).view.cancel(ui);
    }
    fn zoom(&self, window: morf::Size) -> f64 {
        lock(&self.shared)
            .view
            .zoom(Size::new(f64::from(window.w), f64::from(window.h)))
    }
    fn request_resize(&mut self, width: u32, height: u32) -> bool {
        lock(&self.shared).view.request_resize(width, height)
    }
    fn claims_key(&self, key: &morf::Key, mods: morf::Mods) -> bool {
        lock(&self.shared).view.claims_key(key, mods)
    }
}

/// Opens a live embedded `morf-next` editor window for a Classic [`View`] (`morf_baseview::open`).
pub fn open<V: View + 'static>(
    parent: &ParentWindow,
    title: &'static str,
    size: (u32, u32),
    policy: Option<f64>,
    shared: Arc<Mutex<Shared<V>>>,
    requests: Arc<Requests>,
) -> Option<baseview::Window> {
    let native_parent = moose_morf::plugin::parent_window(parent.0)?;
    open_with_native_parent(native_parent, title, size, policy, shared, requests)
}

fn open_with_native_parent<V: View + 'static>(
    native_parent: moose_morf::ParentWindow,
    title: &'static str,
    size: (u32, u32),
    policy: Option<f64>,
    shared: Arc<Mutex<Shared<V>>>,
    requests: Arc<Requests>,
) -> Option<baseview::Window> {
    let scale = policy.unwrap_or(1.0);
    let mut ed = moose_morf::MorfEditor::open(
        native_parent,
        size.0,
        size.1,
        scale,
        title,
        CompatViewAdapter {
            shared,
            requests: Arc::clone(&requests),
            font_synced: false,
        },
    )
    .ok()?;
    let _ = ed.tick(0.0);
    Some(baseview::Window::from_morf_editor(ed, requests))
}

/// Linux threaded alias matching MORF 1's `moose::morf::window::open_threaded`.
pub use self::open as open_threaded;

/// Real embedded parent-window handles backed by [`moose_morf::MorfEditor`].
pub mod baseview {
    use std::sync::Arc;
    use std::time::Instant;

    use moose_morf::MorfEditor;
    use morf::host::View;

    use super::{LogicalSize, Requests, WindowSize};

    trait WindowHost {
        fn tick(&mut self, dt: f64) -> bool;
        fn resize(&mut self, width: u32, height: u32, scale: f64);
        fn logical_size(&self) -> (u32, u32);
        fn scale(&self) -> f64;
        fn close_requested(&self) -> bool;
        #[cfg(unix)]
        fn event_fd(&self) -> Option<std::os::fd::RawFd>;
    }

    impl<V: View + 'static> WindowHost for MorfEditor<V> {
        fn tick(&mut self, dt: f64) -> bool {
            MorfEditor::tick(self, dt).unwrap_or(false)
        }
        fn resize(&mut self, width: u32, height: u32, scale: f64) {
            MorfEditor::resize(self, width, height, scale);
        }
        fn logical_size(&self) -> (u32, u32) {
            MorfEditor::logical_size(self)
        }
        fn scale(&self) -> f64 {
            MorfEditor::scale(self)
        }
        fn close_requested(&self) -> bool {
            MorfEditor::close_requested(self)
        }
        #[cfg(unix)]
        fn event_fd(&self) -> Option<std::os::fd::RawFd> {
            self.window().event_fd()
        }
    }

    /// Embedded native editor window backed by [`MorfEditor`].
    pub struct Window {
        inner: Box<dyn WindowHost>,
        requests: Arc<Requests>,
        last: Instant,
        size: (u32, u32),
        scale: f64,
        open: bool,
    }

    impl std::fmt::Debug for Window {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Window")
                .field("size", &self.size)
                .field("scale", &self.scale)
                .field("open", &self.open)
                .finish()
        }
    }

    /// Alias matching MORF 1's Linux threaded window controller.
    pub type ThreadedWindow = Window;

    impl Window {
        pub(crate) fn from_morf_editor<V: View + 'static>(
            ed: MorfEditor<V>,
            requests: Arc<Requests>,
        ) -> Self {
            let size = ed.logical_size();
            let scale = ed.scale();
            let open = !ed.close_requested();
            Self {
                inner: Box::new(ed),
                requests,
                last: Instant::now(),
                size,
                scale,
                open,
            }
        }

        /// Applies any pending host resize/scale requests and drives one editor tick.
        pub fn tick(&mut self) -> bool {
            if !self.open {
                return false;
            }
            let req_size = self.requests.take_resize();
            let req_scale = self.requests.take_scale();
            match (req_size, req_scale) {
                (Some((w, h)), Some(s)) => self.inner.resize(w, h, s),
                (Some((w, h)), None) => self.inner.resize(w, h, self.inner.scale()),
                (None, Some(s)) => {
                    let (w, h) = self.inner.logical_size();
                    self.inner.resize(w, h, s);
                }
                (None, None) => {}
            }
            let now = Instant::now();
            let dt = now.duration_since(self.last).as_secs_f64();
            self.last = now;
            let rendered = self.inner.tick(dt);
            self.size = self.inner.logical_size();
            self.scale = self.inner.scale();
            if self.inner.close_requested() {
                self.open = false;
            }
            if self.requests.take_native_idle() {
                self.requests.run_idle_hooks();
            }
            rendered
        }

        pub fn close(self) {}

        pub fn is_open(&self) -> bool {
            self.open
        }

        #[cfg(unix)]
        pub fn event_fd(&self) -> Option<std::os::fd::RawFd> {
            self.inner.event_fd()
        }

        pub fn size(&self) -> WindowSize {
            WindowSize {
                logical: LogicalSize::new(f64::from(self.size.0), f64::from(self.size.1)),
                scale_factor: self.scale,
            }
        }

        pub fn window_scale(&self) -> Option<f64> {
            (!cfg!(target_os = "macos") && self.open && self.scale.is_finite() && self.scale > 0.0)
                .then_some(self.scale)
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            self.open = false;
            self.requests.run_close_hooks();
        }
    }
}

/// Poison-recovering lock helper matching MORF 1's `moose::morf::window::lock`.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shared editor state wrapper matching MORF 1's `moose::morf::window::Shared`.
#[derive(Debug, Default)]
pub struct Shared<T> {
    pub ui: morf::prelude::Ui,
    pub view: T,
}

/// Atomic host DPI scale factor (MORF 1's `moose::morf::HostScale`).
#[derive(Debug)]
pub struct HostScale(AtomicU64);

impl Default for HostScale {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl HostScale {
    pub const fn new(scale: f64) -> Self {
        Self(AtomicU64::new(scale.to_bits()))
    }
    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Acquire))
    }
    pub fn set(&self, scale: f64) {
        if scale.is_finite() && scale > 0.0 {
            self.0.store(scale.to_bits(), Ordering::Release);
        }
    }
}

type Callback = Arc<dyn Fn() + Send + Sync>;

/// Cross-thread window wakeup/poll/lifecycle coordinator (MORF 1's `moose::morf::window::Requests`).
#[derive(Default)]
pub struct Requests {
    dirty: AtomicBool,
    native_idle: AtomicBool,
    wayland_open: AtomicBool,
    x11_window: AtomicU32,
    poll_us: AtomicU64,
    pending_size: AtomicU64,
    pending_scale: AtomicU64,
    idle_hooks: Mutex<Vec<Callback>>,
    close_hooks: Mutex<Vec<Callback>>,
}

impl fmt::Debug for Requests {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Requests")
    }
}

impl Requests {
    pub fn redraw(&self) {
        self.dirty.store(true, Ordering::Release);
    }
    pub fn take_redraw(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }
    pub fn scale(&self, factor: f64) {
        if factor.is_finite() && factor > 0.0 {
            self.pending_scale
                .store(factor.clamp(0.25, 8.0).to_bits(), Ordering::Release);
        }
        self.redraw();
    }
    pub fn resize(&self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            let packed = (u64::from(width) << 32) | u64::from(height);
            self.pending_size.store(packed, Ordering::Release);
        }
        self.redraw();
    }
    pub(crate) fn take_resize(&self) -> Option<(u32, u32)> {
        let packed = self.pending_size.swap(0, Ordering::AcqRel);
        if packed == 0 {
            return None;
        }
        let w = (packed >> 32) as u32;
        let h = (packed & 0xFFFF_FFFF) as u32;
        (w > 0 && h > 0).then_some((w, h))
    }
    pub(crate) fn take_scale(&self) -> Option<f64> {
        let bits = self.pending_scale.swap(0, Ordering::AcqRel);
        (bits != 0)
            .then(|| f64::from_bits(bits))
            .filter(|s| s.is_finite() && *s > 0.0)
    }
    pub(crate) fn take_native_idle(&self) -> bool {
        self.native_idle.swap(false, Ordering::AcqRel)
    }
    pub(crate) fn run_idle_hooks(&self) {
        let hooks: Vec<Callback> = lock(&self.idle_hooks).clone();
        for hook in hooks {
            hook();
        }
    }
    pub(crate) fn run_close_hooks(&self) {
        let hooks: Vec<Callback> = lock(&self.close_hooks).clone();
        for hook in hooks {
            hook();
        }
    }
    pub fn set_poll_interval(&self, interval: Option<Duration>) {
        let us = interval.map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
        self.poll_us.store(us, Ordering::Release);
    }
    pub fn poll_interval(&self) -> Option<Duration> {
        let us = self.poll_us.load(Ordering::Acquire);
        (us > 0).then(|| Duration::from_micros(us))
    }
    pub fn request_native_idle(&self) {
        self.native_idle.store(true, Ordering::Release);
    }
    pub fn on_idle(&self, hook: Callback) {
        lock(&self.idle_hooks).push(hook);
    }
    pub fn on_close(&self, hook: Callback) {
        lock(&self.close_hooks).push(hook);
    }
    pub fn wayland_open(&self) -> bool {
        self.wayland_open.load(Ordering::Acquire)
    }
    pub fn x11_window(&self) -> Option<u32> {
        let id = self.x11_window.load(Ordering::Acquire);
        (id != 0).then_some(id)
    }
}

/// Safe native-dialog request/cancel model matching MORF 1's `morf_native_dialog`.
pub mod dialog {
    use super::{Arc, AtomicBool, Ordering, PathBuf};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum DialogKind {
        OpenFile { multiple: bool },
        SaveFile { suggested_name: Option<String> },
        PickFolder,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DialogFilter {
        pub name: String,
        pub extensions: Vec<String>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum Parent {
        #[default]
        None,
        X11(u32),
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DialogRequest {
        pub parent: Option<Parent>,
        pub title: String,
        pub kind: DialogKind,
        pub directory: Option<PathBuf>,
        pub filters: Vec<DialogFilter>,
    }

    #[derive(Debug, Clone, Default)]
    pub struct CancelHandle(Arc<AtomicBool>);
    impl CancelHandle {
        pub fn cancel(&self) {
            self.0.store(true, Ordering::Release);
        }
        pub fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
    }

    #[derive(Debug, Default)]
    pub struct DialogService;
    impl DialogService {
        pub const fn new() -> Self {
            Self
        }
        pub fn cancel_handle(&self) -> CancelHandle {
            CancelHandle::default()
        }
    }
}

/// Tree audit compatibility shim (MORF 1's `morf::audit::{Lint, lint}`).
pub mod audit {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Lint {
        Redundant(String),
        WholeLine(String),
    }
    pub fn lint(_tree: &morf::prelude::El) -> Vec<Lint> {
        Vec::new()
    }
}

/// Polygon fillet compatibility helpers (MORF 1's `morf::geometry::{Fillet, GeometryOptions, Polygon, fillet, union}`).
pub mod geometry {
    use morf::geometry::Point as NPoint;
    use morf::prelude::Path as NPath;

    #[derive(Debug, Clone, Copy, PartialEq, Default)]
    pub struct GeometryOptions {
        pub tolerance: f64,
    }
    #[derive(Debug, Clone, Copy, PartialEq, Default)]
    pub struct Fillet {
        pub convex_radius: f64,
        pub concave_radius: f64,
    }
    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct Polygon {
        pub points: Vec<(f64, f64)>,
    }
    impl Polygon {
        pub fn new<P: Into<(f64, f64)>>(points: Vec<P>) -> Self {
            Self {
                points: points.into_iter().map(Into::into).collect(),
            }
        }
    }
    pub fn union(shapes: &[Polygon], _opts: GeometryOptions) -> Result<Polygon, String> {
        shapes
            .first()
            .cloned()
            .ok_or_else(|| "empty polygon set".into())
    }
    pub fn fillet(shape: &Polygon, spec: Fillet) -> Result<NPath, String> {
        let pts = &shape.points;
        let n = pts.len();
        if n < 3 {
            return Err("polygon needs at least 3 points".into());
        }
        let r = spec.convex_radius.max(0.0);
        let pt = |x: f64, y: f64| NPoint {
            x: x as f32,
            y: y as f32,
        };
        let mut path = NPath::new();
        for i in 0..n {
            let (prev, curr, next) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
            let (ax, ay) = (prev.0 - curr.0, prev.1 - curr.1);
            let (bx, by) = (next.0 - curr.0, next.1 - curr.1);
            let (la, lb) = (ax.hypot(ay), bx.hypot(by));
            let d = r.min(la * 0.45).min(lb * 0.45);
            let rounded = d > 1e-6 && la > 1e-6 && lb > 1e-6;
            let p0 = if rounded {
                pt(curr.0 + ax / la * d, curr.1 + ay / la * d)
            } else {
                pt(curr.0, curr.1)
            };
            if i == 0 {
                path.move_to(p0);
            } else {
                path.line_to(p0);
            }
            if rounded {
                path.quad_to(
                    pt(curr.0, curr.1),
                    pt(curr.0 + bx / lb * d, curr.1 + by / lb * d),
                );
            }
        }
        path.close();
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct CounterView {
        builds: Arc<AtomicUsize>,
        last_pointer: Arc<Mutex<Option<Point>>>,
    }

    impl View for CounterView {
        fn build(
            &mut self,
            _ui: &mut morf::prelude::Ui,
            input: &ClassicInput,
        ) -> morf::prelude::El {
            self.builds.fetch_add(1, Ordering::SeqCst);
            *lock(&self.last_pointer) = input.pointer.pos;
            morf::prelude::block(400.0, 240.0)
        }
        fn zoom(&self, window: Size) -> f64 {
            (window.width / 400.0).min(window.height / 240.0).max(0.1)
        }
    }

    #[test]
    fn compat_window_renders_frame0_and_applies_tick_resize_and_scale() {
        let builds = Arc::new(AtomicUsize::new(0));
        let last_pointer = Arc::new(Mutex::new(None));
        let requests = Arc::new(Requests::default());
        #[allow(clippy::arc_with_non_send_sync)]
        let shared = Arc::new(Mutex::new(Shared {
            ui: morf::prelude::Ui::default(),
            view: CounterView {
                builds: Arc::clone(&builds),
                last_pointer,
            },
        }));

        let mut win = open_with_native_parent(
            moose_morf::ParentWindow::Headless,
            "CompatTest",
            (400, 240),
            Some(1.0),
            shared,
            Arc::clone(&requests),
        )
        .expect("headless compat window");

        assert!(win.is_open());
        assert_eq!(
            builds.load(Ordering::SeqCst),
            1,
            "open must render frame 0 immediately"
        );
        assert_eq!(win.size().logical, LogicalSize::new(400.0, 240.0));

        requests.resize(600, 360);
        requests.scale(1.5);
        assert!(win.tick(), "tick must render after pending resize/scale");
        assert!(builds.load(Ordering::SeqCst) >= 2);
        assert_eq!(win.size().logical, LogicalSize::new(600.0, 360.0));
        assert!((win.size().scale_factor - 1.5).abs() < 1e-6);

        requests.redraw();
        let before = builds.load(Ordering::SeqCst);
        assert!(win.tick(), "tick must rebuild when redraw is requested");
        assert_eq!(builds.load(Ordering::SeqCst), before + 1);
    }
}
