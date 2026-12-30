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
    /// Declarative root-only window bounds and built-in resize grip.
    fn host_bounds(&self) -> Option<crate::HostBounds> {
        None
    }
    /// The user's UI scale setting (`None` = `1.0`). Nothing else zooms the UI.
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
    /// Called when the host window receives a close request (e.g. clicking the titlebar close button).
    /// Return `true` (default) to allow closing, or `false` to veto the close (for example, to show
    /// a confirmation prompt for unsaved changes).
    fn on_close_requested(&mut self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RefusedFloorRequest {
    target: (u32, u32),
    floor_bits: [u32; 2],
    current: (u32, u32),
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
    driver_user_scale_override: Option<f32>,
    pending: VecDeque<crate::Input>,
    dirty_build: bool,
    dirty_layout: bool,
    /// Unconsumed elapsed wall time accumulated across idle `advance()` skips that returned `None`,
    /// so short host ticks (e.g. 16 ms) still advance past caret-blink and tooltip deadlines.
    idle_dt: f64,
    last_grow_state: Option<(f64, [u32; 2])>,
    last_floor_request: Option<(u32, u32, [u32; 2])>,
    last_refused_floor_request: Option<RefusedFloorRequest>,
    last_view_changed: bool,
    last_view_wants_frame: bool,
    last_advance_full_build: bool,
    last_advance_text_edit_consumed: bool,
    last_advance_multi_click: bool,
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
        let mut viewport = crate::ViewportState::new((size.w, size.h));
        viewport.os_dpi = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.25, 8.0)
        } else {
            1.0
        };
        viewport.user_scale_override = view.user_scale_override();
        viewport.bounds = view.host_bounds();
        ui.set_viewport_state(viewport);
        Self {
            last_root: None,
            ui,
            view,
            size,
            scale,
            zoom: 1.0,
            viewport,
            driver_user_scale_override: None,
            pending: VecDeque::new(),
            dirty_build: true,
            dirty_layout: false,
            idle_dt: 0.0,
            last_grow_state: None,
            last_floor_request: None,
            last_refused_floor_request: None,
            last_view_changed: false,
            last_view_wants_frame: false,
            last_advance_full_build: false,
            last_advance_text_edit_consumed: false,
            last_advance_multi_click: false,
        }
    }

    /// Whether [`View::changed`] returned `true` on the most recent [`Self::advance`] call.
    #[inline]
    #[must_use]
    pub const fn last_view_changed(&self) -> bool {
        self.last_view_changed
    }
    /// Returns whether `View::wants_frame()` was `true` on the most recent [`Self::advance`] call.
    #[inline]
    #[must_use]
    pub const fn last_view_wants_frame(&self) -> bool {
        self.last_view_wants_frame
    }
    /// Returns whether the most recent [`Self::advance`] executed a genuine full `View::build`
    /// (as opposed to returning `None` or reusing a retained tree).
    #[inline]
    #[must_use]
    pub const fn last_advance_full_build(&self) -> bool {
        self.last_advance_full_build
    }
    /// Returns whether a focused text control consumed typed text, paste, or clipboard text on any
    /// step of the most recent [`Self::advance`] call.
    #[inline]
    #[must_use]
    pub const fn last_advance_text_edit_consumed(&self) -> bool {
        self.last_advance_text_edit_consumed
    }
    /// Returns whether a double-click or triple-click was classified on any step of the most
    /// recent [`Self::advance`] call.
    #[inline]
    #[must_use]
    pub const fn last_advance_multi_click(&self) -> bool {
        self.last_advance_multi_click
    }

    #[inline]
    fn scale_pos(&self, pos: Option<crate::Vec2>) -> Option<crate::Vec2> {
        pos.map(|p| {
            if (self.zoom - 1.0).abs() > 1e-9 {
                let inv = (1.0 / self.zoom) as f32;
                crate::Vec2::new(p.x * inv, p.y * inv)
            } else {
                p
            }
        })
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
            let can_coalesce = self.pending.back().is_some_and(|prev| {
                is_pure_wheel(prev)
                    && prev.pointer.down == input.pointer.down
                    && prev.pointer.mods == input.pointer.mods
                    && prev.wheel_momentum == input.wheel_momentum
                    && prev.wheel_inverted == input.wheel_inverted
                    && (prev.pointer.pos == input.pointer.pos
                        || self.ui.same_wheel_target(
                            self.scale_pos(prev.pointer.pos),
                            self.scale_pos(input.pointer.pos),
                        ))
            });
            if can_coalesce && let Some(prev) = self.pending.back_mut() {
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

    /// Sets the user's UI scale (`None` = `1.0`).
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
        if self.viewport.host_override.is_some() {
            self.viewport.granted_scale = None;
        }
        self.ui.set_viewport_state(self.viewport);
    }

    /// Records or clears the retained presentation scale when a host refuses a scale-driven
    /// resize, keeping resolved geometry aligned with the granted surface while preserving `os_dpi`.
    pub fn set_granted_scale(&mut self, scale: Option<f64>) {
        self.viewport.granted_scale = scale
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| s.clamp(0.25, 8.0));
        self.ui.set_viewport_state(self.viewport);
    }

    fn sync_viewport(&mut self) -> f64 {
        self.viewport.host_logical = (self.size.w, self.size.h);
        self.viewport.bounds = self.view.host_bounds();
        self.viewport.user_scale_override = self
            .view
            .user_scale_override()
            .or(self.driver_user_scale_override);

        self.ui.set_viewport_state(self.viewport);
        f64::from(self.viewport.effective_zoom())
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
        let now = self.ui.clock_s() + self.idle_dt;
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
    /// Whether the next [`Self::advance`] would render without new input: a dirty tree, an animation, view request, or queued input.
    #[inline]
    #[must_use]
    pub fn wants_frame(&self) -> bool {
        self.dirty_build || self.dirty_layout || !self.pending.is_empty() || self.view.wants_frame()
    }
    /// Delivers a completed OS clipboard image response to the view and schedules a build frame
    /// when the delivery matches the currently active request.
    #[inline]
    pub fn deliver_clipboard_image(&mut self, delivery: crate::ClipboardImageDelivery) -> bool {
        if self.ui.deliver_clipboard_image(delivery) {
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Invalidates all pending/queued clipboard image requests and deliveries on the hosted UI.
    #[inline]
    pub fn invalidate_clipboard_image_requests(&mut self) {
        self.ui.invalidate_clipboard_image_requests();
    }

    /// Invalidates stale clipboard image deliveries while preserving `keep` as the active request.
    #[inline]
    pub fn invalidate_clipboard_image_requests_except(
        &mut self,
        keep: Option<crate::ClipboardImageRequestId>,
    ) {
        self.ui.invalidate_clipboard_image_requests_except(keep);
    }

    /// Whether any queued input is waiting to run on the next [`Self::advance`].
    #[inline]
    #[must_use]
    pub fn has_pending_inputs(&self) -> bool {
        !self.pending.is_empty()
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
    /// Forwards a window close request to [`View::on_close_requested`].
    /// Marks the driver dirty when the view vetoes the close so any confirmation UI renders.
    pub fn request_close(&mut self) -> bool {
        let allow = self.view.on_close_requested();
        if !allow {
            self.dirty_build = true;
        }
        allow
    }
    /// The keys the editor keeps, for the native window to apply as each key arrives. The view's
    /// [`View::claims_key`] is asked for every named key and printable ASCII character under every modifier set.
    #[must_use]
    pub fn key_claims(&self) -> morf_os::KeyClaims {
        let mut claims = self.focus_claims();
        for key in all_claimable_keys() {
            for bits in 0u8..16 {
                let mods = mods_from_bits(bits);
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
    ///
    /// Probes the exact same key and modifier domain as [`Self::key_claims`] (`NAMED_KEYS` and
    /// printable ASCII `'!'..='~'` across all 16 modifier combinations) without conflating
    /// view shortcuts with text/numeric field focus or widget navigation focus.
    #[must_use]
    pub fn view_claims_any_key(&self) -> bool {
        all_claimable_keys()
            .any(|key| (0u8..16).any(|bits| self.view.claims_key(&key, mods_from_bits(bits))))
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
        } else if self.viewport.granted_scale.is_some() {
            if (scale - self.viewport.os_dpi).abs() <= 1e-6 {
                self.viewport.granted_scale = None;
            } else {
                self.viewport.granted_scale = Some(scale);
            }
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
        if (size_changed || scale_changed || zoom_changed)
            && self.last_refused_floor_request.take().is_some()
        {
            self.last_grow_state = None;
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
        let safe_dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let blink_dl = self.ui.next_blink_deadline();
        let tip_dl = self.ui.next_tooltip_deadline();
        let has_timer = blink_dl.is_some() || tip_dl.is_some();
        if !has_timer {
            self.idle_dt = 0.0;
        }
        let total_dt = self.idle_dt + safe_dt;
        let (changed, wants) = (self.view.changed(), self.view.wants_frame());
        self.last_view_changed = changed;
        self.last_view_wants_frame = wants;
        self.last_advance_full_build = false;
        self.last_advance_text_edit_consumed = false;
        self.last_advance_multi_click = false;
        let blink_due = blink_dl.is_some_and(|dl| self.ui.clock_s() + total_dt >= dl);
        let tip_due = tip_dl.is_some_and(|dl| self.ui.clock_s() + total_dt >= dl);
        let timer_due = blink_due || tip_due;
        let any_dirty = self.dirty_build || self.dirty_layout;
        if !any_dirty && !changed && !wants && !timer_due && self.pending.is_empty() {
            if has_timer {
                self.idle_dt = total_dt;
            }
            return None;
        }
        if !any_dirty
            && !changed
            && !wants
            && !timer_due
            && self
                .pending
                .iter()
                .all(|i| is_pure_hover(i) && i.pointer.mods == self.ui.mods())
        {
            let scaled_pos = self
                .pending
                .back()
                .and_then(|i| self.scale_pos(i.pointer.pos));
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
                if has_timer {
                    self.idle_dt = total_dt;
                }
                return None;
            }
        }
        self.idle_dt = 0.0;
        let dt = total_dt;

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
                mods: self.ui.mods(),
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
            // R3: when the viewport changed on a non-reused frame (`!can_reuse`), pre-layout the
            // retained tree once at `layout_size` and refresh `self.ui.rects` before `View::build`
            // runs so `ui.rect()` / `ui.surface_flags()` / `ui.surfaces()` see the new dimensions
            // on the very first build frame (note: when `can_reuse` was true,
            // `retained_layout_reads_unchanged` already updated `self.ui.rects` above).
            if !can_reuse
                && self.ui.viewport_would_change(layout_size)
                && self.ui.has_layout_reads()
                && let Some(prev_root) = self.last_root.as_ref()
            {
                self.ui
                    .refresh_retained_rects_for_resize(prev_root, layout_size);
            }
            if let Some(old) = self.last_root.take() {
                crate::dsl::recycle_el(old);
            }
            self.ui.clear_sized_cache();
            self.last_advance_full_build = true;
            if self.pending.is_empty() {
                let input = crate::Input::from(crate::PointerInput {
                    pos: self.ui.last_pointer_silent(),
                    down: self.ui.last_buttons(),
                    mods: self.ui.mods(),
                    ..crate::PointerInput::default()
                });
                self.run_one(input, layout_size, logical, dt, true);
                self.last_advance_text_edit_consumed = self.ui.text_edit_consumed();
                self.last_advance_multi_click = self.ui.had_multi_click();
            } else {
                let (
                    mut all_edits,
                    mut last_clip,
                    mut any_clip_req,
                    mut last_clip_img_req,
                    mut last_drag,
                    z,
                ) = (Vec::new(), None, false, None, None, self.zoom as f32);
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
                            input.trail.extend(next.trail);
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
                    if input.pointer_cancel {
                        if let Some(old) = self.last_root.take() {
                            crate::dsl::recycle_el(old);
                        }
                        self.ui.clear_sized_cache();
                        self.view.cancel(&mut self.ui);
                    }
                    let is_last = self.pending.is_empty();
                    let step_dt = if is_last { dt } else { 0.0 };
                    self.run_one(input, layout_size, logical, step_dt, is_last);
                    self.last_advance_text_edit_consumed |= self.ui.text_edit_consumed();
                    self.last_advance_multi_click |= self.ui.had_multi_click();
                    all_edits.extend(self.ui.edits().iter().cloned());
                    if let Some(c) = self.ui.take_frame_clipboard() {
                        last_clip = Some(c);
                    }
                    any_clip_req |= self.ui.take_frame_clipboard_request();
                    if let Some(req) = self.ui.take_frame_clipboard_image_request() {
                        last_clip_img_req = Some(req);
                    }
                    let active_img_req = self.ui.active_clipboard_image_request();
                    if last_clip_img_req.is_some_and(|req| Some(req.id) != active_img_req) {
                        last_clip_img_req = None;
                    }
                    if let Some(d) = self.ui.take_frame_file_drag() {
                        last_drag = Some(d);
                    }
                }
                self.ui.restore_batch_outputs(
                    all_edits,
                    last_clip,
                    any_clip_req,
                    last_clip_img_req,
                    last_drag,
                );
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
            if (f64::from(self.size.w) + 0.5 < fw || f64::from(self.size.h) + 0.5 < fh)
                && bounds.is_none_or(|b| b.can_resize())
            {
                let need = self.viewport.host_size_for_layout(floor);
                let (mut tw, mut th) = (need.0.max(cur_u32.0), need.1.max(cur_u32.1));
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
                let refused_key = RefusedFloorRequest {
                    target: (tw, th),
                    floor_bits,
                    current: cur_u32,
                };
                if (tw, th) != cur_u32
                    && self.last_floor_request != Some((tw, th, floor_bits))
                    && self.last_refused_floor_request != Some(refused_key)
                {
                    if self.view.request_resize(tw, th) {
                        self.last_floor_request = Some((tw, th, floor_bits));
                        self.last_refused_floor_request = None;
                    } else {
                        self.last_refused_floor_request = Some(refused_key);
                    }
                }
            }
        }

        self.dirty_build = hover_shifted
            || self.ui.is_animating()
            || self.ui.scroll_clamped()
            || self.ui.rect_read_stale_after_resize()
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
                let (fw, fh) = self.viewport.host_size_for_layout(floor);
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
                if self.view.request_resize(rw, rh) {
                    self.last_refused_floor_request = None;
                } else {
                    self.last_floor_request = None;
                    self.last_grow_state = None;
                    self.dirty_layout = true;
                }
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
        && i.key_events.is_empty()
        && i.keys_up.is_empty()
        && i.keys_up_codes.is_empty()
        && i.text.is_empty()
        && i.paste.is_none()
        && i.clipboard.is_none()
        && !i.clipboard_ready
        && i.ime.is_empty()
        && i.files.is_none()
        && i.outbound_drags.is_empty()
        && !i.pointer_cancel
}

#[inline]
fn is_pure_drag(i: &crate::Input) -> bool {
    !i.pointer.down.is_empty()
        && i.pointer.pressed.is_none()
        && i.pointer.released.is_none()
        && i.wheel == crate::Vec2::ZERO
        && i.keys.is_empty()
        && i.key_events.is_empty()
        && i.keys_up.is_empty()
        && i.keys_up_codes.is_empty()
        && i.text.is_empty()
        && i.paste.is_none()
        && i.clipboard.is_none()
        && !i.clipboard_ready
        && i.ime.is_empty()
        && i.files.is_none()
        && i.outbound_drags.is_empty()
        && !i.pointer_cancel
}

#[inline]
fn is_pure_wheel(i: &crate::Input) -> bool {
    i.pointer.pressed.is_none()
        && i.pointer.released.is_none()
        && (i.wheel.x != 0.0 || i.wheel.y != 0.0)
        && i.keys.is_empty()
        && i.key_events.is_empty()
        && i.keys_up.is_empty()
        && i.keys_up_codes.is_empty()
        && i.text.is_empty()
        && i.paste.is_none()
        && i.clipboard.is_none()
        && !i.clipboard_ready
        && i.ime.is_empty()
        && i.files.is_none()
        && i.outbound_drags.is_empty()
        && !i.pointer_cancel
}

const NAMED_KEYS: [crate::Key; 27] = [
    crate::Key::Space,
    crate::Key::Enter,
    crate::Key::Escape,
    crate::Key::Backspace,
    crate::Key::Delete,
    crate::Key::Insert,
    crate::Key::Tab,
    crate::Key::Home,
    crate::Key::End,
    crate::Key::PageUp,
    crate::Key::PageDown,
    crate::Key::Left,
    crate::Key::Right,
    crate::Key::Up,
    crate::Key::Down,
    crate::Key::F(1),
    crate::Key::F(2),
    crate::Key::F(3),
    crate::Key::F(4),
    crate::Key::F(5),
    crate::Key::F(6),
    crate::Key::F(7),
    crate::Key::F(8),
    crate::Key::F(9),
    crate::Key::F(10),
    crate::Key::F(11),
    crate::Key::F(12),
];

fn all_claimable_keys() -> impl Iterator<Item = crate::Key> {
    NAMED_KEYS
        .into_iter()
        .chain(('!'..='~').map(crate::Key::Char))
}

const fn mods_from_bits(bits: u8) -> crate::Mods {
    crate::Mods {
        shift: bits & 1 != 0,
        ctrl: bits & 2 != 0,
        alt: bits & 4 != 0,
        meta: bits & 8 != 0,
    }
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
        K::Insert => (N::Insert, String::new()),
        K::Tab => (N::Tab, String::new()),
        K::Home => (N::Home, String::new()),
        K::End => (N::End, String::new()),
        K::PageUp => (N::PageUp, String::new()),
        K::PageDown => (N::PageDown, String::new()),
        K::Left => (N::Left, String::new()),
        K::Right => (N::Right, String::new()),
        K::Up => (N::Up, String::new()),
        K::Down => (N::Down, String::new()),
        K::F(n) => (N::F(n), String::new()),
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
    use crate::{El, Input, Look, PointerInput, Size, Ui, Vec2, ViewportState};

    struct ScaleView {
        user_scale: Option<f32>,
        rescaled_calls: Vec<(f64, (u32, u32))>,
        viewport_calls: Vec<ViewportState>,
        resize_requests: Vec<(u32, u32)>,
        seen_zoom_in_build: f32,
    }

    impl View for ScaleView {
        fn build(&mut self, ui: &mut Ui) -> El {
            self.seen_zoom_in_build = ui.viewport().effective_zoom();
            crate::dsl::block(200.0, 100.0).min_w(400.0).min_h(250.0)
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
        let view = ScaleView {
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

        // A plain resize never zooms: the pointer keeps its layout position.
        drv.resize(1600.0, 1000.0, 1.0);
        assert_eq!(drv.view().rescaled_calls.last(), Some(&(1.0, (1600, 1000))));
        assert_eq!(drv.view().viewport_calls.len(), 1);
        assert_eq!(drv.zoom(), 1.0);
        assert_eq!(drv.ui().last_pointer(), Some(Vec2::new(400.0, 250.0)));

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
    fn built_in_window_resize_grip_tracks_live_zoom_drag_clamps_bounds_and_suppresses_when_fixed() {
        use crate::dsl::Cursor;
        use crate::{Button, Buttons};

        // 1. Automatic corner grip from View::host_bounds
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

        // Host applies (1000, 625) mid-drag
        drv.resize(1000.0, 625.0, 1.0);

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

        // 2. Explicit edge zones + aspect ratio locking
        let prop_view = BoundsView {
            bounds: crate::HostBounds::new((800, 500), (400, 250))
                .with_aspect_ratio(8, 5)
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

    #[test]
    fn animation_and_retained_idle_frames_preserve_keyboard_modifiers() {
        use crate::{Button, Buttons, Mods};

        struct AnimatingModsView {
            animate: bool,
            seen_mods: Vec<Mods>,
        }
        impl View for AnimatingModsView {
            fn build(&mut self, ui: &mut Ui) -> El {
                self.seen_mods.push(ui.mods());
                crate::dsl::block(200.0, 120.0).id("pad")
            }
            fn wants_frame(&self) -> bool {
                self.animate
            }
        }

        let ctrl_shift = Mods {
            ctrl: true,
            shift: true,
            alt: false,
            meta: false,
        };
        let mut drv = Driver::new(
            AnimatingModsView {
                animate: true,
                seen_mods: Vec::new(),
            },
            Ui::new(Look::StudioDark),
            Size::new(200.0, 120.0),
            1.0,
        );
        // Initial frame, then pointer down + move with Ctrl+Shift held.
        assert!(drv.advance(0.016).is_some());
        drv.push_input(Input::from(PointerInput {
            pos: Some(Vec2::new(60.0, 60.0)),
            down: Buttons::PRIMARY,
            pressed: Some(Button::Primary),
            mods: ctrl_shift,
            ..PointerInput::default()
        }));
        assert!(drv.advance(0.016).is_some());
        assert_eq!(drv.ui().mods(), ctrl_shift);

        // 5 consecutive non-input animation frames (`pending.is_empty()`) must keep Ctrl+Shift.
        drv.view_mut().seen_mods.clear();
        for frame_idx in 0..5 {
            assert!(
                drv.advance(0.016).is_some(),
                "animation frame {frame_idx} must render"
            );
            assert_eq!(
                drv.ui().mods(),
                ctrl_shift,
                "ui.mods() wiped on animation frame {frame_idx}"
            );
        }
        assert_eq!(drv.view().seen_mods, vec![ctrl_shift; 5]);

        // Retained-layout `reuse_root` path (`pending.is_empty()`, `dirty_layout == true`,
        // `wants_frame() == false`) must also preserve modifiers.
        drv.view_mut().animate = false;
        assert!(drv.advance(0.016).is_some()); // settle last_root with dirty_build = false
        drv.resize(200.0, 120.0, 1.0); // marks dirty_layout = true without dirty_build
        assert!(drv.advance(0.016).is_some());
        assert_eq!(
            drv.ui().mods(),
            ctrl_shift,
            "ui.mods() wiped on retained-root reuse frame"
        );
    }

    #[test]
    fn hover_skip_never_drops_modifier_changes_at_same_pointer_position() {
        use crate::Mods;

        struct HoverSkipView {
            still_mode: bool,
            seen_mods: Vec<Mods>,
        }
        impl View for HoverSkipView {
            fn build(&mut self, ui: &mut Ui) -> El {
                self.seen_mods.push(ui.mods());
                let _ = ui.hovered("knob");
                crate::dsl::block(200.0, 120.0).id("knob")
            }
            fn still(&self, _ui: &Ui) -> bool {
                self.still_mode
            }
            fn hover_only_on_target_change(&self, _ui: &Ui) -> bool {
                !self.still_mode
            }
        }

        for still_mode in [false, true] {
            let mut drv = Driver::new(
                HoverSkipView {
                    still_mode,
                    seen_mods: Vec::new(),
                },
                Ui::new(Look::StudioDark),
                Size::new(200.0, 120.0),
                1.0,
            );
            assert!(drv.advance(0.016).is_some());

            // Hover control at (50, 50) with no modifiers.
            drv.push_input(Input::from(PointerInput {
                pos: Some(Vec2::new(50.0, 50.0)),
                ..PointerInput::default()
            }));
            let _ = drv.advance(0.016);
            assert_eq!(drv.ui().mods(), Mods::default());

            // Same position with Ctrl pressed MUST NOT be skipped.
            let ctrl = Mods {
                ctrl: true,
                ..Mods::default()
            };
            drv.view_mut().seen_mods.clear();
            drv.push_input(Input::from(PointerInput {
                pos: Some(Vec2::new(50.0, 50.0)),
                mods: ctrl,
                ..PointerInput::default()
            }));
            assert!(
                drv.advance(0.016).is_some(),
                "still_mode={still_mode}: Ctrl press at identical hover position must not be skipped"
            );
            assert_eq!(drv.ui().mods(), ctrl);
            assert_eq!(drv.view().seen_mods.last(), Some(&ctrl));

            // Same position with Ctrl released MUST NOT be skipped.
            drv.view_mut().seen_mods.clear();
            drv.push_input(Input::from(PointerInput {
                pos: Some(Vec2::new(50.0, 50.0)),
                mods: Mods::default(),
                ..PointerInput::default()
            }));
            assert!(
                drv.advance(0.016).is_some(),
                "still_mode={still_mode}: Ctrl release at identical hover position must not be skipped"
            );
            assert_eq!(drv.ui().mods(), Mods::default());
            assert_eq!(drv.view().seen_mods.last(), Some(&Mods::default()));

            // Unchanged hover at same position with same mods still skips cleanly.
            drv.push_input(Input::from(PointerInput {
                pos: Some(Vec2::new(50.0, 50.0)),
                mods: Mods::default(),
                ..PointerInput::default()
            }));
            assert!(
                drv.advance(0.016).is_none(),
                "still_mode={still_mode}: unchanged hover should still be skipped"
            );
        }
    }

    #[test]
    fn view_claims_any_key_detects_alt_compound_mods_digits_and_punctuation() {
        use crate::{Key, Mods};

        type ClaimFn = fn(&Key, Mods) -> bool;

        struct ClaimView(ClaimFn);
        impl View for ClaimView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                crate::dsl::block(100.0, 40.0)
            }
            fn claims_key(&self, key: &Key, mods: Mods) -> bool {
                (self.0)(key, mods)
            }
        }

        let cases: &[(&str, ClaimFn, bool)] = &[
            (
                "Alt+Left",
                |k, m| *k == Key::Left && m.alt && !m.ctrl && !m.meta && !m.shift,
                true,
            ),
            (
                "Cmd+Shift+Z",
                |k, m| matches!(k, Key::Char('z' | 'Z')) && m.meta && m.shift && !m.ctrl && !m.alt,
                true,
            ),
            (
                "Ctrl+Shift+Z",
                |k, m| matches!(k, Key::Char('z' | 'Z')) && m.ctrl && m.shift && !m.meta && !m.alt,
                true,
            ),
            (
                "digit Char('1')",
                |k, m| *k == Key::Char('1') && m == Mods::default(),
                true,
            ),
            (
                "punctuation Char('.')",
                |k, m| *k == Key::Char('.') && m == Mods::default(),
                true,
            ),
            (
                "Shift+Char('A')",
                |k, m| *k == Key::Char('A') && m.shift && !m.ctrl && !m.alt && !m.meta,
                true,
            ),
            ("none", |_, _| false, false),
        ];

        for &(label, claim, expected) in cases {
            let drv = Driver::new(
                ClaimView(claim),
                Ui::new(Look::StudioDark),
                Size::new(200.0, 100.0),
                1.0,
            );
            assert_eq!(
                drv.view_claims_any_key(),
                expected,
                "{label}: view_claims_any_key mismatch"
            );
            assert_eq!(
                !drv.key_claims().shortcuts.is_empty(),
                expected,
                "{label}: view_claims_any_key must agree with key_claims().shortcuts"
            );
        }
    }

    #[test]
    fn view_claims_any_key_does_not_conflate_text_field_focus_with_view_shortcuts() {
        struct TextFieldOnlyView;
        impl View for TextFieldOnlyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                crate::dsl::block(120.0, 28.0)
                    .control(crate::A11y::new("name_field", "textbox"))
                    .id("name_field")
            }
        }

        let mut drv = Driver::new(
            TextFieldOnlyView,
            Ui::new(Look::StudioDark),
            Size::new(200.0, 100.0),
            1.0,
        );
        assert!(drv.advance(0.016).is_some());
        drv.ui_mut().focus("name_field");
        assert!(
            drv.ui().focus_is_text(),
            "text field must hold focus before checking claims"
        );
        assert!(
            drv.key_claims().wants_any_key(),
            "focused text field must make key_claims().wants_any_key() true"
        );
        assert!(
            !drv.view_claims_any_key(),
            "view_claims_any_key() must reflect only View::claims_key shortcuts, not text field focus"
        );
    }

    #[test]
    fn ui_rect_sees_new_viewport_adjusted_rect_on_first_build_frame_after_resize() {
        use crate::dsl::{Len, block, row};

        struct RectReadingView {
            seen_canvas_widths: Vec<Option<f32>>,
            always_wants_frame: bool,
            responsive_sidebar: bool,
        }

        impl View for RectReadingView {
            fn build(&mut self, ui: &mut Ui) -> El {
                let seen = ui.rect("canvas").map(|r| r.w);
                self.seen_canvas_widths.push(seen);
                let canvas = block(Len::Fill, Len::Fill).id("canvas");
                if self.responsive_sidebar && ui.viewport().host_logical.0 >= 800.0 {
                    row([block(100.0, Len::Fill).id("sidebar"), canvas]).full()
                } else {
                    canvas
                }
            }

            fn wants_frame(&self) -> bool {
                self.always_wants_frame
            }
        }

        // 1. Static view (exercises `retained_layout_reads_unchanged` path):
        //    first build after resize must see the NEW 640px width immediately, not stale 400px.
        let mut drv = Driver::new(
            RectReadingView {
                seen_canvas_widths: Vec::new(),
                always_wants_frame: false,
                responsive_sidebar: false,
            },
            Ui::new(Look::StudioDark),
            Size::new(400.0, 300.0),
            1.0,
        );
        assert!(drv.advance(1.0 / 60.0).is_some());
        assert_eq!(drv.view().seen_canvas_widths, vec![None]);

        drv.resize(640.0, 360.0, 1.0);
        assert!(drv.advance(1.0 / 60.0).is_some());
        assert_eq!(
            drv.view().seen_canvas_widths.last().copied().flatten(),
            Some(640.0),
            "R3: first build after resize must read updated 640px rect, not stale 400px"
        );
        assert!(
            !drv.ui().rect_read_stale_after_resize(),
            "R3: unchanged topology after resize must not require a corrective follow-up frame"
        );

        // 2. Animated/active view (`can_reuse == false`, e.g. continuous drag with live meters):
        //    first build after resize must STILL see the NEW 720px width immediately.
        drv.view_mut().always_wants_frame = true;
        drv.resize(720.0, 400.0, 1.0);
        assert!(drv.advance(1.0 / 60.0).is_some());
        assert_eq!(
            drv.view().seen_canvas_widths.last().copied().flatten(),
            Some(720.0),
            "R3: active view during continuous drag must read updated 720px rect on first build"
        );
        assert!(
            !drv.ui().rect_read_stale_after_resize(),
            "R3: active view with unchanged topology must not flag stale rect read"
        );

        // 3. Structural breakpoint change on resize: View::build adds a 100px sidebar at >= 800px,
        //    changing `canvas` from pre-laid 820px to final 720px -> corrective follow-up frame
        //    MUST still be scheduled!
        drv.view_mut().always_wants_frame = false;
        drv.view_mut().responsive_sidebar = true;
        drv.resize(820.0, 400.0, 1.0);
        assert!(drv.advance(1.0 / 60.0).is_some());
        assert_eq!(
            drv.view().seen_canvas_widths.last().copied().flatten(),
            Some(820.0),
            "pre-layout before breakpoint build reflects retained single-canvas width 820px"
        );
        assert!(
            drv.ui().rect_read_stale_after_resize(),
            "R3: structural topology change during resize must retain corrective follow-up frame"
        );
        // Corrective follow-up frame delivers the post-breakpoint 720px rect.
        assert!(drv.advance(1.0 / 60.0).is_some());
        assert_eq!(
            drv.view().seen_canvas_widths.last().copied().flatten(),
            Some(720.0),
            "corrective follow-up frame must deliver post-breakpoint 720px rect"
        );
    }

    #[test]
    fn short_idle_ticks_accumulate_past_blink_deadline_without_stalling() {
        struct BlinkTextView;
        impl View for BlinkTextView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                crate::dsl::block(120.0, 28.0)
                    .control(crate::A11y::new("blink_field", "textbox"))
                    .id("blink_field")
            }
        }

        let mut drv = Driver::new(
            BlinkTextView,
            Ui::new(Look::StudioDark),
            Size::new(320.0, 120.0),
            1.0,
        );
        assert!(drv.advance(0.0).is_some(), "initial build");
        drv.ui_mut().focus("blink_field");
        assert!(drv.ui().focus_is_text(), "text field must hold focus");

        let initial_wait = drv
            .blink_wait_s()
            .expect("focused text input must schedule caret blink deadline");
        assert!(
            initial_wait > 0.25,
            "expected ~0.5 s blink wait, got {initial_wait}"
        );

        // Repeated 16 ms idle ticks MUST accumulate unconsumed elapsed time and trigger a frame
        // once the deadline elapses instead of stalling forever with `clock_s + 0.016 < dl`.
        let mut fired_on_tick = None;
        let mut saw_shrinking_wait = false;
        for step in 1..=60 {
            if drv.advance(0.016).is_some() {
                fired_on_tick = Some(step);
                break;
            }
            if let Some(rem) = drv.blink_wait_s()
                && rem < initial_wait - 0.05
            {
                saw_shrinking_wait = true;
            }
        }
        assert!(
            saw_shrinking_wait,
            "blink_wait_s() must shrink across idle ticks as idle_dt accumulates"
        );
        assert!(
            fired_on_tick.is_some_and(|n| (15..=40).contains(&n)),
            "caret blink must fire after ~32x16 ms idle ticks, got {fired_on_tick:?}"
        );
    }

    #[test]
    fn same_batch_escape_clears_clipboard_image_request_instead_of_resurrecting_it() {
        #[derive(Default)]
        struct BatchPasteView {
            requested_ids: Vec<crate::ClipboardImageRequestId>,
            deliveries: Vec<crate::ClipboardImageDelivery>,
        }

        impl View for BatchPasteView {
            fn claims_key(&self, key: &crate::Key, mods: crate::Mods) -> bool {
                matches!(key, crate::Key::Char('v' | 'V')) && mods.command()
            }

            fn build(&mut self, ui: &mut Ui) -> El {
                if let Some(d) = ui.take_clipboard_image() {
                    self.deliveries.push(d);
                }
                if ui
                    .key_events()
                    .iter()
                    .any(|e| matches!(e.key, crate::Key::Char('v' | 'V')) && e.mods.command())
                {
                    self.requested_ids.push(ui.request_clipboard_image());
                }
                crate::dsl::block(120.0, 40.0)
            }
        }

        let mut drv = Driver::new(
            BatchPasteView::default(),
            Ui::new(Look::StudioDark),
            Size::new(320.0, 120.0),
            1.0,
        );
        assert!(drv.advance(0.0).is_some(), "initial build");

        let mut input = crate::InputState::default();
        let cmd = crate::Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..crate::Mods::default()
        };

        // Queue Ctrl/Cmd+V (issues clipboard image request) followed by Escape (cancels) in ONE
        // single Driver::advance batch.
        drv.push_input(input.key(Some(crate::Key::Char('v')), String::new(), cmd, None));
        drv.push_input(input.key(
            Some(crate::Key::Escape),
            String::new(),
            crate::Mods::default(),
            None,
        ));
        let req_out = drv
            .advance(1.0 / 60.0)
            .expect("batch frame")
            .request_clipboard_image;
        assert_eq!(
            req_out, None,
            "Escape in the same batch must clear request_clipboard_image on the returned Frame"
        );
        assert_eq!(
            drv.view().requested_ids.len(),
            1,
            "first batch step must have issued a clipboard image request"
        );
        let canceled_id = drv.view().requested_ids[0];
        assert!(
            !drv.deliver_clipboard_image(crate::ClipboardImageDelivery {
                id: canceled_id,
                outcome: crate::ClipboardImageOutcome::Image(crate::ClipboardImage::Png(vec![
                    0x89, b'P', b'N', b'G'
                ])),
            }),
            "canceled same-batch request ID must not accept any subsequent delivery"
        );
        let _ = drv.advance(1.0 / 60.0);
        assert!(
            drv.view().deliveries.is_empty(),
            "canceled same-batch clipboard image request must never deliver"
        );
    }
}
