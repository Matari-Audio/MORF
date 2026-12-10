//! `morf-web`: runs any [`morf::host::View`] in a browser.
//!
//! [`WebHost`] drives the view's [`Driver`] exactly as `moose-morf`'s native editor does and
//! CPU-rasterizes into an RGBA8 [`Pixmap`] that the page blits with `putImageData`, only over
//! the frame's physical damage rects. An untouched view renders nothing (0 Hz idle).
//! [`export_wasm_host!`] emits the zero-dependency `extern "C"` ABI for one view type, so a
//! plugin's web crate is one macro call; `web/index.html` is the matching page.

use std::cell::RefCell;

use morf::host::{Driver, View};
use morf::prelude::Cursor;
use morf::renderer::{Pixmap, SoftwareRenderer};
use morf::{Button, InputState, Key, Look, Mods, Size, Ui, Vec2};

/// What one [`WebHost::tick`] did: `rendered` means new pixels sit in [`WebHost::dirty_rects`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebFrame {
    pub rendered: bool,
    pub animating: bool,
}

fn clamp_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        1.0
    }
}
fn physical(logical: u32, scale: f64) -> u32 {
    (f64::from(logical) * scale).round().max(1.0) as u32
}

/// One view in a browser canvas. Pointer coordinates are CSS pixels (logical, unzoomed); the
/// driver applies the view's zoom, and the pixmap is CSS size times `devicePixelRatio`.
#[derive(Debug)]
pub struct WebHost<V: View> {
    driver: Driver<V>,
    renderer: SoftwareRenderer,
    pixmap: Pixmap,
    size: (u32, u32),
    scale: f64,
    input: InputState,
    cursor: Cursor,
    clipboard: Option<String>,
    dirty: Vec<[u32; 4]>,
}

impl<V: View> WebHost<V> {
    #[must_use]
    pub fn new(view: V, width: u32, height: u32, scale: f64) -> Self {
        let (w, h, scale) = (width.max(1), height.max(1), clamp_scale(scale));
        let (pw, ph) = (physical(w, scale), physical(h, scale));
        Self {
            driver: Driver::new(
                view,
                Ui::new(Look::StudioDark),
                Size::new(w as f32, h as f32),
                scale,
            ),
            renderer: SoftwareRenderer::new(pw, ph),
            pixmap: Pixmap::new(pw, ph),
            size: (w, h),
            scale,
            input: InputState::default(),
            cursor: Cursor::Default,
            clipboard: None,
            dirty: Vec::new(),
        }
    }

    /// The canvas changed CSS size or `devicePixelRatio`.
    pub fn resize(&mut self, width: u32, height: u32, scale: f64) {
        let (w, h, scale) = (width.max(1), height.max(1), clamp_scale(scale));
        if (w, h) == self.size && (scale - self.scale).abs() < 1e-9 {
            return;
        }
        (self.size, self.scale) = ((w, h), scale);
        self.driver.resize(w as f32, h as f32, scale);
        let (pw, ph) = (physical(w, scale), physical(h, scale));
        self.renderer.resize(pw, ph);
        self.pixmap = Pixmap::new(pw, ph);
    }

    pub fn pointer_move(&mut self, x: f32, y: f32, mods: Mods) {
        self.driver.push_input(self.input.moved(Vec2::new(x, y), mods));
    }
    pub fn pointer_button(&mut self, button: Button, down: bool, x: f32, y: f32, mods: Mods) {
        self.driver.push_input(self.input.button(button, down, Vec2::new(x, y), mods));
    }
    pub fn pointer_leave(&mut self) {
        self.driver.push_input(self.input.left());
    }
    pub fn wheel(&mut self, dx: f32, dy: f32, mods: Mods) {
        self.driver.push_input(self.input.wheel(Vec2::new(dx, dy), mods));
    }
    /// A key press; a character without Ctrl/Cmd also types its text.
    pub fn key(&mut self, key: Key, mods: Mods) {
        let text = match key {
            Key::Char(c) => c.to_string(),
            Key::Space => " ".into(),
            _ => String::new(),
        };
        self.driver.push_input(self.input.key(Some(key), text, mods, None));
    }
    /// The browser `paste` event's text.
    pub fn paste(&mut self, text: String) {
        self.driver.push_input(self.input.paste(text));
    }

    /// Advances the view by `dt_s` and rasterizes only when the driver produced a frame.
    pub fn tick(&mut self, dt_s: f64) -> WebFrame {
        self.dirty.clear();
        let Some(frame) = self.driver.advance(dt_s) else {
            return WebFrame::default();
        };
        let (animating, cursor) = (frame.animating, frame.cursor);
        if let Some(c) = frame.clipboard {
            self.clipboard = Some(c);
        }
        self.cursor = cursor;
        let eff = self.driver.ui_scale() as f32;
        self.renderer
            .render_scene_scaled(self.driver.ui().scene(), eff, &mut self.pixmap);
        let (pw, ph) = (self.pixmap.width(), self.pixmap.height());
        self.dirty.extend(self.renderer.damage_px(pw, ph));
        WebFrame {
            rendered: !self.dirty.is_empty(),
            animating,
        }
    }

    /// RGBA8 pixels, row-major at [`Self::physical_size`].
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        self.pixmap.data()
    }
    #[must_use]
    pub fn physical_size(&self) -> (u32, u32) {
        (self.pixmap.width(), self.pixmap.height())
    }
    /// Physical `[x, y, w, h]` rects the last [`Self::tick`] repainted.
    #[must_use]
    pub fn dirty_rects(&self) -> &[[u32; 4]] {
        &self.dirty
    }
    #[must_use]
    pub const fn cursor(&self) -> Cursor {
        self.cursor
    }
    /// Text the view copied this frame, for `navigator.clipboard.writeText`.
    pub fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard.take()
    }
    #[must_use]
    pub const fn driver(&self) -> &Driver<V> {
        &self.driver
    }
    pub fn driver_mut(&mut self) -> &mut Driver<V> {
        &mut self.driver
    }
    #[must_use]
    pub fn view(&self) -> &V {
        self.driver.view()
    }
    pub fn view_mut(&mut self) -> &mut V {
        self.driver.view_mut()
    }
}

/// ABI key code: `1..=11` name Enter, Escape, Backspace, Delete, Tab, Home, End, Left, Right, Up, Down; `>= 32` is a char.
#[must_use]
pub fn key_from_code(code: u32) -> Option<Key> {
    const NAMED: [Key; 11] = [
        Key::Enter,
        Key::Escape,
        Key::Backspace,
        Key::Delete,
        Key::Tab,
        Key::Home,
        Key::End,
        Key::Left,
        Key::Right,
        Key::Up,
        Key::Down,
    ];
    match code {
        1..=11 => Some(NAMED[code as usize - 1]),
        32 => Some(Key::Space),
        33.. => char::from_u32(code).map(Key::Char),
        _ => None,
    }
}
/// ABI modifier bits: 1 Shift, 2 Ctrl, 4 Alt, 8 Meta.
#[must_use]
pub const fn mods_from_bits(b: u32) -> Mods {
    Mods {
        shift: b & 1 != 0,
        ctrl: b & 2 != 0,
        alt: b & 4 != 0,
        meta: b & 8 != 0,
    }
}
/// ABI button: 0 primary, 1 middle, 2 secondary (DOM `PointerEvent.button`).
#[must_use]
pub const fn button_from_dom(b: u32) -> Button {
    match b {
        1 => Button::Middle,
        2 => Button::Secondary,
        _ => Button::Primary,
    }
}

/// The per-thread slot behind [`export_wasm_host!`]: the host plus the text scratch buffer
/// that carries paste/clipboard strings across the ABI. Browser main thread only.
#[derive(Debug)]
pub struct WasmSlot<V: View> {
    host: RefCell<Option<WebHost<V>>>,
    text: RefCell<Vec<u8>>,
}

impl<V: View> Default for WasmSlot<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: View> WasmSlot<V> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            host: RefCell::new(None),
            text: RefCell::new(Vec::new()),
        }
    }
    pub fn init(&self, view: V, w: f32, h: f32, scale: f32) {
        *self.host.borrow_mut() = Some(WebHost::new(
            view,
            w.round().max(1.0) as u32,
            h.round().max(1.0) as u32,
            f64::from(scale),
        ));
    }
    /// Runs `f` on the host; `None` before `init`. Plugins use this for session and audio state.
    pub fn with_host_mut<R>(&self, f: impl FnOnce(&mut WebHost<V>) -> R) -> Option<R> {
        self.host.borrow_mut().as_mut().map(f)
    }
    /// Sizes the text buffer to `len` bytes for JS to write into and returns its address.
    pub fn text_buf(&self, len: usize) -> *mut u8 {
        let mut t = self.text.borrow_mut();
        t.resize(len, 0);
        t.as_mut_ptr()
    }
    #[must_use]
    pub fn text_ptr(&self) -> *const u8 {
        self.text.borrow().as_ptr()
    }
    /// Pastes the first `len` bytes of the text buffer (lossy UTF-8).
    pub fn paste(&self, len: usize) {
        let s = {
            let t = self.text.borrow();
            String::from_utf8_lossy(&t[..len.min(t.len())]).into_owned()
        };
        self.with_host_mut(|h| h.paste(s));
    }
    /// Moves pending copied text into the text buffer; returns its byte length (0 when none).
    pub fn clipboard(&self) -> usize {
        let Some(s) = self.with_host_mut(WebHost::take_clipboard).flatten() else {
            return 0;
        };
        let mut t = self.text.borrow_mut();
        t.clear();
        t.extend_from_slice(s.as_bytes());
        t.len()
    }
    /// Bit 0: rendered; bit 1: animating (keep requesting frames).
    pub fn tick(&self, dt_s: f64) -> u32 {
        self.with_host_mut(|h| {
            let f = h.tick(dt_s);
            u32::from(f.rendered) | (u32::from(f.animating) << 1)
        })
        .unwrap_or(0)
    }
    #[must_use]
    pub fn pixels_ptr(&self) -> *const u8 {
        self.host
            .borrow()
            .as_ref()
            .map_or(std::ptr::null(), |h| h.pixels().as_ptr())
    }
    #[must_use]
    pub fn physical_size(&self) -> (u32, u32) {
        self.host
            .borrow()
            .as_ref()
            .map_or((0, 0), WebHost::physical_size)
    }
    #[must_use]
    pub fn dirty_ptr(&self) -> *const u32 {
        self.host
            .borrow()
            .as_ref()
            .map_or(std::ptr::null(), |h| h.dirty_rects().as_ptr().cast())
    }
    #[must_use]
    pub fn dirty_count(&self) -> u32 {
        self.host
            .borrow()
            .as_ref()
            .map_or(0, |h| h.dirty_rects().len() as u32)
    }
    /// [`Cursor`] discriminant: Default, Pointer, Text, Grab, Grabbing, EwResize, NsResize, NwseResize, NeswResize, Crosshair, Move, NotAllowed.
    #[must_use]
    pub fn cursor(&self) -> u32 {
        self.host.borrow().as_ref().map_or(0, |h| h.cursor() as u32)
    }
}

/// Emits the browser ABI (`morf_init`, `morf_tick`, pointer/key/wheel/paste entry points and
/// pixel/damage accessors) for `$view`, built by `$make: fn() -> $view`, plus a
/// `with_host_mut` for the plugin's own exports. Invoke once in a `cdylib` crate.
#[macro_export]
macro_rules! export_wasm_host {
    ($view:ty, $make:expr) => {
        ::std::thread_local! { static MORF_WEB_SLOT: $crate::WasmSlot<$view> = const { $crate::WasmSlot::new() }; }
        /// Runs `f` on the live [`$crate::WebHost`]; `None` before `morf_init`.
        pub fn with_host_mut<R>(f: impl FnOnce(&mut $crate::WebHost<$view>) -> R) -> Option<R> { MORF_WEB_SLOT.with(|s| s.with_host_mut(f)) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_init(w: f32, h: f32, scale: f32) { let make: fn() -> $view = $make; MORF_WEB_SLOT.with(|s| s.init(make(), w, h, scale)); }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_resize(w: f32, h: f32, scale: f32) { with_host_mut(|h_| h_.resize(w.round().max(1.0) as u32, h.round().max(1.0) as u32, f64::from(scale))); }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_pointer_move(x: f32, y: f32, mods: u32) { with_host_mut(|h| h.pointer_move(x, y, $crate::mods_from_bits(mods))); }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_pointer_button(button: u32, down: u32, x: f32, y: f32, mods: u32) { with_host_mut(|h| h.pointer_button($crate::button_from_dom(button), down != 0, x, y, $crate::mods_from_bits(mods))); }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_pointer_leave() { with_host_mut(|h| h.pointer_leave()); }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_wheel(dx: f32, dy: f32, mods: u32) { with_host_mut(|h| h.wheel(dx, dy, $crate::mods_from_bits(mods))); }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_key(code: u32, mods: u32) { if let Some(k) = $crate::key_from_code(code) { with_host_mut(|h| h.key(k, $crate::mods_from_bits(mods))); } }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_text_buf(len: usize) -> *mut u8 { MORF_WEB_SLOT.with(|s| s.text_buf(len)) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_text_ptr() -> *const u8 { MORF_WEB_SLOT.with(|s| s.text_ptr()) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_paste(len: usize) { MORF_WEB_SLOT.with(|s| s.paste(len)); }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_clipboard() -> usize { MORF_WEB_SLOT.with(|s| s.clipboard()) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_tick(dt_s: f64) -> u32 { MORF_WEB_SLOT.with(|s| s.tick(dt_s)) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_pixels_ptr() -> *const u8 { MORF_WEB_SLOT.with(|s| s.pixels_ptr()) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_width() -> u32 { MORF_WEB_SLOT.with(|s| s.physical_size().0) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_height() -> u32 { MORF_WEB_SLOT.with(|s| s.physical_size().1) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_dirty_ptr() -> *const u32 { MORF_WEB_SLOT.with(|s| s.dirty_ptr()) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_dirty_count() -> u32 { MORF_WEB_SLOT.with(|s| s.dirty_count()) }
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn morf_cursor() -> u32 { MORF_WEB_SLOT.with(|s| s.cursor()) }
    };
}

/// The page's built-in demo, so `web/index.html` runs as shipped (`cargo build -p morf-web --target wasm32-unknown-unknown --release`).
#[cfg(target_arch = "wasm32")]
pub mod demo {
    use morf::prelude::{IntoEl, button, col, text};
    #[derive(Debug, Default)]
    pub struct Demo {
        clicks: u32,
    }
    impl morf::host::View for Demo {
        fn build(&mut self, ui: &mut morf::Ui) -> morf::El {
            let b = button(ui, "count", "Count");
            if b.changed {
                self.clicks += 1;
            }
            col([
                text(format!("MORF web host: {} clicks", self.clicks)),
                b.el.w(120.0).h(36.0).into_el(),
            ])
            .pad(16.0)
        }
    }
    crate::export_wasm_host!(Demo, Demo::default);
}
