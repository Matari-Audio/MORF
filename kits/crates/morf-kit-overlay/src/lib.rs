#![forbid(unsafe_code)]
//! `morf-kit-overlay`: components that float above the editor or dock beside it. A select (a
//! trigger with a menu pinned under it), action/context menus, and dock panels — all
//! token-styled via [`Tokens::chrome`].

mod action_menu;
mod dock;
pub mod file_actions;

pub use action_menu::{
    MenuItem, MenuPlace, action_menu, action_menu_at, content, context_menu, heading, item, row_id,
    separator, submenu,
};
pub use dock::{Dock, DockPanel, Edge, Splitter, dock, splitter};
pub use file_actions::{FilePathAction, FilePathMenuActions, file_path_menu};

use std::cell::RefCell;
use std::collections::HashMap;

use morf::geometry::{Point, Rect as GeomRect};
use morf::prelude::{
    A11y, Align, Buttons, Color, El, Id, Key, Len, Pin, block, col, row, spacer, stack,
};
use morf::raw::{CanvasKey, Cap, Draw, Path, StrokeStyle, canvas_keyed};
use morf::{Edit, Ui};
use morf_kit::behavior::{consume_escape, unconsumed_escape};
use morf_kit::paint::{solid, stroke};
use morf_kit::plane::{self, Emphasis, Ring, Role, State};
use morf_kit::{Face, Response, Tokens, Tone, Type, activated, ink_text, part_id};

#[derive(Debug, Default)]
struct ActivePopup {
    owner: Option<Id>,
}

#[derive(Debug, Default, Clone, Copy)]
struct PopupState {
    open: bool,
    highlight: usize,
}

thread_local! {
    static MENU_IDS: RefCell<HashMap<Id, Id>> = RefCell::new(HashMap::new());
}

const MAX_ID_CACHE: usize = 1024;

/// Zero-alloc-on-hit interned `"{base}:menu"` id (bounded cache).
fn menu_part_id(base: Id) -> Id {
    MENU_IDS.with(|cache| {
        if let Some(&id) = cache.borrow().get(&base) {
            return id;
        }
        let id = Id::of(&format!("{}:menu", base.as_str()));
        let mut map = cache.borrow_mut();
        if map.len() >= MAX_ID_CACHE {
            map.clear();
        }
        map.insert(base, id);
        id
    })
}

fn claim_active_popup(ui: &mut Ui, popup_id: Id) {
    ui.local::<ActivePopup>(Id::default()).owner = Some(popup_id);
}

fn release_active_popup(ui: &mut Ui, popup_id: Id) {
    let active = ui.local::<ActivePopup>(Id::default());
    if active.owner == Some(popup_id) {
        active.owner = None;
    }
}

fn is_active_popup(ui: &mut Ui, popup_id: Id) -> bool {
    ui.local::<ActivePopup>(Id::default()).owner == Some(popup_id)
}

/// Whether the select owning this trigger currently has its menu open.
pub fn select_is_open(ui: &mut Ui, trigger: Id) -> bool {
    ui.local::<PopupState>(trigger).open && is_active_popup(ui, menu_part_id(trigger))
}

/// Returns the hit-test id of the transparent scrim barrier paired with `popup_id`.
#[must_use]
pub fn popup_scrim_id(popup_id: impl Into<Id>) -> Id {
    popup_id.into().join("scrim")
}

/// Returns `true` when any pointer button pressed the scrim barrier of `popup_id` this frame.
#[must_use]
pub fn popup_scrim_pressed(ui: &Ui, popup_id: impl Into<Id>) -> bool {
    ui.edit(popup_scrim_id(popup_id)) == Some(Edit::Begin)
}

/// Wraps a positioned or pinned overlay `content` (such as a [`popover_frame`] with `.pin(...)`)
/// with a full-viewport transparent pointer barrier keyed by `popup_id`.
///
/// The barrier intercepts primary and middle presses outside `content` so dismissing clicks
/// never leak to underlying controls or re-trigger the popup's own anchor on release, while
/// letting secondary (right) clicks pass through so right-clicking elsewhere dismisses the open
/// popup and opens a new context menu in one click.
#[must_use]
pub fn popup_scrim(popup_id: impl Into<Id>, content: El) -> El {
    let scrim = block(Len::Fill, Len::Fill)
        .capture_buttons(Buttons::PRIMARY | Buttons::MIDDLE)
        .pass_through_buttons(Buttons::SECONDARY)
        .id(popup_scrim_id(popup_id));
    stack([scrim, content])
        .full()
        .overlay()
        .pass_through_buttons(Buttons::SECONDARY)
}

/// Crisp vector chevron triangle (never falls back to font tofu boxes).
#[must_use]
pub fn chevron(open: bool, color: Color) -> El {
    let key = CanvasKey::new(0x6368_6576).bool(open).color(color).finish();
    canvas_keyed(key, move |r| {
        let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let (hw, hh) = (r.w * 0.34, r.h * 0.22);
        let mut p = Path::new();
        if open {
            p.move_to(Point::new(cx - hw, cy + hh));
            p.line_to(Point::new(cx, cy - hh));
            p.line_to(Point::new(cx + hw, cy + hh));
        } else {
            p.move_to(Point::new(cx - hw, cy - hh));
            p.line_to(Point::new(cx + hw, cy - hh));
            p.line_to(Point::new(cx, cy + hh));
        }
        p.close();
        vec![Draw::fill(p, solid(color))]
    })
    .size(10.0, 10.0)
    .fixed()
}

/// One popup item row. Does NOT set `w(Len::Fill)` because the enclosing pinned `col` already uses
/// `Align::Stretch` + `min_w(anchor_width)`; setting `Len::Fill` on children inside a pinned overlay
/// would stretch the popup across the entire root viewport width.
fn popup_item(ui: &mut Ui, t: &Tokens, id: Id, text: &str, lit: bool, role: &'static str) -> El {
    let hovered = morf_kit::hover(ui, t, id);
    let focused = ui.focus_visible(id);
    let state = State::interactive(hovered > 0.0, false, focused, lit);
    let mut surf = plane::surface(
        t,
        Role::Control,
        Role::Floating,
        Emphasis::Quiet,
        state,
        hovered,
        0.0,
    );
    // Clipped/tightly-packed popup rows use Ring::Inset so focus rings never clip or bleed.
    if let Some((rc, rw, _)) = surf.ring {
        surf.ring = Some((rc, rw, Ring::Inset));
    }
    let accent = t.tone(Tone::Accent);
    let mut parts = Vec::with_capacity(2);
    if lit && t.chrome.gradient_accent {
        parts.push(block(t.stroke.bold, Len::Fill).fill(accent).fixed());
    }
    parts.push(ink_text(t, text, Type::Label, Face::Body, surf.ink));
    let pad_l = if lit && t.chrome.gradient_accent {
        t.space.xs
    } else {
        t.space.s
    };
    plane::apply(
        row(parts)
            .gap(t.space.xs)
            .align(Align::Center)
            .h(t.size.control)
            .pad((pad_l, 0.0)),
        &surf,
    )
    .control(A11y::new(text, role))
    .id(id)
}

/// Crisp vector close (`×`) glyph (never falls back to font tofu boxes).
fn close_glyph(color: Color) -> El {
    let key = CanvasKey::new(0x636c_6f73).color(color).finish();
    canvas_keyed(key, move |r| {
        let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let h = r.w.min(r.h) * 0.32;
        let mut p = Path::new();
        p.move_to(Point::new(cx - h, cy - h));
        p.line_to(Point::new(cx + h, cy + h));
        p.move_to(Point::new(cx + h, cy - h));
        p.line_to(Point::new(cx - h, cy + h));
        vec![Draw::stroke(p, solid(color), stroke(1.4, true))]
    })
    .size(10.0, 10.0)
    .fixed()
}

fn apply_popup_chrome(t: &Tokens, el: El) -> El {
    let surf = plane::surface(
        t,
        Role::Floating,
        Role::Canvas,
        Emphasis::Tonal,
        State::NONE,
        0.0,
        0.0,
    );
    // Children resolve against the same overlay ground that the frame paints.
    // Capturing all buttons prevents clicks on popup padding from bubbling up ancestry.
    plane::apply(el.plane(morf_kit::PlaneRole::Overlay), &surf).capture_buttons(Buttons::ALL)
}

#[test]
fn popup_edges_depend_on_contrast_and_never_on_accent_gradients() {
    let mut t = Tokens::studio();
    for ramp in [false, true] {
        t.chrome.gradient_accent = ramp;
        let popup = |t: &Tokens| apply_popup_chrome(t, col(Vec::<El>::new()));
        assert!(popup(&t).style.stroke_fill().is_none());
        assert!(
            popup(&t.clone().high_contrast())
                .style
                .stroke_fill()
                .is_some()
        );
    }
}

/// Vertical cap for `select` popups (~9 rows, clamped to the largest room above or below the
/// trigger) so long option lists scroll cleanly inside the viewport without overlapping their
/// trigger.
fn select_max_height(ui: &Ui, t: &Tokens, base_id: Id) -> f32 {
    let default_cap = (t.size.control * 9.0).max(200.0);
    let vh = ui.viewport().layout_size().h;
    if !vh.is_finite() || vh <= 0.0 {
        return default_cap;
    }
    let avail = ui.rect(base_id).map_or(vh, |r| {
        let below = (vh - (r.y + r.h)).max(0.0);
        let above = r.y.max(0.0);
        below.max(above)
    });
    let room = (avail - t.space.s).max(t.size.control * 3.0);
    default_cap.min(room)
}

fn popup_box(t: &Tokens, items: Vec<El>, pin: Pin, id: Id, width: f32, max_h: f32) -> El {
    let el = col(items)
        .gap(t.space.hair)
        .pad(t.space.xxs)
        .align(Align::Stretch)
        .min_w(width)
        .max_h(max_h)
        .scroll_y();
    apply_popup_chrome(t, el).id(id).pin(pin)
}

/// Header specification for [`popover_frame`]: optional title, optional inline center slot
/// (such as a compact search field on the same header row), right-side close (`×`) button
/// (id `"{id}.close"`), and optional trailing action elements placed before the close button.
#[derive(Debug, Clone, Default)]
pub struct PopoverHeader<'a> {
    pub title: Option<&'a str>,
    pub center: Option<El>,
    pub show_close: bool,
    pub actions: Vec<El>,
}

impl<'a> PopoverHeader<'a> {
    /// Header displaying `title` and a right-side close (`×`) button.
    #[must_use]
    pub fn titled(title: &'a str) -> Self {
        Self {
            title: Some(title),
            center: None,
            show_close: true,
            actions: Vec::new(),
        }
    }

    /// Places an inline flexible element (e.g. a search field) directly on the header row
    /// between the title and trailing actions, eliminating wasted vertical chrome rows.
    #[must_use]
    pub fn center(mut self, el: El) -> Self {
        self.center = Some(el);
        self
    }

    /// Shows or hides the right-side close (`×`) button.
    #[must_use]
    pub fn close(mut self, show_close: bool) -> Self {
        self.show_close = show_close;
        self
    }

    /// Sets trailing header actions placed immediately left of the close button.
    #[must_use]
    pub fn actions(mut self, actions: Vec<El>) -> Self {
        self.actions = actions;
        self
    }
}

fn popover_close_button(ui: &mut Ui, t: &Tokens, id: &str) -> El {
    let hovered = morf_kit::hover(ui, t, id);
    let focused = ui.focus_visible(id);
    let state = State::interactive(hovered > 0.0, false, focused, false);
    let mut surf = plane::surface(
        t,
        Role::Control,
        Role::Floating,
        Emphasis::Quiet,
        state,
        hovered,
        0.0,
    );
    surf.radius = t.chrome.field.radius;
    if let Some((rc, rw, _)) = surf.ring {
        surf.ring = Some((rc, rw, Ring::Inset));
    }
    let side = (t.size.control - t.space.xs).max(t.size.line);
    let ink = t.tone(Tone::Dim).mix(surf.ink, hovered);
    plane::apply(
        row([close_glyph(ink)])
            .center()
            .size(side, side)
            .fixed()
            .control(A11y::new("Close", "button"))
            .id(id),
        &surf,
    )
}

/// Returns `true` when a popover using [`popover_frame`] should dismiss this frame: its close
/// button (`"{popover_id}.close"`) was activated, its [`popup_scrim`] barrier was pressed,
/// `Escape` was pressed, or a press landed outside `anchor` (if provided) and `popover_id`.
#[must_use]
pub fn dismiss_popover(ui: &Ui, anchor: Option<&str>, popover_id: &str) -> bool {
    let close_id = format!("{popover_id}.close");
    if activated(ui, &close_id) || popup_scrim_pressed(ui, popover_id) {
        return true;
    }
    match anchor {
        Some(a) => ui.dismissed(&[a, popover_id]),
        None => ui.dismissed(&[popover_id]),
    }
}

/// Canonical popover container: one tonal surface, one radius (`t.chrome.popup.radius`), one floating
/// elevation shadow, an optional [`PopoverHeader`] (title, trailing actions, and `×` close button
/// with id `"{id}.close"`), and `body` separated by spacing. Does not set `w(Len::Fill)` so
/// pinned overlays stay sized to their content or caller-supplied width.
pub fn popover_frame(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    header: Option<PopoverHeader<'_>>,
    body: Vec<El>,
) -> El {
    let pc = t.chrome.popup;
    let mut sections: Vec<El> = Vec::new();
    if let Some(h) = header
        && (h.title.is_some() || h.center.is_some() || h.show_close || !h.actions.is_empty())
    {
        let mut head = Vec::with_capacity(h.actions.len() + 3);
        if let Some(title) = h.title {
            head.push(ink_text(t, title, Type::Label, Face::Head, t.tone(pc.ink)).lines(1));
        }
        if let Some(center) = h.center {
            head.push(center.flex(1.0));
        } else {
            head.push(spacer());
        }
        head.extend(h.actions);
        if h.show_close {
            let close_id = format!("{id}.close");
            head.push(popover_close_button(ui, t, &close_id));
        }
        sections.push(
            row(head)
                .gap(t.space.s)
                .align(Align::Center)
                .min_h(t.size.control),
        );
        if !body.is_empty() {
            sections.push(col(body).gap(t.space.s).align(Align::Stretch));
        }
    } else {
        sections.extend(body);
    }
    let el = col(sections)
        .gap(t.space.s)
        .pad(t.space.m)
        .align(Align::Stretch);
    apply_popup_chrome(t, el).id(id)
}

/// A trigger showing `options[selected]`; a press opens the options in a menu pinned under it
/// (flipping above near the bottom edge). Picking one, Escape or a press outside closes it.
/// Opening any `select` or `action_menu` closes any other open popup via the shared active-popup
/// coordinator. While open, `ArrowUp`/`ArrowDown`/`PageUp`/`PageDown`/`Home`/`End` move only the
/// highlight cursor (and scroll the menu so the highlighted row stays visible) without mutating
/// `*selected`; `Enter`/`Space` commits and closes; `Escape` reverts and closes.
/// Shared list/menu keyboard navigation reducer used by both [`select_pinned`] and [`action_menu`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListNavCmd {
    Move(usize),
    Confirm,
    EnterSubmenu,
    LeaveSubmenu,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ListNavConfig {
    pub len: usize,
    pub columns: usize,
    pub page_rows: usize,
    pub wrap: bool,
    pub has_parent: bool,
}

pub(crate) fn step_list_nav(
    key: Key,
    cur: Option<usize>,
    cfg: ListNavConfig,
    is_enabled: impl Fn(usize) -> bool,
) -> Option<ListNavCmd> {
    let n = cfg.len;
    if n == 0 {
        return None;
    }
    let cols = cfg.columns.max(1);
    let step_dir = |from: Option<usize>, forward: bool| -> Option<usize> {
        if cfg.wrap {
            let start = match (from, forward) {
                (Some(i), true) => i + 1,
                (Some(i), false) => i + n - 1,
                (None, true) => 0,
                (None, false) => n - 1,
            };
            (0..n)
                .map(|k| (start + if forward { k } else { n * 2 - k }) % n)
                .find(|&i| is_enabled(i))
        } else {
            let i = from.unwrap_or(0).min(n - 1);
            let next = if forward {
                (i + 1).min(n - 1)
            } else {
                i.saturating_sub(1)
            };
            is_enabled(next).then_some(next)
        }
    };
    let next = match key {
        Key::Down | Key::Up if cols > 1 && cur.is_some() => {
            let from = cur?;
            let to = if key == Key::Down {
                from.checked_add(cols)
            } else {
                from.checked_sub(cols)
            };
            Some(to.filter(|&i| i < n && is_enabled(i)).unwrap_or(from))
        }
        Key::Left | Key::Right if cols > 1 => step_dir(cur, key == Key::Right),
        Key::Down => step_dir(cur, true),
        Key::Up => step_dir(cur, false),
        Key::PageDown if cfg.page_rows > 0 => {
            let next = (cur.unwrap_or(0) + cfg.page_rows).min(n - 1);
            is_enabled(next).then_some(next)
        }
        Key::PageUp if cfg.page_rows > 0 => {
            let next = cur.unwrap_or(0).saturating_sub(cfg.page_rows);
            is_enabled(next).then_some(next)
        }
        Key::Home => (0..n).find(|&i| is_enabled(i)),
        Key::End => (0..n).rev().find(|&i| is_enabled(i)),
        Key::Left if cfg.has_parent => return Some(ListNavCmd::LeaveSubmenu),
        Key::Right => return Some(ListNavCmd::EnterSubmenu),
        Key::Enter | Key::Space => return Some(ListNavCmd::Confirm),
        _ => return None,
    };
    next.map(ListNavCmd::Move)
}

/// Option `i` has the id `"{id}:{i}"` and the menu `"{id}:menu"`.
pub fn select(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    selected: &mut usize,
    options: &[&str],
) -> Response {
    select_pinned(ui, t, id, selected, options, Pin::to(id))
}

/// Same as [`select`], with an explicit [`Pin`] placement (for example `Pin::to(id).above()`)
/// applied directly to the floating option list inside the shared [`popup_scrim`] barrier.
pub fn select_pinned(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    selected: &mut usize,
    options: &[&str],
    pin: Pin,
) -> Response {
    let base_id = Id::of(id);
    let popup_id = menu_part_id(base_id);
    let before = *selected;
    let st = *ui.local::<PopupState>(base_id);
    let mut open = st.open && is_active_popup(ui, popup_id);
    let mut highlight = st.highlight;
    let mut submitted = false;
    let mut opened_now = false;
    let mut key_moved = false;
    let max_h = select_max_height(ui, t, base_id);
    let row_step = (t.size.control + t.space.hair).max(1.0);
    let page_rows = ((max_h / row_step).floor() as usize).max(1);

    if open && options.is_empty() {
        open = false;
        release_active_popup(ui, popup_id);
    } else if open {
        let clicked_opt = (0..options.len()).find(|&i| ui.clicked(part_id(base_id, i)));
        let escape = unconsumed_escape(ui);
        let scrim_pressed = popup_scrim_pressed(ui, popup_id);
        let outside = scrim_pressed || ui.clicked_outside(&[popup_id.as_str()]);
        let trigger_click = ui.clicked(base_id);
        if let Some(i) = clicked_opt {
            *selected = i;
            open = false;
            submitted = true;
        } else if escape || outside || trigger_click {
            if escape {
                consume_escape(ui);
            }
            if scrim_pressed && ui.focused(popup_scrim_id(popup_id)) {
                ui.blur();
            }
            open = false;
        } else {
            let focus_k = ui.focus_key();
            let focused_opt =
                (0..options.len()).find(|&i| focus_k == Some(part_id(base_id, i).as_str()));
            let focus_here = focus_k.is_none()
                || focus_k == Some(base_id.as_str())
                || focus_k == Some(popup_id.as_str())
                || focused_opt.is_some();
            if focus_here {
                highlight = highlight.min(options.len() - 1);
                let nav_cfg = ListNavConfig {
                    len: options.len(),
                    columns: 1,
                    page_rows,
                    wrap: false,
                    has_parent: false,
                };
                for ki in 0..ui.keys().len() {
                    let k = ui.keys()[ki];
                    if k.mods.ctrl || k.mods.alt || k.mods.meta {
                        continue;
                    }
                    match step_list_nav(k.key, Some(highlight), nav_cfg, |_| true) {
                        Some(ListNavCmd::Move(next)) => {
                            highlight = next;
                            key_moved = true;
                        }
                        Some(ListNavCmd::Confirm) => {
                            *selected = focused_opt.filter(|_| !key_moved).unwrap_or(highlight);
                            open = false;
                            submitted = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            if open {
                let wy = ui.wheel_in(popup_id).y;
                if wy > 1e-4 {
                    highlight = (highlight + 1).min(options.len() - 1);
                } else if wy < -1e-4 {
                    highlight = highlight.saturating_sub(1);
                }
            }
        }
        if !open {
            release_active_popup(ui, popup_id);
        }
    } else {
        if st.open {
            release_active_popup(ui, popup_id);
        }
        if activated(ui, base_id) && !options.is_empty() {
            open = true;
            opened_now = true;
            highlight = (*selected).min(options.len() - 1);
            claim_active_popup(ui, popup_id);
        }
    }

    if open && (opened_now || key_moved) {
        let pad = t.space.xxs;
        let row_top = pad + highlight as f32 * row_step;
        let row_bot = row_top + t.size.control;
        let view_h = ui
            .rect(popup_id)
            .map(|r| r.h)
            .filter(|&h| h > 0.0)
            .unwrap_or(max_h);
        let cur = ui.scroll_y(popup_id);
        let next = if row_top - pad < cur {
            (row_top - pad).max(0.0)
        } else if row_bot + pad > cur + view_h {
            (row_bot + pad - view_h).max(0.0)
        } else {
            cur
        };
        if (next - cur).abs() > 1e-4 {
            ui.set_scroll_y(popup_id, next);
        }
    }

    {
        let st_mut = ui.local::<PopupState>(base_id);
        st_mut.open = open;
        st_mut.highlight = highlight;
    }

    let hovered = morf_kit::hover(ui, t, base_id);
    let shown = options.get(*selected).copied().unwrap_or_default();
    let mut state = State::interactive(hovered > 0.0, false, ui.focus_visible(base_id), false);
    if open {
        state = state.with(State::OPEN);
    }
    // Focus ring renders ONLY on `focus_visible` (never on `open` alone), via `plane::apply`'s
    // blur-0 spread shadow so pre-existing shadows and `.stroke()` borders survive intact.
    let surf = plane::field(t, state, hovered);
    let chev_ink = if open {
        t.tone(Tone::Accent)
    } else {
        t.tone(Tone::Dim)
    };
    let mut el = plane::apply(
        row([
            ink_text(t, shown, Type::Label, Face::Body, surf.ink),
            spacer(),
            chevron(open, chev_ink),
        ])
        .gap(t.space.xs)
        .align(Align::Center)
        .h(t.size.control)
        .pad((t.space.s, 0.0)),
        &surf,
    )
    .control(A11y::new(shown, "combobox").value(if open { "expanded" } else { "collapsed" }))
    .id(base_id);
    if open {
        let items: Vec<El> = options
            .iter()
            .enumerate()
            .map(|(i, s)| popup_item(ui, t, part_id(base_id, i), s, i == highlight, "option"))
            .collect();
        let width = ui.rect(base_id).map_or(t.size.knob * 2.0, |r| r.w);
        el.children.push(popup_scrim(
            popup_id,
            popup_box(t, items, pin, popup_id, width, max_h),
        ));
    }
    Response {
        changed: *selected != before,
        submitted,
        el,
    }
}

fn clamp_modal_axis(viewport: f32, preferred: f32, min: f32, margin: f32) -> f32 {
    if !viewport.is_finite() || viewport <= 0.0 {
        return 0.0;
    }
    let clean_margin = if margin.is_finite() {
        margin.max(0.0)
    } else {
        0.0
    };
    let available = (viewport - 2.0 * clean_margin).max(0.0);
    let clean_min = if min.is_finite() { min.max(0.0) } else { 0.0 };
    let floor = clean_min.min(available);
    let pref = if preferred.is_nan() { floor } else { preferred };
    pref.clamp(floor, available)
}

/// Computes viewport-safe `(width, height)` bounds for a modal or dialog surface.
///
/// Leaves `margin` pixels on each edge (`available = (viewport - 2 * margin).max(0.0)`), clamps
/// `preferred` into `min.min(available)..=available` per axis, and sanitizes non-finite or
/// negative inputs so the returned dimensions are always finite and non-negative without panicking.
#[must_use]
pub fn clamped_modal_bounds(
    viewport: (f32, f32),
    preferred: (f32, f32),
    min: (f32, f32),
    margin: f32,
) -> (f32, f32) {
    (
        clamp_modal_axis(viewport.0, preferred.0, min.0, margin),
        clamp_modal_axis(viewport.1, preferred.1, min.1, margin),
    )
}

/// Full-stage inset rounded dashed drop-zone highlight frame (`pass_through`, keyed-canvas cached).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn dashed_drop_frame(
    accent: Color,
    wash_alpha: f32,
    ring_alpha: f32,
    inset: f32,
    radius: f32,
    stroke_width: f32,
    dash: f32,
    gap: f32,
) -> El {
    let key = CanvasKey::new(0x6472_6f70)
        .color(accent)
        .f32(wash_alpha)
        .f32(ring_alpha)
        .f32(inset)
        .f32(radius)
        .f32(stroke_width)
        .f32(dash)
        .f32(gap)
        .finish();
    canvas_keyed(key, move |bounds| {
        let w = (bounds.w - inset * 2.0).max(0.0);
        let h = (bounds.h - inset * 2.0).max(0.0);
        if w <= 2.0 || h <= 2.0 {
            return Vec::new();
        }
        let rect = GeomRect::new(inset, inset, w, h);
        let mut frame_path = Path::new();
        frame_path.rounded_rect(rect, radius);
        let style = StrokeStyle {
            width: stroke_width,
            cap: Cap::Round,
            dash: vec![dash, gap],
            ..StrokeStyle::default()
        };
        vec![
            Draw::fill(frame_path.clone(), solid(accent.with_alpha(wash_alpha))),
            Draw::stroke(frame_path, solid(accent.with_alpha(ring_alpha)), style),
        ]
    })
    .full()
    .pass_through()
}
