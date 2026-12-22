//! A menu of commands: checks, shortcuts, submenus and separators, from one list.

use morf::Ui;
use morf::prelude::{A11y, Align, Cursor, El, Id, Key, Len, Pin, block, col, row, spacer};
use morf_kit::behavior::{Cx, Dismiss, DismissCause};
use morf_kit::plane::{self, Emphasis, Ring, Role, State};
use morf_kit::{Face, Symbol, Tokens, Tone, Type, hover, ink_text, part_id, symbol};

use crate::{
    apply_popup_chrome, claim_active_popup, is_active_popup, menu_part_id, release_active_popup,
};

/// Seconds the pointer rests on a row before submenus follow it, so the way to an open submenu
/// may cross its neighbours.
const HOVER_INTENT_S: f64 = 0.18;

#[derive(Debug, Clone, PartialEq)]
enum Kind<M> {
    Command(M),
    Submenu(Vec<MenuItem<M>>),
    Separator,
}

/// One row of an [`action_menu`]: an [`item`], a [`submenu`] or a [`separator`].
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub struct MenuItem<M> {
    kind: Kind<M>,
    label: String,
    shortcut: Option<String>,
    checked: Option<bool>,
    enabled: bool,
}

impl<M> MenuItem<M> {
    fn new(kind: Kind<M>, label: String) -> Self {
        let enabled = !matches!(kind, Kind::Separator);
        Self {
            kind,
            label,
            shortcut: None,
            checked: None,
            enabled,
        }
    }
    /// Shows a check mark while `on`. The caller flips it when the item is picked.
    pub fn toggle(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }
    /// The keys that do the same, shown at the row's end. The menu does not listen for them.
    pub fn shortcut(mut self, keys: impl Into<String>) -> Self {
        self.shortcut = Some(keys.into());
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.enabled = !disabled && !matches!(self.kind, Kind::Separator);
        self
    }
    fn children(&self) -> Option<&[Self]> {
        match &self.kind {
            Kind::Submenu(items) if self.enabled => Some(items),
            _ => None,
        }
    }
}

/// A command; picking it returns `message`.
pub fn item<M>(label: impl Into<String>, message: M) -> MenuItem<M> {
    MenuItem::new(Kind::Command(message), label.into())
}

/// A row that opens `items` beside it.
pub fn submenu<M>(
    label: impl Into<String>,
    items: impl IntoIterator<Item = MenuItem<M>>,
) -> MenuItem<M> {
    MenuItem::new(Kind::Submenu(items.into_iter().collect()), label.into())
}

pub fn separator<M>() -> MenuItem<M> {
    MenuItem::new(Kind::Separator, String::new())
}

#[derive(Debug, Default)]
struct MenuState {
    open: bool,
    /// The row of each open submenu, outermost first.
    path: Vec<usize>,
    /// The row the keyboard is on, in the deepest open menu.
    cursor: Option<usize>,
    /// The row under the pointer and since when.
    rest: Option<(Id, f64)>,
    /// What had the keyboard focus before, when it was the keyboard that gave it.
    opener: Option<Id>,
}

/// One open menu: the id its rows hang off, and the rows.
struct Level<'m, M> {
    base: Id,
    items: &'m [MenuItem<M>],
}

impl<M> Level<'_, M> {
    fn popup(&self) -> Id {
        menu_part_id(self.base)
    }
    fn row(&self, i: usize) -> Id {
        part_id(self.base, i)
    }
    /// The next enabled row from `from` going `step`, round the end.
    fn next(&self, from: Option<usize>, forward: bool) -> Option<usize> {
        let n = self.items.len();
        let start = match (from, forward) {
            (Some(i), true) => i + 1,
            (Some(i), false) => i + n - 1,
            (None, true) => 0,
            (None, false) => n.saturating_sub(1),
        };
        (0..n)
            .map(|k| (start + if forward { k } else { n * 2 - k }) % n)
            .find(|&i| self.items[i].enabled)
    }
}

/// The open menus along `path`, outermost first. Cuts `path` where it no longer leads anywhere.
fn levels<'m, M>(base: Id, items: &'m [MenuItem<M>], path: &mut Vec<usize>) -> Vec<Level<'m, M>> {
    let mut out = vec![Level { base, items }];
    for (depth, &i) in path.iter().enumerate() {
        let Some(level) = out.last() else { break };
        let Some(items) = level.items.get(i).and_then(MenuItem::children) else {
            path.truncate(depth);
            break;
        };
        let base = level.row(i);
        out.push(Level { base, items });
    }
    out
}

/// A menu pinned under `anchor` while `*open`. Returns it, and the message of the item picked.
///
/// ```
/// # use morf::prelude::{El, Ui};
/// # use morf_kit::Tokens;
/// use morf_kit_overlay::{action_menu, item, separator, submenu};
/// #[derive(Clone, Copy, PartialEq)]
/// enum Do { Copy, Paste, Snap, Export(u32) }
/// # fn view(ui: &mut Ui, t: &Tokens, open: &mut bool, snap: bool) -> (El, Option<Do>) {
/// action_menu(ui, t, "edit", open, [
///     item("Copy", Do::Copy).shortcut("Ctrl+C"),
///     item("Paste", Do::Paste).shortcut("Ctrl+V"),
///     separator(),
///     item("Snap to grid", Do::Snap).toggle(snap),
///     submenu("Export", [item("44.1 kHz", Do::Export(44_100)), item("48 kHz", Do::Export(48_000))]),
/// ])
/// # }
/// ```
///
/// The arrow keys move, Right and Left enter and leave a submenu, Enter or Space picks. Escape
/// closes one menu at a time, a press outside all of them. The ids are those of [`crate::menu`]:
/// rows `"{anchor}:{i}"` and the menu `"{anchor}:menu"`; a submenu's hang off its own row.
pub fn action_menu<M>(
    ui: &mut Ui,
    t: &Tokens,
    anchor: impl Into<Id>,
    open: &mut bool,
    items: impl IntoIterator<Item = MenuItem<M>>,
) -> (El, Option<M>) {
    let base = anchor.into();
    let popup = menu_part_id(base);
    let mut items: Vec<MenuItem<M>> = items.into_iter().collect();
    let mut state = std::mem::take(ui.local::<MenuState>(popup));
    if *open && !state.open {
        claim_active_popup(ui, popup);
        state = MenuState {
            open: true,
            opener: ui
                .focus_key()
                .map(Id::of)
                .filter(|id| ui.focus_visible(*id)),
            ..MenuState::default()
        };
        // Off the anchor, or Enter on a row would press the anchor too.
        ui.focus(popup);
    } else if *open && !is_active_popup(ui, popup) {
        *open = false;
    }
    *open &= !items.is_empty();

    let mut picked = None;
    if *open {
        let shown = levels(base, &items, &mut state.path);
        picked = steer(ui, &shown, &mut state);
        *open = picked.is_none();
    }
    // Every menu is a layer of its own, so Escape closes the innermost. One that has just opened
    // is a layer from this frame on.
    let popups: Vec<Id> = levels(base, &items, &mut state.path)
        .iter()
        .map(Level::popup)
        .collect();
    let keep: Vec<&str> = std::iter::once(base)
        .chain(popups.iter().copied())
        .map(|id| id.as_str())
        .collect();
    for (i, &layer) in popups.iter().enumerate() {
        let mut shown = *open;
        match Cx::new(ui).dismiss(layer, &keep, &Dismiss::new(), &mut shown) {
            Some(DismissCause::Escape) if i > 0 => {
                state.cursor = state.path.get(i - 1).copied();
                state.path.truncate(i - 1);
                // `Ui` drops the focus on Escape, but the menu is still open.
                ui.focus(popup);
            }
            Some(_) => *open = false,
            None => {}
        }
    }

    if !*open {
        if state.open {
            release_active_popup(ui, popup);
            let ours = |id: Id| popups.contains(&id);
            let focus = ui.focus_key().map(Id::of);
            match state.opener {
                Some(opener) if focus.is_none_or(ours) => ui.focus(opener),
                _ if focus.is_some_and(ours) => ui.blur(),
                _ => {}
            }
        }
        return (El::empty(), picked.and_then(|path| take(&mut items, &path)));
    }
    let el = draw(ui, t, base, &items, &mut state);
    *ui.local::<MenuState>(popup) = state;
    (el, None)
}

/// Moves through the open menus by pointer and keys. Returns the path of a picked command.
fn steer<M>(ui: &mut Ui, open: &[Level<'_, M>], state: &mut MenuState) -> Option<Vec<usize>> {
    let hot = open.iter().enumerate().find_map(|(depth, level)| {
        let i = (0..level.items.len()).find(|&i| ui.hovered(level.row(i)))?;
        Some((depth, i, level.row(i), &level.items[i]))
    });
    match hot {
        Some((depth, i, id, item)) if item.enabled => {
            let clicked = ui.clicked(id);
            let mut path = state.path[..depth].to_vec();
            path.push(i);
            if clicked && item.children().is_none() {
                return Some(path);
            }
            let now = ui.clock_s();
            let since = match state.rest {
                Some((was, since)) if was == id => since,
                _ => {
                    state.cursor = None;
                    now
                }
            };
            state.rest = Some((id, since));
            let follows = if item.children().is_some() {
                state.path.get(depth) == Some(&i)
            } else {
                path.pop();
                state.path.len() == depth
            };
            if !follows {
                if clicked || now - since >= HOVER_INTENT_S {
                    state.path = path;
                } else {
                    ui.request_frame();
                }
            }
        }
        _ => state.rest = None,
    }

    let deepest = open.last()?;
    for k in ui.keys() {
        if k.mods.ctrl || k.mods.alt || k.mods.meta {
            continue;
        }
        let on = state.cursor.and_then(|i| deepest.items.get(i).zip(Some(i)));
        match k.key {
            Key::Down => state.cursor = deepest.next(state.cursor, true),
            Key::Up => state.cursor = deepest.next(state.cursor, false),
            Key::Home => state.cursor = deepest.next(None, true),
            Key::End => state.cursor = deepest.next(None, false),
            Key::Left if open.len() > 1 => {
                state.path.truncate(open.len() - 1);
                state.cursor = state.path.pop();
                break;
            }
            Key::Right | Key::Enter | Key::Space => {
                let Some((item, i)) = on.filter(|(item, _)| item.enabled) else {
                    continue;
                };
                let mut path = state.path[..open.len() - 1].to_vec();
                path.push(i);
                if let Some(items) = item.children() {
                    let base = deepest.row(i);
                    state.path = path;
                    state.cursor = Level { base, items }.next(None, true);
                    break;
                }
                if k.key != Key::Right {
                    return Some(path);
                }
            }
            _ => {}
        }
    }
    None
}

/// The message at `path`, moved out of `items`.
fn take<M>(items: &mut Vec<MenuItem<M>>, path: &[usize]) -> Option<M> {
    let (&i, rest) = path.split_first()?;
    if i >= items.len() {
        return None;
    }
    match items.swap_remove(i).kind {
        Kind::Command(message) => Some(message),
        Kind::Submenu(mut items) => take(&mut items, rest),
        Kind::Separator => None,
    }
}

fn draw<M>(ui: &mut Ui, t: &Tokens, base: Id, items: &[MenuItem<M>], state: &mut MenuState) -> El {
    let shown = levels(base, items, &mut state.path);
    let last = shown.len() - 1;
    let mut menus = Vec::with_capacity(shown.len());
    for (depth, level) in shown.iter().enumerate() {
        let lit = if depth == last {
            state.cursor
        } else {
            state.path.get(depth).copied()
        };
        let checks = level.items.iter().any(|item| item.checked.is_some());
        let rows: Vec<El> = level
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| draw_row(ui, t, level.row(i), item, lit == Some(i), checks))
            .collect();
        let body = col(rows)
            .gap(t.space.hair)
            .pad(t.space.xxs)
            .align(Align::Stretch);
        let body = apply_popup_chrome(t, body)
            .a11y(A11y::new(level.base.as_str(), "menu"))
            .focusable()
            .id(level.popup());
        menus.push(if depth == 0 {
            let width = ui.rect(base).map_or(0.0, |r| r.w);
            body.min_w(width).pin(base.as_str())
        } else {
            body.pin(Pin::to(level.base.as_str()).right())
        });
    }
    let mut menus = menus.into_iter();
    let mut root = menus.next().unwrap_or_else(El::empty);
    root.children.extend(menus);
    root
}

fn draw_row<M>(ui: &mut Ui, t: &Tokens, id: Id, item: &MenuItem<M>, lit: bool, checks: bool) -> El {
    if matches!(item.kind, Kind::Separator) {
        // Not `rule`: a line that fills would stretch a pinned menu across the window.
        let line = block(Len::Fit, t.stroke.hairline).fill(t.tone(Tone::Hairline));
        return col([line]).pad((0.0, t.space.xxs)).align(Align::Stretch);
    }
    let h = if item.enabled { hover(ui, t, id) } else { 0.0 };
    let state = State::interactive(h > 0.0, false, ui.focus_visible(id), lit);
    let mut surf = plane::surface(
        t,
        Role::Control,
        Role::Floating,
        Emphasis::Quiet,
        state,
        h,
        0.0,
    );
    // Rows touch, so a ring drawn outside one would be cut off.
    if let Some((color, width, _)) = surf.ring {
        surf.ring = Some((color, width, Ring::Inset));
    }
    let faint = surf.ink.with_alpha(0.4);
    let ink = if item.enabled { surf.ink } else { faint };
    let mut parts = Vec::with_capacity(5);
    if checks {
        parts.push(if item.checked == Some(true) {
            symbol(t, Symbol::Check, ink)
        } else {
            block(t.size.icon, t.size.icon).fixed()
        });
    }
    parts.push(ink_text(t, item.label.as_str(), Type::Label, Face::Body, ink).lines(1));
    if matches!(item.kind, Kind::Submenu(_)) {
        parts.extend([spacer(), symbol(t, Symbol::Right, ink)]);
    } else if let Some(keys) = &item.shortcut {
        let ink = if item.enabled {
            t.tone(Tone::Dim)
        } else {
            faint
        };
        let keys = ink_text(t, keys.as_str(), Type::Caption, Face::Mono, ink).lines(1);
        parts.extend([spacer(), keys]);
    }
    let (role, value) = match (&item.kind, item.checked) {
        _ if !item.enabled => ("menuitem", "disabled"),
        (_, Some(true)) => ("menuitemcheckbox", "on"),
        (_, Some(false)) => ("menuitemcheckbox", "off"),
        (Kind::Submenu(_), None) => ("menuitem", if lit { "expanded" } else { "collapsed" }),
        _ => ("menuitem", ""),
    };
    let el = plane::apply(
        row(parts)
            .gap(t.space.s)
            .align(Align::Center)
            .h(t.size.control)
            .pad((t.space.s, 0.0)),
        &surf,
    )
    .a11y(A11y::new(item.label.as_str(), role).value(value))
    .id(id);
    if item.enabled {
        el.cursor(Cursor::Pointer)
    } else {
        el
    }
}
