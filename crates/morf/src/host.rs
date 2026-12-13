#![forbid(unsafe_code)]
//! Full host `View` trait and `Driver<V>` loop with zoom, resize, key routing, and input coalescing.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

pub type Shared<T> = Arc<Mutex<T>>;

#[inline]
pub fn lock<T>(s: &Shared<T>) -> MutexGuard<'_, T> { s.lock().unwrap_or_else(|e| e.into_inner()) }

pub trait View {
    fn build(&mut self, ui: &mut crate::Ui) -> crate::El;
    fn changed(&mut self) -> bool { false }
    fn wants_frame(&self) -> bool { false }
    fn after_frame(&mut self, _ui: &mut crate::Ui) {}
    fn cancel(&mut self, _ui: &mut crate::Ui) {}
    fn zoom(&self, _window: crate::Size) -> f64 { 1.0 }
    fn request_resize(&mut self, _width: u32, _height: u32) -> bool { false }
    fn rescaled(&mut self, _scale: f64, _logical: (u32, u32)) {}
    fn claims_key(&self, _key: &crate::Key, _mods: crate::Mods) -> bool { false }
    fn still(&self, _ui: &crate::Ui) -> bool { false }
    /// When `true`, pure `PointerMove` events skip full rebuilds unless the hovered widget,
    /// scrollbar, OS cursor, or tooltip state changes. Preserves tooltips, cursors, and hover
    /// highlights while eliminating idle intra-widget mouse-move churn.
    fn hover_only_on_target_change(&self, _ui: &crate::Ui) -> bool { false }
    fn min_size(&self) -> crate::Size { crate::Size::new(0.0, 0.0) }
}

pub struct Driver<V: View> {
    // Declared before `ui` so any retained `El` drops before `Ui::drop` clears thread-local pools.
    last_root: Option<crate::El>,
    ui: crate::Ui, view: V, size: crate::Size, scale: f64, zoom: f64,
    pending: VecDeque<crate::Input>, dirty_build: bool, dirty_layout: bool, asked_to_grow: bool,
}

impl<V: View> std::fmt::Debug for Driver<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Driver").field("size", &self.size).field("scale", &self.scale).field("zoom", &self.zoom)
            .field("dirty", &(self.dirty_build || self.dirty_layout)).finish()
    }
}

impl<V: View> Driver<V> {
    pub fn new(view: V, ui: crate::Ui, size: crate::Size, scale: f64) -> Self {
        Self { last_root: None, ui, view, size, scale, zoom: 1.0, pending: VecDeque::new(), dirty_build: true, dirty_layout: false, asked_to_grow: false }
    }

    pub fn push_input(&mut self, input: crate::Input) {
        let hover = is_pure_hover(&input);
        if hover && let Some(prev) = self.pending.back_mut() && is_pure_hover(prev) && prev.pointer.mods == input.pointer.mods {
            *prev = input;
        } else if is_pure_wheel(&input) {
            if input.pointer.down.is_empty()
                && self.pending.back().is_some_and(|prev| is_pure_hover(prev) && prev.pointer.pos == input.pointer.pos && prev.pointer.mods == input.pointer.mods)
            {
                let _ = self.pending.pop_back();
            }
            if let Some(prev) = self.pending.back_mut()
                && is_pure_wheel(prev)
                && prev.pointer.down == input.pointer.down
                && prev.pointer.mods == input.pointer.mods
            {
                prev.wheel.x += input.wheel.x;
                prev.wheel.y += input.wheel.y;
                prev.pointer.pos = input.pointer.pos;
            } else {
                self.pending.push_back(input);
            }
        } else {
            self.pending.push_back(input);
        }
        if !hover { self.dirty_build = true; }
    }

    #[inline] pub fn mark_dirty(&mut self) { self.dirty_build = true; }
    #[inline] pub fn ui_scale(&self) -> f64 { self.scale * self.zoom }
    #[inline] pub fn zoom(&self) -> f64 { self.zoom }
    #[inline] pub fn min_size(&self) -> crate::Size {
        let (vm, um) = (self.view.min_size(), self.ui.raw_min_size());
        crate::Size::new(vm.w.max(um.w), vm.h.max(um.h))
    }
    #[inline] pub fn next_blink_deadline(&self) -> Option<f64> { self.ui.next_blink_deadline() }
    /// Seconds of UI clock until the caret blink is due, so an idle loop can sleep exactly that long.
    #[inline] #[must_use] pub fn blink_wait_s(&self) -> Option<f64> { self.ui.next_blink_deadline().map(|dl| (dl - self.ui.clock_s()).max(0.0)) }
    /// Whether the next [`Self::advance`] would render without new input: a dirty tree, an animation, view request, or queued input.
    #[inline] #[must_use] pub fn wants_frame(&self) -> bool { self.dirty_build || self.dirty_layout || !self.pending.is_empty() || self.view.wants_frame() }
    /// Whether any queued input is a discrete event (click, release, key, files) rather than a continuous hover, drag, or wheel stream.
    #[inline] #[must_use] pub fn has_discrete_input(&self) -> bool { self.pending.iter().any(|i| !is_pure_hover(i) && !is_pure_drag(i) && !is_pure_wheel(i)) }
    /// Whether the editor keeps a key: the focused field's keys, the keys a keyboard-focused element acts on
    /// (Tab, Enter, arrows…), and the view's shortcuts. One rule with [`Self::key_claims`].
    pub fn claims_key(&self, key: &crate::Key, mods: crate::Mods) -> bool {
        let (native, text) = native_key(*key);
        self.focus_claims().claims(native, &text, native_mods(mods)) || self.view.claims_key(key, mods)
    }
    fn focus_claims(&self) -> morf_os::KeyClaims {
        let field = match (self.ui.focus_is_text(), self.ui.focus_is_numeric()) {
            (false, _) => morf_os::FieldClaim::None,
            (true, false) => morf_os::FieldClaim::Text,
            (true, true) => morf_os::FieldClaim::Numeric,
        };
        morf_os::KeyClaims { field, navigation: self.ui.has_visible_focus(), shortcuts: Vec::new() }
    }
    /// The keys the editor keeps, for the native window to apply as each key arrives. The view's
    /// [`View::claims_key`] is asked for every named key and printable ASCII character under every modifier set.
    #[must_use]
    pub fn key_claims(&self) -> morf_os::KeyClaims {
        use crate::Key;
        const NAMED: [Key; 12] = [Key::Space, Key::Enter, Key::Escape, Key::Backspace, Key::Delete, Key::Tab, Key::Home, Key::End, Key::Left, Key::Right, Key::Up, Key::Down];
        let mut claims = self.focus_claims();
        let keys = NAMED.into_iter().chain(('!'..='~').map(Key::Char));
        for key in keys {
            for bits in 0u8..16 {
                let mods = crate::Mods { shift: bits & 1 != 0, ctrl: bits & 2 != 0, alt: bits & 4 != 0, meta: bits & 8 != 0 };
                if self.view.claims_key(&key, mods) { claims.shortcuts.push((native_key(key).0, native_mods(mods))); }
            }
        }
        claims
    }
    /// Whether the view itself claims any shortcut/navigation key (used by hosts to retain OS keyboard focus on click).
    #[must_use]
    pub fn view_claims_any_key(&self) -> bool {
        use crate::{Key, Mods};
        const NAMED: [Key; 12] = [Key::Space, Key::Enter, Key::Escape, Key::Backspace, Key::Delete, Key::Tab, Key::Home, Key::End, Key::Left, Key::Right, Key::Up, Key::Down];
        const MODS: [Mods; 3] = [
            Mods { shift: false, ctrl: false, alt: false, meta: false },
            Mods { shift: false, ctrl: true, alt: false, meta: false },
            Mods { shift: false, ctrl: false, alt: false, meta: true },
        ];
        MODS.iter().any(|&m| NAMED.iter().any(|k| self.view.claims_key(k, m)) || ('a'..='z').any(|c| self.view.claims_key(&Key::Char(c), m)))
    }
    pub fn cancel(&mut self) {
        if let Some(old) = self.last_root.take() { crate::dsl::recycle_el(old); }
        self.ui.clear_sized_cache();
        self.dirty_build = true;
        self.view.cancel(&mut self.ui);
        self.ui.cancel();
    }

    pub fn resize(&mut self, w: f32, h: f32, scale: f64) {
        let old_scale = self.scale;
        let scale_changed = (scale - old_scale).abs() > 1e-6;
        (self.size, self.scale) = (crate::Size::new(w, h), scale);
        if scale_changed {
            self.dirty_build = true;
            self.ui.rescale_pointer(old_scale, scale);
            self.view.rescaled(scale, (w.round().max(0.0) as u32, h.round().max(0.0) as u32));
        } else {
            self.dirty_layout = true;
        }
    }

    pub fn advance(&mut self, dt: f64) -> Option<crate::Frame<'_>> {
        let z = self.view.zoom(self.size);
        if z.is_finite() && z > 0.0 && (z - self.zoom).abs() > 1e-9 { (self.zoom, self.dirty_build) = (z, true); }
        let (changed, wants) = (self.view.changed(), self.view.wants_frame());
        let blink_due = self.ui.next_blink_deadline().is_some_and(|dl| self.ui.clock_s() + dt >= dl);
        let any_dirty = self.dirty_build || self.dirty_layout;
        if !any_dirty && !changed && !wants && !blink_due && self.pending.is_empty() { return None; }
        if !any_dirty && !changed && !wants && !blink_due && self.pending.iter().all(is_pure_hover) {
            let scaled_pos = self.pending.back().and_then(|i| {
                i.pointer.pos.map(|p| {
                    if (self.zoom - 1.0).abs() > 1e-9 {
                        let inv = (1.0 / self.zoom) as f32;
                        crate::Vec2::new(p.x * inv, p.y * inv)
                    } else {
                        p
                    }
                })
            });
            let skip_still = self.view.still(&self.ui) && !self.ui.scrollbar_hover_would_change(scaled_pos);
            let skip_hover = !skip_still
                && self.view.hover_only_on_target_change(&self.ui)
                && !self.ui.hover_target_would_change(scaled_pos);
            if skip_still || skip_hover {
                self.pending.clear();
                return None;
            }
        }

        let logical = crate::Size::new((f64::from(self.size.w) / self.zoom) as f32, (f64::from(self.size.h) / self.zoom) as f32);
        let min = self.min_size();
        let layout_size = crate::Size::new(logical.w.max(min.w), logical.h.max(min.h));
        let mut hover_shifted = false;
        let can_reuse = !self.dirty_build && !changed && !wants && !blink_due && self.pending.is_empty()
            && !self.ui.layout_read_global() && !self.ui.is_animating() && self.last_root.is_some();
        let reuse_root = can_reuse && self.last_root.as_ref().is_some_and(|r| self.ui.retained_layout_reads_unchanged(r, layout_size));
        if reuse_root {
            let input = crate::Input::from(crate::PointerInput { pos: self.ui.last_pointer(), down: self.ui.last_buttons(), ..crate::PointerInput::default() });
            let mut root = self.last_root.take().expect("checked is_some");
            self.ui.begin_frame(input, layout_size, dt);
            self.ui.finish_layout_and_paint_retained(&mut root, true);
            if logical.w < layout_size.w || logical.h < layout_size.h { self.ui.clip_scene_to(crate::Rect { x: 0.0, y: 0.0, w: logical.w, h: logical.h }); }
            self.last_root = Some(root);
            hover_shifted = self.ui.hover_changed_at_last_pointer();
            self.view.after_frame(&mut self.ui);
        } else {
            if let Some(old) = self.last_root.take() { crate::dsl::recycle_el(old); }
            self.ui.clear_sized_cache();
            if self.pending.is_empty() {
                let input = crate::Input::from(crate::PointerInput { pos: self.ui.last_pointer(), down: self.ui.last_buttons(), ..crate::PointerInput::default() });
                self.run_one(input, layout_size, logical, dt, true);
            } else {
                let (mut all_edits, mut last_clip, mut last_drag, z) = (Vec::new(), None, None, self.zoom as f32);
                while let Some(mut input) = self.pending.pop_front() {
                    if is_pure_drag(&input) {
                        while let Some(next) = self.pending.front() && is_pure_drag(next) && next.pointer.down == input.pointer.down && next.pointer.mods == input.pointer.mods {
                            let next = self.pending.pop_front().expect("checked front");
                            if let Some(p) = input.pointer.pos { input.trail.push(p); }
                            input.pointer = next.pointer;
                        }
                    }
                    if self.zoom != 1.0 {
                        if let Some(p) = &mut input.pointer.pos { *p = crate::Vec2::new(p.x / z, p.y / z); }
                        for p in &mut input.trail { *p = crate::Vec2::new(p.x / z, p.y / z); }
                    }
                    let is_last = self.pending.is_empty();
                    let step_dt = if is_last { dt } else { 0.0 };
                    self.run_one(input, layout_size, logical, step_dt, is_last);
                    all_edits.extend(self.ui.edits().iter().cloned());
                    if let Some(c) = self.ui.take_frame_clipboard() { last_clip = Some(c); }
                    if let Some(d) = self.ui.take_frame_file_drag() { last_drag = Some(d); }
                }
                self.ui.restore_batch_outputs(all_edits, last_clip, last_drag);
            }
        }

        if !std::mem::replace(&mut self.asked_to_grow, true) {
            let floor = self.min_size();
            let (fw, fh) = (f64::from(floor.w) * self.zoom, f64::from(floor.h) * self.zoom);
            if f64::from(self.size.w) + 0.5 < fw || f64::from(self.size.h) + 0.5 < fh {
                self.view.request_resize(fw.max(f64::from(self.size.w)).ceil() as u32, fh.max(f64::from(self.size.h)).ceil() as u32);
            }
        }

        self.dirty_build = hover_shifted || self.ui.is_animating() || self.ui.scroll_clamped() || self.view.wants_frame() || !self.pending.is_empty();
        self.dirty_layout = false;
        Some(self.ui.current_frame())
    }

    fn run_one(&mut self, input: crate::Input, layout_size: crate::Size, viewport: crate::Size, dt: f64, keep: bool) {
        self.ui.begin_frame(input, layout_size, dt);
        self.ui.reset_layout_read();
        let mut root = self.view.build(&mut self.ui);
        if keep && !self.ui.layout_read_global() {
            self.ui.finish_layout_and_paint_retained(&mut root, false);
            self.last_root = Some(root);
        } else {
            self.ui.finish_layout_and_paint(root);
        }
        if viewport.w < layout_size.w || viewport.h < layout_size.h { self.ui.clip_scene_to(crate::Rect { x: 0.0, y: 0.0, w: viewport.w, h: viewport.h }); }
        self.view.after_frame(&mut self.ui);
    }

    #[inline] pub fn ui(&self) -> &crate::Ui { &self.ui }
    #[inline] pub fn ui_mut(&mut self) -> &mut crate::Ui { &mut self.ui }
    #[inline] pub fn view(&self) -> &V { &self.view }
    #[inline] pub fn view_mut(&mut self) -> &mut V { &mut self.view }
}

#[inline]
fn is_pure_hover(i: &crate::Input) -> bool {
    i.pointer.down.is_empty() && i.pointer.pressed.is_none() && i.pointer.released.is_none()
        && i.wheel == crate::Vec2::ZERO && i.keys.is_empty() && i.keys_up.is_empty()
        && i.text.is_empty() && i.paste.is_none() && i.ime.is_empty() && i.files.is_none() && i.outbound_drags.is_empty()
}

#[inline]
fn is_pure_drag(i: &crate::Input) -> bool {
    !i.pointer.down.is_empty() && i.pointer.pressed.is_none() && i.pointer.released.is_none()
        && i.wheel == crate::Vec2::ZERO && i.keys.is_empty() && i.keys_up.is_empty()
        && i.text.is_empty() && i.paste.is_none() && i.ime.is_empty() && i.files.is_none() && i.outbound_drags.is_empty()
}

#[inline]
fn is_pure_wheel(i: &crate::Input) -> bool {
    i.pointer.pressed.is_none() && i.pointer.released.is_none()
        && (i.wheel.x != 0.0 || i.wheel.y != 0.0)
        && i.keys.is_empty() && i.keys_up.is_empty()
        && i.text.is_empty() && i.paste.is_none() && i.ime.is_empty() && i.files.is_none() && i.outbound_drags.is_empty()
}

/// A MORF key as the native window reports it, with the text it types.
fn native_key(key: crate::Key) -> (morf_os::NativeKey, String) {
    use crate::Key as K;
    use morf_os::NativeKey as N;
    match key {
        K::Space => (N::Space, " ".into()), K::Enter => (N::Enter, String::new()), K::Escape => (N::Escape, String::new()),
        K::Backspace => (N::Backspace, String::new()), K::Delete => (N::Delete, String::new()), K::Tab => (N::Tab, String::new()),
        K::Home => (N::Home, String::new()), K::End => (N::End, String::new()), K::Left => (N::Left, String::new()),
        K::Right => (N::Right, String::new()), K::Up => (N::Up, String::new()), K::Down => (N::Down, String::new()),
        K::Char(c) => (N::Char(c), c.to_string()),
    }
}

const fn native_mods(m: crate::Mods) -> morf_os::NativeMods { morf_os::NativeMods { shift: m.shift, ctrl: m.ctrl, alt: m.alt, meta: m.meta } }
