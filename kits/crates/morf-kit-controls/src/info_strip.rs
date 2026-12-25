//! Zero-allocation hover parameter status reporting and docked footer [`info_strip`].
//!
//! Controls call [`report_hover`] each frame with static [`ParamMeta`] and a lazy value writer.
//! Unhovered controls return immediately on the first line — zero closure calls, zero formatting,
//! zero heap allocation — and the active/hovered control reuses a single `Ui::local` buffer.

use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, Not};

use morf::Ui;
use morf::prelude::{Align, El, Id, Len, row, spacer};
use morf::raw::MemoToken;
use morf_kit::plane::{self, Emphasis, Role, State};
use morf_kit::{Face, Tokens, Tone, Type, ink_text};

/// Shared `Ui::local` key holding the single reusable hover-status buffer.
const INFO_STRIP_STATE_ID: &str = "morf.info_strip.state";

/// Compact `u8` bitflags listing interaction hints shown in [`info_strip`] and [`hover_tip_line`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ParamHintFlags(u8);

impl ParamHintFlags {
    pub const NONE: Self = Self(0);
    pub const FINE: Self = Self(1 << 0);
    pub const SNAP: Self = Self(1 << 1);
    pub const FREE: Self = Self(1 << 2);
    pub const RESET: Self = Self(1 << 3);
    pub const EXACT: Self = Self(1 << 4);
    pub const MENU: Self = Self(1 << 5);
    pub const MOD_DROP: Self = Self(1 << 6);
    pub const WHEEL: Self = Self(1 << 7);

    /// Common continuous-parameter hint set (`FINE | SNAP | RESET | MENU`).
    pub const STANDARD: Self = Self(Self::FINE.0 | Self::SNAP.0 | Self::RESET.0 | Self::MENU.0);

    #[must_use]
    pub const fn empty() -> Self {
        Self::NONE
    }

    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Formats the active hint labels separated by `" · "` directly into `out` without allocating
    /// any intermediate strings.
    pub fn write_into(self, out: &mut String) {
        const TABLE: [(ParamHintFlags, &str); 8] = [
            (ParamHintFlags::FINE, "Shift Fine"),
            (ParamHintFlags::SNAP, "Ctrl Snap"),
            (ParamHintFlags::FREE, "Alt Free"),
            (ParamHintFlags::RESET, "Dbl Reset"),
            (ParamHintFlags::EXACT, "Enter Exact"),
            (ParamHintFlags::MENU, "R-Click Menu"),
            (ParamHintFlags::MOD_DROP, "Drop Mod"),
            (ParamHintFlags::WHEEL, "Scroll Step"),
        ];
        let mut first = true;
        for (flag, text) in TABLE {
            if self.contains(flag) {
                if !first {
                    out.push_str(" · ");
                }
                out.push_str(text);
                first = false;
            }
        }
    }
}

impl BitOr for ParamHintFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for ParamHintFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for ParamHintFlags {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for ParamHintFlags {
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl Not for ParamHintFlags {
    type Output = Self;
    fn not(self) -> Self::Output {
        Self(!self.0)
    }
}

/// Static metadata describing a parameter for [`report_hover`] and [`info_strip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ParamMeta {
    pub name: &'static str,
    pub desc: &'static str,
    pub hints: ParamHintFlags,
}

impl ParamMeta {
    #[must_use]
    pub const fn new(name: &'static str, desc: &'static str, hints: ParamHintFlags) -> Self {
        Self { name, desc, hints }
    }
}

#[derive(Debug, Default)]
struct HoveredParamState {
    id: Option<Id>,
    name: String,
    desc: String,
    value: String,
    scratch_value: String,
    mod_live: String,
    has_mod: bool,
    hints_text: String,
    hints_flags: ParamHintFlags,
    /// `MemoToken` of the frame in which [`info_strip`] last rendered. When `report_hover` runs
    /// *after* `info_strip` in the same frame (top-bar layout) and the displayed status changes,
    /// matching tokens tell `report_hover` to call `ui.request_frame()` once so 0-Hz hosts never
    /// stall displaying stale text.
    rendered_token: Option<MemoToken>,
}

/// Reports live hover/drag status for `id` into the shared [`info_strip`] buffer.
///
/// Checks `!ui.hovered(id) && !ui.active(id)` FIRST so unhovered controls perform **zero**
/// formatting and **zero** allocation (the `write_value` closure is never invoked). When hovered
/// or active, reuses a single `Ui::local` `String` buffer (`clear()` + write).
pub fn report_hover(
    ui: &mut Ui,
    id: impl Into<Id>,
    meta: ParamMeta,
    write_value: impl FnOnce(&mut String),
    mod_live: Option<&str>,
) {
    report_hover_str(
        ui,
        id,
        meta.name,
        meta.desc,
        meta.hints,
        write_value,
        mod_live,
    );
}

/// Crate-internal borrowed-string variant of [`report_hover`] used by [`crate::ValueControl`] so
/// dynamic `.label(...)` and `.description(...)` overrides populate [`info_strip`] while keeping
/// the exact same zero-allocation unhovered fast path.
pub(crate) fn report_hover_str(
    ui: &mut Ui,
    id: impl Into<Id>,
    name: &str,
    desc: &str,
    hints: ParamHintFlags,
    write_value: impl FnOnce(&mut String),
    mod_live: Option<&str>,
) {
    let id = id.into();
    if !ui.hovered(id) && !ui.active(id) {
        return;
    }
    let is_active = ui.active_id() == Some(id);
    if !is_active
        && let Some(active_id) = ui.active_id()
        && active_id != id
        && ui.local::<HoveredParamState>(INFO_STRIP_STATE_ID).id == Some(active_id)
    {
        // Keep the actively dragged control pinned in the info strip while dragging over siblings.
        return;
    }
    let current_token = ui.memo_token();
    let state = ui.local::<HoveredParamState>(INFO_STRIP_STATE_ID);
    let id_changed = state.id != Some(id);
    state.id = Some(id);

    let name_changed = state.name != name;
    if name_changed {
        state.name.clear();
        state.name.push_str(name);
    }
    let desc_changed = state.desc != desc;
    if desc_changed {
        state.desc.clear();
        state.desc.push_str(desc);
    }

    std::mem::swap(&mut state.value, &mut state.scratch_value);
    state.value.clear();
    write_value(&mut state.value);
    let value_changed = state.value != state.scratch_value;

    let clean_mod = mod_live.filter(|s| !s.is_empty());
    let prev_mod = state.has_mod.then(|| {
        state
            .mod_live
            .strip_prefix("→ ")
            .unwrap_or(state.mod_live.as_str())
    });
    let mod_changed = prev_mod != clean_mod;
    if mod_changed {
        state.mod_live.clear();
        if let Some(live) = clean_mod {
            state.mod_live.push_str("→ ");
            state.mod_live.push_str(live);
            state.has_mod = true;
        } else {
            state.has_mod = false;
        }
    }

    let hints_changed =
        state.hints_flags != hints || (state.hints_text.is_empty() && !hints.is_empty());
    if hints_changed {
        state.hints_text.clear();
        hints.write_into(&mut state.hints_text);
        state.hints_flags = hints;
    }

    let changed =
        id_changed || name_changed || desc_changed || value_changed || mod_changed || hints_changed;
    if changed && state.rendered_token == Some(current_token) {
        ui.request_frame();
    }
}

/// Renders a sleek 1-line docked tonal footer strip showing the currently hovered or dragged
/// parameter reported via [`report_hover`]:
///
/// `[Name]  [Value] [→ Mod]  [Description]   [Shift Fine · Ctrl Snap · Dbl Reset · R-Click Menu]`
///
/// Displays `idle_text` when no control is hovered or active.
#[must_use]
pub fn info_strip(ui: &mut Ui, t: &Tokens, idle_text: &str) -> El {
    let hovered_id = ui.hovered_id();
    let active_id = ui.active_id();
    let current_token = ui.memo_token();
    let state = ui.local::<HoveredParamState>(INFO_STRIP_STATE_ID);
    state.rendered_token = Some(current_token);
    let live = state
        .id
        .is_some_and(|id| hovered_id == Some(id) || active_id == Some(id));

    let content = if live {
        let mut parts: Vec<El> = Vec::with_capacity(6);
        if !state.name.is_empty() {
            parts.push(
                ink_text(
                    t,
                    state.name.as_str(),
                    Type::Caption,
                    Face::Body,
                    t.tone(Tone::Ink),
                )
                .lines(1)
                .shrink(0.0),
            );
        }
        if !state.value.is_empty() {
            parts.push(
                ink_text(
                    t,
                    state.value.as_str(),
                    Type::Caption,
                    Face::Mono,
                    t.tone(Tone::Ink),
                )
                .lines(1)
                .shrink(0.0),
            );
        }
        if state.has_mod && !state.mod_live.is_empty() {
            let mod_ink = t.tone(t.chrome.mod_tone);
            parts.push(
                ink_text(
                    t,
                    state.mod_live.as_str(),
                    Type::Caption,
                    Face::Mono,
                    mod_ink,
                )
                .lines(1)
                .shrink(0.0),
            );
        }
        if !state.desc.is_empty() {
            parts.push(
                ink_text(
                    t,
                    state.desc.as_str(),
                    Type::Caption,
                    Face::Body,
                    t.tone(Tone::Dim),
                )
                .lines(1)
                .min_w(0.0),
            );
        }
        parts.push(spacer());
        if !state.hints_text.is_empty() {
            parts.push(
                ink_text(
                    t,
                    state.hints_text.as_str(),
                    Type::Micro,
                    Face::Mono,
                    t.tone(Tone::Dim),
                )
                .lines(1)
                .shrink(0.0),
            );
        }
        row(parts).gap(t.space.s).align(Align::Center).w(Len::Fill)
    } else {
        state.id = None;
        row([ink_text(t, idle_text, Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1)])
            .align(Align::Center)
            .w(Len::Fill)
    };

    let mut surf = plane::surface(
        t,
        Role::Group,
        Role::Canvas,
        Emphasis::Tonal,
        State::NONE,
        0.0,
        0.0,
    );
    surf.radius = 0.0;
    let strip_h = (t.size.control - 2.0).max(t.size.line);
    plane::apply(content.h(strip_h).pad((t.space.m, 0.0)).clip(), &surf)
}

/// Lazy hover tooltip builder: returns `Some(...)` ONLY when `id` is currently hovered or active.
/// Unhovered controls skip `write_value` completely, avoiding per-frame `format!` allocations.
#[must_use]
pub fn hover_tip_line(
    ui: &Ui,
    id: impl Into<Id>,
    name: &str,
    write_value: impl FnOnce(&mut String),
    hints: ParamHintFlags,
) -> Option<String> {
    let id = id.into();
    if !ui.hovered(id) && !ui.active(id) {
        return None;
    }
    let mut out = String::with_capacity(name.len() + 32);
    if !name.is_empty() {
        out.push_str(name);
        out.push_str(": ");
    }
    write_value(&mut out);
    if !hints.is_empty() {
        if !out.is_empty() {
            out.push_str("  ·  ");
        }
        hints.write_into(&mut out);
    }
    Some(out)
}
