#![forbid(unsafe_code)]
//! `morf-kit-overlay`: components that float above the editor or dock beside it. A select (a
//! trigger with a menu pinned under it), a menu pinned under any anchor, and a drawer — all
//! token-styled via [`Tokens::chrome`].

mod action_menu;
mod dock;
pub mod file_actions;

pub use action_menu::{MenuItem, action_menu, item, separator, submenu};
pub use dock::{Dock, DockPanel, Edge, Splitter, dock, splitter};
pub use file_actions::{FilePathAction, FilePathMenuActions, file_path_menu};

use std::cell::RefCell;
use std::collections::HashMap;

use morf::Ui;
use morf::geometry::{Point, Rect as GeomRect};
use morf::prelude::{A11y, Align, Color, Cursor, El, Id, Key, Len, block, col, row, spacer};
use morf::raw::{CanvasKey, Cap, Draw, Path, StrokeStyle, canvas_keyed};
use morf_kit::paint::{solid, stroke};
use morf_kit::plane::{self, Emphasis, Ring, Role, State};
use morf_kit::{Face, Response, Tokens, Tone, Type, activated, ink_text, part_id, rule};

#[derive(Debug, Default)]
struct ActivePopup {
    owner: Option<Id>,
}

#[derive(Debug, Default, Clone, Copy)]
struct PopupState {
    open: bool,
    highlight: usize,
    kb_nav: bool,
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
    .a11y(A11y::new(text, role))
    .focusable()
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
    plane::apply(el.plane(morf_kit::PlaneRole::Overlay), &surf)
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

fn popup_box(t: &Tokens, items: Vec<El>, anchor: &str, id: Id, width: f32) -> El {
    let el = col(items)
        .gap(t.space.hair)
        .pad(t.space.xxs)
        .align(Align::Stretch)
        .min_w(width);
    apply_popup_chrome(t, el).id(id).pin(anchor)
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
            .cursor(Cursor::Pointer)
            .a11y(A11y::new("Close", "button"))
            .focusable()
            .id(id),
        &surf,
    )
}

/// Returns `true` when a popover using [`popover_frame`] should dismiss this frame: its close
/// button (`"{popover_id}.close"`) was activated, `Escape` was pressed, or a press landed outside
/// `anchor` (if provided) and `popover_id`.
#[must_use]
pub fn dismiss_popover(ui: &Ui, anchor: Option<&str>, popover_id: &str) -> bool {
    let close_id = format!("{popover_id}.close");
    if activated(ui, &close_id) {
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
/// Opening any `select` or `menu` closes any other open popup via the shared active-popup
/// coordinator. While open, `ArrowUp`/`ArrowDown`/`Home`/`End` move only the highlight cursor
/// without mutating `*selected`; `Enter`/`Space` commits and closes; `Escape` reverts and closes.
/// Option `i` has the id `"{id}:{i}"` and the menu `"{id}:menu"`.
pub fn select(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    selected: &mut usize,
    options: &[&str],
) -> Response {
    let base_id = Id::of(id);
    let popup_id = menu_part_id(base_id);
    let before = *selected;
    let st = *ui.local::<PopupState>(base_id);
    let mut open = st.open && is_active_popup(ui, popup_id);
    let mut highlight = st.highlight;
    let mut submitted = false;

    if open && options.is_empty() {
        open = false;
        release_active_popup(ui, popup_id);
    } else if open {
        let clicked_opt = (0..options.len()).find(|&i| ui.clicked(part_id(base_id, i)));
        let escape = ui.keys().iter().any(|k| k.key == Key::Escape);
        let outside = ui.clicked_outside(&[base_id.as_str(), popup_id.as_str()]);
        let trigger_click = ui.clicked(base_id);
        if let Some(i) = clicked_opt {
            *selected = i;
            open = false;
            submitted = true;
        } else if escape || outside || trigger_click {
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
                let mut arrow_moved = false;
                let key_len = ui.keys().len();
                for ki in 0..key_len {
                    let k = ui.keys()[ki];
                    if k.mods.ctrl || k.mods.alt || k.mods.meta {
                        continue;
                    }
                    match k.key {
                        Key::Up => {
                            highlight = highlight.saturating_sub(1);
                            arrow_moved = true;
                        }
                        Key::Down => {
                            highlight = (highlight + 1).min(options.len() - 1);
                            arrow_moved = true;
                        }
                        Key::Home => {
                            highlight = 0;
                            arrow_moved = true;
                        }
                        Key::End => {
                            highlight = options.len() - 1;
                            arrow_moved = true;
                        }
                        Key::Enter | Key::Space => {
                            *selected = focused_opt.filter(|_| !arrow_moved).unwrap_or(highlight);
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
            highlight = (*selected).min(options.len() - 1);
            claim_active_popup(ui, popup_id);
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
    let surf = plane::surface(
        t,
        Role::Field,
        Role::Canvas,
        Emphasis::Tonal,
        state,
        hovered,
        0.0,
    );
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
    .a11y(A11y::new(shown, "combobox").value(if open { "expanded" } else { "collapsed" }))
    .focusable()
    .id(base_id);
    if open {
        let items: Vec<El> = options
            .iter()
            .enumerate()
            .map(|(i, s)| popup_item(ui, t, part_id(base_id, i), s, i == highlight, "option"))
            .collect();
        let width = ui.rect(base_id).map_or(t.size.knob * 2.0, |r| r.w);
        el.children.push(popup_box(t, items, id, popup_id, width));
    }
    Response {
        changed: *selected != before,
        submitted,
        el,
    }
}

/// A menu of `items` pinned under the element `anchor` while `*open`. Picking item `i` returns
/// `Some(i)` and closes it; Escape or a press outside the anchor and the menu closes it.
/// Opening any `menu` or `select` closes any other open popup via the shared active-popup
/// coordinator. While open, `ArrowUp`/`ArrowDown`/`Home`/`End` move the highlight, `Enter`/`Space`
/// commits the highlighted item, and `Escape` closes without picking. Item `i` has the id
/// `"{anchor}:{i}"` and the menu `"{anchor}:menu"`.
pub fn menu(
    ui: &mut Ui,
    t: &Tokens,
    anchor: &str,
    open: &mut bool,
    items: &[&str],
) -> (El, Option<usize>) {
    let base_id = Id::of(anchor);
    let popup_id = menu_part_id(base_id);
    if !*open || items.is_empty() {
        *open = false;
        let st = ui.local::<PopupState>(base_id);
        st.open = false;
        st.kb_nav = false;
        release_active_popup(ui, popup_id);
        return (El::empty(), None);
    }
    let st = *ui.local::<PopupState>(base_id);
    if !st.open {
        claim_active_popup(ui, popup_id);
        *ui.local::<PopupState>(base_id) = PopupState {
            open: true,
            highlight: 0,
            kb_nav: false,
        };
        let rows: Vec<El> = items
            .iter()
            .enumerate()
            .map(|(i, s)| popup_item(ui, t, part_id(base_id, i), s, false, "menuitem"))
            .collect();
        let width = ui.rect(base_id).map_or(t.size.knob * 2.0, |r| r.w);
        let el = popup_box(t, rows, anchor, popup_id, width).a11y(A11y::new(anchor, "menu"));
        return (el, None);
    }
    if !is_active_popup(ui, popup_id) {
        *open = false;
        let st_mut = ui.local::<PopupState>(base_id);
        st_mut.open = false;
        st_mut.kb_nav = false;
        return (El::empty(), None);
    }
    let clicked = (0..items.len()).find(|&i| ui.clicked(part_id(base_id, i)));
    if clicked.is_some() || ui.dismissed(&[base_id.as_str(), popup_id.as_str()]) {
        *open = false;
        let st_mut = ui.local::<PopupState>(base_id);
        st_mut.open = false;
        st_mut.kb_nav = false;
        release_active_popup(ui, popup_id);
        return (El::empty(), clicked);
    }
    let mut highlight = st.highlight.min(items.len() - 1);
    let mut kb_nav = st.kb_nav;
    let focus_k = ui.focus_key();
    let focused_opt = (0..items.len()).find(|&i| focus_k == Some(part_id(base_id, i).as_str()));
    let focus_here = focus_k == Some(base_id.as_str())
        || focus_k == Some(popup_id.as_str())
        || focused_opt.is_some();
    let mut arrow_moved = false;
    let key_len = ui.keys().len();
    for ki in 0..key_len {
        let k = ui.keys()[ki];
        if k.mods.ctrl || k.mods.alt || k.mods.meta {
            continue;
        }
        match k.key {
            Key::Up => {
                highlight = highlight.saturating_sub(1);
                kb_nav = true;
                arrow_moved = true;
            }
            Key::Down => {
                highlight = (highlight + 1).min(items.len() - 1);
                kb_nav = true;
                arrow_moved = true;
            }
            Key::Home => {
                highlight = 0;
                kb_nav = true;
                arrow_moved = true;
            }
            Key::End => {
                highlight = items.len() - 1;
                kb_nav = true;
                arrow_moved = true;
            }
            Key::Enter | Key::Space if kb_nav || focus_here => {
                let picked = focused_opt.filter(|_| !arrow_moved).unwrap_or(highlight);
                *open = false;
                let st_mut = ui.local::<PopupState>(base_id);
                st_mut.open = false;
                st_mut.kb_nav = false;
                release_active_popup(ui, popup_id);
                return (El::empty(), Some(picked));
            }
            _ => {}
        }
    }
    let wy = ui.wheel_in(popup_id).y;
    if wy > 1e-4 {
        highlight = (highlight + 1).min(items.len() - 1);
        kb_nav = true;
    } else if wy < -1e-4 {
        highlight = highlight.saturating_sub(1);
        kb_nav = true;
    }
    {
        let st_mut = ui.local::<PopupState>(base_id);
        st_mut.highlight = highlight;
        st_mut.kb_nav = kb_nav;
    }
    let rows: Vec<El> = items
        .iter()
        .enumerate()
        .map(|(i, s)| {
            popup_item(
                ui,
                t,
                part_id(base_id, i),
                s,
                kb_nav && i == highlight,
                "menuitem",
            )
        })
        .collect();
    let width = ui.rect(base_id).map_or(t.size.knob * 2.0, |r| r.w);
    let el = popup_box(t, rows, anchor, popup_id, width).a11y(A11y::new(anchor, "menu"));
    (el, None)
}

/// A drawer docked under the content it belongs to: `title` and `actions` over a rule, then
/// `body` in a column that scrolls under `"{id}.body"`. The panel is `id`.
#[must_use]
pub fn drawer(t: &Tokens, id: &str, title: &str, actions: Vec<El>, body: Vec<El>) -> El {
    let mut head = vec![
        ink_text(t, title, Type::Label, Face::Head, t.tone(Tone::Ink)),
        spacer(),
    ];
    head.extend(actions);
    let mut surf = plane::surface(
        t,
        Role::Group,
        Role::Canvas,
        Emphasis::Tonal,
        State::NONE,
        0.0,
        0.0,
    );
    surf.fill = Some(t.tone(Tone::Raised));
    plane::apply(
        col([
            row(head)
                .gap(t.space.s)
                .align(Align::Center)
                .h(t.size.control),
            rule(t),
            col(body)
                .gap(t.space.s)
                .align(Align::Stretch)
                .grow(1.0)
                .basis(0.0)
                .scroll()
                .id(format!("{id}.body")),
        ])
        .gap(t.space.s)
        .pad(t.space.m)
        .align(Align::Stretch)
        .w(Len::Fill),
        &surf,
    )
    .id(id)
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
