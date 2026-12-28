//! Headless bench for kit component tests: a `Ui` stepped a frame at a time, rendered at any
//! scale, and a [`Recorder`] value that logs every gesture call as an independent oracle.

use std::any::TypeId;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use morf::InputState;
use morf::prelude::{
    Button, Buttons, El, Input, Key, KeyPress, Mods, PointerInput, Rect, Size, Ui, Vec2,
};
use morf::raw::{Pixmap, SoftwareRenderer};

use crate::value::{BindingKey, Value};

/// One `Ui` at a fixed logical size.
#[derive(Debug)]
pub struct Bench {
    pub ui: Ui,
    pub size: (f32, f32),
    pub clipboard: Option<String>,
    pub clipboard_requested: bool,
}

impl Bench {
    #[must_use]
    pub fn new(size: (f32, f32)) -> Self {
        Self {
            ui: Ui::default(),
            size,
            clipboard: None,
            clipboard_requested: false,
        }
    }

    /// One frame: input, then `build`'s tree laid out and painted. Keeps the frame's clipboard
    /// output in [`Bench::clipboard`] and on-demand read request in [`Bench::clipboard_requested`].
    pub fn frame(&mut self, input: Input, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.ui
            .begin_frame(input, Size::new(self.size.0, self.size.1), 1.0 / 60.0);
        let root = build(&mut self.ui);
        let out = self.ui.end_frame(root);
        self.clipboard = out.clipboard;
        self.clipboard_requested = out.request_clipboard;
        crate::behavior::prune_orphans(&mut self.ui);
    }

    /// The last frame rendered at `scale` (physical pixels, RGBA).
    #[must_use]
    pub fn render(&mut self, scale: f32) -> Pixmap {
        let (w, h) = (
            (self.size.0 * scale).round() as u32,
            (self.size.1 * scale).round() as u32,
        );
        let mut px = Pixmap::new(w, h);
        SoftwareRenderer::new(w, h).render_scene_scaled(self.ui.scene(), scale, &mut px);
        px
    }

    /// `id`'s laid-out rect; panics naming it when missing.
    #[must_use]
    pub fn rect(&self, id: &str) -> Rect {
        self.ui
            .rect(id)
            .unwrap_or_else(|| panic!("{id} is laid out"))
    }

    fn pointer(
        &mut self,
        at: Vec2,
        down: bool,
        pressed: Option<Button>,
        released: Option<Button>,
        shift: bool,
        build: &mut dyn FnMut(&mut Ui) -> El,
    ) {
        let mods = Mods {
            shift,
            ..Mods::default()
        };
        self.frame(
            PointerInput {
                pos: Some(at),
                down: Buttons {
                    primary: down,
                    ..Buttons::default()
                },
                pressed,
                released,
                mods,
            }
            .into(),
            build,
        );
    }
    pub fn hover(&mut self, at: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.pointer(at, false, None, None, false, build);
    }
    pub fn press(&mut self, at: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.pointer(at, true, Some(Button::Primary), None, false, build);
    }
    pub fn move_held(&mut self, at: Vec2, shift: bool, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.pointer(at, true, None, None, shift, build);
    }
    pub fn release(&mut self, at: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.pointer(at, false, None, Some(Button::Primary), false, build);
    }
    /// Hover, press and release at `at`.
    pub fn click(&mut self, at: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.hover(at, build);
        self.press(at, build);
        self.release(at, build);
    }
    pub fn key(&mut self, key: Key, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.frame(
            Input {
                keys: vec![KeyPress {
                    key,
                    mods: Mods::default(),
                }],
                ..Input::default()
            },
            build,
        );
    }
}

/// The centre of `r`.
#[must_use]
pub fn centre(r: Rect) -> Vec2 {
    Vec2::new(r.x + r.w / 2.0, r.y + r.h / 2.0)
}

/// The RGBA of physical pixel `(x, y)`.
#[must_use]
pub fn pixel(px: &Pixmap, x: f32, y: f32) -> [u8; 4] {
    px.pixel(x.max(0.0) as u32, y.max(0.0) as u32)
}

/// A bench driven the way a host drives it: one `Input` per event, buttons and modifiers carried.
#[derive(Debug)]
pub struct Host {
    pub bench: Bench,
    pub input: InputState,
}

impl Host {
    pub fn new(build: &mut dyn FnMut(&mut Ui) -> El) -> Self {
        Self::sized((400.0, 300.0), build)
    }
    /// A window of `size`, with its first frame built.
    pub fn sized(size: (f32, f32), build: &mut dyn FnMut(&mut Ui) -> El) -> Self {
        let mut h = Self {
            bench: Bench::new(size),
            input: InputState::default(),
        };
        h.bench.frame(Input::default(), build);
        h
    }
    pub fn send(
        &mut self,
        event: impl FnOnce(&mut InputState) -> Input,
        build: &mut dyn FnMut(&mut Ui) -> El,
    ) {
        let input = event(&mut self.input);
        self.bench.frame(input, build);
    }
    pub fn go(&mut self, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.send(|i| i.moved(p, i.mods), build);
    }
    pub fn button(&mut self, b: Button, down: bool, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.send(|i| i.button(b, down, p, i.mods), build);
    }
    pub fn press(&mut self, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.go(p, build);
        self.button(Button::Primary, true, p, build);
    }
    pub fn release(&mut self, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.button(Button::Primary, false, p, build);
    }
    pub fn click(&mut self, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.press(p, build);
        self.release(p, build);
    }
    pub fn key(&mut self, key: Key, text: &str, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.send(|i| i.key(Some(key), text.to_owned(), i.mods, None), build);
    }
    pub fn centre(&self, id: &str) -> Vec2 {
        centre(self.bench.rect(id))
    }
    /// Two clicks on `id`, quick enough to be one double click.
    pub fn double_click(&mut self, id: &str, build: &mut dyn FnMut(&mut Ui) -> El) {
        let p = self.centre(id);
        self.click(p, build);
        self.click(p, build);
    }
    /// Text as the keyboard sends it: one press per character.
    pub fn type_text(&mut self, text: &str, build: &mut dyn FnMut(&mut Ui) -> El) {
        for ch in text.chars() {
            self.key(Key::Char(ch), &ch.to_string(), build);
        }
    }
    /// Frames with the pointer at rest, for `seconds`.
    pub fn wait(&mut self, seconds: f64, build: &mut dyn FnMut(&mut Ui) -> El) {
        let until = self.bench.ui.clock_s() + seconds;
        while self.bench.ui.clock_s() < until {
            match self.bench.ui.last_pointer() {
                Some(at) => self.go(at, build),
                None => self.bench.frame(Input::default(), build),
            }
        }
    }
}

/// One gesture call a [`Recorder`] saw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Call {
    Begin,
    Set(f64),
    End,
}

static NEXT_RECORDER_STORE_ID: AtomicU64 = AtomicU64::new(1);

/// A value that only records: the oracle for gesture brackets.
#[derive(Debug, Clone)]
pub struct Recorder {
    pub id: morf::Id,
    pub norm: f64,
    pub default: f64,
    pub steps: usize,
    pub calls: Vec<Call>,
    store_id: u64,
    /// Terminal calls recorded by orphan pruning/teardown when this control unmounted mid-drag.
    orphan_calls: Arc<Mutex<Vec<Call>>>,
}

impl PartialEq for Recorder {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.norm == other.norm
            && self.default == other.default
            && self.steps == other.steps
            && self.all_calls() == other.all_calls()
    }
}

impl Recorder {
    #[must_use]
    pub fn new(id: &str, norm: f64) -> Self {
        Self {
            id: morf::Id::of(id),
            norm,
            default: 0.5,
            steps: 0,
            calls: Vec::new(),
            store_id: NEXT_RECORDER_STORE_ID.fetch_add(1, Ordering::Relaxed),
            orphan_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
    /// Flushes any terminal calls emitted by orphan pruning/teardown into [`Self::calls`].
    pub fn sync(&mut self) {
        let mut pending = self.orphan_calls.lock().expect("lock poisoned");
        if !pending.is_empty() {
            self.calls.append(&mut pending);
        }
    }
    /// Snapshot of all recorded calls, including any terminal calls emitted after unmount.
    #[must_use]
    pub fn all_calls(&self) -> Vec<Call> {
        let pending = self.orphan_calls.lock().expect("lock poisoned");
        let mut out = Vec::with_capacity(self.calls.len() + pending.len());
        out.extend_from_slice(&self.calls);
        out.extend_from_slice(&pending);
        out
    }
    /// Calls of one kind.
    #[must_use]
    pub fn count(&self, want: fn(&Call) -> bool) -> usize {
        let pending = self.orphan_calls.lock().expect("lock poisoned");
        self.calls
            .iter()
            .chain(pending.iter())
            .filter(|c| want(c))
            .count()
    }
    /// Every `Set` lies inside a `Begin … End` bracket, and brackets never nest or stay open.
    #[must_use]
    pub fn bracketed(&self) -> bool {
        let pending = self.orphan_calls.lock().expect("lock poisoned");
        let mut open = false;
        for c in self.calls.iter().chain(pending.iter()) {
            match c {
                Call::Begin if open => return false,
                Call::Begin => open = true,
                Call::Set(_) if !open => return false,
                Call::End if !open => return false,
                Call::End => open = false,
                Call::Set(_) => {}
            }
        }
        !open
    }
}

impl Value for Recorder {
    fn id(&self) -> String {
        self.id.into()
    }
    fn name(&self) -> String {
        self.id.into()
    }
    fn hit_id(&self) -> morf::Id {
        self.id
    }
    fn label(&self) -> std::borrow::Cow<'static, str> {
        self.id.as_str().into()
    }
    fn norm(&self) -> f64 {
        self.norm
    }
    fn default_norm(&self) -> f64 {
        self.default
    }
    fn steps(&self) -> usize {
        self.steps
    }
    fn text(&self) -> String {
        format!("{:.2}", self.norm)
    }
    fn begin(&mut self) {
        self.sync();
        self.calls.push(Call::Begin);
    }
    fn set(&mut self, norm: f64) {
        self.sync();
        self.norm = norm;
        self.calls.push(Call::Set(norm));
    }
    fn end(&mut self) {
        self.sync();
        self.calls.push(Call::End);
    }
    fn binding_key(&self) -> Option<BindingKey> {
        Some(BindingKey {
            kind: TypeId::of::<Self>(),
            store: self.store_id,
            item: 0,
        })
    }
    fn orphan_closer(&self) -> Option<Box<dyn FnOnce()>> {
        let log = Arc::clone(&self.orphan_calls);
        Some(Box::new(move || {
            log.lock().expect("lock poisoned").push(Call::End);
        }))
    }
}
