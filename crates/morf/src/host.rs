#![forbid(unsafe_code)]
//! Full host `View` trait and `Driver<V>` loop with zoom, resize, key routing, and input coalescing.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

pub type Shared<T> = Arc<Mutex<T>>;

#[inline]
pub fn lock<T>(s: &Shared<T>) -> MutexGuard<'_, T> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

pub trait View {
    fn build(&mut self, ui: &mut crate::Ui) -> crate::El;
    fn changed(&mut self) -> bool {
        false
    }
    fn wants_frame(&self) -> bool {
        false
    }
    fn after_frame(&mut self, _ui: &mut crate::Ui) {}
    fn cancel(&mut self, _ui: &mut crate::Ui) {}
    fn zoom(&self, _window: crate::Size) -> f64 {
        1.0
    }
    /// Declarative root-only window bounds, [`crate::ResizePolicy`], and built-in resize grip contract.
    ///
    /// When `Some(bounds)` is returned, [`Self::base_size`], [`Self::min_size`], [`Self::resize_policy`],
    /// and the built-in window corner resize grip derive automatically from `bounds` unless overridden.
    fn host_bounds(&self) -> Option<crate::HostBounds> {
        None
    }
    /// Declarative resize policy for centralized [`crate::ViewportState`] zoom calculation.
    /// Defaults to `self.host_bounds().map(|b| b.policy)`.
    fn resize_policy(&self) -> Option<crate::ResizePolicy> {
        self.host_bounds().map(|b| b.policy)
    }
    /// Base (1x) logical design size used by [`crate::ViewportState`] when [`Self::resize_policy`] is active.
    /// Defaults to `self.host_bounds().map(|b| Size::new(b.default.0 as f32, b.default.1 as f32))`.
    fn base_size(&self) -> Option<crate::Size> {
        self.host_bounds()
            .map(|b| crate::Size::new(b.default.0 as f32, b.default.1 as f32))
    }
    /// Explicit Settings UI scale override (`None` = Auto / follow `resize_policy`, `Some(s)` = fixed zoom).
    fn user_scale_override(&self) -> Option<f32> {
        None
    }
    fn request_resize(&mut self, _width: u32, _height: u32) -> bool {
        false
    }
    fn rescaled(&mut self, _scale: f64, _logical: (u32, u32)) {}
    /// Notification whenever viewport size, DPI scale, or effective zoom changes.
    fn viewport_changed(&mut self, _viewport: &crate::ViewportState) {}
    fn claims_key(&self, _key: &crate::Key, _mods: crate::Mods) -> bool {
        false
    }
    fn still(&self, _ui: &crate::Ui) -> bool {
        false
    }
    /// When `true`, pure `PointerMove` events skip full rebuilds unless the hovered widget,
    /// scrollbar, OS cursor, or tooltip state changes. Preserves tooltips, cursors, and hover
    /// highlights while eliminating idle intra-widget mouse-move churn.
    fn hover_only_on_target_change(&self, _ui: &crate::Ui) -> bool {
        false
    }
    fn min_size(&self) -> crate::Size {
        crate::Size::new(0.0, 0.0)
    }
}

pub struct Driver<V: View> {
    // Declared before `ui` so any retained `El` drops before `Ui::drop` clears thread-local pools.
    last_root: Option<crate::El>,
    ui: crate::Ui,
    view: V,
    size: crate::Size,
    scale: f64,
    zoom: f64,
    viewport: crate::ViewportState,
    policy_override: Option<crate::ResizePolicy>,
    driver_user_scale_override: Option<f32>,
    pending: VecDeque<crate::Input>,
    dirty_build: bool,
    dirty_layout: bool,
    last_grow_state: Option<(f64, [u32; 2])>,
    last_floor_request: Option<(u32, u32, [u32; 2])>,
}

impl<V: View> std::fmt::Debug for Driver<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Driver")
            .field("size", &self.size)
            .field("scale", &self.scale)
            .field("zoom", &self.zoom)
            .field("viewport", &self.viewport)
            .field("dirty", &(self.dirty_build || self.dirty_layout))
            .finish()
    }
}

impl<V: View> Driver<V> {
    pub fn new(view: V, mut ui: crate::Ui, size: crate::Size, scale: f64) -> Self {
        let base = view.base_size().unwrap_or(size);
        let mut viewport = crate::ViewportState::new((base.w, base.h));
        viewport.os_dpi = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.25, 8.0)
        } else {
            1.0
        };
        viewport.host_logical = (size.w, size.h);
        if let Some(p) = view.resize_policy() {
            viewport.policy = p;
        }
        viewport.user_scale_override = view.user_scale_override();
        ui.set_viewport_state(viewport);
        Self {
            last_root: None,
            ui,
            view,
            size,
            scale,
            zoom: 1.0,
            viewport,
            policy_override: None,
            driver_user_scale_override: None,
            pending: VecDeque::new(),
            dirty_build: true,
            dirty_layout: false,
            last_grow_state: None,
            last_floor_request: None,
        }
    }

    pub fn push_input(&mut self, input: crate::Input) {
        let hover = is_pure_hover(&input);
        if hover
            && let Some(prev) = self.pending.back_mut()
            && is_pure_hover(prev)
            && prev.pointer.mods == input.pointer.mods
        {
            *prev = input;
        } else if is_pure_wheel(&input) {
            if input.pointer.down.is_empty()
                && self.pending.back().is_some_and(|prev| {
                    is_pure_hover(prev)
                        && prev.pointer.pos == input.pointer.pos
                        && prev.pointer.mods == input.pointer.mods
                })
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
        if !hover {
            self.dirty_build = true;
        }
    }

    #[inline]
    pub fn mark_dirty(&mut self) {
        self.dirty_build = true;
    }
    /// Updates a typed Geometry Lane without marking layout or the element tree dirty.
    /// The next [`Self::advance`] patches only the lane's commands with zero `View::build` or layout work.
    #[inline]
    pub fn set_lane(&mut self, id: impl Into<crate::LaneId>, value: crate::LaneValue) {
        self.ui.set_lane(id, value);
    }
    #[inline]
    pub fn ui_scale(&self) -> f64 {
        self.scale * self.zoom
    }
    #[inline]
    pub fn zoom(&self) -> f64 {
        self.zoom
    }
    #[inline]
    #[must_use]
    pub fn viewport(&self) -> &crate::ViewportState {
        &self.viewport
    }
    /// Declarative root [`crate::HostBounds`] exposed by the hosted [`View`], if any.
    #[inline]
    #[must_use]
    pub fn host_bounds(&self) -> Option<crate::HostBounds> {
        self.view.host_bounds()
    }

    /// Configures a declarative [`crate::ResizePolicy`] on this driver (used unless the `View`
    /// itself returns `Some(_)` from [`View::resize_policy`]).
    pub fn set_resize_policy(&mut self, policy: crate::ResizePolicy) {
        self.policy_override = Some(policy);
        self.viewport.policy = policy;
        self.dirty_build = true;
    }

    /// Sets the base (1x) logical design size used by [`crate::ViewportState`].
    pub fn set_base_size(&mut self, base: crate::Size) {
        if base.w.is_finite() && base.h.is_finite() && base.w > 0.0 && base.h > 0.0 {
            self.viewport.base_size = (base.w, base.h);
            self.dirty_build = true;
        }
    }

    /// Sets an explicit Settings UI scale override (`None` = Auto / follow `ResizePolicy`).
    pub fn set_user_scale_override(&mut self, scale: Option<f32>) {
        self.driver_user_scale_override = scale.filter(|s| s.is_finite() && *s > 0.0);
        self.viewport.user_scale_override = self
            .view
            .user_scale_override()
            .or(self.driver_user_scale_override);
        self.dirty_build = true;
    }

    /// Records the OS DPI scale on [`crate::ViewportState`] without modifying `host_override`.
    pub fn set_os_dpi(&mut self, os_dpi: f64) {
        if os_dpi.is_finite() && os_dpi > 0.0 {
            self.viewport.os_dpi = os_dpi.clamp(0.25, 8.0);
            self.ui.set_viewport_state(self.viewport);
        }
    }

    /// Sets or clears the explicit host DPI override (`Some(1.0)` is respected over `os_dpi`).
    pub fn set_host_scale_override(&mut self, scale: Option<f64>) {
        self.viewport.host_override = scale
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| s.clamp(0.25, 8.0));
        self.ui.set_viewport_state(self.viewport);
    }

    fn sync_viewport(&mut self) -> f64 {
        if let Some(b) = self.view.base_size()
            && b.w.is_finite()
            && b.h.is_finite()
            && b.w > 0.0
            && b.h > 0.0
        {
            self.viewport.base_size = (b.w, b.h);
        }
        self.viewport.host_logical = (self.size.w, self.size.h);
        self.viewport.user_scale_override = self
            .view
            .user_scale_override()
            .or(self.driver_user_scale_override);

        let active_policy = self.view.resize_policy().or(self.policy_override);
        let z = if let Some(policy) = active_policy {
            self.viewport.policy = policy;
            self.viewport.set_legacy_zoom(None);
            f64::from(self.viewport.effective_zoom())
        } else {
            let raw = self.view.zoom(self.size);
            let z = if raw.is_finite() && raw > 0.0 {
                raw
            } else {
                1.0
            };
            self.viewport.set_legacy_zoom(Some(z as f32));
            z
        };
        self.ui.set_viewport_state(self.viewport);
        z
    }
    #[inline]
    pub fn min_size(&self) -> crate::Size {
        let (vm, um) = (self.view.min_size(), self.ui.raw_min_size());
        crate::Size::new(vm.w.max(um.w), vm.h.max(um.h))
    }
    #[inline]
    pub fn next_blink_deadline(&self) -> Option<f64> {
        self.ui.next_blink_deadline()
    }
    /// Seconds of UI clock until the next scheduled idle wakeup (caret blink or hover tooltip),
    /// so an idle loop can sleep at 0 Hz for exactly that long.
    #[inline]
    #[must_use]
    pub fn blink_wait_s(&self) -> Option<f64> {
        let now = self.ui.clock_s();
        let blink = self.ui.next_blink_deadline().map(|dl| (dl - now).max(0.0));
        let tip = self
            .ui
            .next_tooltip_deadline()
            .map(|dl| (dl - now).max(0.0));
        match (blink, tip) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    /// Whether the next [`Self::advance`] would render without new input: a dirty tree, dirty geometry lane, an animation, view request, or queued input.
    #[inline]
    #[must_use]
    pub fn wants_frame(&self) -> bool {
        self.dirty_build
            || self.dirty_layout
            || self.ui.has_dirty_lanes()
            || !self.pending.is_empty()
            || self.view.wants_frame()
    }
    /// Whether any queued input is a discrete event (click, release, key, files) rather than a continuous hover, drag, or wheel stream.
    #[inline]
    #[must_use]
    pub fn has_discrete_input(&self) -> bool {
        self.pending
            .iter()
            .any(|i| !is_pure_hover(i) && !is_pure_drag(i) && !is_pure_wheel(i))
    }
    /// Whether the editor keeps a key: the focused field's keys, the keys a keyboard-focused element acts on
    /// (Tab, Enter, arrows…), and the view's shortcuts. One rule with [`Self::key_claims`].
    pub fn claims_key(&self, key: &crate::Key, mods: crate::Mods) -> bool {
        let (native, text) = native_key(*key);
        self.focus_claims().claims(native, &text, native_mods(mods))
            || self.view.claims_key(key, mods)
    }
    fn focus_claims(&self) -> morf_os::KeyClaims {
        let field = match (self.ui.focus_is_text(), self.ui.focus_is_numeric()) {
            (false, _) => morf_os::FieldClaim::None,
            (true, false) => morf_os::FieldClaim::Text,
            (true, true) => morf_os::FieldClaim::Numeric,
        };
        morf_os::KeyClaims {
            field,
            navigation: self.ui.has_visible_focus(),
            shortcuts: Vec::new(),
        }
    }
    /// The keys the editor keeps, for the native window to apply as each key arrives. The view's
    /// [`View::claims_key`] is asked for every named key and printable ASCII character under every modifier set.
    #[must_use]
    pub fn key_claims(&self) -> morf_os::KeyClaims {
        use crate::Key;
        const NAMED: [Key; 12] = [
            Key::Space,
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
        let mut claims = self.focus_claims();
        let keys = NAMED.into_iter().chain(('!'..='~').map(Key::Char));
        for key in keys {
            for bits in 0u8..16 {
                let mods = crate::Mods {
                    shift: bits & 1 != 0,
                    ctrl: bits & 2 != 0,
                    alt: bits & 4 != 0,
                    meta: bits & 8 != 0,
                };
                if self.view.claims_key(&key, mods) {
                    claims
                        .shortcuts
                        .push((native_key(key).0, native_mods(mods)));
                }
            }
        }
        claims
    }
    /// Whether the view itself claims any shortcut/navigation key (used by hosts to retain OS keyboard focus on click).
    #[must_use]
    pub fn view_claims_any_key(&self) -> bool {
        use crate::{Key, Mods};
        const NAMED: [Key; 12] = [
            Key::Space,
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
        const MODS: [Mods; 3] = [
            Mods {
                shift: false,
                ctrl: false,
                alt: false,
                meta: false,
            },
            Mods {
                shift: false,
                ctrl: true,
                alt: false,
                meta: false,
            },
            Mods {
                shift: false,
                ctrl: false,
                alt: false,
                meta: true,
            },
        ];
        MODS.iter().any(|&m| {
            NAMED.iter().any(|k| self.view.claims_key(k, m))
                || ('a'..='z').any(|c| self.view.claims_key(&Key::Char(c), m))
        })
    }
    pub fn cancel(&mut self) {
        if let Some(old) = self.last_root.take() {
            crate::dsl::recycle_el(old);
        }
        self.ui.clear_sized_cache();
        self.dirty_build = true;
        self.view.cancel(&mut self.ui);
        self.ui.cancel();
    }

    pub fn resize(&mut self, w: f32, h: f32, scale: f64) {
        let old_size = self.size;
        let old_scale = self.scale;
        let old_zoom = self.zoom;
        let scale = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.25, 8.0)
        } else {
            old_scale
        };
        (self.size, self.scale) = (crate::Size::new(w, h), scale);
        if self.viewport.host_override.is_some() {
            self.viewport.host_override = Some(scale);
        } else {
            self.viewport.os_dpi = scale;
        }
        let new_zoom = self.sync_viewport();
        let scale_changed = (scale - old_scale).abs() > 1e-6;
        let zoom_changed = (new_zoom - old_zoom).abs() > 1e-6;
        let size_changed = (w - old_size.w).abs() > 1e-3 || (h - old_size.h).abs() > 1e-3;
        self.zoom = new_zoom;
        if scale_changed {
            self.ui.rescale_pointer(old_scale, scale);
        }
        if zoom_changed {
            self.ui.rescale_pointer(old_zoom, new_zoom);
        }
        if scale_changed || zoom_changed || (size_changed && self.ui.has_resize_grip()) {
            self.dirty_build = true;
        } else {
            self.dirty_layout = true;
        }
        let logical_u32 = (w.round().max(0.0) as u32, h.round().max(0.0) as u32);
        if size_changed
            && self
                .last_floor_request
                .is_some_and(|(rw, rh, _)| (rw, rh) != logical_u32)
        {
            self.last_floor_request = None;
        }
        if scale_changed || zoom_changed || size_changed {
            self.view.rescaled(scale, logical_u32);
            self.view.viewport_changed(&self.viewport);
        }
    }

    pub fn advance(&mut self, dt: f64) -> Option<crate::Frame<'_>> {
        let old_zoom = self.zoom;
        let z = self.sync_viewport();
        if z.is_finite() && z > 0.0 && (z - old_zoom).abs() > 1e-9 {
            self.zoom = z;
            self.dirty_build = true;
            self.ui.rescale_pointer(old_zoom, z);
            self.view.rescaled(
                self.scale,
                (
                    self.size.w.round().max(0.0) as u32,
                    self.size.h.round().max(0.0) as u32,
                ),
            );
            self.view.viewport_changed(&self.viewport);
        }
        let (changed, wants) = (self.view.changed(), self.view.wants_frame());
        let blink_due = self
            .ui
            .next_blink_deadline()
            .is_some_and(|dl| self.ui.clock_s() + dt >= dl);
        let tip_due = self
            .ui
            .next_tooltip_deadline()
            .is_some_and(|dl| self.ui.clock_s() + dt >= dl);
        let timer_due = blink_due || tip_due;
        let lanes_dirty = self.ui.has_dirty_lanes();
        let any_dirty = self.dirty_build || self.dirty_layout;
        if !any_dirty && !changed && !wants && !timer_due && !lanes_dirty && self.pending.is_empty()
        {
            return None;
        }
        if !any_dirty && !changed && !wants && !timer_due && lanes_dirty && self.pending.is_empty()
        {
            if self.ui.flush_geometry_lanes() > 0 {
                self.ui.tick_clock_only(dt);
                return Some(self.ui.current_frame());
            }
            return None;
        }
        if !any_dirty && !changed && !wants && !timer_due && self.pending.iter().all(is_pure_hover)
        {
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
            let skip_still = self.view.still(&self.ui)
                && !self.ui.scrollbar_hover_would_change(scaled_pos)
                && !self.ui.resize_grip_hover_would_change(scaled_pos);
            let skip_hover = !skip_still
                && (self.view.hover_only_on_target_change(&self.ui)
                    || (self.ui.has_last_pointer()
                        && scaled_pos.is_some()
                        && !self.ui.has_pointer_pos_consumer()
                        && !self.ui.has_active_interaction()))
                && !self.ui.hover_target_would_change(scaled_pos);
            if skip_still || skip_hover {
                if skip_hover {
                    self.ui.set_last_pointer_silent(scaled_pos);
                }
                self.pending.clear();
                if lanes_dirty && self.ui.flush_geometry_lanes() > 0 {
                    self.ui.tick_clock_only(dt);
                    return Some(self.ui.current_frame());
                }
                return None;
            }
        }

        let logical = crate::Size::new(
            (f64::from(self.size.w) / self.zoom) as f32,
            (f64::from(self.size.h) / self.zoom) as f32,
        );
        let min = self.min_size();
        let layout_size = crate::Size::new(logical.w.max(min.w), logical.h.max(min.h));
        let mut hover_shifted = false;
        let can_reuse = !self.dirty_build
            && !changed
            && !wants
            && !timer_due
            && self.pending.is_empty()
            && !self.ui.layout_read_global()
            && !self.ui.is_animating()
            && self.last_root.is_some();
        let reuse_root = can_reuse
            && self
                .last_root
                .as_ref()
                .is_some_and(|r| self.ui.retained_layout_reads_unchanged(r, layout_size));
        if reuse_root {
            let prev_pointer_read = self.ui.has_pointer_pos_consumer();
            let input = crate::Input::from(crate::PointerInput {
                pos: self.ui.last_pointer_silent(),
                down: self.ui.last_buttons(),
                ..crate::PointerInput::default()
            });
            let root = self.last_root.as_mut().expect("checked is_some");
            self.ui.begin_frame(input, layout_size, dt);
            self.ui.set_pointer_pos_consumer(prev_pointer_read);
            self.ui.finish_layout_and_paint_retained(root, true);
            if logical.w < layout_size.w || logical.h < layout_size.h {
                self.ui.clip_scene_to(crate::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: logical.w,
                    h: logical.h,
                });
            }
            hover_shifted = self.ui.hover_changed_at_last_pointer();
            self.view.after_frame(&mut self.ui);
        } else {
            if let Some(old) = self.last_root.take() {
                crate::dsl::recycle_el(old);
            }
            self.ui.clear_sized_cache();
            if self.pending.is_empty() {
                let input = crate::Input::from(crate::PointerInput {
                    pos: self.ui.last_pointer_silent(),
                    down: self.ui.last_buttons(),
                    ..crate::PointerInput::default()
                });
                self.run_one(input, layout_size, logical, dt, true);
            } else {
                let (mut all_edits, mut last_clip, mut last_drag, z) =
                    (Vec::new(), None, None, self.zoom as f32);
                while let Some(mut input) = self.pending.pop_front() {
                    if is_pure_drag(&input) {
                        while let Some(next) = self.pending.front()
                            && is_pure_drag(next)
                            && next.pointer.down == input.pointer.down
                            && next.pointer.mods == input.pointer.mods
                        {
                            let next = self.pending.pop_front().expect("checked front");
                            if let Some(p) = input.pointer.pos {
                                input.trail.push(p);
                            }
                            input.pointer = next.pointer;
                        }
                    }
                    if self.zoom != 1.0 {
                        if let Some(p) = &mut input.pointer.pos {
                            *p = crate::Vec2::new(p.x / z, p.y / z);
                        }
                        for p in &mut input.trail {
                            *p = crate::Vec2::new(p.x / z, p.y / z);
                        }
                    }
                    let is_last = self.pending.is_empty();
                    let step_dt = if is_last { dt } else { 0.0 };
                    self.run_one(input, layout_size, logical, step_dt, is_last);
                    all_edits.extend(self.ui.edits().iter().cloned());
                    if let Some(c) = self.ui.take_frame_clipboard() {
                        last_clip = Some(c);
                    }
                    if let Some(d) = self.ui.take_frame_file_drag() {
                        last_drag = Some(d);
                    }
                }
                self.ui
                    .restore_batch_outputs(all_edits, last_clip, last_drag);
            }
        }

        let floor = self.min_size();
        let floor_bits = [crate::dsl::f32_bits(floor.w), crate::dsl::f32_bits(floor.h)];
        let zoom_grow_due = self.last_grow_state.is_none_or(|(prev_z, prev_f)| {
            (self.zoom - prev_z).abs() > 1e-6 || prev_f != floor_bits
        });
        if zoom_grow_due {
            self.last_grow_state = Some((self.zoom, floor_bits));
            let (fw, fh) = (
                f64::from(floor.w) * self.zoom,
                f64::from(floor.h) * self.zoom,
            );
            let bounds = self.view.host_bounds();
            let cur_u32 = (
                self.size.w.round().max(1.0) as u32,
                self.size.h.round().max(1.0) as u32,
            );
            let already_settled_at_request = self.last_floor_request.is_some_and(|(rw, rh, rf)| {
                (rw, rh) == cur_u32
                    && rf == floor_bits
                    && self.viewport.user_scale_override.is_none()
                    && self.viewport.policy.exponent() >= 1.0 - 1e-5
            });
            if !already_settled_at_request
                && (f64::from(self.size.w) + 0.5 < fw || f64::from(self.size.h) + 0.5 < fh)
                && bounds.is_none_or(|b| b.can_resize())
            {
                let (mut tw, mut th) = self.viewport.solve_host_size_for_floor(floor);
                if let Some(b) = bounds {
                    let min_w = b.min.0.max(1);
                    let min_h = b.min.1.max(1);
                    tw = tw.max(min_w);
                    th = th.max(min_h);
                    if let Some((mw, mh)) = b.max {
                        tw = tw.min(mw.max(min_w));
                        th = th.min(mh.max(min_h));
                    }
                }
                if (tw, th) != cur_u32 && self.last_floor_request != Some((tw, th, floor_bits)) {
                    self.last_floor_request = Some((tw, th, floor_bits));
                    self.view.request_resize(tw, th);
                }
            }
        }

        self.dirty_build = hover_shifted
            || self.ui.is_animating()
            || self.ui.scroll_clamped()
            || self.view.wants_frame()
            || !self.pending.is_empty();
        self.dirty_layout = false;
        Some(self.ui.current_frame())
    }

    fn run_one(
        &mut self,
        input: crate::Input,
        layout_size: crate::Size,
        viewport: crate::Size,
        dt: f64,
        keep: bool,
    ) {
        self.ui.begin_frame(input, layout_size, dt);
        self.ui.reset_layout_read();
        let mut root = self.view.build(&mut self.ui);
        if !self.ui.resize_grip_built_this_frame()
            && let Some(bounds) = self.view.host_bounds()
            && bounds.resize_grip
            && bounds.can_resize()
        {
            let grip = crate::grip::window_resize_grip(&mut self.ui, bounds);
            root = attach_root_overlay(root, grip);
        }
        if keep && !self.ui.layout_read_global() {
            self.ui.finish_layout_and_paint_retained(&mut root, false);
            self.last_root = Some(root);
        } else {
            self.ui.finish_layout_and_paint(root);
        }
        if viewport.w < layout_size.w || viewport.h < layout_size.h {
            self.ui.clip_scene_to(crate::Rect {
                x: 0.0,
                y: 0.0,
                w: viewport.w,
                h: viewport.h,
            });
        }
        self.view.after_frame(&mut self.ui);
        if let Some((mut rw, mut rh)) = self.ui.take_pending_host_resize() {
            let floor = self.min_size();
            if floor.w > 0.0 || floor.h > 0.0 {
                let mut cand_vp = self.viewport;
                cand_vp.host_logical = (rw as f32, rh as f32);
                let (fw, fh) = cand_vp.solve_host_size_for_floor(floor);
                rw = rw.max(fw);
                rh = rh.max(fh);
            }
            if let Some(b) = self.view.host_bounds() {
                (rw, rh) = b.clamp_size(rw as f32, rh as f32);
            }
            let cur_u32 = (
                self.size.w.round().max(1.0) as u32,
                self.size.h.round().max(1.0) as u32,
            );
            if (rw, rh) != cur_u32 {
                self.view.request_resize(rw, rh);
            }
        }
    }

    #[inline]
    pub fn ui(&self) -> &crate::Ui {
        &self.ui
    }
    #[inline]
    pub fn ui_mut(&mut self) -> &mut crate::Ui {
        &mut self.ui
    }
    #[inline]
    pub fn view(&self) -> &V {
        &self.view
    }
    #[inline]
    pub fn view_mut(&mut self) -> &mut V {
        &mut self.view
    }
}

#[inline]
fn attach_root_overlay(mut root: crate::El, grip: crate::El) -> crate::El {
    use crate::dsl::{ElKind, Len, stack};
    match root.kind {
        ElKind::Col | ElKind::Row | ElKind::Stack | ElKind::Block | ElKind::Grid(_) => {
            root.children.push(grip);
            root
        }
        _ => {
            if root.width == Len::Fit {
                root.width = Len::Fill;
            }
            if root.height == Len::Fit {
                root.height = Len::Fill;
            }
            stack([root, grip]).full()
        }
    }
}

#[inline]
fn is_pure_hover(i: &crate::Input) -> bool {
    i.pointer.down.is_empty()
        && i.pointer.pressed.is_none()
        && i.pointer.released.is_none()
        && i.wheel == crate::Vec2::ZERO
        && i.keys.is_empty()
        && i.keys_up.is_empty()
        && i.text.is_empty()
        && i.paste.is_none()
        && i.ime.is_empty()
        && i.files.is_none()
        && i.outbound_drags.is_empty()
}

#[inline]
fn is_pure_drag(i: &crate::Input) -> bool {
    !i.pointer.down.is_empty()
        && i.pointer.pressed.is_none()
        && i.pointer.released.is_none()
        && i.wheel == crate::Vec2::ZERO
        && i.keys.is_empty()
        && i.keys_up.is_empty()
        && i.text.is_empty()
        && i.paste.is_none()
        && i.ime.is_empty()
        && i.files.is_none()
        && i.outbound_drags.is_empty()
}

#[inline]
fn is_pure_wheel(i: &crate::Input) -> bool {
    i.pointer.pressed.is_none()
        && i.pointer.released.is_none()
        && (i.wheel.x != 0.0 || i.wheel.y != 0.0)
        && i.keys.is_empty()
        && i.keys_up.is_empty()
        && i.text.is_empty()
        && i.paste.is_none()
        && i.ime.is_empty()
        && i.files.is_none()
        && i.outbound_drags.is_empty()
}

/// A MORF key as the native window reports it, with the text it types.
fn native_key(key: crate::Key) -> (morf_os::NativeKey, String) {
    use crate::Key as K;
    use morf_os::NativeKey as N;
    match key {
        K::Space => (N::Space, " ".into()),
        K::Enter => (N::Enter, String::new()),
        K::Escape => (N::Escape, String::new()),
        K::Backspace => (N::Backspace, String::new()),
        K::Delete => (N::Delete, String::new()),
        K::Tab => (N::Tab, String::new()),
        K::Home => (N::Home, String::new()),
        K::End => (N::End, String::new()),
        K::Left => (N::Left, String::new()),
        K::Right => (N::Right, String::new()),
        K::Up => (N::Up, String::new()),
        K::Down => (N::Down, String::new()),
        K::Char(c) => (N::Char(c), c.to_string()),
    }
}

const fn native_mods(m: crate::Mods) -> morf_os::NativeMods {
    morf_os::NativeMods {
        shift: m.shift,
        ctrl: m.ctrl,
        alt: m.alt,
        meta: m.meta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{El, Input, Look, PointerInput, ResizePolicy, Size, Ui, Vec2, ViewportState};

    struct PolicyView {
        policy: ResizePolicy,
        base: Size,
        user_scale: Option<f32>,
        rescaled_calls: Vec<(f64, (u32, u32))>,
        viewport_calls: Vec<ViewportState>,
        resize_requests: Vec<(u32, u32)>,
        seen_zoom_in_build: f32,
    }

    impl View for PolicyView {
        fn build(&mut self, ui: &mut Ui) -> El {
            self.seen_zoom_in_build = ui.viewport().effective_zoom();
            crate::dsl::block(200.0, 100.0).min_w(400.0).min_h(250.0)
        }
        fn resize_policy(&self) -> Option<ResizePolicy> {
            Some(self.policy)
        }
        fn base_size(&self) -> Option<Size> {
            Some(self.base)
        }
        fn user_scale_override(&self) -> Option<f32> {
            self.user_scale
        }
        fn rescaled(&mut self, scale: f64, logical: (u32, u32)) {
            self.rescaled_calls.push((scale, logical));
        }
        fn viewport_changed(&mut self, viewport: &ViewportState) {
            self.viewport_calls.push(*viewport);
        }
        fn request_resize(&mut self, w: u32, h: u32) -> bool {
            self.resize_requests.push((w, h));
            true
        }
    }

    #[test]
    fn driver_notifies_on_size_and_zoom_changes_rescales_pointer_and_refires_request_resize() {
        let view = PolicyView {
            policy: ResizePolicy::default(),
            base: Size::new(800.0, 500.0),
            user_scale: None,
            rescaled_calls: Vec::new(),
            viewport_calls: Vec::new(),
            resize_requests: Vec::new(),
            seen_zoom_in_build: 0.0,
        };
        let mut drv = Driver::new(
            view,
            Ui::new(Look::StudioDark),
            Size::new(800.0, 500.0),
            1.0,
        );
        // Set pointer to (400, 250) at zoom 1.0
        drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(400.0, 250.0)),
            ..PointerInput::default()
        }));
        assert!(drv.advance(0.016).is_some());
        assert!((drv.view().seen_zoom_in_build - 1.0).abs() < 1e-5);
        assert_eq!(drv.ui().last_pointer(), Some(Vec2::new(400.0, 250.0)));
        assert!(drv.view().resize_requests.is_empty());

        // Size-only resize (2x diagonal, same DPI 1.0) -> zoom becomes sqrt(2), view notified, pointer rescaled
        drv.resize(1600.0, 1000.0, 1.0);
        assert_eq!(drv.view().rescaled_calls.last(), Some(&(1.0, (1600, 1000))));
        assert_eq!(drv.view().viewport_calls.len(), 1);
        let expected_z = std::f32::consts::SQRT_2;
        assert!((drv.zoom() - f64::from(expected_z)).abs() < 1e-5);
        let ptr = drv.ui().last_pointer().expect("pointer preserved");
        assert!((ptr.x - 400.0 / expected_z).abs() < 1e-2);
        assert!((ptr.y - 250.0 / expected_z).abs() < 1e-2);

        // Shrink back to 500x300 and set Settings user_scale_override = Some(1.5) -> floor 400x250 * 1.5 = 600x375 -> request_resize must re-fire!
        drv.resize(500.0, 300.0, 1.0);
        drv.view_mut().user_scale = Some(1.5);
        assert!(drv.advance(0.016).is_some());
        assert!((drv.view().seen_zoom_in_build - 1.5).abs() < 1e-5);
        assert_eq!(drv.view().resize_requests.last(), Some(&(600, 375)));
    }

    struct BoundsView {
        bounds: crate::HostBounds,
        content_floor: (f32, f32),
        explicit_edges: bool,
        resize_requests: Vec<(u32, u32)>,
    }

    impl View for BoundsView {
        fn host_bounds(&self) -> Option<crate::HostBounds> {
            Some(self.bounds)
        }
        fn build(&mut self, ui: &mut Ui) -> El {
            let body = crate::dsl::col([crate::dsl::block(120.0, 48.0)
                .min_w(self.content_floor.0)
                .min_h(self.content_floor.1)])
            .full();
            if self.explicit_edges {
                crate::dsl::stack([
                    body,
                    crate::window_resize_grip_with_edges(ui, self.bounds, true),
                ])
                .full()
            } else {
                body
            }
        }
        fn request_resize(&mut self, w: u32, h: u32) -> bool {
            self.resize_requests.push((w, h));
            true
        }
    }

    #[test]
    fn driver_solves_floor_greater_than_base_size_in_one_shot_without_ratchet() {
        let view = BoundsView {
            bounds: crate::HostBounds::new((800, 500), (400, 250)),
            content_floor: (1000.0, 625.0),
            explicit_edges: false,
            resize_requests: Vec::new(),
        };
        let mut drv = Driver::new(
            view,
            Ui::new(Look::StudioDark),
            Size::new(800.0, 500.0),
            1.0,
        );
        assert_eq!(
            drv.viewport().policy,
            ResizePolicy::Weighted { exponent: 0.5 }
        );
        assert_eq!(drv.viewport().base_size, (800.0, 500.0));

        // Frame 1: floor (1000, 625) > base (800, 500) under Weighted { 0.5 } must solve (1250, 782) in ONE shot!
        assert!(drv.advance(0.016).is_some());
        assert_eq!(drv.view().resize_requests, vec![(1250, 782)]);

        // Host grants the single requested size; subsequent frames must NOT ratchet!
        drv.resize(1250.0, 782.0, 1.0);
        assert!((drv.zoom() - 1.25).abs() < 1e-4);
        let _ = drv.advance(0.016);
        let _ = drv.advance(0.016);
        assert_eq!(
            drv.view().resize_requests,
            vec![(1250, 782)],
            "Driver::advance must never ratchet frame-by-frame"
        );
    }

    #[test]
    fn driver_holonomic_path_independence_under_host_bounds() {
        let mk = || {
            let v = BoundsView {
                bounds: crate::HostBounds::new((800, 500), (400, 250)),
                content_floor: (300.0, 200.0),
                explicit_edges: false,
                resize_requests: Vec::new(),
            };
            Driver::new(v, Ui::new(Look::StudioDark), Size::new(800.0, 500.0), 1.5)
        };

        // Path A: horizontal 2x (0% zoom) -> vertical 2x (sqrt(2) zoom)
        let mut a = mk();
        a.resize(1600.0, 500.0, 1.5);
        assert!((a.zoom() - 1.0).abs() < 1e-6);
        assert!((a.viewport().layout_size().w - 1600.0).abs() < 1e-4);
        a.resize(1600.0, 1000.0, 1.5);

        // Path B: vertical 2x (0% zoom) -> horizontal 2x (sqrt(2) zoom)
        let mut b = mk();
        b.resize(800.0, 1000.0, 1.5);
        assert!((b.zoom() - 1.0).abs() < 1e-6);
        assert!((b.viewport().layout_size().h - 1000.0).abs() < 1e-4);
        b.resize(1600.0, 1000.0, 1.5);

        assert_eq!(a.viewport().resolve(), b.viewport().resolve());
    }

    #[test]
    fn built_in_window_resize_grip_tracks_live_zoom_drag_clamps_bounds_and_suppresses_when_fixed() {
        use crate::dsl::Cursor;
        use crate::{Button, Buttons};

        // 1. Automatic corner grip from View::host_bounds under Weighted { exponent: 0.5 }
        let view = BoundsView {
            bounds: crate::HostBounds::new((800, 500), (400, 250)).with_max((1400, 900)),
            content_floor: (300.0, 200.0),
            explicit_edges: false,
            resize_requests: Vec::new(),
        };
        let mut drv = Driver::new(
            view,
            Ui::new(Look::StudioDark),
            Size::new(800.0, 500.0),
            1.0,
        );
        assert!(drv.advance(0.016).is_some());

        // Hover bottom-right corner -> Cursor::NwseResize
        drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(794.0, 494.0)),
            ..PointerInput::default()
        }));
        let f_hov = drv.advance(0.016).expect("hover corner wakes frame");
        assert_eq!(f_hov.cursor, Cursor::NwseResize);

        // Press at (794, 494)
        drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(794.0, 494.0)),
            down: Buttons::PRIMARY,
            pressed: Some(Button::Primary),
            ..PointerInput::default()
        }));
        assert!(drv.advance(0.016).is_some());
        assert!(drv.view().resize_requests.is_empty());

        // Drag #1: +200w, +125h in host logical coordinates -> requests (1000, 625)
        drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(994.0, 619.0)),
            down: Buttons::PRIMARY,
            ..PointerInput::default()
        }));
        let f_d1 = drv.advance(0.016).expect("drag frame 1");
        assert_eq!(f_d1.cursor, Cursor::NwseResize);
        assert_eq!(drv.view().resize_requests.last(), Some(&(1000, 625)));

        // Host applies (1000, 625) mid-drag (zoom jumps to sqrt(1.25) = 1.118034)
        drv.resize(1000.0, 625.0, 1.0);
        assert!((drv.zoom() - 1.25_f64.sqrt()).abs() < 1e-5);

        // Drag #2: another +200w, +125h in host logical coordinates -> must accumulate to exact (1200, 750)!
        drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(1194.0, 744.0)),
            down: Buttons::PRIMARY,
            ..PointerInput::default()
        }));
        assert!(drv.advance(0.016).is_some());
        assert_eq!(drv.view().resize_requests.last(), Some(&(1200, 750)));

        // Drag #3: way past max (1400, 900) -> clamps cleanly to (1400, 900)
        drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(2200.0, 1600.0)),
            down: Buttons::PRIMARY,
            ..PointerInput::default()
        }));
        assert!(drv.advance(0.016).is_some());
        assert_eq!(drv.view().resize_requests.last(), Some(&(1400, 900)));

        // Release
        drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(1394.0, 894.0)),
            released: Some(Button::Primary),
            ..PointerInput::default()
        }));
        assert!(drv.advance(0.016).is_some());

        // 2. Explicit edge zones + Proportional auto-aspect ratio locking
        let prop_view = BoundsView {
            bounds: crate::HostBounds::new((800, 500), (400, 250))
                .with_policy(ResizePolicy::Proportional)
                .with_max((1600, 1000)),
            content_floor: (200.0, 100.0),
            explicit_edges: true,
            resize_requests: Vec::new(),
        };
        let mut prop_drv = Driver::new(
            prop_view,
            Ui::new(Look::StudioDark),
            Size::new(800.0, 500.0),
            1.0,
        );
        assert!(prop_drv.advance(0.016).is_some());

        // Hover East edge at (798, 250) -> Cursor::EwResize, drag +160px horizontally -> (960, 600) preserving 8:5!
        prop_drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(798.0, 250.0)),
            ..PointerInput::default()
        }));
        assert_eq!(
            prop_drv.advance(0.016).expect("east hover").cursor,
            Cursor::EwResize
        );
        prop_drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(798.0, 250.0)),
            down: Buttons::PRIMARY,
            pressed: Some(Button::Primary),
            ..PointerInput::default()
        }));
        let _ = prop_drv.advance(0.016);
        prop_drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(958.0, 250.0)),
            down: Buttons::PRIMARY,
            ..PointerInput::default()
        }));
        let _ = prop_drv.advance(0.016);
        assert_eq!(prop_drv.view().resize_requests.last(), Some(&(960, 600)));

        // 3. Fixed bounds suppress the grip completely
        let fixed_view = BoundsView {
            bounds: crate::HostBounds::fixed((800, 500)),
            content_floor: (200.0, 100.0),
            explicit_edges: false,
            resize_requests: Vec::new(),
        };
        let mut fixed_drv = Driver::new(
            fixed_view,
            Ui::new(Look::StudioDark),
            Size::new(800.0, 500.0),
            1.0,
        );
        let _ = fixed_drv.advance(0.016);
        fixed_drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(794.0, 494.0)),
            ..PointerInput::default()
        }));
        assert_eq!(
            fixed_drv.advance(0.016).expect("hover fixed corner").cursor,
            Cursor::Default
        );
    }
}
