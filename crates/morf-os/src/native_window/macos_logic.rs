//! Cross-platform pure-Rust macOS AppKit input, IME, occlusion, and scroll state machines.
//!
//! Extracted from `macos.rs` so the logic compiles and runs under `cargo nextest` on Linux,
//! Windows, and macOS without requiring AppKit FFI.

use super::{NativeEvent, NativeKey, NativeMods, ScrollMeta, ScrollPhase};
use crate::keys::KeyGate;

/// Maximum number of synthetic Backspace deletions emitted for a single
/// `insertText:replacementRange:` call so a misbehaving IME cannot flood the event queue.
pub(super) const MAX_IME_REPLACEMENT_DELETE: usize = 256;

/// Rolling UTF-16 shadow window kept for `selectedRange`, `markedRange`, and
/// `attributedSubstringForProposedRange:actualRange:`.
const MAX_IME_SHADOW_CHARS: usize = 512;

/// Returns `true` for macOS special navigation/editing keys that DAW menu bars (e.g.
/// `Edit -> Delete`, transport, dialog accept/cancel) intercept via `performKeyEquivalent:`
/// even when unmodified.
#[inline]
#[must_use]
pub(super) const fn is_macos_special_key_equivalent(key: NativeKey) -> bool {
    matches!(
        key,
        NativeKey::Backspace
            | NativeKey::Delete
            | NativeKey::Left
            | NativeKey::Right
            | NativeKey::Up
            | NativeKey::Down
            | NativeKey::Home
            | NativeKey::End
            | NativeKey::PageUp
            | NativeKey::PageDown
            | NativeKey::Enter
            | NativeKey::Escape
            | NativeKey::Tab
    )
}

/// Returns `true` when `performKeyEquivalent:` should evaluate `KeyGate` / `NSTextInputContext`
/// for this key event before forwarding to `[super performKeyEquivalent:]`.
#[inline]
#[must_use]
pub(super) const fn is_perform_key_equivalent_eligible(
    is_first_responder: bool,
    key: NativeKey,
    mods: NativeMods,
) -> bool {
    is_first_responder && (mods.meta || mods.ctrl || is_macos_special_key_equivalent(key))
}

/// Identifies a single `NSEvent` already handled in `performKeyEquivalent:` so a subsequent
/// re-dispatched `keyDown:` for the exact same event is never double-delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyEquivStamp {
    timestamp_bits: u64,
    key_code: u16,
    mods: NativeMods,
}

/// One-slot deduplication tracker between `performKeyEquivalent:` and `keyDown:`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct KeyEquivDedup {
    last_handled: Option<KeyEquivStamp>,
}

impl KeyEquivDedup {
    /// Records an `NSEvent` that `performKeyEquivalent:` consumed (`YES`).
    pub(super) fn record(&mut self, timestamp: f64, key_code: u16, mods: NativeMods) {
        self.last_handled = timestamp.is_finite().then_some(KeyEquivStamp {
            timestamp_bits: timestamp.to_bits(),
            key_code,
            mods,
        });
    }

    /// Returns `true` if `keyDown:` matches the exact event just consumed by
    /// `performKeyEquivalent:` and clears the stamp; any non-matching `keyDown:` also
    /// clears any stale stamp so unrelated future events are never suppressed.
    pub(super) fn take_if_matches(
        &mut self,
        timestamp: f64,
        key_code: u16,
        mods: NativeMods,
    ) -> bool {
        let Some(prev) = self.last_handled.take() else {
            return false;
        };
        timestamp.is_finite()
            && prev.timestamp_bits == timestamp.to_bits()
            && prev.key_code == key_code
            && prev.mods == mods
    }

    /// Clears any pending deduplication stamp (e.g. on focus loss or input reset).
    pub(super) fn clear(&mut self) {
        self.last_handled = None;
    }
}

/// Pure-Rust decision for `performKeyEquivalent:` eligibility + `KeyGate` routing + dedup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PerformKeyEquivPlan {
    /// Forward to `[super performKeyEquivalent:]` (host DAW receives the shortcut/menu key).
    ForwardToSuper,
    /// Route through `NSTextInputContext` / `handleEvent:` first because IME composition
    /// is active (or key is a dead key) and text input is active.
    RouteToImeFirst,
    /// Claimed by `KeyGate`: emit `KeyDown(resolved)` and return `YES` (with dedup recorded).
    HandleKeyDown(NativeKey),
}

/// Evaluates `performKeyEquivalent:` routing against `KeyGate` and records `dedup` when claimed.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_perform_key_equivalent(
    is_first_responder: bool,
    raw_key: NativeKey,
    code: u16,
    typed: &str,
    mods: NativeMods,
    is_repeat: bool,
    timestamp: f64,
    route_to_ime: bool,
    was_marked: bool,
    keys: &mut KeyGate,
    dedup: &mut KeyEquivDedup,
) -> PerformKeyEquivPlan {
    if !is_perform_key_equivalent_eligible(is_first_responder, raw_key, mods) {
        return PerformKeyEquivPlan::ForwardToSuper;
    }
    // Command shortcuts (`Cmd+S`, `Cmd+Q`, etc.) belong to host/menu routing even while IME
    // composition is active; never route `mods.meta` into the IME-first branch.
    if route_to_ime && !mods.meta && (was_marked || matches!(raw_key, NativeKey::Unknown(_))) {
        return PerformKeyEquivPlan::RouteToImeFirst;
    }
    let (kept, resolved) =
        keys.admit_and_resolve_key(Some(u32::from(code)), raw_key, typed, mods, true, is_repeat);
    if kept {
        dedup.record(timestamp, code, mods);
        PerformKeyEquivPlan::HandleKeyDown(resolved)
    } else {
        PerformKeyEquivPlan::ForwardToSuper
    }
}

/// Whether a key pressed while IME preedit was active belongs to the candidate window and must not
/// leak as a raw `NativeEvent::KeyDown`.
#[inline]
#[must_use]
pub(super) const fn is_ime_candidate_control_key(key: NativeKey) -> bool {
    matches!(
        key,
        NativeKey::Left
            | NativeKey::Right
            | NativeKey::Up
            | NativeKey::Down
            | NativeKey::Space
            | NativeKey::Tab
            | NativeKey::Escape
            | NativeKey::Enter
    )
}

/// Decides whether `keyDown:` / `performKeyEquivalent:` was consumed by `NSTextInputContext`.
///
/// When `[inputContext handleEvent:]` returns `YES` without invoking `doCommandBySelector:` and
/// without deferring a normal single-ASCII keystroke back to `keyDown:`, AppKit silently consumed
/// the event (e.g. macOS press-and-hold accent popover arrow keys, `Escape`, or repeated held key),
/// so we must not leak a raw `NativeEvent::KeyDown` into the focused field.
#[inline]
#[must_use]
pub(super) const fn ime_consumed_keydown_after_handle_event(
    was_marked: bool,
    handle_event_returned_yes: bool,
    ime_handled: bool,
    ime_deferred_to_keydown: bool,
    ime_did_command: bool,
    has_marked_now: bool,
    key: NativeKey,
) -> bool {
    if ime_handled {
        return true;
    }
    if was_marked && (is_ime_candidate_control_key(key) || has_marked_now) {
        return true;
    }
    handle_event_returned_yes && !ime_did_command && !ime_deferred_to_keydown
}

/// Bounded rolling committed-text shadow buffer backing macOS `NSTextInputClient`
/// `selectedRange`, `markedRange`, `attributedSubstringForProposedRange:actualRange:`, and
/// UTF-16 `replacementRange` conversion for press-and-hold accents and Text Replacement.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct MacImeShadowBuffer {
    text: String,
    utf16_len: usize,
}

impl MacImeShadowBuffer {
    #[inline]
    #[must_use]
    pub(super) const fn utf16_len(&self) -> usize {
        self.utf16_len
    }

    /// Returns `(location, length)` for `NSTextInputClient::selectedRange`.
    #[inline]
    #[must_use]
    pub(super) const fn selected_range(&self) -> (usize, usize) {
        (self.utf16_len, 0)
    }

    /// Returns `Some((location, length))` for `NSTextInputClient::markedRange` when preedit is
    /// non-empty, or `None` (caller returns `NSNotFound`) when unmarked.
    #[inline]
    #[must_use]
    pub(super) const fn marked_range(&self, marked_utf16_len: usize) -> Option<(usize, usize)> {
        if marked_utf16_len == 0 {
            None
        } else {
            Some((self.utf16_len, marked_utf16_len))
        }
    }

    /// Clears the shadow buffer (e.g. on focus loss, unmap, field change, or non-append navigation).
    pub(super) fn clear(&mut self) {
        self.text.clear();
        self.utf16_len = 0;
    }

    /// Appends committed text to the rolling shadow buffer.
    pub(super) fn push_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.text.push_str(s);
        self.utf16_len += s.encode_utf16().count();
        self.trim_to_cap();
    }

    /// Pops `count` Unicode scalar values from the end of the shadow buffer.
    pub(super) fn pop_chars(&mut self, count: usize) {
        for _ in 0..count {
            let Some(ch) = self.text.pop() else {
                break;
            };
            self.utf16_len = self.utf16_len.saturating_sub(ch.len_utf16());
        }
    }

    /// Updates the rolling shadow buffer after a raw `NativeEvent::KeyDown` is dispatched to the
    /// active text field.
    pub(super) fn note_keydown(&mut self, key: NativeKey, text: &str, mods: NativeMods) {
        if mods.ctrl || mods.meta {
            self.clear();
            return;
        }
        match key {
            NativeKey::Backspace => self.pop_chars(1),
            NativeKey::Delete
            | NativeKey::Left
            | NativeKey::Right
            | NativeKey::Up
            | NativeKey::Down
            | NativeKey::Home
            | NativeKey::End
            | NativeKey::PageUp
            | NativeKey::PageDown
            | NativeKey::Enter
            | NativeKey::Escape
            | NativeKey::Tab => self.clear(),
            _ if !text.is_empty() && text.chars().all(|c| !c.is_control()) => {
                self.push_str(text);
            }
            _ => {}
        }
    }

    /// Returns `(substring, actual_utf16_loc, actual_utf16_len)` for
    /// `attributedSubstringForProposedRange:actualRange:`, clamping to the rolling shadow range.
    #[must_use]
    pub(super) fn substring_for_utf16_range(
        &self,
        location: usize,
        length: usize,
    ) -> Option<(String, usize, usize)> {
        if length == 0 || location >= self.utf16_len {
            return None;
        }
        let end_utf16 = location.saturating_add(length).min(self.utf16_len);
        if end_utf16 <= location {
            return None;
        }
        let mut cur_u16 = 0usize;
        let mut start_byte = None;
        let mut actual_start_u16 = 0usize;
        let mut end_byte = self.text.len();
        let mut actual_end_u16 = self.utf16_len;
        for (byte_idx, ch) in self.text.char_indices() {
            let next_u16 = cur_u16 + ch.len_utf16();
            if start_byte.is_none() && next_u16 > location {
                start_byte = Some(byte_idx);
                actual_start_u16 = cur_u16;
            }
            if next_u16 >= end_utf16 {
                end_byte = byte_idx + ch.len_utf8();
                actual_end_u16 = next_u16;
                break;
            }
            cur_u16 = next_u16;
        }
        let start = start_byte?;
        if end_byte <= start {
            return None;
        }
        Some((
            self.text[start..end_byte].to_owned(),
            actual_start_u16,
            actual_end_u16.saturating_sub(actual_start_u16),
        ))
    }

    /// Converts a trailing UTF-16 replacement length strictly covered by the rolling shadow buffer
    /// into Unicode scalar count (so surrogate pairs delete as 1 `Backspace`, not 2).
    ///
    /// Returns `0` when the shadow is empty or does not cover `utf16_to_delete` so we never
    /// blindly delete user text at an unknown caret position.
    #[must_use]
    fn trailing_chars_for_utf16_len(&self, utf16_to_delete: usize) -> usize {
        if utf16_to_delete == 0 || self.utf16_len == 0 || utf16_to_delete > self.utf16_len {
            return 0;
        }
        let mut remaining = utf16_to_delete;
        let mut chars = 0usize;
        for ch in self.text.chars().rev() {
            if remaining == 0 || chars >= MAX_IME_REPLACEMENT_DELETE {
                break;
            }
            remaining = remaining.saturating_sub(ch.len_utf16());
            chars += 1;
        }
        chars.min(MAX_IME_REPLACEMENT_DELETE)
    }

    fn trim_to_cap(&mut self) {
        let total_chars = self.text.chars().count();
        if total_chars <= MAX_IME_SHADOW_CHARS {
            return;
        }
        let drop_chars = total_chars - MAX_IME_SHADOW_CHARS;
        let mut drop_bytes = 0usize;
        let mut drop_u16 = 0usize;
        for ch in self.text.chars().take(drop_chars) {
            drop_bytes += ch.len_utf8();
            drop_u16 += ch.len_utf16();
        }
        self.text.drain(..drop_bytes);
        self.utf16_len = self.utf16_len.saturating_sub(drop_u16);
    }
}

/// Planned event emission for `insertText:replacementRange:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InsertTextPlan {
    /// Emit `NativeImeEvent::Clear` because marked preedit was active.
    pub clear_marked: bool,
    /// Number of committed characters before the caret to delete (via synthetic Backspace)
    /// before committing `commit`.
    pub delete_chars: usize,
    /// Text to emit via `NativeImeEvent::Commit` (`None` when deferred to synchronous `keyDown:`).
    pub commit: Option<String>,
    /// Whether `insertText:replacementRange:` consumed the current synchronous `keyDown:`.
    pub ime_handled_keydown: bool,
    /// Whether a synchronous single-ASCII keystroke inside `handleEvent:` was intentionally
    /// deferred to raw `NativeEvent::KeyDown` (so `handleEvent: == YES` does not swallow it).
    pub deferred_to_keydown: bool,
}

/// Plans `insertText:replacementRange:` behavior for:
/// - macOS press-and-hold accent picker (`e` -> `é` with `replacementRange = {loc, 1}`),
/// - macOS Text Replacement (`omw` -> `On my way!` with `replacementRange = {loc, 3}`),
/// - macOS Dictation / Text Replacement / Character Viewer unmarked single-ASCII commits
///   (`interpret_keydown_text == None` -> never dropped!),
/// - Normal keyboard single-ASCII `keyDown:` routed synchronously through `NSTextInputContext`
///   (`interpret_keydown_text == Some(raw)` matching `text` -> deferred to `keyDown:` so the key
///   is never double-delivered).
#[must_use]
pub(super) fn plan_insert_text(
    text: &str,
    replacement: Option<(usize, usize)>,
    was_marked: bool,
    interpret_keydown_text: Option<&str>,
    shadow: &mut MacImeShadowBuffer,
) -> InsertTextPlan {
    let shadow_len = shadow.utf16_len();
    let utf16_delete = match replacement {
        Some((loc, len)) if len > 0 && shadow_len > 0 => {
            if was_marked {
                // `NativeImeEvent::Clear` removes the marked range starting at `shadow_len`.
                // Only delete committed code units when `replacement` covers a contiguous suffix
                // ending at `shadow_len` (i.e. `loc < shadow_len && loc + len >= shadow_len`).
                if loc < shadow_len && loc.saturating_add(len) >= shadow_len {
                    shadow_len - loc
                } else {
                    0
                }
            } else if loc.checked_add(len) == Some(shadow_len) {
                // Unmarked replacement must end at the exact tail of the shadow buffer so we never
                // emit Backspaces for an out-of-bounds or non-tail range.
                len
            } else {
                0
            }
        }
        _ => 0,
    };
    let delete_chars = shadow.trailing_chars_for_utf16_len(utf16_delete);

    let defer_to_keydown = interpret_keydown_text.is_some_and(|raw_keydown| {
        !was_marked
            && delete_chars == 0
            && text.chars().count() == 1
            && text.is_ascii()
            && text == raw_keydown
    });

    let (commit, ime_handled_keydown) = if defer_to_keydown {
        (None, false)
    } else {
        let has_commit = !text.is_empty();
        let handled =
            interpret_keydown_text.is_some() && (was_marked || delete_chars > 0 || has_commit);
        (has_commit.then(|| text.to_owned()), handled)
    };

    if delete_chars > 0 {
        shadow.pop_chars(delete_chars);
    }
    if let Some(ref committed) = commit {
        shadow.push_str(committed);
    }

    InsertTextPlan {
        clear_marked: was_marked,
        delete_chars,
        commit,
        ime_handled_keydown,
        deferred_to_keydown: defer_to_keydown,
    }
}

/// Transition produced by [`OcclusionState::update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OcclusionTransition {
    Unchanged,
    BecameOccluded,
    BecameVisible,
}

/// Tracks a macOS window's occlusion state (`NSWindowDidChangeOcclusionStateNotification`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct OcclusionState {
    occluded: bool,
}

impl OcclusionState {
    #[inline]
    #[must_use]
    pub(super) const fn is_occluded(self) -> bool {
        self.occluded
    }

    /// Updates occlusion state and returns whether the window transitioned between visible and occluded.
    pub(super) fn update(&mut self, now_occluded: bool) -> OcclusionTransition {
        if self.occluded == now_occluded {
            return OcclusionTransition::Unchanged;
        }
        self.occluded = now_occluded;
        if now_occluded {
            OcclusionTransition::BecameOccluded
        } else {
            OcclusionTransition::BecameVisible
        }
    }
}

/// Returns `true` when a `MainThreadPump` attached to one or more views should pause its
/// autonomous 60-120 Hz timer because every attached view is currently occluded.
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "superseded on macOS by gated helper; pinned by tests"
    )
)]
#[inline]
#[must_use]
pub(super) fn should_pause_pump_for_occlusion(view_occluded_states: &[bool]) -> bool {
    !view_occluded_states.is_empty() && view_occluded_states.iter().all(|&occluded| occluded)
}

/// `NSWindowOcclusionStateVisible` bit (`1 << 1`) from AppKit's `NSWindow.h`.
pub(super) const NS_WINDOW_OCCLUSION_STATE_VISIBLE: u64 = 1 << 1;

/// Per-view visibility state evaluated by [`should_pause_pump_for_occlusion_gated`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PumpOcclusionView {
    pub occluded: bool,
    pub has_presented_once: bool,
    pub has_been_visible: bool,
    pub is_out_of_process: bool,
}

/// Updates `has_been_visible` (`wgpu#8309`) and returns `true` iff a macOS view should be
/// treated as occluded from `NSWindow.occlusionState`.
///
/// NEVER reports occluded when `occlusionState == 0` on an out-of-process ViewBridge host OR
/// before `NS_WINDOW_OCCLUSION_STATE_VISIBLE` has ever been observed.
#[inline]
#[must_use]
pub(super) fn macos_view_is_occluded(
    has_window: bool,
    raw_occlusion_bits: u64,
    is_out_of_process: bool,
    has_been_visible: &mut bool,
) -> bool {
    if has_window && (raw_occlusion_bits & NS_WINDOW_OCCLUSION_STATE_VISIBLE) != 0 {
        *has_been_visible = true;
    }
    has_window
        && !is_out_of_process
        && *has_been_visible
        && (raw_occlusion_bits & NS_WINDOW_OCCLUSION_STATE_VISIBLE) == 0
}

/// Computes effective visibility snapshot occlusion bits matching [`macos_view_is_occluded`],
/// so `surface_visibility_snapshot` never reports occluded when `occlusionState == 0` on an
/// out-of-process ViewBridge host or before `has_been_visible` has ever been observed.
#[inline]
#[must_use]
pub(super) const fn effective_macos_occlusion_bits(
    has_window: bool,
    raw_occlusion_bits: u64,
    is_out_of_process: bool,
    has_been_visible: bool,
) -> u64 {
    if !has_window {
        0
    } else if (raw_occlusion_bits & NS_WINDOW_OCCLUSION_STATE_VISIBLE) != 0 {
        raw_occlusion_bits
    } else if is_out_of_process || !has_been_visible {
        raw_occlusion_bits | NS_WINDOW_OCCLUSION_STATE_VISIBLE
    } else {
        raw_occlusion_bits
    }
}

/// Returns `true` when a `MainThreadPump` should pause for occlusion across all attached views.
///
/// Never pauses an out-of-process ViewBridge host view, a view that has never observed
/// `NS_WINDOW_OCCLUSION_STATE_VISIBLE` (`wgpu#8309`), or a view before its first visible frame
/// has landed.
#[inline]
#[must_use]
pub(super) fn should_pause_pump_for_occlusion_gated(view_states: &[PumpOcclusionView]) -> bool {
    !view_states.is_empty()
        && view_states.iter().all(|v| {
            !v.is_out_of_process && v.has_been_visible && v.has_presented_once && v.occluded
        })
}

/// Computes the initial AppKit logical point size `(width, height)` for an embedded
/// `MorfNativeView` inside `parent_bounds_pt`.
///
/// When the host container already has non-empty logical bounds (`>= 1x1` pt), adopts
/// `parent_bounds_pt` directly so callers passing logical dimensions at an uninitialized
/// `scale == 1.0` never get double-divided by Retina or fractional display scales.
#[inline]
#[must_use]
pub(super) fn embedded_initial_logical_size(
    parent_bounds_pt: (f64, f64),
    requested_phys: (u32, u32),
    scale: f64,
) -> (f64, f64) {
    let (pw, ph) = parent_bounds_pt;
    if pw.is_finite() && ph.is_finite() && pw >= 1.0 && ph >= 1.0 {
        (pw, ph)
    } else {
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        (
            (f64::from(requested_phys.0.max(1)) / s).max(1.0),
            (f64::from(requested_phys.1.max(1)) / s).max(1.0),
        )
    }
}

/// Returns `true` when a `CALayer`'s `frame` diverges from the hosting `NSView`'s `bounds`.
#[inline]
#[must_use]
pub(super) fn should_sync_layer_frame(
    layer_origin: (f64, f64),
    layer_size: (f64, f64),
    view_origin: (f64, f64),
    view_size: (f64, f64),
) -> bool {
    let coords = [
        (layer_origin.0, view_origin.0),
        (layer_origin.1, view_origin.1),
        (layer_size.0, view_size.0),
        (layer_size.1, view_size.1),
    ];
    coords
        .into_iter()
        .any(|(cur, dst)| !cur.is_finite() || !dst.is_finite() || (cur - dst).abs() > 0.5)
}

/// Action plan computed when `MorfNSView` moves into a non-nil `NSWindow` (`viewDidMoveToWindow`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ViewMoveToWindowPlan {
    pub transition: OcclusionTransition,
    pub emit_expose: bool,
    pub wake_event_loop: bool,
    pub sync_pump_occlusion: bool,
}

/// Plans occlusion update, repaint (`Expose`), and wake actions when `viewDidMoveToWindow`
/// attaches a view to a non-nil `NSWindow`.
///
/// Always emits `Expose` and wakes the event loop even when `OcclusionState::update` returns
/// `Unchanged` (for example initial attachment to a visible window whose initial state was
/// already `occluded == false`), guaranteeing the editor never misses its first repaint.
#[inline]
#[must_use]
pub(super) fn plan_view_did_move_to_window(
    occlusion: &mut OcclusionState,
    now_occluded: bool,
) -> ViewMoveToWindowPlan {
    let transition = occlusion.update(now_occluded);
    ViewMoveToWindowPlan {
        transition,
        emit_expose: true,
        wake_event_loop: true,
        sync_pump_occlusion: true,
    }
}

/// Returns `true` when `CAMetalLayer.drawableSize` diverges from the target physical pixel extent.
#[inline]
#[must_use]
pub(super) fn should_sync_drawable_size(
    current_w: f64,
    current_h: f64,
    target_w: u32,
    target_h: u32,
) -> bool {
    let tw = f64::from(target_w.max(1));
    let th = f64::from(target_h.max(1));
    !current_w.is_finite()
        || !current_h.is_finite()
        || (current_w - tw).abs() > 0.5
        || (current_h - th).abs() > 0.5
}

/// Maps raw AppKit `NSEventPhase` bitflags into platform-neutral [`ScrollPhase`].
#[inline]
#[must_use]
pub(super) const fn macos_scroll_phase(raw_bits: usize) -> ScrollPhase {
    // Apple `NSEventPhase` constants (`AppKit/NSEvent.h`):
    // None=0, Began=1<<0, Stationary=1<<1, Changed=1<<2, Ended=1<<3, Cancelled=1<<4, MayBegin=1<<5.
    match raw_bits {
        0 => ScrollPhase::None,
        bits if (bits & (1 << 4)) != 0 => ScrollPhase::Cancelled,
        bits if (bits & (1 << 3)) != 0 => ScrollPhase::Ended,
        bits if (bits & (1 << 0)) != 0 => ScrollPhase::Began,
        bits if (bits & (1 << 2)) != 0 => ScrollPhase::Changed,
        bits if (bits & (1 << 1)) != 0 => ScrollPhase::Stationary,
        bits if (bits & (1 << 5)) != 0 => ScrollPhase::MayBegin,
        _ => ScrollPhase::None,
    }
}

/// Normalizes AppKit `scrollingDeltaX` / `scrollingDeltaY` into MORF wheel units.
#[inline]
#[must_use]
pub(super) fn macos_scroll_deltas(delta_x: f64, delta_y: f64, precise: bool) -> (f32, f32) {
    let unit = if precise { 10.0 } else { 1.0 };
    ((-delta_x / unit) as f32, (delta_y / unit) as f32)
}

/// Builds a [`NativeEvent::Scroll`] carrying macOS trackpad gesture phase, `momentumPhase`,
/// and `isDirectionInvertedFromDevice` metadata.
#[inline]
#[must_use]
pub(super) fn macos_scroll_event(
    delta_x: f64,
    delta_y: f64,
    precise: bool,
    phase_bits: usize,
    momentum_phase_bits: usize,
    direction_inverted: bool,
    mods: NativeMods,
) -> NativeEvent {
    let (dx, dy) = macos_scroll_deltas(delta_x, delta_y, precise);
    NativeEvent::Scroll {
        dx,
        dy,
        mods,
        meta: ScrollMeta {
            phase: macos_scroll_phase(phase_bits),
            momentum_phase: macos_scroll_phase(momentum_phase_bits),
            direction_inverted,
            precise,
        },
    }
}

#[inline]
#[must_use]
fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Returns `true` when an embedded macOS plugin view is hosted inside an out-of-process XPC /
/// ViewBridge Audio Unit host (such as Logic Pro Apple Silicon's `AUHostingServiceXPC_arrow` or
/// an AUv3 extension), where spawning a real top-level child `NSPanel` breaks click activation
/// and key-window routing.
///
/// Standalone windows (`hosted == false`) and normal in-process `Regular` / `Accessory` hosts
/// always return `false`.
#[must_use]
pub(super) fn is_out_of_process_macos_host(
    hosted: bool,
    activation_policy_prohibited: bool,
    parent_window_class: Option<&str>,
    process_name: Option<&str>,
    bundle_path: &str,
) -> bool {
    if !hosted {
        return false;
    }
    if activation_policy_prohibited
        || std::path::Path::new(bundle_path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("appex"))
    {
        return true;
    }
    if parent_window_class.is_some_and(|cls| {
        contains_ascii_case_insensitive(cls, "nsservicewindow")
            || contains_ascii_case_insensitive(cls, "viewservice")
            || contains_ascii_case_insensitive(cls, "remoteview")
            || contains_ascii_case_insensitive(cls, "auhosting")
            || contains_ascii_case_insensitive(cls, "tuinswindow")
    }) {
        return true;
    }
    process_name.is_some_and(|name| contains_ascii_case_insensitive(name, "auhostingservice"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{FieldClaim, KeyClaims};

    #[test]
    fn g03_perform_key_equivalent_eligibility_covers_unmodified_special_keys_and_shortcuts() {
        let none = NativeMods::default();
        let shift = NativeMods {
            shift: true,
            ..none
        };
        let cmd = NativeMods { meta: true, ..none };
        let ctrl = NativeMods { ctrl: true, ..none };

        for special in [
            NativeKey::Backspace,
            NativeKey::Delete,
            NativeKey::Left,
            NativeKey::Right,
            NativeKey::Up,
            NativeKey::Down,
            NativeKey::Home,
            NativeKey::End,
            NativeKey::PageUp,
            NativeKey::PageDown,
            NativeKey::Enter,
            NativeKey::Escape,
            NativeKey::Tab,
        ] {
            assert!(
                is_perform_key_equivalent_eligible(true, special, none),
                "unmodified {special:?} must be eligible when first responder"
            );
            assert!(
                is_perform_key_equivalent_eligible(true, special, shift),
                "Shift+{special:?} must be eligible when first responder"
            );
            assert!(
                !is_perform_key_equivalent_eligible(false, special, none),
                "{special:?} must NOT be eligible when not first responder"
            );
        }

        // Regular unmodified printable keys and Space remain on `keyDown:`, not `performKeyEquivalent:`.
        assert!(!is_perform_key_equivalent_eligible(
            true,
            NativeKey::Char('a'),
            none
        ));
        assert!(!is_perform_key_equivalent_eligible(
            true,
            NativeKey::Space,
            none
        ));
        // Command and Control shortcuts remain eligible when first responder.
        assert!(is_perform_key_equivalent_eligible(
            true,
            NativeKey::Char('z'),
            cmd
        ));
        assert!(is_perform_key_equivalent_eligible(
            true,
            NativeKey::Char('c'),
            ctrl
        ));
        assert!(!is_perform_key_equivalent_eligible(
            false,
            NativeKey::Char('z'),
            cmd
        ));
    }

    #[test]
    fn g03_key_gate_routing_and_dedup_prevent_daw_steal_and_double_delivery() {
        let none = NativeMods::default();
        let mut keys = KeyGate::new_hosted();
        let mut dedup = KeyEquivDedup::default();

        // 1. Hosted plugin with no claims: Backspace/Delete/Return/Escape/Arrows/Tab must forward
        // to the DAW (`ForwardToSuper`) and must NOT poison dedup.
        keys.set(&KeyClaims::default(), true);
        for (key, code) in [
            (NativeKey::Backspace, 51u16),
            (NativeKey::Delete, 117),
            (NativeKey::Left, 123),
            (NativeKey::Enter, 36),
            (NativeKey::Escape, 53),
            (NativeKey::Tab, 48),
        ] {
            let plan = plan_perform_key_equivalent(
                true, key, code, "", none, false, 100.25, false, false, &mut keys, &mut dedup,
            );
            assert_eq!(
                plan,
                PerformKeyEquivPlan::ForwardToSuper,
                "unclaimed {key:?} must pass to DAW"
            );
            assert!(
                !dedup.take_if_matches(100.25, code, none),
                "forwarded {key:?} must not set dedup stamp"
            );
        }

        // 2. Text field focused (`FieldClaim::Text`): unmodified Backspace/Delete/Arrows/Return/Escape
        // are claimed in `performKeyEquivalent:` (preventing Logic/Pro Tools `Edit -> Delete` steal),
        // and any re-dispatched `keyDown:` for the exact same NSEvent is suppressed.
        keys.set(
            &KeyClaims {
                field: FieldClaim::Text,
                navigation: false,
                shortcuts: Vec::new(),
            },
            true,
        );
        let plan = plan_perform_key_equivalent(
            true,
            NativeKey::Backspace,
            51,
            "",
            none,
            false,
            200.5,
            true,
            false,
            &mut keys,
            &mut dedup,
        );
        assert_eq!(
            plan,
            PerformKeyEquivPlan::HandleKeyDown(NativeKey::Backspace)
        );
        // Exact same NSEvent arriving at `keyDown:` is suppressed once.
        assert!(dedup.take_if_matches(200.5, 51, none));
        // A second check for the same stamp does not suppress again.
        assert!(!dedup.take_if_matches(200.5, 51, none));

        // 3. Auto-repeat or next press has a newer timestamp -> NOT suppressed.
        let plan_repeat = plan_perform_key_equivalent(
            true,
            NativeKey::Backspace,
            51,
            "",
            none,
            true,
            200.6,
            true,
            false,
            &mut keys,
            &mut dedup,
        );
        assert_eq!(
            plan_repeat,
            PerformKeyEquivPlan::HandleKeyDown(NativeKey::Backspace)
        );
        assert!(!dedup.take_if_matches(200.7, 51, none));
        // Non-matching keyDown also clears stale stamp.
        assert!(!dedup.take_if_matches(200.6, 51, none));

        // 4. Tab claimed via navigation focus -> handled in `performKeyEquivalent:`.
        keys.set(
            &KeyClaims {
                field: FieldClaim::None,
                navigation: true,
                shortcuts: Vec::new(),
            },
            true,
        );
        let plan_tab = plan_perform_key_equivalent(
            true,
            NativeKey::Tab,
            48,
            "\t",
            none,
            false,
            300.0,
            false,
            false,
            &mut keys,
            &mut dedup,
        );
        assert_eq!(plan_tab, PerformKeyEquivPlan::HandleKeyDown(NativeKey::Tab));
        assert!(dedup.take_if_matches(300.0, 48, none));

        // 5. Active IME preedit (`was_marked == true`): unmodified special key routes to IME first,
        // while `Cmd+S` / `Cmd+Q` MUST bypass IME-first so unclaimed host shortcuts reach the DAW.
        let plan_ime = plan_perform_key_equivalent(
            true,
            NativeKey::Backspace,
            51,
            "",
            none,
            false,
            400.0,
            true,
            true,
            &mut keys,
            &mut dedup,
        );
        assert_eq!(plan_ime, PerformKeyEquivPlan::RouteToImeFirst);

        let cmd = NativeMods {
            meta: true,
            ..NativeMods::default()
        };
        let plan_cmd_s_unclaimed = plan_perform_key_equivalent(
            true,
            NativeKey::Char('s'),
            1,
            "s",
            cmd,
            false,
            410.0,
            true,
            true,
            &mut keys,
            &mut dedup,
        );
        assert_eq!(plan_cmd_s_unclaimed, PerformKeyEquivPlan::ForwardToSuper);
        assert!(!dedup.take_if_matches(410.0, 1, cmd));

        // 6. Focus loss / input reset clears any pending dedup stamp.
        dedup.record(500.0, 51, none);
        dedup.clear();
        assert!(!dedup.take_if_matches(500.0, 51, none));
    }

    #[test]
    fn g20_press_and_hold_replacement_range_deletes_base_char_before_committing_accent() {
        let mut shadow = MacImeShadowBuffer::default();
        let none = NativeMods::default();

        // User presses and holds 'e' -> initial keyDown types 'e'.
        shadow.note_keydown(NativeKey::Char('e'), "e", none);
        assert_eq!(shadow.selected_range(), (1, 0));
        assert_eq!(
            shadow.substring_for_utf16_range(0, 1),
            Some(("e".to_owned(), 0, 1))
        );

        // User selects 'é' from macOS press-and-hold popover (`replacementRange = {0, 1}`).
        // Simulate picking via mouse (outside interpretKeyEvents:) -> deletes 1 char, commits "é".
        let plan = plan_insert_text("é", Some((0, 1)), false, None, &mut shadow);
        assert_eq!(
            plan,
            InsertTextPlan {
                clear_marked: false,
                delete_chars: 1,
                commit: Some("é".to_owned()),
                ime_handled_keydown: false,
                deferred_to_keydown: false,
            }
        );
        assert_eq!(shadow.selected_range(), (1, 0));
        assert_eq!(
            shadow.substring_for_utf16_range(0, 1),
            Some(("é".to_owned(), 0, 1))
        );

        // Selecting via number key '2' inside `handleEvent:` also deletes 1 char, commits "é",
        // and marks `ime_handled_keydown = true` so '2' does NOT leak into the text field.
        let mut shadow2 = MacImeShadowBuffer::default();
        shadow2.note_keydown(NativeKey::Char('e'), "e", none);
        let plan_num = plan_insert_text("é", Some((0, 1)), false, Some("2"), &mut shadow2);
        assert_eq!(
            plan_num,
            InsertTextPlan {
                clear_marked: false,
                delete_chars: 1,
                commit: Some("é".to_owned()),
                ime_handled_keydown: true,
                deferred_to_keydown: false,
            }
        );
    }

    #[test]
    fn g20_dictation_and_text_replacement_unmarked_single_ascii_commits_are_preserved() {
        let mut shadow = MacImeShadowBuffer::default();

        // 1. Dictation / Voice Control commits a single unmarked ASCII character outside `handleEvent:`.
        // Must NEVER be dropped!
        let dictation = plan_insert_text("a", None, false, None, &mut shadow);
        assert_eq!(
            dictation,
            InsertTextPlan {
                clear_marked: false,
                delete_chars: 0,
                commit: Some("a".to_owned()),
                ime_handled_keydown: false,
                deferred_to_keydown: false,
            }
        );

        // 2. Text Replacement replacing "omw" (3 chars) with a single ASCII symbol "!" outside `handleEvent:`.
        shadow.clear();
        shadow.push_str("omw");
        let replacement = plan_insert_text("!", Some((0, 3)), false, None, &mut shadow);
        assert_eq!(
            replacement,
            InsertTextPlan {
                clear_marked: false,
                delete_chars: 3,
                commit: Some("!".to_owned()),
                ime_handled_keydown: false,
                deferred_to_keydown: false,
            }
        );

        // 3. Normal synchronous `keyDown:` for 'a' routed through `handleEvent:` MUST still
        // defer to `keyDown:` (no duplicate "aa") and mark `deferred_to_keydown = true`.
        let normal_key = plan_insert_text("a", None, false, Some("a"), &mut shadow);
        assert_eq!(
            normal_key,
            InsertTextPlan {
                clear_marked: false,
                delete_chars: 0,
                commit: None,
                ime_handled_keydown: false,
                deferred_to_keydown: true,
            }
        );

        // 4. Marked IME commit replacing only its marked range does NOT emit spurious backspaces.
        shadow.clear();
        shadow.push_str("hi");
        assert_eq!(shadow.marked_range(2), Some((2, 2)));
        let marked_commit = plan_insert_text("日本", Some((2, 2)), true, Some("\r"), &mut shadow);
        assert_eq!(
            marked_commit,
            InsertTextPlan {
                clear_marked: true,
                delete_chars: 0,
                commit: Some("日本".to_owned()),
                ime_handled_keydown: true,
                deferred_to_keydown: false,
            }
        );

        // 5. Surrogate pair (2 UTF-16 code units = 1 Unicode scalar) deletes as 1 Backspace, not 2.
        shadow.clear();
        shadow.push_str("😀");
        assert_eq!(shadow.utf16_len(), 2);
        let emoji_replace = plan_insert_text("😁", Some((0, 2)), false, None, &mut shadow);
        assert_eq!(emoji_replace.delete_chars, 1);
        assert_eq!(emoji_replace.commit.as_deref(), Some("😁"));

        // 6. Bogus/out-of-bounds, non-tail, or empty-shadow replacementRange MUST emit 0 Backspaces
        // (never blindly delete user text from an unknown or mismatched caret!).
        let bogus = plan_insert_text("x", Some((0, usize::MAX / 2)), false, None, &mut shadow);
        assert_eq!(bogus.delete_chars, 0);

        shadow.clear();
        let empty_shadow = plan_insert_text("é", Some((0, 1)), false, None, &mut shadow);
        assert_eq!(empty_shadow.delete_chars, 0);
        assert_eq!(empty_shadow.commit.as_deref(), Some("é"));

        shadow.clear();
        shadow.push_str("hello");
        let non_tail = plan_insert_text("Z", Some((0, 2)), false, None, &mut shadow);
        assert_eq!(non_tail.delete_chars, 0);
        assert_eq!(non_tail.commit.as_deref(), Some("Z"));

        // Marked branch: non-tail range emits 0 Backspaces; tail-aligned prefix deletes exact suffix.
        shadow.clear();
        shadow.push_str("abc");
        let marked_non_tail = plan_insert_text("Z", Some((0, 1)), true, None, &mut shadow);
        assert_eq!(marked_non_tail.delete_chars, 0);

        shadow.clear();
        shadow.push_str("ab");
        let marked_tail_prefix = plan_insert_text("B", Some((1, 3)), true, None, &mut shadow);
        assert_eq!(marked_tail_prefix.delete_chars, 1);
        assert_eq!(marked_tail_prefix.commit.as_deref(), Some("B"));
    }

    #[test]
    fn g20_handle_event_silent_ime_consumption_vs_normal_keys_and_commands() {
        // 1. Normal ASCII 'a' deferred to keyDown: handleEvent returned YES, deferred=true -> NOT consumed.
        assert!(!ime_consumed_keydown_after_handle_event(
            false,
            true,
            false,
            true,
            false,
            false,
            NativeKey::Char('a'),
        ));

        // 2. Normal command key (Backspace/Left/Escape) with no popover: doCommandBySelector fired -> NOT consumed.
        assert!(!ime_consumed_keydown_after_handle_event(
            false,
            true,
            false,
            false,
            true,
            false,
            NativeKey::Left,
        ));

        // 3. Press-and-hold popover silently intercepts Left/Escape/repeated 'e':
        // handleEvent returned YES, neither doCommandBySelector nor deferred insertText fired -> CONSUMED!
        assert!(ime_consumed_keydown_after_handle_event(
            false,
            true,
            false,
            false,
            false,
            false,
            NativeKey::Left,
        ));
        assert!(ime_consumed_keydown_after_handle_event(
            false,
            true,
            false,
            false,
            false,
            false,
            NativeKey::Escape,
        ));
        assert!(ime_consumed_keydown_after_handle_event(
            false,
            true,
            false,
            false,
            false,
            false,
            NativeKey::Char('e'),
        ));

        // 4. Accent commit (insertText handled): CONSUMED.
        assert!(ime_consumed_keydown_after_handle_event(
            false,
            true,
            true,
            false,
            false,
            false,
            NativeKey::Char('2'),
        ));

        // 5. Active CJK composition candidate control key: CONSUMED even if handleEvent=false.
        assert!(ime_consumed_keydown_after_handle_event(
            true,
            false,
            false,
            false,
            true,
            false,
            NativeKey::Escape,
        ));

        // 6. Fallback without inputContext (handleEvent=false) on normal unmarked key: NOT consumed.
        assert!(!ime_consumed_keydown_after_handle_event(
            false,
            false,
            false,
            false,
            false,
            false,
            NativeKey::Backspace,
        ));
    }

    #[test]
    fn g19_occlusion_state_and_pump_pause_resume_and_drawable_sync() {
        let mut occ = OcclusionState::default();
        assert!(!occ.is_occluded());
        assert_eq!(occ.update(false), OcclusionTransition::Unchanged);
        assert_eq!(occ.update(true), OcclusionTransition::BecameOccluded);
        assert!(occ.is_occluded());
        assert_eq!(occ.update(true), OcclusionTransition::Unchanged);
        assert_eq!(occ.update(false), OcclusionTransition::BecameVisible);
        assert!(!occ.is_occluded());

        // Multi-window pump pauses ONLY when every attached window is occluded.
        assert!(!should_pause_pump_for_occlusion(&[]));
        assert!(should_pause_pump_for_occlusion(&[true]));
        assert!(should_pause_pump_for_occlusion(&[true, true]));
        assert!(!should_pause_pump_for_occlusion(&[true, false]));
        assert!(!should_pause_pump_for_occlusion(&[false, false]));

        // Drawable size sync detects physical size mismatches and non-finite sizes.
        assert!(!should_sync_drawable_size(800.0, 600.0, 800, 600));
        assert!(should_sync_drawable_size(800.0, 600.0, 802, 600));
        assert!(should_sync_drawable_size(f64::NAN, 600.0, 800, 600));
    }

    #[test]
    fn g29_macos_scroll_phase_momentum_and_direction_inverted_mapping() {
        assert_eq!(macos_scroll_phase(0), ScrollPhase::None);
        assert_eq!(macos_scroll_phase(1 << 0), ScrollPhase::Began);
        assert_eq!(macos_scroll_phase(1 << 1), ScrollPhase::Stationary);
        assert_eq!(macos_scroll_phase(1 << 2), ScrollPhase::Changed);
        assert_eq!(macos_scroll_phase(1 << 3), ScrollPhase::Ended);
        assert_eq!(macos_scroll_phase(1 << 4), ScrollPhase::Cancelled);
        assert_eq!(macos_scroll_phase(1 << 5), ScrollPhase::MayBegin);

        let mods = NativeMods::default();
        let direct = macos_scroll_event(20.0, -30.0, true, 1 << 2, 0, true, mods);
        assert_eq!(
            direct,
            NativeEvent::Scroll {
                dx: -2.0,
                dy: -3.0,
                mods,
                meta: ScrollMeta {
                    phase: ScrollPhase::Changed,
                    momentum_phase: ScrollPhase::None,
                    direction_inverted: true,
                    precise: true,
                },
            }
        );
        if let NativeEvent::Scroll { meta, .. } = direct {
            assert!(!meta.is_momentum());
        }

        let coasting = macos_scroll_event(0.0, 15.0, true, 0, 1 << 2, true, mods);
        if let NativeEvent::Scroll { dx, dy, meta, .. } = coasting {
            assert_eq!((dx, dy), (0.0, 1.5));
            assert!(meta.is_momentum());
            assert_eq!(meta.momentum_phase, ScrollPhase::Changed);
            assert!(meta.direction_inverted);
            assert!(meta.precise);
        } else {
            panic!("expected NativeEvent::Scroll");
        }
    }

    #[test]
    fn macos_occlusion_pre_first_shown_guard_and_view_did_move_to_window_expose() {
        let mk =
            |occluded, has_presented_once, has_been_visible, is_out_of_process| PumpOcclusionView {
                occluded,
                has_presented_once,
                has_been_visible,
                is_out_of_process,
            };
        assert!(!should_pause_pump_for_occlusion_gated(&[]));
        // Never pauses before first shown, before has_been_visible, or on out-of-process hosts.
        assert!(!should_pause_pump_for_occlusion_gated(&[mk(
            true, false, true, false
        )]));
        assert!(!should_pause_pump_for_occlusion_gated(&[mk(
            true, true, false, false
        )]));
        assert!(!should_pause_pump_for_occlusion_gated(&[mk(
            true, true, true, true
        )]));
        assert!(!should_pause_pump_for_occlusion_gated(&[
            mk(true, true, true, false),
            mk(true, false, true, false),
        ]));
        assert!(!should_pause_pump_for_occlusion_gated(&[mk(
            false, true, true, false
        )]));
        // Normal top-level window that observed VISIBLE, presented once, and is now occluded pauses.
        assert!(should_pause_pump_for_occlusion_gated(&[mk(
            true, true, true, false
        )]));
        assert!(should_pause_pump_for_occlusion_gated(&[
            mk(true, true, true, false),
            mk(true, true, true, false),
        ]));

        // wgpu#8309 + out-of-process ViewBridge occlusion rules:
        // (a) Out-of-process host with occlusionState == 0 on frames 1..N never reports occluded.
        let mut oop_seen = false;
        assert!(!macos_view_is_occluded(true, 0, true, &mut oop_seen));
        assert!(!oop_seen);
        assert_ne!(
            effective_macos_occlusion_bits(true, 0, true, oop_seen)
                & NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            0
        );
        // Even after observing VISIBLE once, out-of-process host stays non-occluded at 0.
        assert!(!macos_view_is_occluded(
            true,
            NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            true,
            &mut oop_seen
        ));
        assert!(oop_seen);
        assert!(!macos_view_is_occluded(true, 0, true, &mut oop_seen));
        assert_ne!(
            effective_macos_occlusion_bits(true, 0, true, oop_seen)
                & NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            0
        );

        // (b) Normal top-level window with occlusionState == 0 before ever visible is NOT occluded.
        let mut top_seen = false;
        assert!(!macos_view_is_occluded(true, 0, false, &mut top_seen));
        assert!(!top_seen);
        assert_ne!(
            effective_macos_occlusion_bits(true, 0, false, top_seen)
                & NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            0
        );

        // (c) Normal top-level window that observed VISIBLE and then drops to 0 IS occluded.
        assert!(!macos_view_is_occluded(
            true,
            NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            false,
            &mut top_seen
        ));
        assert!(top_seen);
        assert!(macos_view_is_occluded(true, 0, false, &mut top_seen));
        assert_eq!(
            effective_macos_occlusion_bits(true, 0, false, top_seen)
                & NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            0
        );

        // (d) Detached view reports 0 effective occlusion bits.
        assert_eq!(effective_macos_occlusion_bits(false, 0, true, false), 0);

        // `viewDidMoveToWindow` into a non-nil NSWindow MUST always emit Expose and wake the
        // event loop even when `OcclusionState::update(false)` returns `Unchanged`.
        let mut occ = OcclusionState::default();
        let initial_visible = plan_view_did_move_to_window(&mut occ, false);
        assert_eq!(initial_visible.transition, OcclusionTransition::Unchanged);
        assert!(initial_visible.emit_expose);
        assert!(initial_visible.wake_event_loop);
        assert!(initial_visible.sync_pump_occlusion);

        let moved_occluded = plan_view_did_move_to_window(&mut occ, true);
        assert_eq!(
            moved_occluded.transition,
            OcclusionTransition::BecameOccluded
        );
        assert!(moved_occluded.emit_expose);
        assert!(moved_occluded.wake_event_loop);
        assert!(moved_occluded.sync_pump_occlusion);
    }

    #[test]
    fn embedded_initial_logical_size_avoids_retina_and_fractional_double_division() {
        // Retina 2x host container at 920x480 pt with caller passing scale=1.0 logical guess (920, 480):
        // must adopt parent_bounds (920x480) instead of dividing to half-size (460x240).
        assert_eq!(
            embedded_initial_logical_size((920.0, 480.0), (920, 480), 2.0),
            (920.0, 480.0)
        );
        // Fractional 1.5x and 1.25x scales likewise adopt non-empty parent container bounds verbatim.
        assert_eq!(
            embedded_initial_logical_size((920.0, 480.0), (920, 480), 1.5),
            (920.0, 480.0)
        );
        assert_eq!(
            embedded_initial_logical_size((800.0, 500.0), (800, 500), 1.25),
            (800.0, 500.0)
        );
        // Empty or sub-1pt parent container falls back to requested_phys / scale.
        assert_eq!(
            embedded_initial_logical_size((0.0, 0.0), (1840, 960), 2.0),
            (920.0, 480.0)
        );
        assert_eq!(
            embedded_initial_logical_size((0.5, 480.0), (1380, 720), 1.5),
            (920.0, 480.0)
        );
        // Non-finite or zero scale safely clamps to 1.0 on fallback.
        assert_eq!(
            embedded_initial_logical_size((0.0, 0.0), (920, 480), 0.0),
            (920.0, 480.0)
        );
        assert_eq!(
            embedded_initial_logical_size((0.0, 0.0), (920, 480), f64::NAN),
            (920.0, 480.0)
        );

        assert!(!should_sync_layer_frame(
            (0.0, 0.0),
            (920.0, 480.0),
            (0.0, 0.0),
            (920.2, 479.8)
        ));
        assert!(should_sync_layer_frame(
            (0.0, 0.0),
            (460.0, 240.0),
            (0.0, 0.0),
            (920.0, 480.0)
        ));
        assert!(should_sync_layer_frame(
            (1.0, 0.0),
            (920.0, 480.0),
            (0.0, 0.0),
            (920.0, 480.0)
        ));
    }

    #[test]
    fn extension_and_service_hosts() {
        let path = "/App.app/PlugIns/Filter.appex/";
        assert!(is_out_of_process_macos_host(true, false, None, None, path));
        assert!(!is_out_of_process_macos_host(
            false, false, None, None, path
        ));
        assert!(!is_out_of_process_macos_host(
            true,
            false,
            None,
            None,
            "/Filter.appex/Host.app"
        ));
        assert!(is_out_of_process_macos_host(
            true,
            false,
            Some("NSServiceWindow"),
            None,
            ""
        ));
    }

    #[test]
    fn out_of_process_macos_host_rejects_standalone_even_with_host_signals() {
        assert!(!is_out_of_process_macos_host(
            false,
            true,
            Some("_NSViewServiceWindow"),
            Some("AUHostingServiceXPC_arrow"),
            "",
        ));
        assert!(!is_out_of_process_macos_host(
            false,
            false,
            Some("NSRemoteView"),
            Some("AUHostingService"),
            "",
        ));
        assert!(!is_out_of_process_macos_host(false, false, None, None, ""));
    }

    #[test]
    fn out_of_process_macos_host_rejects_in_process_daws_and_tests() {
        for (window_class, process_name) in [
            (Some("NSWindow"), Some("Live")),
            (Some("REAPERWindow"), Some("REAPER")),
            (Some("NSWindow"), Some("Cubase 14")),
            (Some("NSWindow"), Some("Bitwig Studio")),
            (Some("NSWindow"), Some("Studio One")),
            (Some("NSPanel"), Some("os_host_interaction")),
            (None, None),
        ] {
            assert!(
                !is_out_of_process_macos_host(true, false, window_class, process_name, ""),
                "in-process host ({window_class:?}, {process_name:?}) must keep native top-level windows enabled"
            );
        }
    }

    #[test]
    fn out_of_process_macos_host_detects_logic_pro_apple_silicon_and_individual_signals() {
        // Full Logic Pro Apple Silicon AUHostingService signature.
        assert!(is_out_of_process_macos_host(
            true,
            true,
            Some("_NSViewServiceWindow"),
            Some("AUHostingServiceXPC_arrow"),
            "",
        ));

        // Activation policy Prohibited alone.
        assert!(is_out_of_process_macos_host(
            true,
            true,
            Some("NSWindow"),
            Some("Logic Pro"),
            "",
        ));
        assert!(is_out_of_process_macos_host(true, true, None, None, ""));

        // Parent window class signals independently (case-insensitive).
        for cls in [
            "NSViewServiceWindow",
            "_NSViewServiceWindow",
            "NSRemoteView",
            "NSRemoteViewWindow",
            "AUHostingWindow",
            "TUINSWindow",
            "Custom_ViewService_Bridge",
        ] {
            assert!(
                is_out_of_process_macos_host(true, false, Some(cls), Some("Host"), ""),
                "parent window class {cls:?} must trigger out-of-process fallback"
            );
        }

        // Process name signal independently (case-insensitive).
        for proc_name in [
            "AUHostingService",
            "AUHostingServiceXPC_arrow",
            "auhostingservice-arm64",
        ] {
            assert!(
                is_out_of_process_macos_host(true, false, Some("NSWindow"), Some(proc_name), ""),
                "process name {proc_name:?} must trigger out-of-process fallback"
            );
        }
    }
}
