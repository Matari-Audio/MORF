//! Composable right-click parameter context menu built on [`morf_kit_overlay::context_menu`].
//!
//! Provides a shared per-`Ui` parameter clipboard (`"morf.param_clipboard"`), a right-click /
//! `Shift+F10` trigger helper ([`param_menu_trigger`]), and a capability-driven menu builder
//! ([`param_menu`]) emitting typed [`ParamMenuAction`] values.

use std::cell::RefCell;
use std::collections::HashMap;

use morf::Ui;
use morf::geometry::Point;
use morf::prelude::{Button, El, Id, Key, Vec2};
use morf_kit::behavior::Cx;
use morf_kit::{Tokens, Value, commit};
use morf_kit_overlay::{MenuItem, MenuPlace, context_menu, heading, item, separator, submenu};

/// Shared `Ui::local` slot storing the last copied normalized parameter value and display text.
const CLIPBOARD_ID: &str = "morf.param_clipboard";

const MAX_POPUP_ID_CACHE: usize = 1024;

thread_local! {
    static POPUP_IDS: RefCell<HashMap<Id, Id>> = RefCell::new(HashMap::new());
}

/// Zero-alloc-on-hit interned `"{base}:menu"` popup id matching `morf_kit_overlay::context_menu`.
fn menu_popup_id(base: Id) -> Id {
    POPUP_IDS.with(|cache| {
        if let Some(&id) = cache.borrow().get(&base) {
            return id;
        }
        let id = Id::of(&format!("{}:menu", base.as_str()));
        let mut map = cache.borrow_mut();
        if map.len() >= MAX_POPUP_ID_CACHE {
            map.clear();
        }
        map.insert(base, id);
        id
    })
}

/// Clipboard storing the last copied normalized parameter value and formatted display text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParamClipboard {
    copied: Option<CopiedParam>,
}

#[derive(Debug, Clone, PartialEq)]
struct CopiedParam {
    norm: f64,
    text: String,
}

impl ParamClipboard {
    /// Creates an empty parameter clipboard.
    #[must_use]
    pub const fn new() -> Self {
        Self { copied: None }
    }

    /// Stores `(norm, text)`, clamping finite values into `0.0..=1.0` and normalizing non-finite
    /// values to `0.0`.
    pub fn copy(&mut self, norm: f64, text: impl Into<String>) {
        let clean = if norm.is_finite() {
            norm.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.copied = Some(CopiedParam {
            norm: clean,
            text: text.into(),
        });
    }

    /// Returns the stored `(norm, text)`, if any.
    #[must_use]
    pub fn copied(&self) -> Option<(f64, &str)> {
        self.copied.as_ref().map(|c| (c.norm, c.text.as_str()))
    }

    /// Clears the clipboard.
    pub fn clear(&mut self) {
        self.copied = None;
    }
}

/// Stores `(norm, text)` in the shared parameter clipboard so any control in the same `Ui` can
/// paste it via [`param_menu`].
pub fn copy_param(ui: &mut Ui, norm: f64, text: impl Into<String>) {
    ui.local::<ParamClipboard>(CLIPBOARD_ID).copy(norm, text);
}

/// Returns the last copied `(norm, text)` stored in the shared parameter clipboard, if any.
#[must_use]
pub fn copied_param(ui: &mut Ui) -> Option<(f64, &str)> {
    ui.local::<ParamClipboard>(CLIPBOARD_ID).copied()
}

/// Clears the shared parameter clipboard.
pub fn clear_param_clipboard(ui: &mut Ui) {
    ui.local::<ParamClipboard>(CLIPBOARD_ID).clear();
}

/// MIDI Learn state shown inside [`param_menu`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiLearnMenuState {
    /// Not mapped and not currently listening for MIDI input.
    Unmapped,
    /// Armed and waiting for an incoming MIDI CC message.
    Armed,
    /// Mapped to a MIDI source described by the contained label (e.g. `"CC 74 (Ch 1)"`).
    Mapped(String),
}

/// One modulation route targeting a parameter, listed inside [`param_menu`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParamModRoute<'a> {
    /// Stable caller-chosen route identifier returned in [`ParamMenuAction::ModInspect`] and
    /// [`ParamMenuAction::ModClear`].
    pub id: u64,
    /// Display label for the route (e.g. `"LFO 1 (+24%)"`).
    pub label: &'a str,
}

impl<'a> ParamModRoute<'a> {
    #[must_use]
    pub const fn new(id: u64, label: &'a str) -> Self {
        Self { id, label }
    }
}

/// Typed action returned when the user picks an item from [`param_menu`].
#[derive(Debug, Clone, PartialEq)]
pub enum ParamMenuAction<E = ()> {
    Reset,
    EnterExact,
    Copy,
    Paste(f64),
    ToggleLock,
    ToggleFine,
    ToggleSnap,
    MidiLearnArm,
    MidiLearnCancel,
    MidiUnlearn,
    ModClear(u64),
    ModClearAll,
    ModInspect(u64),
    Custom(E),
}

/// Convenience helper wrapping a custom command `action` into a [`MenuItem`] for
/// [`ParamMenuCaps::extra`].
pub fn param_menu_custom<E>(label: impl Into<String>, action: E) -> MenuItem<ParamMenuAction<E>> {
    item(label, ParamMenuAction::Custom(action))
}

/// Capability flags and optional state describing which rows [`param_menu`] shows.
#[derive(Debug, Clone)]
#[must_use]
pub struct ParamMenuCaps<'a, E = ()> {
    /// Optional parameter title shown as a non-interactive heading at the top of the menu.
    pub header: Option<&'a str>,
    /// Optional current `(norm, text)` used to automatically populate the shared clipboard when
    /// `Copy` is picked (callers may also call [`copy_param`] manually on [`ParamMenuAction::Copy`]).
    pub current: Option<(f64, &'a str)>,
    /// Show `"Reset to Default"`.
    pub reset: bool,
    /// When `true`, `"Reset to Default"` is shown disabled because the value is already at default.
    pub at_default: bool,
    /// Show `"Enter Value..."`.
    pub exact_entry: bool,
    /// Show `"Copy Value"` and `"Paste Value"` (backed by the shared clipboard).
    pub copy_paste: bool,
    /// `Some(locked)` shows a checkable `"Lock Parameter"` toggle row. When `Some(true)`, mutating
    /// value commands (`Reset`, `Enter Value...`, `Paste Value`) are automatically disabled.
    pub locked: Option<bool>,
    /// `Some(on)` shows a checkable `"Fine Adjustment"` toggle row.
    pub fine: Option<bool>,
    /// `Some(on)` shows a checkable `"Snap to Detents"` toggle row.
    pub snap: Option<bool>,
    /// Optional MIDI Learn rows reflecting the current mapping state.
    pub midi_learn: Option<MidiLearnMenuState>,
    /// Active modulation routes targeting this parameter.
    pub mod_routes: &'a [ParamModRoute<'a>],
    /// Extra caller-defined menu items appended after a separator.
    pub extra: Vec<MenuItem<ParamMenuAction<E>>>,
}

impl<E> Default for ParamMenuCaps<'_, E> {
    /// Safe parameter-menu defaults with `exact_entry: false` so controls without an inline text
    /// editor (such as meters or glyph toggles) do not offer a dead `"Enter Value..."` row.
    /// Opt in explicitly via [`Self::exact_entry`]`(true)` for inline-editable controls.
    fn default() -> Self {
        Self::new().exact_entry(false)
    }
}

impl<'a, E> ParamMenuCaps<'a, E> {
    /// Standard parameter menu: reset, exact entry, and copy/paste enabled.
    pub const fn new() -> Self {
        Self {
            header: None,
            current: None,
            reset: true,
            at_default: false,
            exact_entry: true,
            copy_paste: true,
            locked: None,
            fine: None,
            snap: None,
            midi_learn: None,
            mod_routes: &[],
            extra: Vec::new(),
        }
    }

    pub const fn header(mut self, header: &'a str) -> Self {
        self.header = Some(header);
        self
    }

    /// Supplies the control's current `(norm, text)` so picking `"Copy Value"` updates the shared
    /// clipboard automatically.
    pub const fn current(mut self, norm: f64, text: &'a str) -> Self {
        self.current = Some((norm, text));
        self
    }

    pub const fn reset(mut self, on: bool) -> Self {
        self.reset = on;
        self
    }

    /// Marks the parameter as already at its default value, disabling `"Reset to Default"`.
    pub const fn at_default(mut self, on: bool) -> Self {
        self.at_default = on;
        self
    }

    pub const fn exact_entry(mut self, on: bool) -> Self {
        self.exact_entry = on;
        self
    }

    pub const fn copy_paste(mut self, on: bool) -> Self {
        self.copy_paste = on;
        self
    }

    pub const fn locked(mut self, locked: bool) -> Self {
        self.locked = Some(locked);
        self
    }

    pub const fn fine(mut self, fine: bool) -> Self {
        self.fine = Some(fine);
        self
    }

    pub const fn snap(mut self, snap: bool) -> Self {
        self.snap = Some(snap);
        self
    }

    pub fn midi_learn(mut self, state: MidiLearnMenuState) -> Self {
        self.midi_learn = Some(state);
        self
    }

    pub const fn mod_routes(mut self, routes: &'a [ParamModRoute<'a>]) -> Self {
        self.mod_routes = routes;
        self
    }

    pub fn extra(mut self, items: impl IntoIterator<Item = MenuItem<ParamMenuAction<E>>>) -> Self {
        self.extra.extend(items);
        self
    }
}

fn rect_center(ui: &Ui, id: Id) -> Point {
    ui.rect(id).map_or(Point::new(0.0, 0.0), |r| {
        Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5)
    })
}

/// Returns the anchor [`Point`] to open a parameter context menu on `id` when either:
/// - `Button::Secondary` clicked `id` (returns the pointer position, or control center fallback), or
/// - `Shift+F10` was pressed while `id` held keyboard focus (returns control center).
///
/// Note: `morf::Key` currently exposes `Key::F(10)` without a dedicated `ContextMenu` variant;
/// `Shift+F10` is the cross-platform keyboard context-menu chord. Do not combine this helper with
/// [`crate::EditTrigger::SecondaryClick`] or [`crate::EditTrigger::AltSecondaryClick`] on the same
/// control, as both consume `Button::Secondary`.
///
/// On idle frames this never reads `Ui::last_pointer()`, preserving 0-Hz idle tracking.
#[must_use]
pub fn param_menu_trigger(ui: &Ui, id: impl Into<Id>) -> Option<Point> {
    let id = id.into();
    if ui.clicked_with(id, Button::Secondary) {
        return Some(
            ui.last_pointer()
                .map_or_else(|| rect_center(ui, id), |p| Point::new(p.x, p.y)),
        );
    }
    if ui.focused(id)
        && ui
            .keys()
            .iter()
            .any(|k| k.key == Key::F(10) && k.mods.shift && !k.mods.alt && !k.mods.command())
    {
        return Some(rect_center(ui, id));
    }
    None
}

/// Renders a cursor-anchored parameter context menu while `*open` using
/// [`morf_kit_overlay::context_menu`]. Returns `(El, Option<ParamMenuAction<E>>)`.
///
/// Prefer hosting one shared `param_menu` state at the view root (tracking the active parameter
/// target, open flag, and anchor [`Point`]) so right-clicking a second control cleanly replaces
/// the currently open menu without per-control overlay boilerplate.
///
/// When `!*open`, skips building menu items completely (zero per-frame item allocation).
pub fn param_menu<E>(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    open: &mut bool,
    pos: impl Into<MenuPlace>,
    caps: ParamMenuCaps<'_, E>,
) -> (El, Option<ParamMenuAction<E>>) {
    let id = id.into();
    if !*open {
        return context_menu(ui, t, id, pos, open, std::iter::empty());
    }

    let clipboard = ui.local::<ParamClipboard>(CLIPBOARD_ID).copied.clone();
    let mut items: Vec<MenuItem<ParamMenuAction<E>>> = Vec::with_capacity(12 + caps.extra.len());
    let mut has_body = false;

    if let Some(title) = caps.header {
        items.push(heading(title));
    }

    let mut push_section = |items: &mut Vec<MenuItem<ParamMenuAction<E>>>| {
        if has_body {
            items.push(separator());
        }
        has_body = true;
    };

    let is_locked = caps.locked == Some(true);

    if caps.reset || caps.exact_entry {
        push_section(&mut items);
        if caps.reset {
            items.push(
                item("Reset to Default", ParamMenuAction::Reset)
                    .shortcut("Alt+Click")
                    .disabled(caps.at_default || is_locked),
            );
        }
        if caps.exact_entry {
            items.push(
                item("Enter Value...", ParamMenuAction::EnterExact)
                    .shortcut("Enter")
                    .disabled(is_locked),
            );
        }
    }

    if caps.copy_paste {
        push_section(&mut items);
        items.push(item("Copy Value", ParamMenuAction::Copy));
        match clipboard {
            Some(c) => {
                let label = if c.text.is_empty() {
                    "Paste Value".to_owned()
                } else {
                    format!("Paste ({})", c.text)
                };
                items.push(item(label, ParamMenuAction::Paste(c.norm)).disabled(is_locked));
            }
            None => {
                items.push(item("Paste Value", ParamMenuAction::Paste(0.0)).disabled(true));
            }
        }
    }

    if caps.locked.is_some() || caps.fine.is_some() || caps.snap.is_some() {
        push_section(&mut items);
        if let Some(locked) = caps.locked {
            items.push(item("Lock Parameter", ParamMenuAction::ToggleLock).toggle(locked));
        }
        if let Some(fine) = caps.fine {
            items.push(
                item("Fine Adjustment", ParamMenuAction::ToggleFine)
                    .toggle(fine)
                    .shortcut("Shift"),
            );
        }
        if let Some(snap) = caps.snap {
            items.push(
                item("Snap to Detents", ParamMenuAction::ToggleSnap)
                    .toggle(snap)
                    .shortcut("Ctrl"),
            );
        }
    }

    if let Some(midi) = caps.midi_learn {
        push_section(&mut items);
        match midi {
            MidiLearnMenuState::Unmapped => {
                items.push(item("MIDI Learn", ParamMenuAction::MidiLearnArm));
            }
            MidiLearnMenuState::Armed => {
                items.push(item("Cancel MIDI Learn", ParamMenuAction::MidiLearnCancel));
            }
            MidiLearnMenuState::Mapped(desc) => {
                items.push(item(
                    format!("MIDI Learn (replace {desc})"),
                    ParamMenuAction::MidiLearnArm,
                ));
                items.push(item(
                    format!("Clear MIDI ({desc})"),
                    ParamMenuAction::MidiUnlearn,
                ));
            }
        }
    }

    if !caps.mod_routes.is_empty() {
        push_section(&mut items);
        for route in caps.mod_routes {
            items.push(submenu(
                route.label,
                [
                    item("Inspect Route", ParamMenuAction::ModInspect(route.id)),
                    item("Clear Route", ParamMenuAction::ModClear(route.id)),
                ],
            ));
        }
        items.push(item("Clear All Modulation", ParamMenuAction::ModClearAll));
    }

    if !caps.extra.is_empty() {
        push_section(&mut items);
        items.extend(caps.extra);
    }

    let (el, picked) = context_menu(ui, t, id, pos, open, items);
    if matches!(picked, Some(ParamMenuAction::Copy))
        && let Some((norm, text)) = caps.current
    {
        copy_param(ui, norm, text);
    }
    (el, picked)
}

/// Generic right-click / `Shift+F10` parameter context-menu controller eliminating per-editor
/// menu state, trigger polling, and `Reset` / `Copy` / `Paste` / `EnterExact` dispatch
/// boilerplate.
#[derive(Debug, Clone)]
pub struct ParamMenu<P: Copy + Eq> {
    pub open: bool,
    pub target: Option<P>,
    pub pos: Vec2,
    pub clipboard: ParamClipboard,
}

impl<P: Copy + Eq> Default for ParamMenu<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Copy + Eq> ParamMenu<P> {
    /// Creates a closed parameter menu controller with an empty clipboard.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            open: false,
            target: None,
            pos: Vec2::new(0.0, 0.0),
            clipboard: ParamClipboard::new(),
        }
    }

    /// Returns `true` while the menu is open on a target parameter.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open && self.target.is_some()
    }

    /// Returns the currently targeted parameter while the menu is open.
    #[must_use]
    pub const fn target(&self) -> Option<P> {
        if self.open { self.target } else { None }
    }

    /// Closes the menu and clears its active target.
    pub fn close(&mut self) {
        self.open = false;
        self.target = None;
    }

    /// Opens the menu for `target` at screen-space `pos`.
    pub fn open_at(&mut self, target: P, pos: Point) {
        self.open = true;
        self.target = Some(target);
        self.pos = Vec2::new(pos.x, pos.y);
    }

    /// Polls [`param_menu_trigger`] across `(param, id)` pairs in a single pass.
    ///
    /// Returns `true` if a control triggered the menu on this frame (so callers can dismiss other
    /// popovers or overlays).
    pub fn poll(&mut self, ui: &Ui, ids: impl IntoIterator<Item = (P, Id)>) -> bool {
        let mut opened = false;
        for (param, id) in ids {
            if let Some(anchor) = param_menu_trigger(ui, id) {
                self.open_at(param, anchor);
                opened = true;
            }
        }
        opened
    }

    /// Polls [`param_menu_trigger`] for a single `(param, id)` pair.
    pub fn poll_one(&mut self, ui: &Ui, param: P, id: impl Into<Id>) -> bool {
        if let Some(anchor) = param_menu_trigger(ui, id) {
            self.open_at(param, anchor);
            true
        } else {
            false
        }
    }

    /// Renders the menu for the active target `v`, automatically handling `Reset`, `Copy`,
    /// `Paste`, and `EnterExact` via [`morf_kit::commit`], [`ParamClipboard`], and
    /// [`Cx::queue_edit`], while trapping keyboard focus inside the open popup.
    ///
    /// Pass [`ParamMenuCaps::default()`] (where `exact_entry` is `false` by default) for controls
    /// without an inline editor, or opt in via `.exact_entry(true)` for inline-editable controls.
    ///
    /// Returns `(Some(el), picked)` while open (or `(None, picked)` on the frame an action closes
    /// the menu), forwarding any non-handled actions such as `ToggleLock`, `ToggleFine`,
    /// `ToggleSnap`, `MidiLearn*`, or `Mod*` back to the caller.
    pub fn render_for(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        id: impl Into<Id>,
        v: &mut (impl Value + ?Sized),
        caps: ParamMenuCaps<'_, ()>,
    ) -> (Option<El>, Option<ParamMenuAction<()>>) {
        self.render_for_with(ui, t, id, v, caps, std::iter::empty())
    }

    /// Like [`Self::render_for`], additionally appending `custom_rows` and returning any
    /// picked [`ParamMenuAction`] (including custom, lock/fine/snap, MIDI learn, or modulation
    /// actions) alongside the optional overlay element.
    pub fn render_for_with<E>(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        id: impl Into<Id>,
        mut v: &mut (impl Value + ?Sized),
        caps: ParamMenuCaps<'_, E>,
        custom_rows: impl IntoIterator<Item = MenuItem<ParamMenuAction<E>>>,
    ) -> (Option<El>, Option<ParamMenuAction<E>>) {
        let id = id.into();
        if !self.is_open() {
            let mut closed = false;
            let _ = param_menu::<E>(
                ui,
                t,
                id,
                &mut closed,
                Point::new(0.0, 0.0),
                ParamMenuCaps::default(),
            );
            self.open = false;
            self.target = None;
            return (None, None);
        }

        // Seed shared Ui clipboard from controller clipboard if the Ui slot is empty.
        if copied_param(ui).is_none()
            && let Some((norm, text)) = self.clipboard.copied()
        {
            copy_param(ui, norm, text);
        }

        let norm = v.norm();
        let default_norm = v.default_norm();
        let text = v.text();
        let label = v.label();
        let at_default = caps.at_default || (norm - default_norm).abs() <= 1e-4;
        let exact_entry = caps.exact_entry && v.can_parse();

        let header = caps
            .header
            .or_else(|| (!label.is_empty()).then_some(label.as_ref()));
        let current = caps.current.unwrap_or((norm, text.as_str()));

        let mut extra = caps.extra;
        extra.extend(custom_rows);

        let effective = ParamMenuCaps {
            header,
            current: Some(current),
            reset: caps.reset,
            at_default,
            exact_entry,
            copy_paste: caps.copy_paste,
            locked: caps.locked,
            fine: caps.fine,
            snap: caps.snap,
            midi_learn: caps.midi_learn,
            mod_routes: caps.mod_routes,
            extra,
        };

        let (el, picked) = param_menu(
            ui,
            t,
            id,
            &mut self.open,
            Point::new(self.pos.x, self.pos.y),
            effective,
        );

        if self.open {
            ui.trap_focus(menu_popup_id(id));
        } else {
            self.target = None;
        }

        match &picked {
            Some(ParamMenuAction::Reset) => {
                commit(&mut v, default_norm);
                ui.request_frame();
            }
            Some(ParamMenuAction::Copy) => {
                let (cn, ct) = current;
                copy_param(ui, cn, ct);
                self.clipboard.copy(cn, ct);
            }
            Some(ParamMenuAction::Paste(pasted)) => {
                commit(&mut v, *pasted);
                ui.request_frame();
            }
            Some(ParamMenuAction::EnterExact) => {
                Cx::new(ui).queue_edit(v.hit_id().join("value"), text);
                ui.request_frame();
            }
            _ => {}
        }

        (self.open.then_some(el), picked)
    }
}
