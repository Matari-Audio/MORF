//! A menu of commands: checks, shortcuts, submenus, headings and separators, from one list.

use morf::Ui;
use morf::geometry::Point;
use morf::prelude::{
    A11y, Align, Cursor, El, Id, Justify, Key, Len, Pin, Vec2, block, col, row, spacer,
};
use morf_kit::behavior::{Cx, Dismiss, DismissCause};
use morf_kit::plane::{self, Emphasis, Ring, Role, State};
use morf_kit::{Face, Symbol, Tokens, Tone, Type, focus_line, hover, ink_text, part_id, symbol};

use crate::{
    apply_popup_chrome, claim_active_popup, is_active_popup, menu_part_id, popup_scrim,
    popup_scrim_id, popup_scrim_pressed, release_active_popup,
};

/// Seconds the pointer rests on a row before submenus follow it, so the way to an open submenu
/// may cross its neighbours.
const HOVER_INTENT_S: f64 = 0.18;

#[derive(Debug, Clone)]
enum Kind<M> {
    Command(M),
    Submenu(Vec<MenuItem<M>>),
    Heading,
    Separator,
    Content(Box<El>),
}

/// One row of an [`action_menu`]: an [`item`], a [`submenu`], a [`heading`], a [`separator`] or
/// other [`content`].
#[derive(Debug, Clone)]
#[must_use]
pub struct MenuItem<M> {
    kind: Kind<M>,
    label: String,
    shortcut: Option<String>,
    checked: Option<bool>,
    selected: bool,
    stays: bool,
    tip: Option<String>,
    face: Option<El>,
    enabled: bool,
}

impl<M> MenuItem<M> {
    fn new(kind: Kind<M>, label: String) -> Self {
        let enabled = matches!(kind, Kind::Command(_) | Kind::Submenu(_));
        Self {
            kind,
            label,
            shortcut: None,
            checked: None,
            selected: false,
            stays: false,
            tip: None,
            face: None,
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
        self.enabled = !disabled && matches!(self.kind, Kind::Command(_) | Kind::Submenu(_));
        self
    }
    /// Lights the row as the current choice of its group.
    pub fn selected(mut self, on: bool) -> Self {
        self.selected = on;
        self
    }
    /// Leaves the menu open when this is picked.
    pub fn stays(mut self) -> Self {
        self.stays = true;
        self
    }
    pub fn tip(mut self, tip: impl Into<String>) -> Self {
        self.tip = Some(tip.into());
        self
    }
    /// Draws the row as `el`. The menu still picks it, names it and moves the keyboard over it.
    /// Its id is [`row_id`], for the hover.
    pub fn face(mut self, el: El) -> Self {
        self.face = Some(el);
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

/// A title over the rows that follow.
pub fn heading<M>(label: impl Into<String>) -> MenuItem<M> {
    MenuItem::new(Kind::Heading, label.into())
}

/// Anything else in a menu, such as a slider. Using it leaves the menu open.
pub fn content<M>(el: El) -> MenuItem<M> {
    MenuItem::new(Kind::Content(Box::new(el)), String::new())
}

/// The id of row `i` in the menu of `anchor`. Headings and separators count.
#[must_use]
pub fn row_id(anchor: impl Into<Id>, i: usize) -> Id {
    part_id(anchor.into(), i)
}

/// Where an [`action_menu`] opens and how it lays its rows out. `Default` hangs one column under
/// the start of the anchor.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[must_use]
pub struct MenuPlace {
    at: Option<Point>,
    end: bool,
    columns: usize,
    max_height: Option<f32>,
    blur: f32,
}

impl MenuPlace {
    /// Opens at `at`, for a right click, in viewport/layout-space coordinates (pinned via
    /// [`Pin::at`] so the menu flips and clamps cleanly inside the viewport).
    pub const fn at(at: Point) -> Self {
        Self {
            at: Some(at),
            end: false,
            columns: 1,
            max_height: None,
            blur: 0.0,
        }
    }
    /// Lines the menu up with the end of the anchor.
    pub const fn align_end(mut self) -> Self {
        self.end = true;
        self
    }
    /// Lays short rows side by side. The arrow keys then move both ways.
    pub const fn columns(mut self, columns: usize) -> Self {
        self.columns = columns;
        self
    }
    /// Scrolls the rows past this height.
    pub const fn max_height(mut self, height: f32) -> Self {
        self.max_height = Some(height);
        self
    }
    /// Blurs what a see-through menu covers.
    pub const fn backdrop_blur(mut self, radius: f32) -> Self {
        self.blur = radius;
        self
    }
}

impl From<Point> for MenuPlace {
    fn from(at: Point) -> Self {
        Self::at(at)
    }
}

impl From<Vec2> for MenuPlace {
    fn from(at: Vec2) -> Self {
        Self::at(Point::new(at.x, at.y))
    }
}

impl From<(f32, f32)> for MenuPlace {
    fn from((x, y): (f32, f32)) -> Self {
        Self::at(Point::new(x, y))
    }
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
    /// The enabled row `columns` away from `from`, or `from` at the edge.
    fn across(&self, from: usize, columns: usize, forward: bool) -> usize {
        let to = if forward {
            from.checked_add(columns)
        } else {
            from.checked_sub(columns)
        };
        to.filter(|&i| self.items.get(i).is_some_and(|item| item.enabled))
            .unwrap_or(from)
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
/// closes one menu at a time, a press outside all of them. Row ids are `"{anchor}:{i}"` and the
/// menu id is `"{anchor}:menu"`; a submenu's hang off its own row.
pub fn action_menu<M>(
    ui: &mut Ui,
    t: &Tokens,
    anchor: impl Into<Id>,
    open: &mut bool,
    items: impl IntoIterator<Item = MenuItem<M>>,
) -> (El, Option<M>) {
    action_menu_at(ui, t, anchor, MenuPlace::default(), open, items)
}

/// A cursor-anchored context menu pinned at layout-space `pos` (via [`Pin::at`], flipping and
/// clamping cleanly inside the viewport) while `*open`. Returns the floating menu element and the
/// message of the picked item.
///
/// Reuses [`action_menu_at`]'s rendering, submenu hover-intent, keyboard navigation, and
/// Escape / outside-click dismissal.
pub fn context_menu<M>(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    pos: impl Into<MenuPlace>,
    open: &mut bool,
    items: impl IntoIterator<Item = MenuItem<M>>,
) -> (El, Option<M>) {
    action_menu_at(ui, t, id, pos.into(), open, items)
}

/// An [`action_menu`] with a [`MenuPlace`].
pub fn action_menu_at<M>(
    ui: &mut Ui,
    t: &Tokens,
    anchor: impl Into<Id>,
    place: MenuPlace,
    open: &mut bool,
    items: impl IntoIterator<Item = MenuItem<M>>,
) -> (El, Option<M>) {
    let base = anchor.into();
    let popup = menu_part_id(base);
    let mut items: Vec<MenuItem<M>> = items.into_iter().collect();
    let mut state = std::mem::take(ui.local::<MenuState>(popup));
    // A caller may also close a menu by no longer calling for it.
    let opening = *open && (!state.open || ui.rect(popup).is_none());
    if opening {
        claim_active_popup(ui, popup);
        state = MenuState {
            open: true,
            cursor: items.iter().position(|i| i.selected && i.enabled),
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

    let scrim_id = popup_scrim_id(popup);
    let scrim_pressed = *open && !opening && popup_scrim_pressed(ui, popup);
    let mut picked = None;
    if scrim_pressed {
        *open = false;
    } else if *open && !opening {
        let shown = levels(base, &items, &mut state.path);
        picked = steer(ui, &shown, &mut state, place.columns.max(1));
        *open = picked.as_deref().is_none_or(|path| stays(&items, path));
    }
    // Every menu is a layer of its own, so Escape closes the innermost. One that has just opened
    // is a layer from this frame on.
    let popups: Vec<Id> = levels(base, &items, &mut state.path)
        .iter()
        .map(Level::popup)
        .collect();
    let keep: Vec<&str> = popups.iter().map(|id| id.as_str()).collect();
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
            let ours = |id: Id| popups.contains(&id) || id == scrim_id;
            let focus = ui.focus_key().map(Id::of);
            match state.opener {
                Some(opener) if !scrim_pressed && focus.is_none_or(ours) => ui.focus(opener),
                _ if focus.is_some_and(ours) => ui.blur(),
                _ => {}
            }
        }
        return (El::empty(), picked.and_then(|path| take(&mut items, &path)));
    }
    let el = popup_scrim(popup, draw(ui, t, base, place, &items, &mut state));
    *ui.local::<MenuState>(popup) = state;
    (el, picked.and_then(|path| take(&mut items, &path)))
}

/// Moves through the open menus by pointer and keys. Returns the path of a picked command.
fn steer<M>(
    ui: &mut Ui,
    open: &[Level<'_, M>],
    state: &mut MenuState,
    columns: usize,
) -> Option<Vec<usize>> {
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
    // Only the outermost menu has columns.
    let columns = if open.len() == 1 { columns } else { 1 };
    // A control in a `content` row has the keys while it has the focus.
    let first = open.first()?;
    if let Some(id) = ui.focus_key().map(Id::of) {
        // A screen reader may put the focus on a row.
        let row = (0..deepest.items.len()).find(|&i| deepest.row(i) == id);
        if row.is_some() {
            state.cursor = row;
        } else if id != first.base && id != first.popup() {
            return None;
        }
    }
    for k in ui.keys() {
        if k.mods.command() || k.mods.alt {
            continue;
        }
        let on = state.cursor.and_then(|i| deepest.items.get(i).zip(Some(i)));
        match k.key {
            Key::Down | Key::Up if columns > 1 && state.cursor.is_some() => {
                let down = k.key == Key::Down;
                state.cursor = state.cursor.map(|i| deepest.across(i, columns, down));
            }
            Key::Left | Key::Right if columns > 1 => {
                state.cursor = deepest.next(state.cursor, k.key == Key::Right);
            }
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

/// Whether the item at `path` leaves the menu open.
fn stays<M>(items: &[MenuItem<M>], path: &[usize]) -> bool {
    let Some((&i, rest)) = path.split_first() else {
        return false;
    };
    match items.get(i) {
        Some(item) if rest.is_empty() => item.stays,
        Some(item) => item.children().is_some_and(|items| stays(items, rest)),
        None => false,
    }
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
        Kind::Heading | Kind::Separator | Kind::Content(_) => None,
    }
}

fn draw<M>(
    ui: &mut Ui,
    t: &Tokens,
    base: Id,
    place: MenuPlace,
    items: &[MenuItem<M>],
    state: &mut MenuState,
) -> El {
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
        let columns = if depth == 0 { place.columns.max(1) } else { 1 };
        let mut rows = Vec::with_capacity(level.items.len());
        let mut side = Vec::new();
        for (i, item) in level.items.iter().enumerate() {
            let look = RowLook {
                lit: lit == Some(i),
                checks,
                centered: columns > 1,
            };
            let el = draw_row(ui, t, level.row(i), item, look);
            if columns > 1 && matches!(item.kind, Kind::Command(_) | Kind::Submenu(_)) {
                side.push(el);
                continue;
            }
            if !side.is_empty() {
                rows.push(side_by_side(t, columns, std::mem::take(&mut side)));
            }
            rows.push(el);
        }
        if !side.is_empty() {
            rows.push(side_by_side(t, columns, side));
        }
        let mut body = col(rows).gap(t.space.hair).align(Align::Stretch);
        if let Some(height) = place.max_height.filter(|_| depth == 0) {
            body = body.max_h(height).scroll().id(level.popup().join("rows"));
        }
        let body = col([body]).pad(t.space.xxs).align(Align::Stretch);
        let body = apply_popup_chrome(t, body)
            .control(A11y::new(level.base.as_str(), "menu"))
            .when(place.blur > 0.0, |el| el.backdrop_blur(place.blur))
            .id(level.popup());
        let menu = if depth > 0 {
            body.pin(Pin::to(level.base.as_str()).right())
        } else if let Some(at) = place.at {
            body.pin(Pin::at((at.x, at.y)))
        } else {
            let width = ui.rect(base).map_or(0.0, |r| r.w);
            let pin = Pin::to(base.as_str()).below();
            body.min_w(width)
                .pin(if place.end { pin.align_end() } else { pin })
        };
        menus.push(menu);
    }
    let mut menus = menus.into_iter();
    let mut root = menus.next().unwrap_or_else(El::empty);
    root.children.extend(menus);
    root
}

/// `items` read across `columns`, each as wide as its longest row. A grid would fill the window.
fn side_by_side(t: &Tokens, columns: usize, items: Vec<El>) -> El {
    let mut lanes: Vec<Vec<El>> = (0..columns).map(|_| Vec::new()).collect();
    for (i, el) in items.into_iter().enumerate() {
        lanes[i % columns].push(el);
    }
    row(lanes
        .into_iter()
        .map(|lane| col(lane).gap(t.space.hair).align(Align::Stretch).grow(1.0)))
    .gap(t.space.hair)
    .align(Align::Start)
}

#[derive(Clone, Copy)]
struct RowLook {
    lit: bool,
    checks: bool,
    centered: bool,
}

fn draw_row<M>(ui: &mut Ui, t: &Tokens, id: Id, item: &MenuItem<M>, look: RowLook) -> El {
    let RowLook {
        lit,
        checks,
        centered,
    } = look;
    if matches!(item.kind, Kind::Separator) {
        // Not `rule`: a line that fills would stretch a pinned menu across the window.
        let line = block(Len::Fit, t.stroke.hairline).fill(t.tone(Tone::Hairline));
        return col([line]).pad((0.0, t.space.xxs)).align(Align::Stretch);
    }
    if let Kind::Content(el) = &item.kind {
        return (**el).clone();
    }
    if matches!(item.kind, Kind::Heading) {
        let ink = t.tone(Tone::Dim);
        let title = ink_text(t, item.label.as_str(), Type::Caption, Face::Head, ink).lines(1);
        return row([title]).pad((t.space.s, t.space.xs));
    }
    let h = if item.enabled { hover(ui, t, id) } else { 0.0 };
    let state = State::interactive(h > 0.0, false, ui.focus_visible(id), lit || item.selected);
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
        _ if item.selected => ("menuitemcheckbox", "on"),
        (_, Some(false)) => ("menuitemcheckbox", "off"),
        (Kind::Submenu(_), None) => ("menuitem", if lit { "expanded" } else { "collapsed" }),
        _ => ("menuitem", ""),
    };
    let el = match &item.face {
        // A selected row already stands out.
        Some(face) => focus_line(t, face.clone(), lit && !item.selected),
        None => plane::apply(
            row(parts)
                .gap(t.space.s)
                .align(Align::Center)
                .when(centered, |el| el.justify(Justify::Center))
                .h(t.size.control)
                .pad((t.space.s, 0.0)),
            &surf,
        ),
    }
    .a11y(A11y::new(item.label.as_str(), role).value(value))
    .id(id);
    let el = match &item.tip {
        Some(tip) => el.tip(tip.as_str()),
        None => el,
    };
    if item.enabled {
        el.cursor(Cursor::Pointer)
    } else {
        el
    }
}
